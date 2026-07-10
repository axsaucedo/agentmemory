"""In-process reopen regression test.

The sqllogictest `restart` directive is unusable with duckdb-sqllogictest-python
on DuckDB 1.5 (it replays non-replayable settings), so this scenario lives in
plain Python. It guards the extension's most subtle failure mode: anything that
pins the database instance past the host's close — such as a connection
retained at LOAD — makes the reconnect below hang forever rather than fail.

Usage: reopen_test.py <path-to-extension>
"""
import os
import sys
import tempfile
import threading

import duckdb

EXT = os.path.abspath(sys.argv[1])
CONFIG = {"allow_unsigned_extensions": "true"}


def main():
    with tempfile.TemporaryDirectory() as d:
        db = os.path.join(d, "reopen.db")

        con = duckdb.connect(db, config=CONFIG)
        con.execute(f"LOAD '{EXT}'")
        con.execute(
            "INSERT INTO mem.long_term_facts (content, embedding) VALUES ('survives reopen', [0.5, 0.5, 0.0]::FLOAT[])"
        )
        con.close()

        # In-process reopen of the same file: hangs if the extension pins the
        # database instance.
        con = duckdb.connect(db, config=CONFIG)
        con.execute(f"LOAD '{EXT}'")
        rows = con.execute("SELECT content FROM memory_recall([0.5, 0.5, 0.0]::FLOAT[], k := 1)").fetchall()
        assert rows == [("survives reopen",)], rows
        assert con.execute("SELECT value FROM mem.meta WHERE key='schema_version'").fetchone()[0] == "3"
        con.close()
    print("reopen test: OK")


if __name__ == "__main__":
    # A watchdog turns the hang into a loud failure instead of a stuck CI job.
    watchdog = threading.Timer(60, lambda: (print("reopen test: HANG (instance pinned past close)"), os._exit(1)))
    watchdog.daemon = True
    watchdog.start()
    main()
    watchdog.cancel()
