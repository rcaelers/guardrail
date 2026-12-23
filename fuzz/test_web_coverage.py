"""Regression tests for the independent production line counts."""
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import web_coverage as coverage


class CoverageTests(unittest.TestCase):
    def setUp(self):
        self.rest = {("routes/db_api.rs", n) for n in range(1, 20)}
        self.rest.add(("routes/invite.rs", 1))
        self.base = self.rest | {("main.rs", n) for n in range(1, 5)} | {("app.rs", 1)}

    def test_suites_cannot_borrow_each_others_hits(self):
        # The union covers everything. Neither suite reaches its own floor.
        regular = self.base - {("routes/db_api.rs", n) for n in range(1, 4)}
        fuzz = self.base - {("routes/db_api.rs", n) for n in range(4, 10)}
        fuzz.add(("tests/common.rs", 1))
        fuzz.add(("routes/db_api.rs", 999))
        report, passed = coverage.summary(self.base, {"regular": regular, "fuzz": fuzz})
        self.assertFalse(passed)
        self.assertIn("regular | REST | 17 / 20 | 85.00% | 90% | Fail", report)
        self.assertIn("fuzz | Server | 19 / 25 | 76.00% | 80% | Fail", report)
        self.assertIn("fuzz | REST | 14 / 20 | 70.00% | 85% | Fail", report)

    def test_inclusive_floors(self):
        regular = self.rest - {("routes/db_api.rs", 1), ("routes/db_api.rs", 2)}
        fuzz = regular - {("routes/db_api.rs", 3)}
        _, passed = coverage.summary(self.base, {
            "regular": regular | {("main.rs", 1), ("main.rs", 2)},
            "fuzz": fuzz | {("main.rs", 1), ("main.rs", 2), ("main.rs", 3)},
        })
        self.assertTrue(passed)

    def test_empty_rest_map_is_an_error(self):
        with self.assertRaises(ValueError):
            coverage.summary({("main.rs", 1)}, {})

    def test_only_profiles_from_the_selected_suite_are_merged(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "build.profraw").touch()
            (root / "regular").mkdir()
            (root / "regular/test.profraw").touch()
            with self.assertRaisesRegex(RuntimeError, "No LLVM profiles"):
                coverage.measure(root, root, "empty", "test", lambda env: None)

            def replay(env):
                Path(env["LLVM_PROFILE_FILE"]).with_name("worker.profraw").touch()

            with patch("subprocess.run") as merge, patch.object(coverage, "line_map"):
                coverage.measure(root, root, "fuzz", "target", replay)
            inputs = [p for p in merge.call_args.args[0] if str(p).endswith(".profraw")]
            self.assertEqual(inputs, [root / "fuzz/worker.profraw"])

    def test_generic_instances_count_once_and_missed_lines_remain_in_lcov(self):
        data = f"SF:{coverage.SOURCE}/main.rs\nDA:1,2\nDA:1,0\nDA:2,0\nend_of_record\n"
        with patch("subprocess.check_output", return_value=data):
            base = coverage.line_map(Path("."), "server")
            hits = coverage.line_map(Path("."), "suite", "profile")
        self.assertEqual(base, {("main.rs", 1), ("main.rs", 2)})
        self.assertEqual(hits, {("main.rs", 1)})
        with tempfile.TemporaryDirectory() as tmp:
            report = Path(tmp) / "suite.lcov"
            coverage.write_lcov(report, base, hits | {("tests/common.rs", 42)})
            self.assertEqual(report.read_text(),
                             "SF:src/web/server/src/main.rs\nDA:1,1\nDA:2,0\nLF:2\nLH:1\nend_of_record\n")
