# agent_memory

An embedded, end-to-end agent memory engine as a DuckDB extension. `LOAD agent_memory` turns any DuckDB database — a file on disk or an in-memory instance — into a tiered memory store for AI agents: no server, no sidecar, no external vector database.

```sql
LOAD agent_memory;

-- Store memories: plain SQL on plain tables.
INSERT INTO mem.long_term_facts (content, embedding, user_id, importance)
VALUES ('User prefers short answers', [0.1, 0.9, 0.0]::FLOAT[], 'u1', 0.7);

-- Recall: scoped hybrid retrieval with explainable scores.
SELECT content, score, score_semantic, score_recency
FROM memory_recall([0.1, 0.9, 0.0]::FLOAT[], for_user := 'u1', k := 5);

-- One call returns the prompt-ready context block for a session.
SELECT tier, content FROM memory_context('session-1', for_user := 'u1');
```

With an embedding endpoint configured (two `mem.meta` keys — see below), text goes in directly:

```sql
INSERT INTO mem.long_term_facts (content, embedding, user_id)
SELECT 'User prefers short answers', memory_embed('User prefers short answers'), 'u1';

SELECT content, score FROM memory_recall_text('what style does the user like?', for_user := 'u1');
```

## Memory model

Three tiers, all ordinary DuckDB tables under the `mem` schema:

| Tier | Table | Holds |
|---|---|---|
| Short-term | `mem.short_term_turns` | Verbatim conversation turns per session |
| Medium-term | `mem.medium_term_summaries` | Rolling, versioned per-session summaries |
| Long-term | `mem.long_term_facts` | Facts and structured agent state with embeddings, scoping envelope (namespace/agent/user/session), importance, pinning and TTL |

`memory_recall` fuses four signals — semantic similarity, keyword relevance, recency decay and importance — with per-row weight renormalization, returning every component score alongside the total. `memory_stats()`, `memory_expired()`, `memory_fold_needed()` and `memory_window(session)` provide observability.

Because memory is just tables, every mutation — storing, touching, purging, hard erasure (e.g. GDPR) — is plain DML inside your own transactions. See [`examples/demo.sql`](examples/demo.sql) and [`examples/lifecycle.sql`](examples/lifecycle.sql).

### Beyond conversation: todos, plans, working set

`mem.long_term_facts` is the agent's durable state file: `content` remains the recallable text, while nullable `structured JSON` carries a typed payload. The documented `kind` vocabulary is intentionally open and has no `CHECK` constraint:

| Kind | Purpose | Example structured payload |
|---|---|---|
| `fact` (default) | Durable knowledge and preferences | `NULL` or application JSON |
| `todo` | Scoped work awaiting action | `{"status":"pending","depends_on":["todo-id"]}` |
| `plan` | Ordered intended work | `{"steps":["implement","test"]}` |
| `entity` | Current working-set references | `{"entity_type":"file","value":"src/main.rs"}` |

The SELECT-only views `mem.todos`, `mem.plans` and `mem.working_set` expose useful JSON fields without hiding the source row's scope and lifecycle columns. `memory_recall(..., kind := 'todo')` narrows retrieval to one kind; omitting `kind` preserves all-kind recall. `memory_context(..., include_todos := true)` appends an `## Open todos` block for in-scope todos whose status is neither `done` nor `cancelled`. See [`examples/agent_state.sql`](examples/agent_state.sql).

### Text in, memories out

`memory_extract(text)` calls a configured OpenAI-compatible `/chat/completions` endpoint and returns a native list of candidate structs (`content`, `kind`, `importance`, `structured`). Configure `extract_endpoint` and optionally `extract_model`, `extract_timeout_ms` (default 30000), and `extract_api_key_env` in `mem.meta`; the API-key setting falls back to `embed_api_key_env`, while chat and embedding endpoints remain independent. NULL input returns NULL, small talk may return an empty list, and malformed or failed responses abort the calling query without touching state. Extraction makes one chat request per input row.

The resulting one-statement add pipeline is atomic:

```sql
INSERT INTO mem.long_term_facts
    (content, kind, importance, structured, embedding, user_id)
SELECT c.content, c.kind, c.importance, c.structured,
       memory_embed(c.content), 'u1'
FROM (
    SELECT unnest(memory_extract(
        'user: call me Alex, and remind me to renew my passport'
    )) AS c
);
```

Run extraction per exchange for immediate memory, at session/write checkpoints for fewer calls, or at fold time over the bounded `memory_fold_plan` chunk. See [`examples/extract.sql`](examples/extract.sql) for configuration and the extract-at-fold sketch.

### Reconciliation and audit

Writes remain instant ADD-only DML. Unlike mem0's inline per-add reconciliation, reconciliation here is a separate batched pass. `memory_reconcile_plan(for_user := ..., in_namespace := ..., for_agent := ..., threshold := 0.90)` is a pure SQL plan over one explicit scope. It uses variable-length-list cosine similarity and deterministic leader-based grouping: each active row selects its most-similar earlier row of the same kind above the threshold. This simpler grouping is intentionally not recursive connected-component clustering.

The host reviews each leader/member pair, optionally asks an LLM to merge or resolve contradictions, then applies accepted changes in one transaction. The same transaction records every `ADD`, `UPDATE`, `DELETE` or `MERGE` in `mem.facts_history`; `memory_history(fact := id)` returns one row's newest-first trail, and `memory_stats()` reports the total history count. History is by-convention DML rather than automatic because DuckDB has no triggers. A host may delete merged members or mark them superseded in `structured` and expire them from default recall. See [`examples/reconcile.sql`](examples/reconcile.sql) for the complete plan/apply/history pattern.

### Consolidation: the fold loop

When a session's unfolded turns exceed the token budget, `memory_fold_plan(session)` returns one oldest-first chunk plus the next digest version. The `mem.meta` defaults are `budget_tokens=8000`, `fold_target_tokens=4000` and `fold_chunk_tokens=2000`; `max_batch` overrides the chunk size per call, and one oversized turn is always returned so progress cannot stall. The host applies each chunk as its own digest version, summarizing the previous digest plus that chunk, and repeats while `memory_fold_needed()` reports the session. `memory_window(session)` always returns its current turn/token counts, thresholds, percentage used, tokens over target and latest digest version—even below budget or with no turns. See [`examples/fold.sql`](examples/fold.sql).

### Hybrid keyword recall

With an `fts` index over `mem.long_term_facts` (two documented statements, re-run to reindex), `score_keyword` upgrades from LIKE containment to BM25 relevance, min-max normalized — with a per-row LIKE fallback for rows the index doesn't cover yet, and `fts_stale_rows` in `memory_stats()` showing when to reindex. See [`examples/hybrid.sql`](examples/hybrid.sql).

### In-engine embeddings (opt-in)

`memory_embed(text)` calls any OpenAI-compatible `/embeddings` endpoint (OpenAI, Azure, Ollama, LiteLLM, vLLM, TEI), batching each row chunk into one request; `memory_recall_text` / `memory_context_text` embed the query and delegate to the vector entry points — behaviorally identical by construction. Configuration is plain `mem.meta` keys (`embed_endpoint`, `embed_model`, `embed_timeout_ms`), with the API key resolved from an environment variable named by `embed_api_key_env` — the key never enters SQL or the database file. Unconfigured or unreachable, the call fails with a clear error and the vector paths keep working: the engine never requires a network. See [`examples/embed.sql`](examples/embed.sql).

### Scaling vector recall

Default vector recall is an exact scan — transactional and correct under any filter, ~50ms at 10k facts / ~300ms at 100k (osx_arm64, 384-dim). Past that, [`examples/hnsw.sql`](examples/hnsw.sql) documents the opt-in `vss` HNSW projection recipe.

## Status

v0.1.0: Phase 1 (core store: schema, recall, context assembly, lifecycle), Phase 2 (BM25 hybrid recall, consolidation fold loop, HNSW recipe) and Phase 3 (in-engine embedding and extraction clients, text-in recall/context) are complete.

## Building

Requires Rust, Python 3, and GNU Make. Targets DuckDB v1.5.4.

```sh
git submodule update --init
make configure   # one-time: venv, platform detection
make debug       # or: make release
make test
```

The built extension lands in `build/<debug|release>/agent_memory.duckdb_extension`; load it with `allow_unsigned_extensions` enabled:

```sh
duckdb -unsigned -c "LOAD 'build/release/agent_memory.duckdb_extension'; FROM memory_stats();"
```

## License

Apache-2.0
