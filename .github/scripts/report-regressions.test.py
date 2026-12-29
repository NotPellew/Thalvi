#!/usr/bin/env python3
"""report-regressions against a fake `gh`: which issues a failed Heavy run files or comments on."""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "report-regressions"
# Answers the reads from files, records each write, and fails the command named in GH_FAIL.
FAKE_GH = """#!/usr/bin/env python3
import json, os, sys
from pathlib import Path

args = sys.argv[1:]
command = " ".join(args[:1] if args[0] == "api" else args[:2])
if args[-1].endswith("/annotations"):
    command = "annotations"
if command == os.environ["GH_FAIL"]:
    sys.exit("gh: HTTP 502")
state = Path(os.environ["GH_STATE"])
if command == "annotations":
    pages = json.loads((state / "api.json").read_text())
    jobs = {str(job["id"]): job for page in pages for job in page["jobs"]}
    print(json.dumps([{"message": jobs[args[-1].split("/")[-2]]["annotation"]}]))
elif command in ("api", "issue list"):
    print((state / f"{args[0]}.json").read_text())
else:
    with (state / "writes").open("a") as writes:
        writes.write(json.dumps(args) + "\\n")
"""


def job(name: str, conclusion: str = "failure", step: str = "test", step_conclusion: str | None = "failure") -> dict:
    steps = [{"name": "Set up job", "conclusion": "success"}, {"name": step, "conclusion": step_conclusion}]
    return {"name": name, "conclusion": conclusion, "steps": steps}


def cancelled(name: str, annotation: str = "The job has exceeded the maximum execution time of 1h0m0s") -> dict:
    """A cancelled job, by default at its time limit, with its running step never concluded."""
    return job(name, "cancelled", "update", None) | {"annotation": annotation}


def report(jobs: list[dict], open_issues: dict[int, str], fail: str = "") -> tuple[int, list[tuple[str, str, str]]]:
    """The script's exit code and its writes as (command, issue title or number, body)."""
    with tempfile.TemporaryDirectory() as tmp:
        state = Path(tmp)
        gh = state / "gh"
        gh.write_text(FAKE_GH)
        gh.chmod(0o755)
        # Two pages, as `gh api --paginate --slurp` returns them.
        numbered = [found | {"id": number} for number, found in enumerate(jobs)]
        (state / "api.json").write_text(json.dumps([{"jobs": numbered[:2]}, {"jobs": numbered[2:]}]))
        issues = [{"number": number, "title": title} for number, title in open_issues.items()]
        (state / "issue.json").write_text(json.dumps(issues))
        git = ["git", "-C", tmp, "-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "core.hooksPath="]
        subprocess.run([*git, "init", "-q"], check=True)
        for subject in ("verified", "landed since"):
            subprocess.run([*git, "commit", "-q", "--allow-empty", "-m", subject], check=True)
        sha, base = subprocess.run(
            [*git, "rev-parse", "HEAD", "HEAD^"], check=True, capture_output=True, text=True
        ).stdout.split()
        env = os.environ | {
            "PATH": f"{tmp}{os.pathsep}{os.environ['PATH']}",
            "GH_STATE": tmp,
            "GH_FAIL": fail,
            "GITHUB_SERVER_URL": "https://github.example",
            "GITHUB_REPOSITORY": "o/r",
            "GITHUB_RUN_ID": "7",
            "GITHUB_RUN_ATTEMPT": "1",
            "GITHUB_SHA": sha,
            "BASE": base,
        }
        done = subprocess.run([sys.executable, str(SCRIPT)], cwd=tmp, env=env, capture_output=True, text=True)
        writes = []
        if (state / "writes").exists():
            for line in (state / "writes").read_text().splitlines():
                args = json.loads(line)
                target = args[2] if args[1] == "comment" else args[args.index("--title") + 1]
                body = args[args.index("--body") + 1]
                assert f"https://github.example/o/r/actions/runs/7 failed on `main` at {sha}." in body
                assert "landed since\n```" in body and " verified\n" not in body
                writes.append((args[1], target, body.split("\n\n")[1]))
        return done.returncode, writes


TITLE = "CI regression on main: "


class Report(unittest.TestCase):
    def test_files_one_issue_per_failing_job(self) -> None:
        cases = [
            (
                "two jobs, one aggregate and one passing",
                [job("explore", step="explore Settings"), job("ci / formal"), job("ci / ci-ok"), job("fuzz", "success")],
                {},
                [
                    ("create", TITLE + "explore", "- explore: step `explore Settings`"),
                    ("create", TITLE + "ci / formal", "- ci / formal: step `test`"),
                ],
            ),
            (
                "shards are one job, installers are not",
                [
                    job("mutants (0)"),
                    job("mutants (5)"),
                    job("signed update (appimage)"),
                    cancelled("signed update (nsis)"),
                ],
                {},
                [
                    ("create", TITLE + "mutants", "- mutants (0): step `test`\n- mutants (5): step `test`"),
                    ("create", TITLE + "signed update (appimage)", "- signed update (appimage): step `test`"),
                    ("create", TITLE + "signed update (nsis)", "- signed update (nsis): step `update`"),
                ],
            ),
            (
                "one job with an open issue and one without",
                [job("mutants (3)"), job("end to end (hyprland)")],
                {12: TITLE + "mutants", 9: "CI regression on main"},
                [
                    ("comment", "12", "- mutants (3): step `test`"),
                    ("create", TITLE + "end to end (hyprland)", "- end to end (hyprland): step `test`"),
                ],
            ),
            ("only an aggregate job", [job("ci / ci-ok")], {}, []),
            ("a cancel by hand", [cancelled("fuzz", "The operation was canceled."), job("ci / ci-ok")], {}, []),
        ]
        for name, jobs, open_issues, writes in cases:
            with self.subTest(name):
                self.assertEqual(report(jobs, open_issues), (0, writes))

    def test_a_failed_github_call_fails_the_report(self) -> None:
        for call in ("api", "annotations", "issue list", "issue create", "issue comment"):
            with self.subTest(call):
                jobs = [job("fuzz"), job("explore"), cancelled("mutants (0)")]
                code, _ = report(jobs, {3: TITLE + "fuzz"}, fail=call)
                self.assertNotEqual(code, 0)


if __name__ == "__main__":
    unittest.main()
