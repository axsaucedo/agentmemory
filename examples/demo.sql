-- agent_memory end-to-end demo: store, recall, assemble context.
-- Continue with examples/lifecycle.sql, then examples/fold.sql.
-- Run with a DuckDB >= 1.5.4 client:
--   duckdb -unsigned demo.db < examples/demo.sql   (adjust LOAD path as needed)

LOAD agent_memory;

------------------------------------------------------------------------------
-- 1. Record a conversation as short-term turns.
------------------------------------------------------------------------------
INSERT INTO mem.short_term_turns (session_id, role, content, user_id) VALUES
    ('s1', 'user',      'hi! call me Alex, and please keep answers short', 'u1'),
    ('s1', 'assistant', 'Noted, Alex — short answers it is.',              'u1');

------------------------------------------------------------------------------
-- 2. Store extracted long-term facts. Literal vectors keep this
--    demo self-contained; memory_embed() is available for configured hosts.
------------------------------------------------------------------------------
INSERT INTO mem.long_term_facts (content, embedding, user_id, importance, pinned) VALUES
    ('User is called Alex',           [0.9, 0.1, 0.0]::FLOAT[], 'u1', 0.8, true),
    ('User prefers short answers',    [0.1, 0.9, 0.0]::FLOAT[], 'u1', 0.7, false),
    ('User asked about DuckDB today', [0.5, 0.5, 0.1]::FLOAT[], 'u1', 0.3, false);

-- A rolling session summary: the medium-term tier.
INSERT INTO mem.medium_term_summaries (session_id, version, content) VALUES
    ('s1', 1, 'Alex introduced themselves and asked for short answers.');

------------------------------------------------------------------------------
-- 3. Recall: scoped, weighted hybrid retrieval with explainable scores.
------------------------------------------------------------------------------
SELECT content, round(score, 3) AS score,
       round(score_semantic, 3) AS semantic, round(score_recency, 3) AS recency
FROM memory_recall([0.9, 0.1, 0.0]::FLOAT[], for_user := 'u1', k := 3);

-- Keyword-only recall (no embedding at hand):
SELECT content, score_keyword
FROM memory_recall(NULL, query_text := 'short answers', for_user := 'u1', k := 1);

------------------------------------------------------------------------------
-- 4. Context assembly: one call returns the prompt-ready tiers.
------------------------------------------------------------------------------
SELECT tier, content
FROM memory_context('s1', query_embedding := [0.9, 0.1, 0.0]::FLOAT[], for_user := 'u1');

------------------------------------------------------------------------------
-- 5. Observability.
------------------------------------------------------------------------------
SELECT * FROM memory_stats();
