import contextlib
import io
import importlib.util
import json
import os
import sqlite3
import tempfile
import unittest

SCRIPT = os.path.join(os.path.dirname(__file__), "harness-metrics.py")
spec = importlib.util.spec_from_file_location("harness_metrics", SCRIPT)
hm = importlib.util.module_from_spec(spec)
spec.loader.exec_module(hm)


class HarnessMetricsTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.db = os.path.join(self.tmp.name, "state.sqlite")
        c = sqlite3.connect(self.db)
        c.executescript("""
        CREATE TABLE threads(id TEXT PRIMARY KEY, parent_thread_id TEXT, relationship TEXT);
        CREATE TABLE runs(id TEXT PRIMARY KEY, thread_id TEXT, provider TEXT, model TEXT,
          status TEXT, input_tokens INTEGER, output_tokens INTEGER, reasoning_tokens INTEGER,
          cache_read_tokens INTEGER, cache_creation_tokens INTEGER,
          duration_ms INTEGER, error_message TEXT, started_at TEXT);
        CREATE TABLE swarm_boards(id TEXT PRIMARY KEY, coordinator_thread_id TEXT);
        CREATE TABLE swarm_members(thread_id TEXT PRIMARY KEY, role TEXT);
        INSERT INTO threads VALUES ('direct', NULL, NULL), ('coord', NULL, NULL),
          ('worker', NULL, NULL), ('child', 'direct', 'delegated');
        INSERT INTO swarm_boards VALUES ('board', 'coord');
        INSERT INTO swarm_members VALUES ('worker', 'worker');
        INSERT INTO runs VALUES ('r1','direct','"claude"','m','"completed"',100,20,0,40,5,1000,NULL,'2026-01-01T00:00:00Z');
        INSERT INTO runs VALUES ('r2','coord','"codex"','m','"failed"',50,0,5,10,0,2000,'oops','2026-01-02T00:00:00Z');
        INSERT INTO runs VALUES ('r3','worker','"codex"','m','"cancelled"',25,0,0,0,0,3000,'oops','2026-01-03T00:00:00Z');
        INSERT INTO runs VALUES ('r4','child','"claude"','m','"completed"',10,10,0,0,0,500,NULL,'2026-01-04T00:00:00Z');
        """)
        c.commit(); c.close()

    def tearDown(self):
        self.tmp.cleanup()

    def test_summary_and_roles(self):
        report = hm.summarize(hm.load_rows(self.db))
        self.assertEqual(report["runs"], 4)
        self.assertEqual(report["completed_runs"], 2)
        self.assertEqual(report["wasted_tokens"], 75)
        self.assertEqual(report["total_tokens"], 215)
        self.assertEqual(report["duration_ms_p50"], 1500)
        self.assertEqual(set(report["by_role"]), {"direct:user", "swarm:coordinator", "swarm:worker", "delegated:child"})
        self.assertEqual(report["by_provider"]["claude"]["runs"], 2)
        self.assertEqual(report["top_errors"][0], {"message": "oops", "count": 2})

    def test_time_filter_and_comparison(self):
        rows = hm.load_rows(self.db, since="2026-01-02T00:00:00Z", until="2026-01-04T00:00:00Z")
        self.assertEqual(len(rows), 2)
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(
                hm.main(["--db", self.db, "--compare-before", "2026-01-03T00:00:00Z", "--json"]),
                0,
            )

    def test_read_only_connection(self):
        hm.load_rows(self.db)
        with self.assertRaises(sqlite3.OperationalError):
            sqlite3.connect("file:" + self.db + "?mode=ro", uri=True).execute("INSERT INTO threads VALUES ('x',NULL,NULL)")

    def test_usage_metrics_distinguish_cache_zero_and_missing(self):
        c = sqlite3.connect(self.db)
        c.execute("INSERT INTO threads VALUES ('missing',NULL,NULL)")
        c.execute("""INSERT INTO runs VALUES
          ('r5','direct','\"claude\"','m','\"completed\"',100,20,NULL,40,5,1000,NULL,'2026-01-05T00:00:00Z'),
          ('r6','missing','\"claude\"','m','\"completed\"',NULL,NULL,NULL,NULL,NULL,1000,NULL,'2026-01-06T00:00:00Z'),
          ('r7','direct','\"claude\"','m','\"completed\"',0,0,0,0,0,1000,NULL,'2026-01-07T00:00:00Z')""")
        c.commit()
        c.close()

        report = hm.summarize(hm.load_rows(self.db))
        self.assertEqual(report["usage_recorded_runs"], 6)
        self.assertEqual(report["usage_missing_runs"], 1)
        self.assertEqual(report["input_tokens"], 285)
        self.assertEqual(report["cache_read_tokens"], 90)
        self.assertEqual(report["cache_read_tokens_recorded_runs"], 6)
        self.assertEqual(report["cache_write_tokens"], 10)
        self.assertEqual(report["by_provider"]["claude"]["usage_recorded_runs"], 4)
        self.assertEqual(report["by_role"]["direct:user"]["usage_recorded_runs"], 3)
        self.assertEqual(report["total_tokens"], 335)

        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            result = hm.main(["--db", self.db, "--json"])
        self.assertEqual(result, 0)
        cli_report = json.loads(output.getvalue())
        self.assertEqual(cli_report["input_tokens"], 285)
        self.assertEqual(cli_report["total_tokens"], 335)
        self.assertEqual(cli_report["by_provider"]["claude"]["cache_read_tokens"], 80)
        self.assertEqual(cli_report["by_provider"]["claude"]["input_tokens"], 210)
        self.assertEqual(cli_report["by_role"]["direct:user"]["input_tokens"], 200)
        self.assertEqual(cli_report["by_role"]["direct:user"]["cache_write_tokens"], 10)

    def test_total_tokens_count_normalized_input_and_output_once_per_provider(self):
        # These are the normalized Usage values asserted by parsers/tests.rs:
        # Claude (348-385), Codex (283-301), Antigravity (305-345), and
        # OpenCode (152-197; summed across step usage events).
        rows = [
            {"provider": '"claude"', "status": '"completed"', "input_tokens": 41620,
             "output_tokens": 380, "reasoning_tokens": 100, "cache_read_tokens": 40000,
             "cache_creation_tokens": 1500, "duration_ms": 1, "role": "direct:user", "error_message": None},
            {"provider": '"codex"', "status": '"completed"', "input_tokens": 1148907,
             "output_tokens": 3658, "reasoning_tokens": 250, "cache_read_tokens": 1096832,
             "cache_creation_tokens": 400, "duration_ms": 1, "role": "direct:user", "error_message": None},
            {"provider": '"antigravity"', "status": '"completed"', "input_tokens": 11126,
             "output_tokens": 49, "reasoning_tokens": None, "cache_read_tokens": None,
             "cache_creation_tokens": None, "duration_ms": 1, "role": "direct:user", "error_message": None},
            {"provider": '"opencode"', "status": '"completed"', "input_tokens": 32,
             "output_tokens": 9, "reasoning_tokens": None, "cache_read_tokens": None,
             "cache_creation_tokens": None, "duration_ms": 1, "role": "direct:user", "error_message": None},
        ]

        report = hm.summarize(rows)

        self.assertEqual(report["total_tokens"], 1205781)
        self.assertEqual(report["by_provider"]["claude"]["total_tokens"], 42000)
        self.assertEqual(report["by_provider"]["codex"]["total_tokens"], 1152565)
        self.assertEqual(report["by_provider"]["antigravity"]["total_tokens"], 11175)
        self.assertEqual(report["by_provider"]["opencode"]["total_tokens"], 41)
        self.assertEqual(report["reasoning_tokens"], 350)
        claude_reasoning_example = dict(rows[0], input_tokens=0, output_tokens=100,
                                       reasoning_tokens=40, cache_read_tokens=0,
                                       cache_creation_tokens=0)
        self.assertEqual(hm.summarize([claude_reasoning_example])["total_tokens"], 100)

    def test_naive_and_offset_timestamps_normalize_to_utc(self):
        # Naive --compare-before must not raise TypeError against Z-suffixed rows
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            result = hm.main(["--db", self.db, "--compare-before", "2026-01-03T00:00:00", "--json"])
        self.assertEqual(result, 0)
        report = json.loads(output.getvalue())
        self.assertEqual(report["comparison"]["before"]["runs"], 2)
        self.assertEqual(report["comparison"]["after"]["runs"], 2)

        # Offset --since / --until normalize to UTC before SQL comparison
        rows = hm.load_rows(
            self.db,
            since="2026-01-02T09:00:00+09:00",
            until="2026-01-04T09:00:00+09:00",
        )
        self.assertEqual([r["id"] for r in rows], ["r2", "r3"])

        # Naive --since / --until also normalize cleanly to UTC
        naive_rows = hm.load_rows(
            self.db,
            since="2026-01-02T00:00:00",
            until="2026-01-04T00:00:00",
        )
        self.assertEqual([r["id"] for r in naive_rows], ["r2", "r3"])

if __name__ == "__main__":
    unittest.main()
