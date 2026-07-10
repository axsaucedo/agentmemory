-- One long-term row shape for facts, todos, plans and working-set entities.
-- kind is deliberately open vocabulary; structured carries optional typed JSON.
-- Continue with examples/extract.sql for text-in creation and
-- examples/reconcile.sql for batched cleanup and history.

LOAD agent_memory;

-- Todos can be semantic memories when an embedding is available.
INSERT INTO mem.long_term_facts
    (kind, content, structured, embedding, user_id, session_id, importance)
VALUES
    ('todo', 'Add migration coverage',
     '{"status":"pending","depends_on":["design-schema"]}',
     [0.9, 0.1, 0.0]::FLOAT[], 'u1', 's1', 0.8);

-- Plans and entities work without embeddings and retain the same scope,
-- importance, pinning and TTL envelope as facts.
INSERT INTO mem.long_term_facts
    (kind, content, structured, agent_id, user_id, pinned)
VALUES
    ('plan', 'Ship the storage-generalization PR',
     '{"steps":["implement","test","publish"]}', 'coding-agent', 'u1', true),
    ('entity', 'Current source file',
     '{"entity_type":"file","value":"src/macros.rs"}', 'coding-agent', 'u1', false);

-- Typed views are SELECT-only ergonomic projections over the source table.
SELECT title, status, depends_on FROM mem.todos;
SELECT title, steps FROM mem.plans;
SELECT content, entity_type, value FROM mem.working_set;

-- Recall all state by default, or narrow to one documented kind.
SELECT kind, content, score
FROM memory_recall([0.9, 0.1, 0.0]::FLOAT[], for_user := 'u1');

SELECT content, score
FROM memory_recall([0.9, 0.1, 0.0]::FLOAT[], for_user := 'u1', kind := 'todo');

-- Todo context is opt-in and contains only open, in-scope todos.
SELECT tier, content
FROM memory_context('s1', for_user := 'u1', include_todos := true);
