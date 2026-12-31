#!/usr/bin/env python3
"""Exercise reporting with shard output on disk and an in-memory GitHub issue."""

import json
import os
import runpy
import subprocess
import sys
import tempfile
import unittest
from contextlib import chdir
from pathlib import Path
from unittest.mock import patch

REPORT = Path(__file__).resolve().with_name("report-mutants")


class Reporting(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        (self.root / "src").mkdir()
        self.hold = self.root / "src/hold.rs"
        self.hold.write_text("\n" * 41 + "    if !waiting { stop(); }\n    if !ended { finish(); }\n")
        (self.root / "src/app.rs").write_text("\n\nfn run() { start(); }\n")
        self.issues = []
        self.comments = []

    def shard(self, index, missed="", timeout=""):
        path = self.root if index is None else self.root / f"mutants-{index}"
        path.mkdir(exist_ok=True)
        counts = {"total_mutants": 1}
        for kind, text in (("missed", missed), ("timeout", timeout)):
            (path / f"{kind}.txt").write_text(text)
            counts[kind] = len(text.splitlines())
        (path / "outcomes.json").write_text(json.dumps(counts))

    def read(self, args):
        rows = self.comments if "/comments?" in args[-1] else self.issues
        return json.dumps([[], rows])

    def post(self, args, *, check):
        fields = dict(arg.split("=", 1) for arg in args if "=" in arg)
        if args[2].endswith("/issues"):
            self.issues.append({"number": 7, **fields})
        elif args[2].endswith("/issues/7/comments"):
            self.comments.append({"user": {"login": "github-actions[bot]"}, **fields})
        else:
            self.fail(f"unexpected issue target {args[2]}")

    def report(self, expected=2, *, shards=2, fail=False):
        env = {"GITHUB_SERVER_URL": "https://example.org", "GITHUB_REPOSITORY": "o/r",
               "GITHUB_RUN_ID": "15", "GITHUB_SHA": "abc"}
        write = subprocess.CalledProcessError(1, "gh") if fail else self.post
        with (
            chdir(self.root),
            patch.dict(os.environ, env),
            patch.object(sys, "argv", [str(REPORT), str(self.root), str(shards), str(expected)]),
            patch.object(subprocess, "check_output", side_effect=self.read),
            patch.object(subprocess, "run", side_effect=write),
        ):
            runpy.run_path(str(REPORT), run_name="__main__")

    def test_only_new_findings_reach_the_issue_even_when_lines_move(self):
        self.shard(0)
        self.shard(1)
        self.report()
        self.assertFalse(self.issues)
        self.shard(1, missed="src/hold.rs:42:8: delete ! in stopped")
        self.report()
        self.assertIn("delete ! in stopped", self.issues[0]["body"])
        self.assertNotIn("labels", self.issues[0])
        self.hold.write_text("\n" * 15 + self.hold.read_text())
        self.shard(0, missed="src/hold.rs:57:8: delete ! in stopped")
        self.shard(1, timeout="src/app.rs:3:7: replace run with ()")
        self.report()
        self.report()
        self.assertEqual(len(self.issues), 1)
        self.assertEqual(len(self.comments), 1)
        self.assertIn("timeout", self.comments[0]["body"])
        self.assertNotIn("delete !", self.comments[0]["body"])
        self.shard(None, missed="src/hold.rs:58:8: delete ! in stopped")
        self.report(expected=1, shards=1)
        self.assertIn("src/hold.rs:58:8", self.comments[1]["body"])

    def test_missing_results_and_failed_posts_leave_the_batch_incomplete(self):
        self.shard(0, missed="src/hold.rs:42:8: delete ! in stopped")
        with self.assertRaises(FileNotFoundError):
            self.report()
        self.shard(1)
        with self.assertRaises(SystemExit):
            self.report(expected=3)
        self.assertFalse(self.issues)
        with self.assertRaises(subprocess.CalledProcessError):
            self.report(fail=True)
        self.report()
        self.assertEqual(len(self.issues), 1)


if __name__ == "__main__":
    unittest.main()
