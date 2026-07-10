"""BM25 hybrid recall test (fts soft dependency).

Exercises the flavor switch that sqllogictests cannot: memory_recall is
registered in its BM25 flavor when LOAD finds an fts index over mem.long_term_facts
(examples/hybrid.sql), and rows written after the reindex — invisible to the
stale index — degrade per-row to the LIKE fallback.

Skips (exit 0) when the fts extension cannot be installed, e.g. offline.

Usage: fts_test.py <path-to-extension>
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
        db = os.path.join(d, "fts.db")

        con = duckdb.connect(db, config=CONFIG)
        con.execute(f"LOAD '{EXT}'")
        try:
            con.execute("INSTALL fts")
        except duckdb.Error as e:
            print(f"fts test: SKIP (cannot install fts: {e})")
            return
        con.execute(
            """INSERT INTO mem.long_term_facts (content, user_id) VALUES
               ('fox fox fox fox fox',                     'u1'),
               ('fox fox and a dog',                       'u1'),
               ('a single fox sleeps here quietly today',  'u1'),
               ('lazy dogs sleep through the day',         'u1')"""
        )

        # Reindex exactly as documented in examples/hybrid.sql.
        con.execute("LOAD fts")
        con.execute("PRAGMA create_fts_index('mem.long_term_facts', 'id', 'content', overwrite = 1)")
        con.execute(
            "INSERT INTO mem.meta (key, value) VALUES ('fts_indexed_at', now()::VARCHAR)"
            " ON CONFLICT DO UPDATE SET value = excluded.value"
        )
        # A row the index does not cover: must fall back to LIKE per-row.
        con.execute("INSERT INTO mem.long_term_facts (content, user_id) VALUES ('brand new fox row', 'u1')")
        con.close()

        # Reopen: LOAD now finds fts_mem_long_term_facts and registers the BM25 flavor.
        con = duckdb.connect(db, config=CONFIG)
        con.execute(f"LOAD '{EXT}'")

        rows = con.execute(
            """SELECT content, score_keyword
               FROM memory_recall(NULL, query_text := 'fox', k := 10)
               ORDER BY score_keyword DESC, content"""
        ).fetchall()
        scores = dict(rows)

        # BM25-ranked and min-max normalized over the matched candidates:
        # graded relevance (term frequency), not mere containment.
        assert scores["fox fox fox fox fox"] == 1.0, rows
        assert 0.0 < scores["fox fox and a dog"] < 1.0, rows
        assert scores["a single fox sleeps here quietly today"] == 0.0, rows
        # No match anywhere: 0.0, as in the LIKE flavor.
        assert scores["lazy dogs sleep through the day"] == 0.0, rows
        # Stale row (postdates the index): BM25 yields NULL, the per-row LIKE
        # fallback still surfaces it — exactly as the LIKE flavor would.
        assert scores["brand new fox row"] == 1.0, rows

        # Staleness observability: exactly one fact postdates the reindex stamp.
        stale_rows = con.execute(
            "SELECT fts_stale_rows FROM memory_stats() WHERE tier = 'facts'"
        ).fetchone()[0]
        assert stale_rows == 1, stale_rows

        con.close()
    print("fts test: OK")


if __name__ == "__main__":
    watchdog = threading.Timer(60, lambda: (print("fts test: HANG"), os._exit(1)))
    watchdog.daemon = True
    watchdog.start()
    main()
    watchdog.cancel()
