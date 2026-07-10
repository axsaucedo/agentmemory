-- HNSW opt-in recipe: accelerating vector recall for large stores.
-- Keyword-side acceleration and its reindex cadence are in examples/hybrid.sql.
--
-- Default recall is an exact brute-force scan over mem.long_term_facts.embedding —
-- transactional, WAL-safe, correct under any filter, and milliseconds at
-- agent-memory scale (ADR-0003). Reach for this recipe only when a profiled
-- deployment outgrows the scan.
--
-- vss HNSW indexes require a fixed-dimension ARRAY column, while mem.long_term_facts
-- stores variable FLOAT[] lists so any model dimension coexists. The recipe is
-- therefore a host-materialized projection: a fixed-ARRAY side table indexed
-- by vss, joined back to mem.long_term_facts by id. The host owns refreshing it (same
-- explicit-maintenance posture as the fts reindex, examples/hybrid.sql).
--
-- Caveats you accept (vss experimental persistence): the index is not
-- WAL-recovered — a crash between checkpoints can corrupt it (drop and
-- recreate to repair); deletes degrade the graph until recreated.

LOAD agent_memory;

INSTALL vss;
LOAD vss;
SET hnsw_enable_experimental_persistence = true;

-- Materialize / refresh the projection for one embedding dimension (384 here).
CREATE OR REPLACE TABLE mem.long_term_facts_indexed AS
SELECT id, embedding::FLOAT[384] AS embedding
FROM mem.long_term_facts
WHERE embedding IS NOT NULL AND len(embedding) = 384;

CREATE INDEX IF NOT EXISTS facts_hnsw ON mem.long_term_facts_indexed
USING HNSW (embedding) WITH (metric = 'cosine');

-- Accelerated candidate pre-selection: HNSW shortlist first (the optimizer
-- matches array_cosine_distance to the cosine-metric index), exact fusion
-- scoring on the shortlist via the ordinary recall macro.
WITH shortlist AS (
    SELECT id
    FROM mem.long_term_facts_indexed
    ORDER BY array_cosine_distance(embedding, $query::FLOAT[384])
    LIMIT 200
)
SELECT r.*
FROM memory_recall($query::FLOAT[], k := 10) r
JOIN shortlist USING (id);
