-- In-engine embeddings: text in, memories out (ADR-0004 Layer 1).
-- This is the embedding half of the one-statement pipeline in
-- examples/extract.sql.
--
-- memory_embed(text) calls a configured OpenAI-compatible /embeddings
-- endpoint — OpenAI, Azure OpenAI, Ollama, LiteLLM, vLLM, TEI all speak the
-- shape — and returns FLOAT[]. memory_recall_text / memory_context_text embed
-- the query and delegate to memory_recall / memory_context, so the text and
-- vector entry points are behaviorally identical.
--
-- This layer is opt-in by configuration. Unconfigured, memory_embed raises a
-- clear error and everything else (vectors in, plain DML, recall) works
-- untouched: the engine never *requires* a network.

LOAD agent_memory;

------------------------------------------------------------------------------
-- Configure: three mem.meta keys, plus one naming the API-key env var.
-- The key itself never enters SQL text, tables, or the database file.
------------------------------------------------------------------------------
INSERT INTO mem.meta (key, value) VALUES
    ('embed_endpoint',    'http://localhost:11434/v1/embeddings'),  -- e.g. Ollama
    ('embed_model',       'nomic-embed-text'),
    ('embed_timeout_ms',  '5000'),                                  -- optional (default 5000)
    ('embed_api_key_env', 'OPENAI_API_KEY')                         -- optional; omit for local endpoints
ON CONFLICT DO UPDATE SET value = excluded.value;

------------------------------------------------------------------------------
-- Write with in-engine embeddings. Rows in a batch are embedded in ONE
-- HTTP request; a NULL text yields a NULL embedding without a call.
------------------------------------------------------------------------------
INSERT INTO mem.long_term_facts (content, embedding, user_id, importance)
SELECT content, memory_embed(content), 'u1', 0.6
FROM (VALUES
    ('User prefers short answers'),
    ('User works in the Europe/Madrid timezone')
) v(content);

------------------------------------------------------------------------------
-- Recall by text: embeds the query, then fuses semantic + keyword + recency
-- + importance exactly as memory_recall would with the same vector.
------------------------------------------------------------------------------
SELECT content, score, score_semantic, score_keyword
FROM memory_recall_text('what answer style does the user like?', for_user := 'u1', k := 5);

-- The prompt-ready context block, fact tier recalled by text.
SELECT tier, content
FROM memory_context_text('session-1', 'answer style', for_user := 'u1');

------------------------------------------------------------------------------
-- Failure is clean by construction: a down endpoint / bad key / timeout fails
-- the *calling query* with a memory_embed-prefixed error; nothing is written,
-- and the Layer-0 vector paths keep working. There is no partial state.
------------------------------------------------------------------------------
