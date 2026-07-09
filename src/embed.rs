//! Layer 1 of the ADR-0004 embedding boundary: an in-engine embedding client.
//!
//! `memory_embed_http` is the raw scalar function — text plus explicit
//! configuration in, `FLOAT[]` out — calling an OpenAI-compatible
//! `/embeddings` endpoint (OpenAI, Azure, Ollama, LiteLLM, vLLM, TEI, ...).
//! Hosts never call it directly: the `memory_embed(text)` macro supplies the
//! configuration from `mem.meta` keys (`embed_endpoint`, `embed_model`,
//! `embed_timeout_ms`, `embed_api_key_env` — see examples/embed.sql).
//!
//! A scalar function performing HTTP is sound where retained-connection SQL
//! was not (the P1 finding): invoke runs inside query execution on data DuckDB
//! hands it, touching no database state. The API key never enters SQL text or
//! extension tables: DuckDB's secrets manager has no C-API surface (validated
//! against v1.5.4 bindings), so `embed_api_key_env` names an environment
//! variable and the process environment is read here, at call time.
//!
//! All texts in a chunk are batched into one HTTP request. Failure is clean by
//! construction (ADR-0004): the error fails the calling query with a
//! `memory_embed:`-prefixed message and no state is touched — Layer 0
//! (host-provided vectors) remains fully usable.

use std::error::Error;
use std::time::Duration;

use duckdb::{
    core::{DataChunkHandle, LogicalTypeHandle, LogicalTypeId},
    vscalar::{ScalarFunctionSignature, VScalar},
    vtab::arrow::WritableVector,
    Connection,
};
use libduckdb_sys::duckdb_string_t;

/// Reads a VARCHAR argument cell. DuckDB's default NULL handling short-circuits
/// rows with any NULL argument before invoke (P1 finding), and the
/// `memory_embed` macro coalesces every configuration argument, so all cells
/// seen here are valid.
fn varchar_cell(input: &DataChunkHandle, col: usize, row: usize) -> String {
    let vector = input.flat_vector(col);
    let mut cell = unsafe { vector.as_slice_with_len::<duckdb_string_t>(input.len()) }[row];
    duckdb::types::DuckString::new(&mut cell).as_str().to_string()
}

fn embed_request(
    endpoint: &str,
    model: &str,
    timeout_ms: i64,
    api_key_env: &str,
    texts: &[String],
) -> Result<Vec<Vec<f32>>, Box<dyn Error>> {
    let mut body = serde_json::json!({ "input": texts });
    if !model.is_empty() {
        body["model"] = serde_json::json!(model);
    }

    let mut request = ureq::post(endpoint)
        .timeout(Duration::from_millis(timeout_ms.max(1) as u64))
        .set("Content-Type", "application/json");
    if !api_key_env.is_empty() {
        let key = std::env::var(api_key_env).map_err(|_| {
            format!("memory_embed: environment variable '{api_key_env}' (embed_api_key_env) is not set")
        })?;
        request = request.set("Authorization", &format!("Bearer {key}"));
    }

    let response = request.send_json(body).map_err(|e| match e {
        ureq::Error::Status(code, resp) => {
            let detail = resp.into_string().unwrap_or_default();
            let detail = detail.get(..200).unwrap_or(&detail);
            format!("memory_embed: endpoint returned HTTP {code}: {detail}")
        }
        ureq::Error::Transport(t) => format!("memory_embed: request to '{endpoint}' failed: {t}"),
    })?;

    let payload: serde_json::Value = response.into_json()?;
    let data = payload["data"]
        .as_array()
        .ok_or("memory_embed: response has no 'data' array (endpoint is not OpenAI-compatible?)")?;
    if data.len() != texts.len() {
        return Err(format!(
            "memory_embed: sent {} inputs but received {} embeddings",
            texts.len(),
            data.len()
        )
        .into());
    }

    // The API may return out of order; the `index` field is authoritative.
    let mut embeddings: Vec<Vec<f32>> = vec![Vec::new(); texts.len()];
    for item in data {
        let idx = item["index"].as_u64().unwrap_or(u64::MAX) as usize;
        let values = item["embedding"]
            .as_array()
            .ok_or("memory_embed: response item has no 'embedding' array")?;
        if idx >= embeddings.len() {
            return Err("memory_embed: response 'index' out of range".into());
        }
        embeddings[idx] = values
            .iter()
            .map(|v| v.as_f64().map(|f| f as f32))
            .collect::<Option<_>>()
            .ok_or("memory_embed: non-numeric value in 'embedding' array")?;
    }
    Ok(embeddings)
}

/// memory_embed_http(text, endpoint, model, timeout_ms, api_key_env) -> FLOAT[]
struct EmbedHttp;

impl VScalar for EmbedHttp {
    type State = ();

    fn invoke(
        _: &Self::State,
        input: &mut DataChunkHandle,
        output: &mut dyn WritableVector,
    ) -> Result<(), Box<dyn Error>> {
        let rows = input.len();
        let texts: Vec<String> = (0..rows).map(|r| varchar_cell(input, 0, r)).collect();
        // Configuration arguments come from scalar subqueries over mem.meta:
        // constant across the chunk, so row 0 speaks for all.
        let endpoint = varchar_cell(input, 1, 0);
        let model = varchar_cell(input, 2, 0);
        let timeout_ms =
            unsafe { input.flat_vector(3).as_slice_with_len::<i64>(rows) }[0];
        let api_key_env = varchar_cell(input, 4, 0);

        let embeddings = embed_request(&endpoint, &model, timeout_ms, &api_key_env, &texts)?;

        let mut list = output.list_vector();
        let flat: Vec<f32> = embeddings.iter().flatten().copied().collect();
        unsafe { list.set_child(&flat) };
        let mut offset = 0usize;
        for (row, embedding) in embeddings.iter().enumerate() {
            list.set_entry(row, offset, embedding.len());
            offset += embedding.len();
        }
        Ok(())
    }

    fn signatures() -> Vec<ScalarFunctionSignature> {
        vec![ScalarFunctionSignature::exact(
            vec![
                LogicalTypeHandle::from(LogicalTypeId::Varchar),
                LogicalTypeHandle::from(LogicalTypeId::Varchar),
                LogicalTypeHandle::from(LogicalTypeId::Varchar),
                LogicalTypeHandle::from(LogicalTypeId::Bigint),
                LogicalTypeHandle::from(LogicalTypeId::Varchar),
            ],
            LogicalTypeHandle::list(&LogicalTypeHandle::from(LogicalTypeId::Float)),
        )]
    }

    /// HTTP-backed: never let the optimizer fold a call away or reuse it
    /// across statements as a constant.
    fn volatile() -> bool {
        true
    }
}

pub fn register_scalar(con: &Connection) -> duckdb::Result<()> {
    con.register_scalar_function::<EmbedHttp>("memory_embed_http")
}
