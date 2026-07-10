# agent_memory

`agent_memory` is the agent's state file: an embedded DuckDB extension for durable conversation memory, facts, todos, plans and working-set entities. `LOAD agent_memory` turns any DuckDB database—on disk or in memory—into a scoped state store with no server, sidecar or external vector database. Conversation memory is the founding three-tier model, not the product boundary.

## Text in, memories out

With extraction and embedding endpoints configured, one statement extracts atomic state, embeds it and stores it transactionally:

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

SELECT kind, content, score
FROM memory_recall_text('what should I remember about Alex?', for_user := 'u1');
```

`memory_extract` calls an OpenAI-compatible `/chat/completions` endpoint and returns candidate structs; `memory_embed` calls an independently configured `/embeddings` endpoint. NULL input stays NULL, small talk may produce an empty list, and any failed or malformed response aborts the statement without partial writes. API keys are read from environment variables named by `mem.meta` values and never enter SQL or the database. See [`examples/extract.sql`](examples/extract.sql) and [`examples/embed.sql`](examples/embed.sql).

## State model

Conversation memory uses three explicit tiers, all ordinary DuckDB tables:

| Tier | Table | Holds |
|---|---|---|
| Short-term turns | `mem.short_term_turns` | Verbatim conversation turns and the live window |
| Medium-term summaries | `mem.medium_term_summaries` | Versioned summaries produced by fold chunks |
| Long-term facts | `mem.long_term_facts` | Recallable facts and structured agent state |

The long-term row is the shared state envelope: `content` is recallable text; nullable `structured JSON` carries typed payloads; namespace, agent, user and session fields scope the row; importance, pinning and TTL apply uniformly.

| Kind | Purpose | Example `structured` payload |
|---|---|---|
| `fact` (default) | Durable knowledge and preferences | `NULL` or application JSON |
| `todo` | Scoped work awaiting action | `{"status":"pending","depends_on":["todo-id"]}` |
| `plan` | Ordered intended work | `{"steps":["implement","test"]}` |
| `entity` | Working-set references | `{"entity_type":"file","value":"src/main.rs"}` |

The vocabulary is deliberately open—there is no `CHECK` constraint. SELECT-only views provide typed ergonomics without hiding the source row: `mem.todos`, `mem.plans` and `mem.working_set`.

## Durable session flow

For durable sessions, append short-term turns, inspect the window, fold bounded oldest-first chunks into medium-term summaries, and extract durable long-term facts from exchanges or folded batches:

```sql
INSERT INTO mem.short_term_turns (session_id, role, content, user_id)
VALUES ('s1', 'user', 'Call me Alex', 'u1');

SELECT * FROM memory_window('s1');
SELECT * FROM memory_fold_needed();
SELECT * FROM memory_fold_plan('s1');

SELECT tier, content
FROM memory_context_text('s1', 'what matters now?', for_user := 'u1', include_todos := true);
```

`memory_window` always returns one row—even below budget or with no turns—showing unfolded turns/tokens, budget, fold target, percentage used, tokens over target and the current medium-term summary version (`digest_version`). When over budget, the host applies one `memory_fold_plan` chunk in a transaction, writes one new summary version, marks those turns folded, then repeats while `memory_fold_needed` reports the session. One oversized turn is still selected, so progress cannot stall. See [`examples/fold.sql`](examples/fold.sql).

## Surface reference

| Kind | Surface | Description |
|---|---|---|
| Table | `mem.short_term_turns` | Verbatim short-term turns and folded/window state |
| Table | `mem.medium_term_summaries` | Versioned medium-term summaries with fold watermarks |
| Table | `mem.long_term_facts` | Long-term facts plus todos, plans and working-set entities |
| Table | `mem.facts_history` | Explicit `ADD`/`UPDATE`/`DELETE`/`MERGE` mutation log |
| Table | `mem.meta` | Schema version, fold settings and endpoint configuration |
| View | `mem.todos` | Todo titles, status, dependencies, scope and lifecycle fields |
| View | `mem.plans` | Plan titles, steps, scope and lifecycle fields |
| View | `mem.working_set` | Entity type/value plus scope and lifecycle fields |
| Macro | `memory_recall` | Layer-0 scoped hybrid recall from vectors and/or text |
| Macro | `memory_recall_text` | Embed a text query, then run hybrid recall |
| Macro | `memory_context` | Assemble summary, facts, turns and optional open todos |
| Macro | `memory_context_text` | Text-query convenience for `memory_context` |
| Macro | `memory_window` | One-row session-window usage and summary-version telemetry |
| Macro | `memory_fold_plan` | Select one bounded oldest-first fold chunk |
| Macro | `memory_fold_needed` | List sessions currently over the token budget |
| Macro | `memory_extract` | Extract typed state candidates from conversation text |
| Macro | `memory_reconcile_plan` | Find near-duplicate leader/member pairs in an explicit scope |
| Macro | `memory_history` | Return one fact's newest-first mutation trail |
| Macro | `memory_stats` | Per-tier counts, schema version, FTS staleness and history count |
| Macro | `memory_expired` | Preview TTL-expired, unpinned long-term rows |
| Macro | `memory_embed` | Embed text through a configured OpenAI-compatible endpoint |

### `mem.meta` settings

| Key | Default | Purpose |
|---|---:|---|
| `budget_tokens` | `8000` | Window threshold that makes a session need folding |
| `fold_target_tokens` | `4000` | Desired post-fold window size |
| `fold_chunk_tokens` | `2000` | Maximum planned fold chunk; overridable with `max_batch` |
| `embed_endpoint` | required for embedding | Full `/embeddings` endpoint |
| `embed_model` | empty | Embedding model name |
| `embed_timeout_ms` | `5000` | Embedding request timeout |
| `embed_api_key_env` | empty | Environment-variable name containing the API key |
| `extract_endpoint` | required for extraction | Full `/chat/completions` endpoint; never inherited from embedding |
| `extract_model` | empty | Chat model name |
| `extract_timeout_ms` | `30000` | Extraction request timeout |
| `extract_api_key_env` | `embed_api_key_env` | Extraction API-key environment-variable name |

## Deterministic Layer 0

Network features are optional. The foundation is plain SQL with host-supplied vectors of any dimension:

```sql
LOAD agent_memory;

INSERT INTO mem.long_term_facts (content, embedding, user_id, importance)
VALUES ('User prefers short answers', [0.1, 0.9, 0.0]::FLOAT[], 'u1', 0.7);

SELECT content, score, score_semantic, score_keyword, score_recency, score_importance
FROM memory_recall([0.1, 0.9, 0.0]::FLOAT[], for_user := 'u1', k := 5);
```

`memory_recall` fuses semantic similarity, keyword relevance, recency and importance with per-row weight renormalization and returns every component score. Exact vector recall is transactional and correct under any filter, ~50ms at 10k facts / ~300ms at 100k (osx_arm64, 384-dim). Past that, [`examples/hnsw.sql`](examples/hnsw.sql) documents the opt-in `vss` HNSW projection.

With an `fts` index over `mem.long_term_facts`, keyword scoring upgrades from LIKE containment to min-max-normalized BM25. DuckDB macros bind eagerly, so the LOAD-time probe selects the BM25 flavor on the next open after index creation. Rows written after the last reindex fall back per row to LIKE, and `memory_stats()` exposes `fts_stale_rows`. See [`examples/hybrid.sql`](examples/hybrid.sql).

## Reconciliation, lifecycle and audit

Writes stay immediate ADD-only DML. `memory_reconcile_plan` is a separate batched, scope-explicit pass: deterministic leader-based grouping pairs each active row with its most-similar earlier same-kind row above the threshold. The host reviews the plan, optionally asks an LLM to merge or resolve contradictions, then applies accepted mutations in one transaction.

The same transaction records every mutation by convention in `mem.facts_history`; `memory_history(fact := id)` reads the trail. History is not automatic because DuckDB has no triggers. All other lifecycle operations—touching access counts, TTL purge and hard scoped erasure—are ordinary DML in the host transaction. See [`examples/reconcile.sql`](examples/reconcile.sql) and [`examples/lifecycle.sql`](examples/lifecycle.sql).

## Examples

Follow this learning path:

1. [`examples/demo.sql`](examples/demo.sql) — self-contained tour of the three conversation tiers, recall, context and stats.
2. [`examples/lifecycle.sql`](examples/lifecycle.sql) — access tracking, TTL purge and scoped hard erasure.
3. [`examples/fold.sql`](examples/fold.sql) — window telemetry and chunked short-term-turn folding into medium-term summaries.
4. [`examples/agent_state.sql`](examples/agent_state.sql) — todos, plans, working-set entities and typed views.
5. [`examples/extract.sql`](examples/extract.sql) — extraction configuration, one-statement add and extract-at-fold cadence.
6. [`examples/reconcile.sql`](examples/reconcile.sql) — batched duplicate planning, transactional apply and mutation history.
7. [`examples/embed.sql`](examples/embed.sql) — embedding configuration, batching and text-query conveniences.
8. [`examples/hnsw.sql`](examples/hnsw.sql) — opt-in HNSW projection for larger vector stores.
9. [`examples/hybrid.sql`](examples/hybrid.sql) — companion FTS/BM25 indexing and staleness observability recipe.

## Building

Requires Rust, Python 3 and GNU Make. Targets DuckDB v1.5.4.

```sh
git submodule update --init
make configure
make debug       # or: make release
make test
```

The built extension is `build/<debug|release>/agent_memory.duckdb_extension`; load unsigned local builds with:

```sh
duckdb -unsigned -c "LOAD 'build/release/agent_memory.duckdb_extension'; FROM memory_stats();"
```

## Status

v0.1.0 includes the embedded state schema, scoped hybrid recall, context assembly, chunked folding, lifecycle/audit tools, in-engine embedding and extraction clients, and opt-in FTS/HNSW acceleration.

## License

Apache-2.0
