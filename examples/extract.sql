-- Layer-2 extraction: raw conversation text -> atomic agent-state candidates.
-- This builds on examples/agent_state.sql and uses memory_embed as configured
-- in examples/embed.sql.

LOAD agent_memory;

------------------------------------------------------------------------------
-- Configure an OpenAI-compatible /chat/completions endpoint. The API key
-- remains in the process environment; mem.meta stores only its variable name.
------------------------------------------------------------------------------
INSERT INTO mem.meta (key, value) VALUES
    ('extract_endpoint',    'http://localhost:11434/v1/chat/completions'),
    ('extract_model',       'qwen2.5:7b'),
    ('extract_timeout_ms',  '30000'),
    ('extract_api_key_env', 'OPENAI_API_KEY')
ON CONFLICT DO UPDATE SET value = excluded.value;

-- memory_embed remains independently configured at its /embeddings endpoint;
-- see examples/embed.sql. extract_api_key_env falls back to embed_api_key_env
-- when both endpoints use the same credential.

------------------------------------------------------------------------------
-- One-statement add: extract -> embed -> store atomically.
--
-- DuckDB rejects scalar subqueries inside FROM-table-function arguments, and
-- memory_extract's config macro intentionally uses mem.meta subqueries. The
-- projection form of unnest keeps the native LIST(STRUCT) surface and lets the
-- whole pipeline remain one statement.
------------------------------------------------------------------------------
INSERT INTO mem.long_term_facts
    (content, kind, importance, structured, embedding, user_id)
SELECT c.content, c.kind, c.importance, c.structured,
       memory_embed(c.content), 'u1'
FROM (
    SELECT unnest(memory_extract(
        'user: call me Alex, and remind me to renew my passport'
    )) AS c
);

------------------------------------------------------------------------------
-- Extraction cadences (choose per workload):
-- 1. Per exchange: extract immediately after each user/assistant pair.
-- 2. At checkpoints: extract a bounded batch at a session or write boundary.
-- 3. At fold: extract from exactly the chunk selected by memory_fold_plan.
------------------------------------------------------------------------------

-- Extract-at-fold sketch. Run extraction before marking this plan chunk folded;
-- then write the chunk's next summary and mark the same ids folded in the host's
-- transaction (examples/fold.sql). A malformed/network response aborts without
-- touching state.
WITH fold_text AS (
    SELECT string_agg(role || ': ' || content, e'\n' ORDER BY event_at) AS text
    FROM memory_fold_plan('s1')
), candidates AS (
    SELECT unnest(memory_extract(text)) AS candidate
    FROM fold_text
    WHERE text IS NOT NULL
)
SELECT candidate.* FROM candidates;
