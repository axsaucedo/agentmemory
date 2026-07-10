-- Batched reconciliation: pure candidate planning, host-owned apply DML,
-- and an explicit mutation log in the same transaction.
-- See examples/agent_state.sql for the shared state row and typed views.

LOAD agent_memory;

-- ADD stays instant. Literal vectors keep this example self-contained.
INSERT INTO mem.long_term_facts
    (id, content, embedding, namespace, agent_id, user_id, created_at)
VALUES
    ('00000000-0000-0000-0000-000000000001',
     'User lives in Berlin', [1.0, 0.0]::FLOAT[],
     'default', 'assistant', 'u1', TIMESTAMP '2026-01-01 10:00:00'),
    ('00000000-0000-0000-0000-000000000002',
     'The user is based in Berlin', [0.99, 0.01]::FLOAT[],
     'default', 'assistant', 'u1', TIMESTAMP '2026-01-01 10:01:00'),
    ('00000000-0000-0000-0000-000000000003',
     'User prefers dark mode', [0.0, 1.0]::FLOAT[],
     'default', 'assistant', 'u1', TIMESTAMP '2026-01-01 10:02:00');

-- History is explicit by-convention DML, written beside the mutation by the
-- same host transaction in production (shown separately here for readability).
INSERT INTO mem.facts_history (fact_id, event, new_content, actor)
SELECT id, 'ADD', content, 'host'
FROM mem.long_term_facts
WHERE id IN (
    '00000000-0000-0000-0000-000000000001',
    '00000000-0000-0000-0000-000000000002',
    '00000000-0000-0000-0000-000000000003'
);

-- Scope is explicit. The pure plan returns leader/member pairs and similarity;
-- a host may send each pair to an LLM to merge or resolve contradictions.
SELECT *
FROM memory_reconcile_plan(
    for_user := 'u1',
    in_namespace := 'default',
    for_agent := 'assistant',
    threshold := 0.90
);

-- APPLY one accepted group. "User lives in Berlin, Germany" stands in for the
-- host/LLM merge result. Every mutation and its history row share a transaction.
BEGIN;

INSERT INTO mem.facts_history
    (fact_id, event, old_content, new_content, actor)
VALUES
    ('00000000-0000-0000-0000-000000000001', 'MERGE',
     'User lives in Berlin', 'User lives in Berlin, Germany', 'reconcile'),
    ('00000000-0000-0000-0000-000000000002', 'DELETE',
     'The user is based in Berlin', NULL, 'reconcile');

UPDATE mem.long_term_facts
SET content = 'User lives in Berlin, Germany'
WHERE id = '00000000-0000-0000-0000-000000000001';

DELETE FROM mem.long_term_facts
WHERE id = '00000000-0000-0000-0000-000000000002';

COMMIT;

SELECT *
FROM memory_history(fact := '00000000-0000-0000-0000-000000000001');

-- Soft-delete alternative: keep the member row, record an UPDATE history event,
-- and mark it superseded in structured state while expiring it from default
-- recall. For example, in the same transaction as its history INSERT:
--
-- UPDATE mem.long_term_facts
-- SET structured = json_merge_patch(
--         coalesce(structured, '{}'),
--         '{"status":"superseded","superseded_by":"00000000-0000-0000-0000-000000000001"}'
--     ),
--     expires_at = now()
-- WHERE id = '00000000-0000-0000-0000-000000000002';
