"""Layer-1 embedding client test (ADR-0004) against a local OpenAI-shape stub.

sqllogictest cannot host an HTTP server, so this lives in the plain-Python
family. Covers: the clear error when unconfigured, mem.meta configuration,
NULL-in/NULL-out, chunk batching (one HTTP request for many rows), the
API-key-by-environment-variable indirection, the vector/text behavioral
identity invariant (memory_recall_text == memory_recall(memory_embed(q))),
and clean failure — an unreachable endpoint fails the query without touching
state, leaving Layer 0 fully usable.

Usage: embed_test.py <path-to-extension>
"""
import json
import os
import sys
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer

import duckdb

EXT = os.path.abspath(sys.argv[1])
CONFIG = {"allow_unsigned_extensions": "true"}


def fake_embedding(text):
    """Deterministic 3-dim embedding; exactly representable in FLOAT."""
    return [float(len(text) % 7), float(sum(map(ord, text)) % 32) / 32.0, 0.5]


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.requests.append((dict(self.headers), body))
        data = [
            {"index": i, "embedding": fake_embedding(t)}
            for i, t in enumerate(body["input"])
        ]
        payload = json.dumps({"model": body.get("model"), "data": data}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, *args):
        pass


def main():
    server = HTTPServer(("127.0.0.1", 0), Handler)
    server.requests = []
    threading.Thread(target=server.serve_forever, daemon=True).start()
    endpoint = f"http://127.0.0.1:{server.server_address[1]}/v1/embeddings"

    con = duckdb.connect(config=CONFIG)
    con.execute(f"LOAD '{EXT}'")

    # Unconfigured: a clear error, not a silent NULL.
    try:
        con.execute("SELECT memory_embed('hello')").fetchall()
        raise AssertionError("expected an error while embed_endpoint is unset")
    except duckdb.Error as e:
        assert "embed_endpoint" in str(e), e

    con.execute(
        "INSERT INTO mem.meta VALUES ('embed_endpoint', ?), ('embed_model', 'stub-model')",
        [endpoint],
    )

    # Text in, FLOAT[] out; the model key is forwarded.
    vec = con.execute("SELECT memory_embed('hello')").fetchone()[0]
    assert vec == fake_embedding("hello"), vec
    assert server.requests[-1][1]["model"] == "stub-model"

    # NULL in, NULL out — the scalar is never invoked for NULL rows.
    assert con.execute("SELECT memory_embed(NULL)").fetchone()[0] is None

    # Batching: many rows (with NULLs interleaved) embed in ONE request.
    before = len(server.requests)
    rows = con.execute(
        """SELECT t, memory_embed(t)
           FROM (VALUES ('alpha'), (NULL), ('beta'), ('gamma')) v(t)"""
    ).fetchall()
    embedded = dict(rows)
    assert embedded["beta"] == fake_embedding("beta"), rows
    assert embedded[None] is None
    assert len(server.requests) == before + 1, "expected one batched request"
    assert server.requests[-1][1]["input"] == ["alpha", "beta", "gamma"]

    # API key: mem.meta names the environment variable, never holds the key.
    os.environ["AGENT_MEMORY_TEST_KEY"] = "test-secret"
    con.execute("INSERT INTO mem.meta VALUES ('embed_api_key_env', 'AGENT_MEMORY_TEST_KEY')")
    con.execute("SELECT memory_embed('authed')").fetchone()
    assert server.requests[-1][0].get("Authorization") == "Bearer test-secret"

    # The ADR-0004 invariant: text-in recall is behaviorally identical to
    # vector-in recall over the embedded query.
    con.execute(
        """INSERT INTO mem.long_term_facts (content, embedding, user_id)
           SELECT c, memory_embed(c), 'u1'
           FROM (VALUES ('the sky is blue'), ('grass is green'), ('water is wet')) v(c)"""
    )
    by_text = con.execute(
        "SELECT content, score FROM memory_recall_text('grass is green', for_user := 'u1')"
    ).fetchall()
    by_vector = con.execute(
        """SELECT content, score FROM memory_recall(
               memory_embed('grass is green'),
               query_text := 'grass is green', for_user := 'u1')"""
    ).fetchall()
    assert by_text == by_vector, (by_text, by_vector)
    assert by_text[0][0] == "grass is green", by_text

    # The text convenience forwards the optional kind filter.
    con.execute(
        """INSERT INTO mem.long_term_facts
               (kind, content, structured, embedding, user_id, session_id)
           VALUES ('todo', 'mow the grass', '{"status":"pending"}',
                   memory_embed('mow the grass'), 'u1', 's1')"""
    )
    todo_rows = con.execute(
        "SELECT kind, content FROM memory_recall_text('mow the grass', for_user := 'u1', kind := 'todo')"
    ).fetchall()
    assert todo_rows == [("todo", "mow the grass")], todo_rows

    # memory_context_text assembles the fact tier by text.
    con.execute("INSERT INTO mem.short_term_turns (session_id, role, content) VALUES ('s1', 'user', 'hi')")
    tiers = con.execute(
        "SELECT tier, content FROM memory_context_text('s1', 'water is wet', k := 1, for_user := 'u1')"
    ).fetchall()
    assert ("fact", "water is wet") in tiers and ("turn", "hi") in tiers, tiers
    todo_context = con.execute(
        "SELECT content FROM memory_context_text('s1', 'water is wet', k := 1, for_user := 'u1', include_todos := true) WHERE tier = 'todos'"
    ).fetchone()[0]
    assert todo_context == "## Open todos\n- mow the grass", todo_context

    # Clean failure: an unreachable endpoint fails the call with a clear
    # message; Layer 0 (vectors in, DML, recall) keeps working untouched.
    con.execute("UPDATE mem.meta SET value = 'http://127.0.0.1:9/nope' WHERE key = 'embed_endpoint'")
    try:
        con.execute("SELECT memory_embed('x')").fetchall()
        raise AssertionError("expected a transport error")
    except duckdb.Error as e:
        assert "memory_embed" in str(e), e
    counts = con.execute("SELECT total_rows FROM memory_stats() WHERE tier = 'facts'").fetchone()[0]
    assert counts == 4, counts
    assert con.execute(
        "SELECT content FROM memory_recall(NULL, query_text := 'grass', for_user := 'u1', kind := 'fact')"
    ).fetchone()[0] == "grass is green"

    con.close()
    server.shutdown()
    print("embed test: OK")


if __name__ == "__main__":
    watchdog = threading.Timer(120, lambda: (print("embed test: HANG"), os._exit(1)))
    watchdog.daemon = True
    watchdog.start()
    main()
    watchdog.cancel()
