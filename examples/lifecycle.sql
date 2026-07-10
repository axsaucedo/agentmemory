-- agent_memory lifecycle operations.
--
-- All memory state lives in ordinary tables under the `mem` schema, so every
-- lifecycle operation is plain DML: it runs inside your own transaction, and
-- there is nothing to unlearn. These are the canonical statements.
-- See examples/reconcile.sql for the mutation-history convention.

LOAD agent_memory;

------------------------------------------------------------------------------
-- Touch: record an access on recalled long-term facts (feeds importance/reconciliation).
------------------------------------------------------------------------------
UPDATE mem.long_term_facts
SET access_count = access_count + 1, last_accessed_at = now()
WHERE id IN (
    SELECT id FROM memory_recall([1.0, 0.0, 0.0]::FLOAT[], for_user := 'u1', k := 5)
);

------------------------------------------------------------------------------
-- Purge: drop TTL-expired, unpinned facts. memory_expired() previews victims.
------------------------------------------------------------------------------
SELECT count(*) AS to_purge FROM memory_expired();

DELETE FROM mem.long_term_facts
WHERE expires_at IS NOT NULL AND expires_at <= now() AND NOT pinned;

------------------------------------------------------------------------------
-- Erase: hard cross-tier deletion for a scope (e.g. a GDPR request for one
-- user). One transaction, medium-term summaries of affected sessions first.
------------------------------------------------------------------------------
BEGIN TRANSACTION;

DELETE FROM mem.medium_term_summaries WHERE session_id IN (
    SELECT session_id FROM mem.short_term_turns WHERE user_id = 'u1'
    UNION
    SELECT session_id FROM mem.long_term_facts WHERE user_id = 'u1' AND session_id IS NOT NULL
);
DELETE FROM mem.long_term_facts WHERE user_id = 'u1';
DELETE FROM mem.short_term_turns WHERE user_id = 'u1';

COMMIT;

-- The same pattern applies to any envelope key or combination:
--   WHERE namespace = ... / agent_id = ... / session_id = ...
