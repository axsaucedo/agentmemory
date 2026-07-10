//! Layer 2 of the ADR-0004 boundary: in-engine extraction of agent state.
//!
//! `memory_extract_http` is the raw scalar: text plus explicit configuration
//! in, `LIST(STRUCT(...))` out. The public `memory_extract(text)` macro supplies
//! configuration from `mem.meta` (see examples/extract.sql). HTTP runs inside
//! query execution, reads API keys only from the named environment variable,
//! and never touches database state.

use std::error::Error;
use std::time::Duration;

use duckdb::{
    core::{DataChunkHandle, Inserter, LogicalTypeHandle, LogicalTypeId},
    vscalar::{ScalarFunctionSignature, VScalar},
    vtab::arrow::WritableVector,
    Connection,
};
use libduckdb_sys::duckdb_string_t;
use serde_json::Value;

const SYSTEM_PROMPT: &str = r#"Extract atomic, self-contained memory candidates from the conversation. Return only a strict JSON array with this shape: [{"content":"...","kind":"fact|todo|plan|entity","importance":0.0,"structured":{}|null}]. Use fact for durable knowledge, todo for pending work, plan for intended multi-step work, and entity for working-set references. Importance must be between 0 and 1. Return [] when nothing is worth storing."#;

#[derive(Debug)]
struct Candidate {
    content: String,
    kind: String,
    importance: f64,
    structured: Option<String>,
}

fn varchar_cell(input: &DataChunkHandle, col: usize, row: usize) -> String {
    let vector = input.flat_vector(col);
    let mut cell = unsafe { vector.as_slice_with_len::<duckdb_string_t>(input.len()) }[row];
    duckdb::types::DuckString::new(&mut cell)
        .as_str()
        .to_string()
}

fn strip_markdown_fence(text: &str) -> &str {
    let trimmed = text.trim();
    if !trimmed.starts_with("```") {
        return trimmed;
    }
    let after_open = trimmed.split_once('\n').map(|(_, rest)| rest).unwrap_or("");
    after_open.strip_suffix("```").unwrap_or(after_open).trim()
}

fn parse_candidates(text: &str) -> Result<Vec<Candidate>, Box<dyn Error>> {
    let value: Value = serde_json::from_str(strip_markdown_fence(text))
        .map_err(|e| format!("memory_extract: model output is not valid JSON: {e}"))?;
    let items =
        match &value {
            Value::Array(items) => items,
            Value::Object(object) if object.len() == 1 => object
                .values()
                .next()
                .and_then(Value::as_array)
                .ok_or("memory_extract: model output object must contain one array field")?,
            _ => return Err(
                "memory_extract: model output must be an array or an object with one array field"
                    .into(),
            ),
        };

    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let object = item
                .as_object()
                .ok_or_else(|| format!("memory_extract: candidate {index} is not an object"))?;
            let content = object
                .get("content")
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| format!("memory_extract: candidate {index} has no content"))?;
            let kind = object
                .get("kind")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("memory_extract: candidate {index} has no kind"))?;
            if !matches!(kind, "fact" | "todo" | "plan" | "entity") {
                return Err(format!(
                    "memory_extract: candidate {index} has unsupported kind '{kind}'"
                )
                .into());
            }
            let importance = object
                .get("importance")
                .and_then(Value::as_f64)
                .filter(|value| (0.0..=1.0).contains(value))
                .ok_or_else(|| {
                    format!("memory_extract: candidate {index} has invalid importance")
                })?;
            let structured = match object.get("structured") {
                None | Some(Value::Null) => None,
                Some(value @ Value::Object(_)) => Some(value.to_string()),
                Some(_) => {
                    return Err(format!(
                        "memory_extract: candidate {index} structured payload is not an object"
                    )
                    .into())
                }
            };
            Ok(Candidate {
                content: content.to_string(),
                kind: kind.to_string(),
                importance,
                structured,
            })
        })
        .collect()
}

fn extract_request(
    endpoint: &str,
    model: &str,
    timeout_ms: i64,
    api_key_env: &str,
    text: &str,
) -> Result<Vec<Candidate>, Box<dyn Error>> {
    let mut body = serde_json::json!({
        "messages": [
            {"role": "system", "content": SYSTEM_PROMPT},
            {"role": "user", "content": text}
        ],
        "response_format": {"type": "json_object"}
    });
    if !model.is_empty() {
        body["model"] = serde_json::json!(model);
    }

    let mut request = ureq::post(endpoint)
        .timeout(Duration::from_millis(timeout_ms.max(1) as u64))
        .set("Content-Type", "application/json");
    if !api_key_env.is_empty() {
        let key = std::env::var(api_key_env).map_err(|_| {
            format!("memory_extract: environment variable '{api_key_env}' (extract_api_key_env) is not set")
        })?;
        request = request.set("Authorization", &format!("Bearer {key}"));
    }

    let response = request.send_json(body).map_err(|error| match error {
        ureq::Error::Status(code, response) => {
            let detail = response.into_string().unwrap_or_default();
            let detail = detail.get(..200).unwrap_or(&detail);
            format!("memory_extract: endpoint returned HTTP {code}: {detail}")
        }
        ureq::Error::Transport(error) => {
            format!("memory_extract: request to '{endpoint}' failed: {error}")
        }
    })?;
    let payload: Value = response
        .into_json()
        .map_err(|e| format!("memory_extract: endpoint response is not valid JSON: {e}"))?;
    let content = payload
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .ok_or("memory_extract: response has no choices[0].message.content")?;
    parse_candidates(content)
}

/// memory_extract_http(text, endpoint, model, timeout_ms, api_key_env)
///   -> STRUCT(content VARCHAR, kind VARCHAR, importance DOUBLE,
///             structured VARCHAR)[]
struct ExtractHttp;

impl VScalar for ExtractHttp {
    type State = ();

    fn invoke(
        _: &Self::State,
        input: &mut DataChunkHandle,
        output: &mut dyn WritableVector,
    ) -> Result<(), Box<dyn Error>> {
        let rows = input.len();
        let endpoint = varchar_cell(input, 1, 0);
        let model = varchar_cell(input, 2, 0);
        let timeout_ms = unsafe { input.flat_vector(3).as_slice_with_len::<i64>(rows) }[0];
        let api_key_env = varchar_cell(input, 4, 0);

        // Extraction is deliberately one chat request per input row. DuckDB
        // still invokes the scalar vectorized over the input chunk.
        let mut extracted = Vec::with_capacity(rows);
        for row in 0..rows {
            extracted.push(extract_request(
                &endpoint,
                &model,
                timeout_ms,
                &api_key_env,
                &varchar_cell(input, 0, row),
            )?);
        }

        let total: usize = extracted.iter().map(Vec::len).sum();
        let mut list = output.list_vector();
        let mut offset = 0;
        for (row, candidates) in extracted.iter().enumerate() {
            list.set_entry(row, offset, candidates.len());
            offset += candidates.len();
        }
        list.set_len(total);

        if total > 0 {
            let candidates = list.struct_child(total);
            let contents = candidates.child(0, total);
            let kinds = candidates.child(1, total);
            let mut importances = candidates.child(2, total);
            let mut structured = candidates.child(3, total);
            let importance_values = unsafe { importances.as_mut_slice_with_len::<f64>(total) };
            let mut index = 0;
            for batch in &extracted {
                for candidate in batch {
                    contents.insert(index, &candidate.content);
                    kinds.insert(index, &candidate.kind);
                    importance_values[index] = candidate.importance;
                    if let Some(payload) = &candidate.structured {
                        structured.insert(index, payload);
                    } else {
                        structured.set_null(index);
                    }
                    index += 1;
                }
            }
        }
        Ok(())
    }

    fn signatures() -> Vec<ScalarFunctionSignature> {
        let candidate = LogicalTypeHandle::struct_type(&[
            ("content", LogicalTypeId::Varchar.into()),
            ("kind", LogicalTypeId::Varchar.into()),
            ("importance", LogicalTypeId::Double.into()),
            ("structured", LogicalTypeId::Varchar.into()),
        ]);
        vec![ScalarFunctionSignature::exact(
            vec![
                LogicalTypeId::Varchar.into(),
                LogicalTypeId::Varchar.into(),
                LogicalTypeId::Varchar.into(),
                LogicalTypeId::Bigint.into(),
                LogicalTypeId::Varchar.into(),
            ],
            LogicalTypeHandle::list(&candidate),
        )]
    }

    fn volatile() -> bool {
        true
    }
}

pub fn register_scalar(con: &Connection) -> duckdb::Result<()> {
    con.register_scalar_function::<ExtractHttp>("memory_extract_http")
}
