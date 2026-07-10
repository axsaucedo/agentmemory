-- The consolidation fold: short-term turns -> versioned session digest.
--
-- Folding is host-orchestrated (the extension cannot execute SQL after LOAD):
-- memory_fold_plan() computes the fold *selection* — which turns to fold and
-- the next digest version — and the host applies it with the DML below in one
-- transaction. The documented host pattern is one fold check per turn
-- boundary or write batch; the check is cheap when under budget.
--
-- Budget knobs live in mem.meta and are overridable per call:
--   UPDATE mem.meta SET value = '16000' WHERE key = 'budget_tokens';
--   UPDATE mem.meta SET value = '8000'  WHERE key = 'fold_target_tokens';

LOAD agent_memory;

-- Which sessions are over budget? (empty result = nothing to do)
SELECT * FROM memory_fold_needed();

-- Fold one session. The digest content below is the verbatim fallback —
-- replace the string_agg expression with an LLM-produced summary of the same
-- rows for semantic compression (the plan rows carry role/content/event_at).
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

-- Idempotent: with the folded turns marked, the plan is empty and re-running
-- the transaction inserts nothing and updates nothing.
SELECT count(*) AS remaining_plan_rows FROM memory_fold_plan('s1');
