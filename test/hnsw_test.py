"""HNSW opt-in recipe validation (vss soft dependency).

Validates the documented examples/hnsw.sql recipe once: a fixed-ARRAY
projection of mem.long_term_facts, a persistent vss HNSW index over it, the optimizer
actually using the index, and the shortlist join back through memory_recall.

Skips (exit 0) when the vss extension cannot be installed, e.g. offline.

Usage: hnsw_test.py <path-to-extension>
"""
import os
import sys
import tempfile
import threading

import duckdb

EXT = os.path.abspath(sys.argv[1])
CONFIG = {"allow_unsigned_extensions": "true"}
DIM = 8


def main():
    with tempfile.TemporaryDirectory() as d:
        db = os.path.join(d, "hnsw.db")

        con = duckdb.connect(db, config=CONFIG)
        con.execute(f"LOAD '{EXT}'")
        try:
            con.execute("INSTALL vss")
        except duckdb.Error as e:
            print(f"hnsw test: SKIP (cannot install vss: {e})")
            return
        con.execute("LOAD vss")
        con.execute("SET hnsw_enable_experimental_persistence = true")

        con.execute(
            f"""INSERT INTO mem.long_term_facts (content, embedding)
                SELECT 'fact ' || i,
                       list_transform(range({DIM}), x -> random())::FLOAT[]
                FROM range(500) r(i)"""
        )
        target = con.execute("SELECT embedding FROM mem.long_term_facts LIMIT 1").fetchone()[0]

        # The recipe, verbatim from examples/hnsw.sql.
        con.execute(
            f"""CREATE OR REPLACE TABLE mem.long_term_facts_indexed AS
                SELECT id, embedding::FLOAT[{DIM}] AS embedding
                FROM mem.long_term_facts
                WHERE embedding IS NOT NULL AND len(embedding) = {DIM}"""
        )
        con.execute(
            "CREATE INDEX IF NOT EXISTS facts_hnsw ON mem.long_term_facts_indexed"
            " USING HNSW (embedding) WITH (metric = 'cosine')"
        )

        knn = f"""SELECT id FROM mem.long_term_facts_indexed
                  ORDER BY array_cosine_distance(embedding, ?::FLOAT[{DIM}]) LIMIT 5"""
        plan = str(con.execute("EXPLAIN " + knn, [target]).fetchall())
        assert "HNSW_INDEX_SCAN" in plan, f"optimizer did not use the HNSW index:\n{plan}"

        # Shortlist + exact fusion scoring: the queried vector's own fact wins.
        rows = con.execute(
            f"""WITH shortlist AS ({knn})
                SELECT r.content
                FROM memory_recall(?::FLOAT[], k := 3) r
                JOIN shortlist USING (id)
                ORDER BY r.score DESC""",
            [target, target],
        ).fetchall()
        assert rows and rows[0] == ("fact 0",), rows

        con.close()
    print("hnsw test: OK")


if __name__ == "__main__":
    watchdog = threading.Timer(120, lambda: (print("hnsw test: HANG"), os._exit(1)))
    watchdog.daemon = True
    watchdog.start()
    main()
    watchdog.cancel()
