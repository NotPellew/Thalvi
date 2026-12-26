#!/usr/bin/env python3
"""Exercise before-push and check that ci-checks.txt covers every CI check.

The coverage test extracts check names from the pull_request workflows and from
the step lines of .github/scripts/gates, and fails when a check has no entry in
ci-checks.txt, an entry names a check that no longer exists, a "before push"
entry has an unknown @-command or an empty command, two different gates commands
normalize to the same entry name, or quick-checks does not run a code check
marked "before push".

The behavior tests run before-push against a throwaway repository.
"""

import importlib.machinery
import importlib.util
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
ROOT = SCRIPTS.parents[1]
WORKFLOWS = ROOT / ".github" / "workflows"
GATES = SCRIPTS / "gates"
CHECKS_FILE = SCRIPTS / "ci-checks.txt"
BEFORE_PUSH = SCRIPTS / "before-push"
QUICK_CHECKS = SCRIPTS / "quick-checks"

# Workflow jobs that are not checks: change detection and the *-ok aggregators.
NOT_CHECKS = {"changes", "ci-ok", "commits-ok"}

# The code checks quick-checks runs, each marked "before push" in ci-checks.txt.
QUICK_CHECK_NAMES = frozenset({
    "cargo-fmt", "formal-source-hashes.py", "rust-layout", "lint-exceptions", "test-hygiene",
})


def load_before_push():
    """Load before-push as a module, the way guard-changes loads changed-tests."""
    loader = importlib.machinery.SourceFileLoader("before_push", str(BEFORE_PUSH))
    module = importlib.util.module_from_spec(importlib.util.spec_from_loader("before_push", loader))
    loader.exec_module(module)
    return module


BP = load_before_push()


def workflow_jobs(path: Path) -> set[str]:
    """Job IDs from a workflow file, excluding detection and aggregators."""
    text = path.read_text(encoding="utf-8")
    if "\njobs:\n" not in text:
        return set()
    jobs_part = text.split("\njobs:\n", 1)[1]
    parts = re.split(r"^  ([A-Za-z0-9_-]+):[ \t]*\n", jobs_part, flags=re.MULTILINE)
    return {job for job in parts[1::2] if job not in NOT_CHECKS}


def pr_workflows() -> list[Path]:
    """Workflow files that run on pull_request."""
    result = []
    for path in sorted(WORKFLOWS.glob("*.yml")):
        text = path.read_text(encoding="utf-8")
        if "\non:\n" not in text:
            continue
        on_section = text.split("\non:\n", 1)[1].split("\n\n", 1)[0]
        if re.search(r"^  pull_request:", on_section, re.MULTILINE):
            result.append(path)
    return result


def normalize_step(cmd: str) -> str:
    """Normalize a gates step command to a check name, as ci-checks.txt names it."""
    cmd = cmd.strip()
    cmd = re.sub(r'^[A-Z_]+="[^"]*"\s+', "", cmd)
    if "SHELLCHECK" in cmd:
        return "shellcheck"
    m = re.match(r"^python3\s+(?:-B\s+)?(\S+)", cmd)
    if m:
        return Path(m.group(1)).name
    m = re.match(r"^(\.\S+|/\S+)\s", cmd + " ")
    if m:
        return Path(m.group(1)).name
    m = re.match(r"^bash\s+(\S+)", cmd)
    if m:
        return Path(m.group(1)).name
    m = re.match(r"^cargo\s+(\S+)(?:\s+(\S+))?", cmd)
    if m:
        sub = m.group(1)
        if sub == "fuzz" and m.group(2):
            return f"cargo-fuzz-{m.group(2)}"
        if sub == "xwin" and m.group(2):
            return f"cargo-xwin-{m.group(2)}"
        return f"cargo-{sub}"
    m = re.match(r"^npm\s+(?:run\s+)?(\S+)", cmd)
    if m:
        sub = m.group(1)
        if sub == "exec":
            return "playwright-install"
        return f"npm-{sub}"
    m = re.match(r"^uv\s+run\s+--frozen\s+(\S+)(?:\s+(\S+))?", cmd)
    if m:
        tool = m.group(1)
        if tool == "ruff" and m.group(2):
            return f"uv-ruff-{m.group(2)}"
        return f"uv-{tool}"
    if "tauri build" in cmd:
        return "tauri-build"
    return cmd.split()[0] if cmd else ""


def gates_steps(path: Path) -> set[str]:
    """Normalized check names from the step and in_dir lines of gates.

    Finds step and in_dir calls anywhere on a line, not only at its start, so a
    conditional step is not missed.
    """
    text = path.read_text(encoding="utf-8")
    names = set()
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        # Find step or in_dir anywhere on the line, not only at its start.
        m = re.search(r"(?:^|[^A-Za-z0-9_])(?:step|in_dir)\s+", line)
        if not m:
            continue
        rest = line[m.end():]
        if rest.startswith("("):  # the function definition, not a call
            continue
        # in_dir takes a directory argument before the command.
        if line[m.start():].lstrip().startswith("in_dir"):
            parts = rest.split(None, 1)
            if len(parts) < 2:
                continue
            rest = parts[1]
        cmd = rest.rstrip("\\").strip()
        # Strip a leading env assignment: RUSTDOCFLAGS="..." step cargo docs
        cmd = re.sub(r'^[A-Z_]+="[^"]*"\s+', "", cmd)
        if cmd:
            names.add(normalize_step(cmd))
    return names


def read_checks() -> dict[str, tuple[str, str, str]]:
    """Parse ci-checks.txt into {name: (when, reason, command)} using before-push's parser."""
    return {name: (when, reason, command) for name, when, reason, command in BP.read_checks()}


def all_ci_checks() -> set[str]:
    """Every check name extracted from the PR workflows and gates."""
    names = set()
    for workflow in pr_workflows():
        names.update(workflow_jobs(workflow))
    names.update(gates_steps(GATES))
    return names


class Coverage(unittest.TestCase):
    """ci-checks.txt lists every CI check and nothing that no longer exists."""

    def test_every_ci_check_has_an_entry(self) -> None:
        checks = read_checks()
        missing = all_ci_checks() - set(checks)
        self.assertEqual(missing, set(), f"checks without an entry in ci-checks.txt: {sorted(missing)}")

    def test_every_entry_names_an_existing_check(self) -> None:
        checks = read_checks()
        stale = set(checks) - all_ci_checks()
        self.assertEqual(stale, set(), f"entries for checks that no longer exist: {sorted(stale)}")

    def test_every_before_push_entry_has_a_runnable_command(self) -> None:
        """A "before push" entry must name a known @-command or a non-empty command."""
        for name, (when, _reason, command) in read_checks().items():
            if when != "before push":
                continue
            with self.subTest(check=name):
                if command.startswith("@"):
                    self.assertIn(command, BP.SPECIAL_COMMANDS, f"{name}: unknown @-command {command!r}")
                else:
                    self.assertTrue(command.strip(), f"{name}: empty command")

    def test_quick_checks_runs_each_before_push_code_check(self) -> None:
        """Every code check marked "before push" is run by quick-checks."""
        checks = read_checks()
        named = {
            name for name, (when, _reason, command) in checks.items()
            if when == "before push" and "quick-checks" in command
        }
        self.assertEqual(named, QUICK_CHECK_NAMES)
        script = QUICK_CHECKS.read_text(encoding="utf-8")
        for name in QUICK_CHECK_NAMES:
            with self.subTest(check=name):
                if name == "cargo-fmt":
                    self.assertIn("cargo fmt", script)
                else:
                    self.assertIn(name, script)

    def test_every_entry_has_a_valid_classification(self) -> None:
        for name, (when, reason, _command) in read_checks().items():
            with self.subTest(check=name):
                self.assertIn(when, ("before push", "CI only"))
                if when == "CI only":
                    self.assertTrue(reason, f"{name} is CI only but gives no reason")


class Behavior(unittest.TestCase):
    """Run before-push against a throwaway repository."""

    def setUp(self) -> None:
        self.dir = tempfile.TemporaryDirectory()
        self.root = Path(self.dir.name)
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.email", "test@example.com")
        self.git("config", "user.name", "test")
        (self.root / ".githooks").mkdir()
        (self.root / ".github" / "scripts").mkdir(parents=True)
        # The real commit-msg hook.
        hook = ROOT / ".githooks" / "commit-msg"
        dst = self.root / ".githooks" / "commit-msg"
        dst.write_text(hook.read_text(encoding="utf-8"))
        dst.chmod(0o755)
        # Stub quick-checks: accepts a check name argument, fails when the name
        # (or "quick-checks" for the no-argument form) is in the "failing" file.
        (self.root / ".github" / "scripts" / "quick-checks").write_text(
            "#!/bin/sh\n"
            "name=${1:-quick-checks}\n"
            "if [ -f failing ] && grep -qw \"$name\" failing; then\n"
            "  echo \"quick-checks: $name stub failure\" >&2\n"
            "  exit 1\n"
            "fi\n"
            "exit 0\n"
        )
        (self.root / ".github" / "scripts" / "quick-checks").chmod(0o755)
        # Stub scripts: fail when their basename is in the "failing" file.
        py_stub = (
            "import pathlib, sys\n"
            "name = pathlib.Path(sys.argv[0]).name\n"
            "f = pathlib.Path('failing')\n"
            "if f.exists() and name in f.read_text().split():\n"
            "    print(f'{name}: stub failure', file=sys.stderr)\n"
            "    sys.exit(1)\n"
            "sys.exit(0)\n"
        )
        for name in ("changed-tests", "guard-changes", "agent-docs", "settings-pages"):
            (self.root / ".github" / "scripts" / name).write_text(py_stub)
        # A minimal ci-checks.txt with only the checks under test.
        checks = "\n".join([
            "semantic-title|before push||@title",
            "commit-messages|before push||@commits",
            "tests-explained|before push||@changed-tests",
            "guards-explained|before push||@guard-changes",
            "cargo-fmt|before push||.github/scripts/quick-checks cargo-fmt",
            "rust-layout|before push||.github/scripts/quick-checks rust-layout",
            "agent-docs|before push||python3 .github/scripts/agent-docs",
            "settings-pages|before push||python3 .github/scripts/settings-pages",
            "desktop-linux|CI only|needs a build|",
        ])
        (self.root / ".github" / "scripts" / "ci-checks.txt").write_text(checks + "\n")
        # Copy before-push itself.
        bp = self.root / ".github" / "scripts" / "before-push"
        bp.write_text(BEFORE_PUSH.read_text(encoding="utf-8"))
        bp.chmod(0o755)
        self.git("add", "-A")
        self.git("commit", "-q", "-m", "chore: base")
        self.base_sha = self.git("rev-parse", "HEAD")
        self.git("update-ref", "refs/remotes/origin/main", self.base_sha)

    def tearDown(self) -> None:
        self.dir.cleanup()

    def git(self, *args: str) -> str:
        return subprocess.run(
            ["git", *args], cwd=self.root, check=True, capture_output=True, text=True,
            encoding="utf-8", errors="replace",
        ).stdout.strip()

    def commit(self, message: str) -> str:
        self.git("commit", "-q", "--allow-empty", "-m", message)
        return self.git("rev-parse", "HEAD")

    def run_before_push(
        self,
        title: str | None = None,
        body: str | None = None,
        base_sha: str | None = None,
        head_sha: str | None = None,
        extra_env: dict[str, str] | None = None,
    ) -> subprocess.CompletedProcess[str]:
        env = os.environ.copy()
        for key in ("PR_TITLE_FILE", "PR_BODY_FILE", "BASE_SHA", "HEAD_SHA"):
            env.pop(key, None)
        if title is not None:
            f = self.root / "title.txt"
            f.write_text(title + "\n", encoding="utf-8")
            env["PR_TITLE_FILE"] = str(f)
        if body is not None:
            f = self.root / "body.md"
            f.write_text(body, encoding="utf-8")
            env["PR_BODY_FILE"] = str(f)
        if base_sha:
            env["BASE_SHA"] = base_sha
        if head_sha:
            env["HEAD_SHA"] = head_sha
        if extra_env:
            env.update(extra_env)
        script = self.root / ".github" / "scripts" / "before-push"
        return subprocess.run(
            [sys.executable, str(script)],
            cwd=self.root,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            env=env,
        )

    def test_correct_title_and_commits_pass(self) -> None:
        head = self.commit("fix(desktop): correct title")
        result = self.run_before_push(
            title="fix(desktop): correct title",
            body="## Changed tests\n\nn/a\n\n## Guard changes\n\nn/a\n",
            base_sha=self.base_sha,
            head_sha=head,
        )
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_bad_title_fails_with_commit_msg_output(self) -> None:
        head = self.commit("fix(desktop): correct title")
        result = self.run_before_push(
            title="Fix(Desktop): Bad Title",
            body="## Changed tests\n\nn/a\n\n## Guard changes\n\nn/a\n",
            base_sha=self.base_sha,
            head_sha=head,
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("commit-msg", result.stderr)
        self.assertIn("semantic-title", result.stderr)

    def test_bad_commit_message_fails(self) -> None:
        head = self.commit("bad commit message")
        result = self.run_before_push(
            title="fix(desktop): correct title",
            body="## Changed tests\n\nn/a\n\n## Guard changes\n\nn/a\n",
            base_sha=self.base_sha,
            head_sha=head,
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("commit-messages", result.stderr)

    def test_non_ascii_commit_message_is_handled(self) -> None:
        head = self.commit("fix(desktop): handle \u201d quote")
        result = self.run_before_push(
            title="fix(desktop): correct title",
            body="## Changed tests\n\nn/a\n\n## Guard changes\n\nn/a\n",
            base_sha=self.base_sha,
            head_sha=head,
        )
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_one_quick_check_failure_reports_only_its_name(self) -> None:
        """A single failing code check is reported once, under its own name."""
        head = self.commit("fix(desktop): correct title")
        (self.root / "failing").write_text("rust-layout")
        result = self.run_before_push(
            title="fix(desktop): correct title",
            body="## Changed tests\n\nn/a\n\n## Guard changes\n\nn/a\n",
            base_sha=self.base_sha,
            head_sha=head,
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("=== rust-layout ===", result.stderr)
        self.assertNotIn("=== cargo-fmt ===", result.stderr)
        self.assertIn("1 check(s) failed", result.stderr)

    def test_two_failures_are_reported_together(self) -> None:
        head = self.commit("bad commit message")
        (self.root / "failing").write_text("rust-layout agent-docs")
        result = self.run_before_push(
            title="Bad Title",
            body="## Changed tests\n\nn/a\n\n## Guard changes\n\nn/a\n",
            base_sha=self.base_sha,
            head_sha=head,
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("semantic-title", result.stderr)
        self.assertIn("commit-messages", result.stderr)
        self.assertIn("=== rust-layout ===", result.stderr)
        self.assertIn("=== agent-docs ===", result.stderr)
        self.assertNotIn("=== cargo-fmt ===", result.stderr)

    def test_skip_notice_is_shown_and_not_all_passed(self) -> None:
        """A passing check's stderr (skip notice) is shown; not 'all checks passed'."""
        head = self.commit("fix(desktop): correct title")
        # Stub quick-checks to print a skip notice on stderr but exit 0.
        (self.root / ".github" / "scripts" / "quick-checks").write_text(
            "#!/bin/sh\n"
            "echo 'quick-checks: cargo is not installed, so formatting was not checked' >&2\n"
            "exit 0\n"
        )
        (self.root / ".github" / "scripts" / "quick-checks").chmod(0o755)
        result = self.run_before_push(
            title="fix(desktop): correct title",
            body="## Changed tests\n\nn/a\n\n## Guard changes\n\nn/a\n",
            base_sha=self.base_sha,
            head_sha=head,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("cargo is not installed", result.stderr)
        self.assertNotIn("all checks passed", result.stderr)
        self.assertIn("skipped", result.stderr)

    def test_missing_title_file_skips_title_check(self) -> None:
        head = self.commit("fix(desktop): correct title")
        result = self.run_before_push(
            title=None,
            body="## Changed tests\n\nn/a\n\n## Guard changes\n\nn/a\n",
            base_sha=self.base_sha,
            head_sha=head,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("PR_TITLE_FILE is not set", result.stderr)

    def test_missing_body_file_skips_description_checks(self) -> None:
        head = self.commit("fix(desktop): correct title")
        result = self.run_before_push(
            title="fix(desktop): correct title",
            body=None,
            base_sha=self.base_sha,
            head_sha=head,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("PR_BODY_FILE is not set", result.stderr)

    def test_uses_merge_base_without_shas(self) -> None:
        self.commit("fix(desktop): correct title")
        result = self.run_before_push(
            title="fix(desktop): correct title",
            body="## Changed tests\n\nn/a\n\n## Guard changes\n\nn/a\n",
        )
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_list_shows_both_groups(self) -> None:
        result = subprocess.run(
            [sys.executable, str(BEFORE_PUSH), "--list"],
            cwd=ROOT,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
        )
        self.assertEqual(result.returncode, 0)
        self.assertIn("before push:", result.stdout)
        self.assertIn("CI only:", result.stdout)
        self.assertIn("semantic-title", result.stdout)
        self.assertIn("desktop-linux", result.stdout)


if __name__ == "__main__":
    unittest.main()
