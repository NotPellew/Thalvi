#!/usr/bin/env python3
"""The Heavy workflow's range step picks the base for mutation testing: a scoped dispatch on a
branch behind `verified` runs from the merge base, a full run, push or schedule on the same
commit is refused, and a commit that contains `verified` is unchanged."""

import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

WORKFLOWS = Path(__file__).resolve().parents[1] / "workflows"


def range_step_script() -> str:
    """The run: script of the start job's range step in heavy.yml."""
    text = (WORKFLOWS / "heavy.yml").read_text()
    parts = re.split(r"^  ([A-Za-z0-9_-]+):[ \t]*\n", text.split("\njobs:\n", 1)[1], flags=re.MULTILINE)
    jobs = dict(zip(parts[1::2], parts[2::2], strict=True))
    start = jobs["start"]
    match = re.search(r"- id: range\n        run: \|\n((?:          .*\n?)+)", start)
    if match is None:
        raise AssertionError("heavy.yml's start job has no range step with a run: | script")
    return "\n".join(line[10:] for line in match.group(1).split("\n") if line.startswith(" " * 10))


def git(repo: Path, *args: str) -> str:
    return subprocess.check_output(
        ["git", "-C", str(repo), "-c", "user.email=test@example.com", "-c", "user.name=test", *args],
        text=True,
    ).strip()


def commit(repo: Path, message: str) -> str:
    git(repo, "commit", "-q", "--allow-empty", "-m", message)
    return git(repo, "rev-parse", "HEAD")


class RangeStep(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.repo = Path(self.temp.name) / "repo"
        self.repo.mkdir()
        git(self.repo, "init", "-q", "-b", "main")
        # The repo is its own origin, so `git ls-remote origin <ref>` works for push events.
        git(self.repo, "remote", "add", "origin", str(self.repo))
        # main: A --- B --- C
        self.a = commit(self.repo, "A")
        self.b = commit(self.repo, "B")
        self.c = commit(self.repo, "C")
        git(self.repo, "update-ref", "refs/remotes/origin/main", self.c)
        # branch: A --- B --- D (diverges from main at B)
        git(self.repo, "switch", "-q", "-c", "branch", self.b)
        self.d = commit(self.repo, "D")
        git(self.repo, "update-ref", "refs/remotes/origin/branch", self.d)
        git(self.repo, "switch", "-q", "main")
        # verified points at B (an ancestor of both C and D).
        git(self.repo, "tag", "verified", self.b)
        self.script = range_step_script()

    def tearDown(self):
        self.temp.cleanup()

    def run_step(self, event: str, sha: str, scope: str = "all",
                 ref: str = "refs/heads/main") -> subprocess.CompletedProcess:
        env = os.environ.copy()
        for key in ("GITHUB_EVENT_NAME", "GITHUB_SHA", "SCOPE", "GITHUB_OUTPUT",
                     "GITHUB_STEP_SUMMARY", "GITHUB_REF", "GITHUB_REF_NAME"):
            env.pop(key, None)
        output = Path(self.temp.name) / "output"
        summary = Path(self.temp.name) / "summary"
        output.unlink(missing_ok=True)
        summary.unlink(missing_ok=True)
        env.update(
            GITHUB_EVENT_NAME=event,
            GITHUB_SHA=sha,
            SCOPE=scope,
            GITHUB_OUTPUT=str(output),
            GITHUB_STEP_SUMMARY=str(summary),
            GITHUB_REF=ref,
            GITHUB_REF_NAME=ref.removeprefix("refs/heads/"),
        )
        return subprocess.run(
            ["bash", "-euo", "pipefail", "-c", self.script],
            cwd=self.repo, env=env, capture_output=True, text=True,
        )

    def output_base(self) -> str:
        output = Path(self.temp.name) / "output"
        fields = dict(line.split("=", 1) for line in output.read_text().splitlines())
        return fields["base"]

    def summary_text(self) -> str:
        summary = Path(self.temp.name) / "summary"
        return summary.read_text() if summary.exists() else ""

    def test_scoped_dispatch_behind_verified_uses_merge_base(self):
        # verified moves to C, which is not an ancestor of branch commit D.
        git(self.repo, "tag", "-f", "verified", self.c)
        result = self.run_step("workflow_dispatch", self.d, scope="thalvi-desktop",
                                ref="refs/heads/branch")
        self.assertEqual(result.returncode, 0, result.stderr)
        merge_base = git(self.repo, "merge-base", self.c, self.d)
        self.assertEqual(self.output_base(), merge_base)
        self.assertIn("merge base", self.summary_text())

    def test_full_dispatch_on_same_commit_is_refused(self):
        git(self.repo, "tag", "-f", "verified", self.c)
        result = self.run_step("workflow_dispatch", self.d, scope="all",
                                ref="refs/heads/branch")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("not an ancestor", result.stdout + result.stderr)

    def test_push_on_same_commit_is_refused(self):
        git(self.repo, "tag", "-f", "verified", self.c)
        result = self.run_step("push", self.d, scope="all", ref="refs/heads/branch")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("not an ancestor", result.stdout + result.stderr)

    def test_schedule_on_same_commit_is_refused(self):
        git(self.repo, "tag", "-f", "verified", self.c)
        result = self.run_step("schedule", self.d, scope="all", ref="refs/heads/branch")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("not an ancestor", result.stdout + result.stderr)

    def test_commit_containing_verified_is_unchanged(self):
        # C contains verified (B is an ancestor of C); full run keeps today's base.
        result = self.run_step("workflow_dispatch", self.c, scope="all")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.output_base(), self.b)
        self.assertIn("Testing the commits since verified", self.summary_text())

    def test_scoped_dispatch_containing_verified_is_unchanged(self):
        result = self.run_step("workflow_dispatch", self.c, scope="thalvi-desktop")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.output_base(), self.b)
        self.assertIn("Testing the commits since verified", self.summary_text())

    def test_no_verified_tag_uses_parent(self):
        git(self.repo, "tag", "-d", "verified")
        result = self.run_step("workflow_dispatch", self.c, scope="all")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.output_base(), self.b)
        self.assertIn("No verified tag yet", self.summary_text())


if __name__ == "__main__":
    unittest.main()
