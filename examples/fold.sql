-- The fold: short-term turns -> versioned medium-term summaries.
-- Start with examples/demo.sql; extraction from a fold chunk is shown in
-- examples/extract.sql.
--
-- Folding is host-orchestrated (the extension cannot execute SQL after LOAD):
-- memory_fold_plan() computes one bounded, oldest-first chunk and its next
-- summary version. The host applies it with the DML below in one transaction,
-- then repeats while memory_fold_needed() still reports the session. Each
-- chunk becomes its own summary version, so every summarizer call stays bounded.
--
-- Budget knobs live in mem.meta and are overridable per call:
--   UPDATE mem.meta SET value = '16000' WHERE key = 'budget_tokens';
--   UPDATE mem.meta SET value = '8000'  WHERE key = 'fold_target_tokens';
--   UPDATE mem.meta SET value = '2000'  WHERE key = 'fold_chunk_tokens';

LOAD agent_memory;

-- Which sessions are over budget? (empty result = nothing to do)
SELECT * FROM memory_fold_needed();
SELECT * FROM memory_window('s1');

-- Host catch-up loop:
-- WHILE memory_fold_needed() contains 's1', run this transaction once. The
-- summary content below is the verbatim fallback; in production summarize the
-- previous summary plus exactly these plan rows with the LLM.
BEGIN;

INSERT INTO mem.medium_term_summaries (session_id, version, content, covers_turns_to)
SELECT
    's1',
    any_value(next_version),
    coalesce(
        (SELECT content || e'\n' FROM mem.medium_term_summaries
         WHERE session_id = 's1' ORDER BY version DESC LIMIT 1),
        ''
    ) || string_agg(role || ': ' || content, e'\n' ORDER BY event_at),
    max(event_at)
FROM memory_fold_plan('s1')
HAVING count(*) > 0;

UPDATE mem.short_term_turns SET folded = true
WHERE id IN (SELECT id FROM memory_fold_plan('s1'));

COMMIT;

-- Observe progress, then repeat the transaction if the session is still over
-- budget. memory_fold_plan('s1', max_batch := 1000) overrides the configured
-- chunk size for one call when a smaller summarizer context requires it.
SELECT * FROM memory_window('s1');
SELECT * FROM memory_fold_needed() WHERE session_id = 's1';
