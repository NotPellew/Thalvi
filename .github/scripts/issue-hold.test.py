#!/usr/bin/env python3
import json
import subprocess
import sys
import tempfile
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


def event_payload(action, number, login, labels, label=None, pull_request=False, title="Issue report"):
    issue = {
        "number": number,
        "title": title,
        "body": "Report body <!-- $(touch body-not-run) -->",
        "state": "open",
        "user": {"login": login, "type": "Bot" if login.endswith("[bot]") else "User"},
        "author_association": "NONE",
        "labels": [{"name": name} for name in labels],
    }
    if pull_request:
        issue["pull_request"] = {"url": f"https://api.github.com/repos/NotPellew/Thalvi/pulls/{number}"}
    payload = {"action": action, "issue": issue, "repository": {"full_name": "NotPellew/Thalvi"}}
    if label is not None:
        payload["label"] = {"name": label}
    return payload


class EventCheck(unittest.TestCase):
    def test_events(self) -> None:
        cases = (
            ("owner opened", "opened", 301, "NotPellew", (), None, False, "$(touch title-not-run)", []),
            ("owner reopened ready", "reopened", 302, "NotPellew", ("ready",), None, False, "", []),
            ("owner labeled ready", "labeled", 303, "NotPellew", ("ready",), "ready", False, "", []),
            ("actions bot opened", "opened", 306, "github-actions[bot]", (), None, False, "", []),
            ("actions bot labeled ready", "labeled", 307, "github-actions[bot]", ("ready",), "ready", False, "", []),
            ("outside contributor opened", "opened", 401, "outside-contributor", (), None, False, "", [("401", "add", "needs-decision")]),
            ("outside first-time reopened", "reopened", 402, "outside-newcomer", (), None, False, "", [("402", "add", "needs-decision")]),
            ("outside none labeled ready", "labeled", 403, "outside-user", ("ready",), "ready", False, "", [("403", "remove", "ready")]),
            # The event label names ready although the issue payload's labels do not.
            ("outside labeled ready label only", "labeled", 407, "outside-user", (), "ready", False, "", [("407", "remove", "ready")]),
            ("outside none opened ready", "opened", 404, "outside-user", ("ready",), None, False, "", [("404", "add", "needs-decision"), ("404", "remove", "ready")]),
            ("outside labeled other", "labeled", 405, "outside-user", ("area:desktop",), "area:desktop", False, "", []),
            ("outside unlabeled", "unlabeled", 408, "outside-user", ("ready",), "needs-decision", False, "", []),
            ("legacy ghost reopened ready", "reopened", 652, "ghost", ("ready",), None, False, "", []),
            ("new ghost opened ready", "opened", 1196, "ghost", ("ready",), None, False, "", [("1196", "add", "needs-decision"), ("1196", "remove", "ready")]),
            ("pull request labeled ready", "labeled", 406, "outside-user", ("ready",), "ready", True, "", []),
        )
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "event.json"
            for name, action, number, login, labels, label, pull_request, title, want in cases:
                with self.subTest(case=name):
                    path.write_text(
                        json.dumps(event_payload(action, number, login, labels, label, pull_request, title)),
                        encoding="utf-8",
                    )
                    result = run("event", str(path))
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
