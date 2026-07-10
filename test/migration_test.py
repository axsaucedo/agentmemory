"""First-load migration from the persisted v2 long-term table shape."""

import pathlib
import sys
import tempfile

import duckdb


EXT = pathlib.Path(sys.argv[1]).resolve()
CONFIG = {"allow_unsigned_extensions": "true"}

V2_SCHEMA = """
CREATE SCHEMA mem;
CREATE TABLE mem.meta (key VARCHAR PRIMARY KEY, value VARCHAR NOT NULL);
INSERT INTO mem.meta VALUES ('schema_version', '2');
CREATE TABLE mem.long_term_facts (
    id UUID PRIMARY KEY DEFAULT uuid(),
    kind VARCHAR NOT NULL DEFAULT 'fact',
    content VARCHAR NOT NULL,
    embedding FLOAT[],
    namespace VARCHAR NOT NULL DEFAULT 'default',
    agent_id VARCHAR,
    user_id VARCHAR,
    session_id VARCHAR,
    event_at TIMESTAMP NOT NULL DEFAULT now(),
    created_at TIMESTAMP NOT NULL DEFAULT now(),
    source VARCHAR,
    importance FLOAT NOT NULL DEFAULT 0.5,
    access_count INTEGER NOT NULL DEFAULT 0,
    last_accessed_at TIMESTAMP,
    pinned BOOLEAN NOT NULL DEFAULT false,
    expires_at TIMESTAMP,
    metadata JSON
);
INSERT INTO mem.long_term_facts (content) VALUES ('survives migration');
"""


def main():
    pathlib.Path("tmp").mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir="tmp") as directory:
        database = pathlib.Path(directory) / "v2.duckdb"
        con = duckdb.connect(database, config=CONFIG)
        con.execute(V2_SCHEMA)
        con.close()

        con = duckdb.connect(database, config=CONFIG)
        con.execute(f"LOAD '{EXT}'")
        columns = con.execute(
            "SELECT count(*) FROM information_schema.columns "
            "WHERE table_schema='mem' AND table_name='long_term_facts' "
            "AND column_name='structured' AND data_type='JSON'"
        ).fetchone()[0]
        assert columns == 1, columns
        assert con.execute("SELECT value FROM mem.meta WHERE key='schema_version'").fetchone()[0] == "4"
        assert con.execute("SELECT content FROM mem.long_term_facts").fetchone()[0] == "survives migration"
        assert con.execute("SELECT count(*) FROM mem.todos").fetchone()[0] == 0
        assert con.execute("SELECT count(*) FROM mem.facts_history").fetchone()[0] == 0
        con.close()
    print("migration test: OK")


if __name__ == "__main__":
    main()
