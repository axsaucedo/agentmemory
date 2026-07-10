-- Hybrid recall: upgrading the keyword signal from LIKE containment to BM25.
-- For vector acceleration at larger scale, continue with examples/hnsw.sql.
--
-- The fts extension is a soft dependency. Without it, memory_recall's
-- score_keyword is LIKE containment (present/absent). With an fts index over
-- mem.long_term_facts, the same column carries BM25 relevance, min-max normalized
-- within the candidate set.
--
-- The fts index never auto-updates (DuckDB fts semantics), so the engine
-- tracks staleness explicitly: reindex stamps fts_indexed_at in mem.meta and
-- memory_stats() reports fts_stale_rows — facts written since the stamp.
-- Stale rows are not lost: they degrade per-row to the LIKE fallback inside
-- the BM25 flavor, so recall stays behaviorally consistent between modes.

LOAD agent_memory;

------------------------------------------------------------------------------
-- Reindex: run after write batches, or when memory_stats shows staleness.
-- (This is the whole documented memory_reindex pattern — two statements.)
------------------------------------------------------------------------------
INSTALL fts;
LOAD fts;

PRAGMA create_fts_index('mem.long_term_facts', 'id', 'content', overwrite = 1);

INSERT INTO mem.meta (key, value) VALUES ('fts_indexed_at', now()::VARCHAR)
ON CONFLICT DO UPDATE SET value = excluded.value;

------------------------------------------------------------------------------
-- DuckDB macros bind eagerly, so memory_recall picks up the BM25 flavor when
-- the extension is loaded against a database whose fts index already exists —
-- i.e. on the next open of this database file. From then on:
------------------------------------------------------------------------------

-- Ranked keyword recall: multi-term BM25 relevance, not just containment.
SELECT content, round(score_keyword, 3) AS keyword
FROM memory_recall(NULL, query_text := 'quick brown fox', k := 5);

-- Staleness observability: fts_stale_rows on the long-term facts tier.
SELECT tier, total_rows, fts_stale_rows FROM memory_stats() WHERE tier = 'facts';
