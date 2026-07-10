"""Layer-2 extraction and atomic extract -> embed -> store pipeline test."""

import json
import os
import sys
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer

import duckdb


EXT = os.path.abspath(sys.argv[1])
CONFIG = {"allow_unsigned_extensions": "true"}


def fake_embedding(text):
    return [float(len(text)), 0.5]


def extraction_content(text):
    if text == "small talk":
        return "[]"
    if text == "malformed":
        return "not JSON"
    if text.startswith("user: call me Alex"):
        candidates = [
            {
                "content": "User is called Alex",
                "kind": "fact",
                "importance": 0.8,
                "structured": None,
            },
            {
                "content": "Renew passport",
                "kind": "todo",
                "importance": 0.7,
                "structured": {"status": "pending", "depends_on": []},
            },
        ]
        return "```json\n" + json.dumps({"memories": candidates}) + "\n```"
    return "[]"


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.requests.append((self.path, dict(self.headers), body))
        if self.path == "/v1/embeddings":
            data = [
                {"index": index, "embedding": fake_embedding(text)}
                for index, text in enumerate(body["input"])
            ]
            response = {"data": data}
        else:
            text = body["messages"][-1]["content"]
            response = {
                "choices": [{"message": {"content": extraction_content(text)}}]
            }
        payload = json.dumps(response).encode()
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
    base = f"http://127.0.0.1:{server.server_address[1]}"

    con = duckdb.connect(config=CONFIG)
    con.execute(f"LOAD '{EXT}'")

    # NULL short-circuits before configuration and makes no request.
    assert con.execute("SELECT memory_extract(NULL)").fetchone()[0] is None
    assert server.requests == []

    # Embedding configuration does not supply the independent chat endpoint.
    # Only the API-key environment-variable name is shared as a fallback.
    os.environ["AGENT_MEMORY_EXTRACT_TEST_KEY"] = "extract-secret"
    con.execute(
        """INSERT INTO mem.meta VALUES
             ('embed_endpoint', ?),
             ('embed_api_key_env', 'AGENT_MEMORY_EXTRACT_TEST_KEY')""",
        [base + "/v1/embeddings"],
    )
    try:
        con.execute("SELECT memory_extract('hello')").fetchall()
        raise AssertionError("expected missing extract_endpoint error")
    except duckdb.Error as error:
        assert "extract_endpoint" in str(error), error

    con.execute(
        """INSERT INTO mem.meta VALUES
             ('extract_endpoint', ?),
             ('extract_model', 'chat-stub'),
             ('extract_timeout_ms', '30000')""",
        [base + "/v1/chat/completions"],
    )

    rows = con.execute(
        """SELECT c.content, c.kind, c.importance, c.structured
           FROM (SELECT unnest(memory_extract(
               'user: call me Alex and renew my passport'
           )) AS c)"""
    ).fetchall()
    assert rows == [
        ("User is called Alex", "fact", 0.8, None),
        (
            "Renew passport",
            "todo",
            0.7,
            '{"depends_on":[],"status":"pending"}',
        ),
    ], rows
    path, headers, body = server.requests[-1]
    assert path == "/v1/chat/completions"
    assert headers.get("Authorization") == "Bearer extract-secret"
    assert body["model"] == "chat-stub"
    assert body["response_format"] == {"type": "json_object"}
    assert "strict JSON array" in body["messages"][0]["content"]

    # Empty extraction is legitimate; malformed model output is a clear error.
    assert con.execute(
        "SELECT count(*) FROM (SELECT unnest(memory_extract('small talk')))"
    ).fetchone()[0] == 0
    before = con.execute("SELECT count(*) FROM mem.long_term_facts").fetchone()[0]
    try:
        con.execute(
            """INSERT INTO mem.long_term_facts (content, kind, importance, structured)
               SELECT c.content, c.kind, c.importance, c.structured
               FROM (SELECT unnest(memory_extract('malformed')) AS c)"""
        )
        raise AssertionError("expected malformed extraction error")
    except duckdb.Error as error:
        assert "memory_extract: model output is not valid JSON" in str(error), error
    assert con.execute("SELECT count(*) FROM mem.long_term_facts").fetchone()[0] == before

    # Vectorized invoke still makes exactly one chat request per non-NULL row.
    before_requests = len(server.requests)
    con.execute(
        "SELECT memory_extract(text) FROM (VALUES ('row one'), (NULL), ('row two')) v(text)"
    ).fetchall()
    assert len(server.requests) == before_requests + 2

    # The unlock: extract -> embed -> store atomically in one SQL statement.
    con.execute(
        """INSERT INTO mem.long_term_facts
               (content, kind, importance, structured, embedding, user_id)
           SELECT c.content, c.kind, c.importance, c.structured,
                  memory_embed(c.content), 'u1'
           FROM (SELECT unnest(memory_extract(
               'user: call me Alex and renew my passport'
           )) AS c)"""
    )
    stored = con.execute(
        """SELECT content, kind, round(importance::DOUBLE, 2), structured::VARCHAR, embedding
           FROM mem.long_term_facts ORDER BY content"""
    ).fetchall()
    assert stored == [
        ("Renew passport", "todo", 0.7, '{"depends_on":[],"status":"pending"}', fake_embedding("Renew passport")),
        ("User is called Alex", "fact", 0.8, None, fake_embedding("User is called Alex")),
    ], stored

    con.close()
    server.shutdown()
    print("extract test: OK")


if __name__ == "__main__":
    main()
