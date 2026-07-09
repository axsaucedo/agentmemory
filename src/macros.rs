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

/// memory_recall: scoped hybrid recall over mem.facts with weighted linear
/// fusion (ADR-0001, ADR-0003). Component scores are returned alongside the
/// total so ranking is explainable. The keyword signal is the documented LIKE
/// containment fallback in P1; BM25 replaces it in P2 behind the same column.
///
/// Weights renormalize per row over the signals actually present: a NULL
/// query_embedding (or dimension mismatch) drops the semantic term, a NULL
/// query_text drops the keyword term.
const RECALL: &str = r#"
CREATE OR REPLACE MACRO memory_recall(
    query_embedding,
    query_text := NULL,
    k := 10,
    in_namespace := 'default',
    for_agent := NULL,
    for_user := NULL,
    for_session := NULL,
    w_semantic := 0.55,
    w_keyword := 0.20,
    w_recency := 0.15,
    w_importance := 0.10,
    half_life_days := 30.0,
    include_expired := false
) AS TABLE
WITH scored AS (
    SELECT
        f.*,
        CASE
            WHEN query_embedding IS NOT NULL AND f.embedding IS NOT NULL
                 AND len(f.embedding) = len(query_embedding)
            THEN (list_cosine_similarity(f.embedding, query_embedding) + 1.0) / 2.0
        END AS score_semantic,
        CASE
            WHEN query_text IS NOT NULL
            THEN CASE WHEN contains(lower(f.content), lower(query_text)) THEN 1.0 ELSE 0.0 END
        END AS score_keyword,
        exp(-0.6931471805599453 * greatest(date_diff('second', f.event_at, now()), 0) / 86400.0 / half_life_days) AS score_recency,
        least(least(greatest(f.importance, 0.0), 1.0) + CASE WHEN f.pinned THEN 0.25 ELSE 0.0 END, 1.0) AS score_importance
    FROM mem.facts f
    WHERE f.namespace = in_namespace
      AND (for_agent IS NULL OR f.agent_id = for_agent)
      AND (for_user IS NULL OR f.user_id = for_user)
      AND (for_session IS NULL OR f.session_id = for_session)
      AND (include_expired OR f.expires_at IS NULL OR f.expires_at > now())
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
    query_text := NULL
) AS TABLE
SELECT * FROM (
    SELECT
        'digest' AS tier,
        d.id,
        d.content,
        d.created_at AS ts,
        NULL::DOUBLE AS score
    FROM mem.digests d
    WHERE d.session_id = for_session
      AND d.version = (SELECT max(version) FROM mem.digests WHERE session_id = for_session)
    UNION ALL
    SELECT 'fact', r.id, r.content, r.event_at, r.score
    FROM memory_recall(
        query_embedding,
        query_text := query_text,
        k := k,
        in_namespace := in_namespace,
        for_user := for_user
    ) r
    UNION ALL
    SELECT 'turn', t.id, t.content, t.event_at, NULL::DOUBLE
    FROM mem.turns t
    WHERE t.session_id = for_session AND NOT t.folded
)
ORDER BY CASE tier WHEN 'digest' THEN 0 WHEN 'fact' THEN 1 ELSE 2 END, ts ASC;
"#;

/// memory_stats: per-tier observability — row counts, pinned/folded counts,
/// expired backlog, distinct sessions — plus the store's schema version.
const STATS: &str = r#"
CREATE OR REPLACE MACRO memory_stats() AS TABLE
SELECT
    'facts' AS tier,
    count(*) AS total_rows,
    count(*) FILTER (pinned) AS pinned_or_folded,
    count(*) FILTER (expires_at IS NOT NULL AND expires_at <= now()) AS expired,
    count(DISTINCT session_id) AS sessions,
    (SELECT value FROM mem.meta WHERE key = 'schema_version') AS schema_version
FROM mem.facts
UNION ALL
SELECT 'turns', count(*), count(*) FILTER (folded), NULL, count(DISTINCT session_id),
    (SELECT value FROM mem.meta WHERE key = 'schema_version')
FROM mem.turns
UNION ALL
SELECT 'digests', count(*), NULL, NULL, count(DISTINCT session_id),
    (SELECT value FROM mem.meta WHERE key = 'schema_version')
FROM mem.digests;
"#;

/// memory_expired: facts eligible for purging — TTL-expired and not pinned.
/// The purge itself is one DELETE the host runs (examples/lifecycle.sql), so
/// it stays inside the host's transaction.
const EXPIRED: &str = r#"
CREATE OR REPLACE MACRO memory_expired() AS TABLE
SELECT * FROM mem.facts
WHERE expires_at IS NOT NULL AND expires_at <= now() AND NOT pinned;
"#;

/// memory_fold_plan: the fold *selection* for one session (ADR-0001), pure
/// read. When the session's unfolded turns exceed the token budget, returns
/// the oldest turns to fold so that the kept (newest) window fits within the
/// fold target, along with the next digest version. Applying the fold is
/// documented DML the host runs in one transaction (examples/fold.sql), so
/// the digest content can be the verbatim fallback or an LLM summary.
///
/// budget/target default to the mem.meta engine defaults; token counts fall
/// back to a chars/4 estimate when the host did not supply token_estimate.
const FOLD_PLAN: &str = r#"
CREATE OR REPLACE MACRO memory_fold_plan(
    for_session,
    budget := NULL,
    target := NULL
) AS TABLE
WITH ordered AS (
    SELECT
        t.*,
        coalesce(t.token_estimate, cast(ceil(length(t.content) / 4.0) AS BIGINT)) AS tokens,
        sum(coalesce(t.token_estimate, cast(ceil(length(t.content) / 4.0) AS BIGINT)))
            OVER (ORDER BY t.event_at DESC, t.created_at DESC, t.id) AS kept_tokens,
        sum(coalesce(t.token_estimate, cast(ceil(length(t.content) / 4.0) AS BIGINT)))
            OVER () AS total_tokens
    FROM mem.turns t
    WHERE t.session_id = for_session AND NOT t.folded
)
SELECT
    o.id,
    o.role,
    o.content,
    o.tokens,
    o.event_at,
    (SELECT coalesce(max(version), 0) + 1 FROM mem.digests WHERE session_id = for_session) AS next_version
FROM ordered o
WHERE o.total_tokens > coalesce(budget, (SELECT value::BIGINT FROM mem.meta WHERE key = 'budget_tokens'))
  AND o.kept_tokens > coalesce(target, (SELECT value::BIGINT FROM mem.meta WHERE key = 'fold_target_tokens'))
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
FROM mem.turns
WHERE NOT folded
GROUP BY session_id
HAVING unfolded_tokens > budget_tokens;
"#;

/// Register all read macros. Order matters: memory_context binds against
/// memory_recall at creation time.
pub fn register_macros(con: &Connection) -> duckdb::Result<()> {
    con.execute_batch(RECALL)?;
    con.execute_batch(CONTEXT)?;
    con.execute_batch(STATS)?;
    con.execute_batch(EXPIRED)?;
    con.execute_batch(FOLD_PLAN)?;
    con.execute_batch(FOLD_NEEDED)?;
    Ok(())
}
