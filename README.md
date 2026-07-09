# agentmemory

An embedded, end-to-end agent memory engine as a DuckDB extension. `LOAD agentmemory` turns any DuckDB database — a file on disk or an in-memory instance — into a tiered memory store for AI agents: no server, no sidecar, no external vector database.

```sql
LOAD agentmemory;

-- Store memories: plain SQL on plain tables.
INSERT INTO mem.facts (content, embedding, user_id, importance)
VALUES ('User prefers short answers', [0.1, 0.9, 0.0]::FLOAT[], 'u1', 0.7);

-- Recall: scoped hybrid retrieval with explainable scores.
SELECT content, score, score_semantic, score_recency
FROM memory_recall([0.1, 0.9, 0.0]::FLOAT[], for_user := 'u1', k := 5);

-- One call returns the prompt-ready context block for a session.
SELECT tier, content FROM memory_context('session-1', for_user := 'u1');
```

## Memory model

Three tiers, all ordinary DuckDB tables under the `mem` schema:

| Tier | Table | Holds |
|---|---|---|
| Short-term | `mem.turns` | Verbatim conversation turns per session |
| Medium-term | `mem.digests` | Rolling, versioned per-session summaries |
| Long-term | `mem.facts` | Atomic facts with embeddings, scoping envelope (namespace/agent/user/session), importance, pinning and TTL |

`memory_recall` fuses four signals — semantic similarity, keyword match, recency decay and importance — with per-row weight renormalization, returning every component score alongside the total. `memory_stats()` and `memory_expired()` provide observability.

Because memory is just tables, every mutation — storing, touching, purging, hard erasure (e.g. GDPR) — is plain DML inside your own transactions. See [`examples/demo.sql`](examples/demo.sql) and [`examples/lifecycle.sql`](examples/lifecycle.sql).

## Status

Phase 1 (core store: schema, recall, context assembly, lifecycle) is complete. Upcoming: BM25 keyword retrieval and HNSW vector indexing (P2), in-engine embedding integration and distribution packaging (P3).

## Building

Requires Rust, Python 3, and GNU Make. Targets DuckDB v1.5.4.

```sh
git submodule update --init
make configure   # one-time: venv, platform detection
make debug       # or: make release
make test
```

The built extension lands in `build/<debug|release>/agentmemory.duckdb_extension`; load it with `allow_unsigned_extensions` enabled:

```sh
duckdb -unsigned -c "LOAD 'build/release/agentmemory.duckdb_extension'; FROM memory_stats();"
```

## License

Apache-2.0
