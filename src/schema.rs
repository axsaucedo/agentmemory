//! LOAD-time idempotent schema creation and versioning (ADR-0002, ADR-0003).
//!
//! Loading the extension turns a database into a memory store: the `memory`
//! schema and its tables are created `IF NOT EXISTS` through the entrypoint
//! connection. All state is ordinary DuckDB tables, so WAL, checkpointing and
//! reopen semantics are DuckDB's own.

use duckdb::Connection;

/// Version of the table schemas written by this build of the extension.
/// Incremented independently of the crate version; forward-only migrations
/// bring older stores up to date, newer stores fail loudly (ADR-0003).
pub const SCHEMA_VERSION: i64 = 4;

const DDL: &str = r#"
CREATE SCHEMA IF NOT EXISTS mem;

CREATE TABLE IF NOT EXISTS mem.meta (
    key VARCHAR PRIMARY KEY,
    value VARCHAR NOT NULL
);

-- Short-term tier: verbatim conversation turns (ADR-0001).
CREATE TABLE IF NOT EXISTS mem.short_term_turns (
    id UUID PRIMARY KEY DEFAULT uuid(),
    session_id VARCHAR NOT NULL,
    namespace VARCHAR NOT NULL DEFAULT 'default',
    agent_id VARCHAR,
    user_id VARCHAR,
    role VARCHAR NOT NULL,
    content VARCHAR NOT NULL,
    token_estimate INTEGER,
    folded BOOLEAN NOT NULL DEFAULT false,
    event_at TIMESTAMP NOT NULL DEFAULT now(),
    created_at TIMESTAMP NOT NULL DEFAULT now(),
    metadata JSON
);

-- Medium-term tier: rolling per-session digests, versioned monotonically.
CREATE TABLE IF NOT EXISTS mem.medium_term_summaries (
    id UUID PRIMARY KEY DEFAULT uuid(),
    session_id VARCHAR NOT NULL,
    version INTEGER NOT NULL,
    content VARCHAR NOT NULL,
    covers_turns_to TIMESTAMP,
    created_at TIMESTAMP NOT NULL DEFAULT now(),
    metadata JSON
);

-- Long-term tier: atomic facts carrying the full envelope (ADR-0001).
-- embedding is a variable-length FLOAT[] list so any model dimension coexists
-- without DDL ceremony (ADR-0003).
CREATE TABLE IF NOT EXISTS mem.long_term_facts (
    id UUID PRIMARY KEY DEFAULT uuid(),
    kind VARCHAR NOT NULL DEFAULT 'fact',
    content VARCHAR NOT NULL,
    structured JSON,
    embedding FLOAT[],
    namespace VARCHAR NOT NULL DEFAULT 'default',
    agent_id VARCHAR,
    user_id VARCHAR,
    session_id VARCHAR,
    event_at TIMESTAMP NOT NULL DEFAULT now(),
    created_at TIMESTAMP NOT NULL DEFAULT now(),
    source VARCHAR,
    importance FLOAT NOT NULL DEFAULT 0.5,
    access_count INTEGER NOT NULL DEFAULT 0,
    last_accessed_at TIMESTAMP,
    pinned BOOLEAN NOT NULL DEFAULT false,
    expires_at TIMESTAMP,
    metadata JSON
);

CREATE TABLE IF NOT EXISTS mem.facts_history (
    id UUID PRIMARY KEY DEFAULT uuid(),
    fact_id UUID NOT NULL,
    event VARCHAR NOT NULL CHECK (event IN ('ADD', 'UPDATE', 'DELETE', 'MERGE')),
    old_content VARCHAR,
    new_content VARCHAR,
    old_structured JSON,
    new_structured JSON,
    actor VARCHAR,
    created_at TIMESTAMP NOT NULL DEFAULT now()
);
"#;

const STATE_VIEWS: &str = r#"
CREATE OR REPLACE VIEW mem.todos AS
SELECT
    id, content AS title,
    structured->>'status' AS status,
    structured->'depends_on' AS depends_on,
    namespace, agent_id, user_id, session_id,
    importance, pinned, expires_at, event_at, created_at, metadata
FROM mem.long_term_facts
WHERE kind = 'todo';

CREATE OR REPLACE VIEW mem.plans AS
SELECT
    id, content AS title,
    structured->'steps' AS steps,
    namespace, agent_id, user_id, session_id,
    importance, pinned, expires_at, event_at, created_at, metadata
FROM mem.long_term_facts
WHERE kind = 'plan';

CREATE OR REPLACE VIEW mem.working_set AS
SELECT
    id, content,
    structured->>'entity_type' AS entity_type,
    structured->>'value' AS value,
    namespace, agent_id, user_id, session_id,
    importance, pinned, expires_at, event_at, created_at, metadata
FROM mem.long_term_facts
WHERE kind = 'entity';
"#;

/// Create the memory schema idempotently and verify the schema version.
///
/// Returns `Ok(false)` when the database is read-only (creation skipped
/// gracefully per ADR-0002 — an existing store remains readable), `Ok(true)`
/// when the schema exists and is at a supported version.
pub fn ensure_schema(con: &Connection) -> Result<bool, Box<dyn std::error::Error>> {
    if let Err(e) = con.execute_batch(DDL) {
        let msg = e.to_string().to_lowercase();
        if msg.contains("read-only") || msg.contains("read only") {
            return Ok(false);
        }
        return Err(Box::new(e));
    }

    // v2 -> v3: generalize long-term rows with an optional typed payload.
    // DuckDB supports IF NOT EXISTS here, keeping both migration and reload
    // idempotent without constraining the deliberately open kind vocabulary.
    con.execute_batch(
        "ALTER TABLE mem.long_term_facts ADD COLUMN IF NOT EXISTS structured JSON;",
    )?;
    // v3 -> v4 facts_history is created by the IF NOT EXISTS DDL above.
    con.execute_batch(STATE_VIEWS)?;

    con.execute(
        "INSERT INTO mem.meta (key, value) VALUES ('schema_version', ?) ON CONFLICT DO NOTHING",
        [SCHEMA_VERSION.to_string()],
    )?;

    // Engine defaults, recorded at creation (ADR-0003) and overridable by the
    // host with plain UPDATEs on mem.meta. Read by memory_fold_plan and
    // memory_fold_needed when no explicit budget/target/chunk is passed.
    con.execute_batch(
        "INSERT INTO mem.meta (key, value) VALUES
             ('budget_tokens', '8000'),
             ('fold_target_tokens', '4000'),
             ('fold_chunk_tokens', '2000')
         ON CONFLICT DO NOTHING;",
    )?;

    let stored: i64 = con.query_row(
        "SELECT value::BIGINT FROM mem.meta WHERE key = 'schema_version'",
        [],
        |row| row.get(0),
    )?;
    if stored > SCHEMA_VERSION {
        return Err(format!(
            "memory store schema_version {stored} is newer than this extension supports ({SCHEMA_VERSION}); upgrade the agent_memory extension"
        )
        .into());
    }
    if stored < SCHEMA_VERSION {
        con.execute(
            "UPDATE mem.meta SET value = ? WHERE key = 'schema_version'",
            [SCHEMA_VERSION.to_string()],
        )?;
    }
    Ok(true)
}
