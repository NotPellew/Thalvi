#!/usr/bin/env python3
import subprocess
import sys
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().with_name("issue-hold")
FIXTURES = Path(__file__).resolve().with_name("issue-hold-fixtures")


def run(*args: str, stdin: str | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(SCRIPT), *args],
        input=stdin,
        capture_output=True,
        text=True,
        check=True,
    )


def plan(output: str) -> list[tuple[str, str, str]]:
    return [tuple(line.split("\t")) for line in output.splitlines() if line]


class EventCheck(unittest.TestCase):
    def test_events(self) -> None:
        cases = {
            "owner-opened.json": [],
            "owner-reopened-ready.json": [],
            "owner-labeled-ready.json": [],
            "actions-bot-opened.json": [],
            "actions-bot-labeled-ready.json": [],
            "outside-contributor-opened.json": [("401", "add", "needs-decision")],
            "outside-first-time-reopened.json": [("402", "add", "needs-decision")],
            "outside-none-labeled-ready.json": [("403", "remove", "ready")],
            "outside-labeled-ready-label-only.json": [("407", "remove", "ready")],
            "outside-none-opened-ready.json": [
                ("404", "add", "needs-decision"),
                ("404", "remove", "ready"),
            ],
            "outside-labeled-other.json": [],
            "legacy-ghost-reopened-ready.json": [],
            "new-ghost-opened-ready.json": [("1196", "add", "needs-decision"), ("1196", "remove", "ready")],
            "pull-request-labeled-ready.json": [],
        }
        for fixture, want in cases.items():
            with self.subTest(fixture=fixture):
                result = run("event", str(FIXTURES / fixture))
                self.assertEqual(plan(result.stdout), want)
                self.assertEqual(result.stderr, "")


class SweepCheck(unittest.TestCase):
    def test_open_issues(self) -> None:
        fixture = (FIXTURES / "open-issues.json").read_text(encoding="utf-8")
        result = run("sweep", stdin=fixture)
        self.assertEqual(
            plan(result.stdout),
            [
                ("204", "add", "needs-decision"),
                ("204", "remove", "ready"),
                ("205", "add", "needs-decision"),
                ("207", "remove", "ready"),
            ],
        )
        self.assertEqual(result.stderr, "")

    def test_paginated_arrays(self) -> None:
        issues = (FIXTURES / "open-issues.json").read_text(encoding="utf-8")
        result = run("sweep", stdin=issues + "\n" + issues)
        self.assertEqual(len(plan(result.stdout)), 8)

    def test_classify(self) -> None:
        fixture = (FIXTURES / "open-issues.json").read_text(encoding="utf-8")
        result = run("classify", stdin=fixture)
        self.assertIn("#201 NotPellew (User, OWNER): trusted, no change", result.stdout)
        self.assertIn("#1001 ghost (User, NONE): legacy ghost, no change", result.stdout)
        self.assertIn("#203 github-actions[bot] (Bot, NONE): trusted, no change", result.stdout)
        self.assertIn("#204 outside-user (User, NONE): would add needs-decision, remove ready", result.stdout)
        self.assertIn("#206 outside-newcomer (User, FIRST_TIME_CONTRIBUTOR): no change", result.stdout)
        self.assertIn("classified 7 open issues; 3 would change", result.stdout)


if __name__ == "__main__":
    unittest.main()
