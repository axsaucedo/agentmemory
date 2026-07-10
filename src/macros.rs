//! The read contract: persistent SQL macros registered at LOAD (ADR-0002).
//!
//! Macros are `CREATE OR REPLACE` so every LOAD refreshes them to this build's
//! definition (TEMP macros would be per-connection and invisible to other
//! connections). They are pure reads — all mutations, including lifecycle
//! operations, are plain DML on the `mem.*` tables (see examples/lifecycle.sql).
//!
//! Scope parameters are named `in_namespace` / `for_agent` / `for_user` /
//! `for_session` rather than the bare envelope column names because DuckDB
//! resolves unqualified identifiers in a macro body to columns before macro
//! parameters, so a parameter named `namespace` could never be compared
//! against the `namespace` column.

use duckdb::Connection;

/// memory_recall: scoped hybrid recall over mem.long_term_facts with weighted linear
/// fusion (ADR-0001, ADR-0003). Component scores are returned alongside the
/// total so ranking is explainable.
///
/// The keyword signal has two flavors behind the same score_keyword column:
/// BM25 through the fts index when `PRAGMA create_fts_index` has been run on
/// mem.long_term_facts (min-max normalized within the candidate set, falling back
/// per-row to LIKE containment for rows the index does not cover — i.e. rows
/// written since the last reindex, or true non-matches), and plain LIKE
/// containment otherwise. DuckDB macros bind eagerly, so the flavor is chosen
/// at LOAD time by probing for the fts_mem_long_term_facts schema (see register_macros).
///
/// Weights renormalize per row over the signals actually present: a NULL
/// query_embedding (or dimension mismatch) drops the semantic term, a NULL
/// query_text drops the keyword term.
const RECALL_TEMPLATE: &str = r#"
CREATE OR REPLACE MACRO memory_recall(
    query_embedding,
    query_text := NULL,
    k := 10,
    in_namespace := 'default',
    for_agent := NULL,
    for_user := NULL,
    for_session := NULL,
    kind := NULL,
    w_semantic := 0.55,
    w_keyword := 0.20,
    w_recency := 0.15,
    w_importance := 0.10,
    half_life_days := 30.0,
    include_expired := false
) AS TABLE
WITH args AS (
    SELECT kind AS filter_kind
), candidates AS (
    SELECT f.*
    FROM mem.long_term_facts f, args a
    WHERE f.namespace = in_namespace
      AND (for_agent IS NULL OR f.agent_id = for_agent)
      AND (for_user IS NULL OR f.user_id = for_user)
      AND (for_session IS NULL OR f.session_id = for_session)
      AND (a.filter_kind IS NULL OR f.kind = a.filter_kind)
      AND (include_expired OR f.expires_at IS NULL OR f.expires_at > now())
),
kw AS (
__KW_CTE__
),
scored AS (
    SELECT
        c.*,
        CASE
            WHEN query_embedding IS NOT NULL AND c.embedding IS NOT NULL
                 AND len(c.embedding) = len(query_embedding)
            THEN (list_cosine_similarity(c.embedding, query_embedding) + 1.0) / 2.0
        END AS score_semantic,
        exp(-0.6931471805599453 * greatest(date_diff('second', c.event_at, now()), 0) / 86400.0 / half_life_days) AS score_recency,
        least(least(greatest(c.importance, 0.0), 1.0) + CASE WHEN c.pinned THEN 0.25 ELSE 0.0 END, 1.0) AS score_importance
    FROM kw c
)
SELECT
    * EXCLUDE (score_semantic, score_keyword, score_recency, score_importance),
    score_semantic,
    score_keyword,
    score_recency,
    score_importance,
    (
        coalesce(w_semantic * score_semantic, 0.0)
        + coalesce(w_keyword * score_keyword, 0.0)
        + w_recency * score_recency
        + w_importance * score_importance
    ) / (
        CASE WHEN score_semantic IS NOT NULL THEN w_semantic ELSE 0.0 END
        + CASE WHEN score_keyword IS NOT NULL THEN w_keyword ELSE 0.0 END
        + w_recency + w_importance
    ) AS score
FROM scored
ORDER BY score DESC, created_at DESC
LIMIT k;
"#;

/// LIKE-containment keyword flavor: the always-available fallback.
const KW_LIKE: &str = r#"
    SELECT
        c.*,
        CASE
            WHEN query_text IS NOT NULL
            THEN CASE WHEN contains(lower(c.content), lower(query_text)) THEN 1.0 ELSE 0.0 END
        END AS score_keyword
    FROM candidates c
"#;

/// BM25 keyword flavor: raw match_bm25 min-max normalized over the candidate
/// set (a lone matched row scores 1.0), degrading per-row to LIKE containment
/// where BM25 yields NULL — rows absent from a stale index score exactly as
/// they would in the LIKE flavor, keeping the two modes behaviorally
/// consistent (ADR-0003).
const KW_BM25: &str = r#"
    SELECT
        c.* EXCLUDE (bm25_raw),
        CASE
            WHEN query_text IS NOT NULL
            THEN coalesce(
                (c.bm25_raw - min(c.bm25_raw) OVER ())
                    / nullif(max(c.bm25_raw) OVER () - min(c.bm25_raw) OVER (), 0),
                CASE WHEN c.bm25_raw IS NOT NULL THEN 1.0 END,
                CASE WHEN contains(lower(c.content), lower(query_text)) THEN 1.0 ELSE 0.0 END
            )
        END AS score_keyword
    FROM (
        SELECT
            c2.*,
            CASE WHEN query_text IS NOT NULL
                 THEN fts_mem_long_term_facts.match_bm25(c2.id, query_text)
            END AS bm25_raw
        FROM candidates c2
    ) c
"#;

/// memory_context: the assembled tiered context block for one session — the
/// latest digest, top-k facts, then the live (unfolded) turn window — as one
/// result set with a tier column (ADR-0002).
const CONTEXT: &str = r#"
CREATE OR REPLACE MACRO memory_context(
    for_session,
    k := 5,
    in_namespace := 'default',
    for_user := NULL,
    query_embedding := NULL,
    query_text := NULL,
    include_todos := false
) AS TABLE
SELECT * FROM (
    SELECT
        'digest' AS tier,
        d.id,
        d.content,
        d.created_at AS ts,
        NULL::DOUBLE AS score
    FROM mem.medium_term_summaries d
    WHERE d.session_id = for_session
      AND d.version = (SELECT max(version) FROM mem.medium_term_summaries WHERE session_id = for_session)
    UNION ALL
    SELECT 'fact', r.id, r.content, r.event_at, r.score
    FROM memory_recall(
        query_embedding,
        query_text := query_text,
        k := k,
        in_namespace := in_namespace,
        for_user := for_user,
        kind := 'fact'
    ) r
    UNION ALL
    SELECT 'turn', t.id, t.content, t.event_at, NULL::DOUBLE
    FROM mem.short_term_turns t
    WHERE t.session_id = for_session AND NOT t.folded
    UNION ALL
    SELECT
        'todos',
        NULL::UUID,
        '## Open todos' || e'\n' || string_agg('- ' || todo.content, e'\n' ORDER BY todo.created_at, todo.id),
        max(todo.created_at),
        NULL::DOUBLE
    FROM mem.long_term_facts todo
    WHERE include_todos
      AND todo.kind = 'todo'
      AND todo.namespace = in_namespace
      AND (for_user IS NULL OR todo.user_id = for_user)
      AND (todo.session_id IS NULL OR todo.session_id = for_session)
      AND (todo.expires_at IS NULL OR todo.expires_at > now())
      AND ((todo.structured->>'status') IS NULL OR (todo.structured->>'status') NOT IN ('done', 'cancelled'))
    HAVING count(*) > 0
)
ORDER BY CASE tier WHEN 'digest' THEN 0 WHEN 'fact' THEN 1 WHEN 'turn' THEN 2 ELSE 3 END, ts ASC;
"#;

/// memory_stats: per-tier observability — row counts, pinned/folded counts,
/// expired backlog, distinct sessions — plus the store's schema version and
/// fts staleness: facts written after fts_indexed_at are invisible to BM25
/// (they degrade to the LIKE fallback) until the host reindexes
/// (examples/hybrid.sql).
const STATS: &str = r#"
CREATE OR REPLACE MACRO memory_stats() AS TABLE
SELECT
    'facts' AS tier,
    count(*) AS total_rows,
    count(*) FILTER (pinned) AS pinned_or_folded,
    count(*) FILTER (expires_at IS NOT NULL AND expires_at <= now()) AS expired,
    count(DISTINCT session_id) AS sessions,
    (SELECT value FROM mem.meta WHERE key = 'schema_version') AS schema_version,
    CASE WHEN EXISTS (SELECT 1 FROM mem.meta WHERE key = 'fts_indexed_at')
         THEN count(*) FILTER (created_at >
             (SELECT value::TIMESTAMP FROM mem.meta WHERE key = 'fts_indexed_at'))
    END AS fts_stale_rows
FROM mem.long_term_facts
UNION ALL
SELECT 'turns', count(*), count(*) FILTER (folded), NULL, count(DISTINCT session_id),
    (SELECT value FROM mem.meta WHERE key = 'schema_version'), NULL
FROM mem.short_term_turns
UNION ALL
SELECT 'digests', count(*), NULL, NULL, count(DISTINCT session_id),
    (SELECT value FROM mem.meta WHERE key = 'schema_version'), NULL
FROM mem.medium_term_summaries
UNION ALL
SELECT 'history', count(*), NULL, NULL, NULL,
    (SELECT value FROM mem.meta WHERE key = 'schema_version'), NULL
FROM mem.facts_history;
"#;

/// memory_expired: facts eligible for purging — TTL-expired and not pinned.
/// The purge itself is one DELETE the host runs (examples/lifecycle.sql), so
/// it stays inside the host's transaction.
const EXPIRED: &str = r#"
CREATE OR REPLACE MACRO memory_expired() AS TABLE
SELECT * FROM mem.long_term_facts
WHERE expires_at IS NOT NULL AND expires_at <= now() AND NOT pinned;
"#;

/// memory_reconcile_plan: pure, scope-explicit candidate discovery for a
/// separate batched reconciliation pass. This deliberately uses deterministic
/// leader-based grouping rather than recursive connected components: each row
/// chooses its most-similar earlier row of the same kind above the threshold.
const RECONCILE_PLAN: &str = r#"
CREATE OR REPLACE MACRO memory_reconcile_plan(
    for_user,
    in_namespace := 'default',
    for_agent := NULL,
    threshold := 0.90
) AS TABLE
WITH scoped AS (
    SELECT *
    FROM mem.long_term_facts
    WHERE user_id = for_user
      AND namespace = in_namespace
      AND (for_agent IS NULL OR agent_id = for_agent)
      AND embedding IS NOT NULL
      AND (expires_at IS NULL OR expires_at > now())
), pairs AS (
    SELECT
        earlier.id AS leader_id,
        later.id AS member_id,
        earlier.kind,
        earlier.content AS leader_content,
        later.content AS member_content,
        list_cosine_similarity(earlier.embedding, later.embedding) AS similarity,
        earlier.created_at AS leader_created_at
    FROM scoped later
    JOIN scoped earlier
      ON earlier.kind = later.kind
     AND len(earlier.embedding) = len(later.embedding)
     AND (earlier.created_at < later.created_at
          OR (earlier.created_at = later.created_at AND earlier.id < later.id))
), ranked AS (
    SELECT *, row_number() OVER (
        PARTITION BY member_id
        ORDER BY similarity DESC, leader_created_at ASC, leader_id ASC
    ) AS match_rank
    FROM pairs
    WHERE similarity >= threshold
)
SELECT
    leader_id AS group_id,
    leader_id,
    member_id,
    kind,
    leader_content,
    member_content,
    similarity
FROM ranked
WHERE match_rank = 1
ORDER BY leader_created_at, leader_id, member_id;
"#;

/// memory_history: newest-first mutation trail for one durable state row.
/// Hosts write this log by convention in the same transaction as the mutation.
const HISTORY: &str = r#"
CREATE OR REPLACE MACRO memory_history(fact) AS TABLE
SELECT * FROM mem.facts_history
WHERE fact_id = fact
ORDER BY created_at DESC, id DESC;
"#;

/// memory_fold_plan: the fold *selection* for one session (ADR-0001), pure
/// read. When the session's unfolded turns exceed the token budget, returns
/// the oldest turns to fold so that the kept (newest) window moves toward the
/// fold target, bounded to one summarizer-sized chunk, along with the next
/// digest version. Applying the fold is documented DML the host runs in one
/// transaction (examples/fold.sql), so each chunk becomes its own digest.
///
/// budget/target/max_batch default to the mem.meta engine defaults; token
/// counts fall back to a chars/4 estimate when token_estimate is absent. The
/// oldest turn is always selected even when it alone exceeds max_batch.
const FOLD_PLAN: &str = r#"
CREATE OR REPLACE MACRO memory_fold_plan(
    for_session,
    budget := NULL,
    target := NULL,
    max_batch := NULL
) AS TABLE
WITH ordered AS (
    SELECT
        t.*,
        coalesce(t.token_estimate, cast(ceil(length(t.content) / 4.0) AS BIGINT)) AS tokens,
        sum(coalesce(t.token_estimate, cast(ceil(length(t.content) / 4.0) AS BIGINT)))
            OVER (ORDER BY t.event_at DESC, t.created_at DESC, t.id) AS kept_tokens,
        sum(coalesce(t.token_estimate, cast(ceil(length(t.content) / 4.0) AS BIGINT)))
            OVER () AS total_tokens
    FROM mem.short_term_turns t
    WHERE t.session_id = for_session AND NOT t.folded
), backlog AS (
    SELECT
        o.*,
        row_number() OVER (ORDER BY o.event_at, o.created_at, o.id) AS chunk_row,
        sum(o.tokens) OVER (ORDER BY o.event_at, o.created_at, o.id) AS chunk_tokens
    FROM ordered o
    WHERE o.total_tokens > coalesce(budget, (SELECT value::BIGINT FROM mem.meta WHERE key = 'budget_tokens'))
      AND o.kept_tokens > coalesce(target, (SELECT value::BIGINT FROM mem.meta WHERE key = 'fold_target_tokens'))
)
SELECT
    o.id,
    o.role,
    o.content,
    o.tokens,
    o.event_at,
    (SELECT coalesce(max(version), 0) + 1 FROM mem.medium_term_summaries WHERE session_id = for_session) AS next_version
FROM backlog o
WHERE o.chunk_tokens <= coalesce(max_batch, (SELECT value::BIGINT FROM mem.meta WHERE key = 'fold_chunk_tokens'))
   OR o.chunk_row = 1
ORDER BY o.event_at ASC, o.created_at ASC, o.id;
"#;

/// memory_fold_needed: sessions whose unfolded turns exceed the token budget —
/// the observability hook that makes fold neglect visible (ADR-0002).
const FOLD_NEEDED: &str = r#"
CREATE OR REPLACE MACRO memory_fold_needed(budget := NULL) AS TABLE
SELECT
    session_id,
    sum(coalesce(token_estimate, cast(ceil(length(content) / 4.0) AS BIGINT))) AS unfolded_tokens,
    any_value(coalesce(budget, (SELECT value::BIGINT FROM mem.meta WHERE key = 'budget_tokens'))) AS budget_tokens
FROM mem.short_term_turns
WHERE NOT folded
GROUP BY session_id
HAVING unfolded_tokens > budget_tokens;
"#;

/// memory_window: one-row session window observability, including sessions
/// with no turns. Unlike memory_fold_needed it has no threshold filter.
const WINDOW: &str = r#"
CREATE OR REPLACE MACRO memory_window(for_session) AS TABLE
WITH turn_window AS (
    SELECT
        count(*) AS unfolded_turns,
        coalesce(sum(coalesce(token_estimate, cast(ceil(length(content) / 4.0) AS BIGINT))), 0) AS unfolded_tokens
    FROM mem.short_term_turns
    WHERE session_id = for_session AND NOT folded
), settings AS (
    SELECT
        (SELECT value::BIGINT FROM mem.meta WHERE key = 'budget_tokens') AS budget,
        (SELECT value::BIGINT FROM mem.meta WHERE key = 'fold_target_tokens') AS fold_target
)
SELECT
    w.unfolded_turns,
    w.unfolded_tokens,
    s.budget,
    s.fold_target,
    coalesce(w.unfolded_tokens * 100.0 / nullif(s.budget, 0), 0.0) AS pct_used,
    greatest(w.unfolded_tokens - s.fold_target, 0) AS tokens_over_target,
    coalesce((SELECT max(version) FROM mem.medium_term_summaries WHERE session_id = for_session), 0) AS digest_version
FROM turn_window w, settings s;
"#;

/// memory_embed: text in, FLOAT[] out (ADR-0004 Layer 1). A thin macro over
/// the memory_embed_http scalar (src/embed.rs) that supplies configuration
/// from mem.meta: embed_endpoint (required — a missing key raises a clear
/// error), embed_model, embed_timeout_ms (default 5000), and embed_api_key_env
/// (the *name* of the environment variable holding the API key — the key
/// itself never enters SQL or tables; see examples/embed.sql).
///
/// The CASE guard keeps NULL-in/NULL-out per row without ever invoking the
/// scalar — and, more importantly, keeps the coalesced configuration
/// arguments from masking an unconfigured endpoint as a silent NULL.
const EMBED: &str = r#"
CREATE OR REPLACE MACRO memory_embed(query_text) AS
CASE WHEN query_text IS NULL THEN NULL ELSE
    memory_embed_http(
        query_text,
        coalesce(
            (SELECT value FROM mem.meta WHERE key = 'embed_endpoint'),
            error('memory_embed: no embed_endpoint configured in mem.meta — see examples/embed.sql')
        ),
        coalesce((SELECT value FROM mem.meta WHERE key = 'embed_model'), ''),
        coalesce((SELECT value::BIGINT FROM mem.meta WHERE key = 'embed_timeout_ms'), 5000),
        coalesce((SELECT value FROM mem.meta WHERE key = 'embed_api_key_env'), '')
    )
END;
"#;

/// memory_extract: conversation text in, typed memory candidates out. The raw
/// HTTP scalar receives explicit configuration while this public macro reads
/// mem.meta. Endpoint/model remain independent from embeddings; only the API
/// key environment-variable name sensibly falls back to embed_api_key_env.
const EXTRACT: &str = r#"
CREATE OR REPLACE MACRO memory_extract(input_text) AS
CASE WHEN input_text IS NULL THEN NULL ELSE
    memory_extract_http(
        input_text,
        coalesce(
            (SELECT value FROM mem.meta WHERE key = 'extract_endpoint'),
            error('memory_extract: no extract_endpoint configured in mem.meta — see examples/extract.sql')
        ),
        coalesce((SELECT value FROM mem.meta WHERE key = 'extract_model'), ''),
        coalesce((SELECT value::BIGINT FROM mem.meta WHERE key = 'extract_timeout_ms'), 30000),
        coalesce(
            (SELECT value FROM mem.meta WHERE key = 'extract_api_key_env'),
            (SELECT value FROM mem.meta WHERE key = 'embed_api_key_env'),
            ''
        )
    )
END;
"#;

/// memory_recall_text: the text-in convenience — embeds the query, then
/// delegates to memory_recall with both the vector and the text, so hybrid
/// fusion sees every signal. Behaviorally identical to calling memory_recall
/// with memory_embed's vector yourself (the ADR-0004 test invariant), and it
/// inherits whichever keyword flavor memory_recall was registered with.
const RECALL_TEXT: &str = r#"
CREATE OR REPLACE MACRO memory_recall_text(
    query_text,
    k := 10,
    in_namespace := 'default',
    for_agent := NULL,
    for_user := NULL,
    for_session := NULL,
    kind := NULL,
    w_semantic := 0.55,
    w_keyword := 0.20,
    w_recency := 0.15,
    w_importance := 0.10,
    half_life_days := 30.0,
    include_expired := false
) AS TABLE
SELECT * FROM memory_recall(
    memory_embed(query_text),
    query_text := query_text,
    k := k,
    in_namespace := in_namespace,
    for_agent := for_agent,
    for_user := for_user,
    for_session := for_session,
    kind := kind,
    w_semantic := w_semantic,
    w_keyword := w_keyword,
    w_recency := w_recency,
    w_importance := w_importance,
    half_life_days := half_life_days,
    include_expired := include_expired
);
"#;

/// memory_context_text: memory_context with the fact tier recalled by text.
const CONTEXT_TEXT: &str = r#"
CREATE OR REPLACE MACRO memory_context_text(
    for_session,
    query_text,
    k := 5,
    in_namespace := 'default',
    for_user := NULL,
    include_todos := false
) AS TABLE
SELECT * FROM memory_context(
    for_session,
    k := k,
    in_namespace := in_namespace,
    for_user := for_user,
    query_embedding := memory_embed(query_text),
    query_text := query_text,
    include_todos := include_todos
);
"#;

/// True when a host has run `PRAGMA create_fts_index('mem.long_term_facts', ...)` — the
/// fts extension materializes the index as the fts_mem_long_term_facts schema, which
/// persists in the database file across reopens.
fn fts_index_present(con: &Connection) -> bool {
    con.query_row(
        "SELECT count(*) FROM duckdb_schemas() WHERE schema_name = 'fts_mem_long_term_facts'",
        [],
        |row| row.get::<_, i64>(0),
    )
    .map(|n| n > 0)
    .unwrap_or(false)
}

/// Register all read macros. Order matters: memory_context binds against
/// memory_recall at creation time.
///
/// memory_recall is registered in its BM25 flavor when the fts index exists
/// (binding it autoloads fts); if the index is absent — or fts cannot be
/// loaded in this environment — the LIKE flavor is registered instead, so
/// LOAD never fails on account of the soft dependency. An index created
/// mid-session upgrades the macro on the next open (examples/hybrid.sql).
pub fn register_macros(con: &Connection) -> duckdb::Result<()> {
    let bm25_registered = fts_index_present(con)
        && con
            .execute_batch(&RECALL_TEMPLATE.replace("__KW_CTE__", KW_BM25))
            .is_ok();
    if !bm25_registered {
        con.execute_batch(&RECALL_TEMPLATE.replace("__KW_CTE__", KW_LIKE))?;
    }
    con.execute_batch(CONTEXT)?;
    con.execute_batch(STATS)?;
    con.execute_batch(EXPIRED)?;
    con.execute_batch(RECONCILE_PLAN)?;
    con.execute_batch(HISTORY)?;
    con.execute_batch(FOLD_PLAN)?;
    con.execute_batch(FOLD_NEEDED)?;
    con.execute_batch(WINDOW)?;
    // Public HTTP macros bind against raw scalars registered before schema
    // setup; text recall/context then bind against memory_embed and the read
    // macros above, in that order.
    con.execute_batch(EMBED)?;
    con.execute_batch(EXTRACT)?;
    con.execute_batch(RECALL_TEXT)?;
    con.execute_batch(CONTEXT_TEXT)?;
    Ok(())
}
