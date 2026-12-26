#!/usr/bin/env python3
"""The three cargo mutants callers pass the same explicit per-mutant time limit, and a timeouts
status still fails each workflow's mutants step (issue #1060)."""

import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
REPO = SCRIPTS.parents[1]
WORKFLOWS = SCRIPTS.parent / "workflows"
# Each workflow's mutants job whose step arguments the test runs and records.
WORKFLOW_OF = {"PR CI": "ci.yml", "Heavy": "heavy.yml"}
# Every ${{ ... }} expression of those steps, replaced with a fixed value for a local run.
EXPRESSIONS = {
    "matrix.shard": "0",
    "matrix.entry.id": "desktop-0",
    "matrix.entry.package": "thalvi-desktop",
    "matrix.entry.shard": "0",
    "matrix.entry.shards": "1",
    "needs.mutants-plan.outputs.shards": "1",
    "needs.mutants-plan.outputs.mutants": "10",
}
TIMEOUT = re.compile(r"--timeout[= ]([0-9]+)")
FAKE_CARGO = """#!/usr/bin/env bash
printf 'args: %s\\n' "$*" >> "$CARGO_LOG"
exit "${CARGO_EXIT:-0}"
"""
FAKE_RUSTC = """#!/usr/bin/env bash
if [[ ${1:-} == -vV ]]; then
  echo 'host: x86_64-unknown-linux-gnu'
fi
"""
# mutants-local refuses other systems; its arguments are the same in Git Bash on Windows.
FAKE_UNAME = """#!/usr/bin/env bash
echo Linux
"""


def job_block(workflow: Path, job_id: str) -> str:
    """One top-level job's lines, split by indentation as required-checks.test.py splits jobs."""
    parts = re.split(
        r"^  ([A-Za-z0-9_-]+):[ \t]*\n",
        workflow.read_text().split("\njobs:\n", 1)[1],
        flags=re.MULTILINE,
    )
    jobs = dict(zip(parts[1::2], parts[2::2], strict=True))
    if job_id not in jobs:
        raise AssertionError(f"workflow {workflow.name} has no job '{job_id}'")
    return jobs[job_id]


def replace_expressions(script: str, workflow: Path) -> str:
    def value(match: re.Match[str]) -> str:
        expr = match.group(1).strip()
        if expr not in EXPRESSIONS:
            raise AssertionError(
                "no fixed placeholder for ${{ " + expr + " }} in "
                + workflow.name + "'s mutants step; add one"
            )
        return EXPRESSIONS[expr]

    return re.sub(r"\$\{\{(.*?)\}\}", value, script)


def mutants_step_script(workflow: Path, job_id: str = "mutants") -> str:
    """The run: script of the job's step that runs `cargo mutants --in-place`, found by job id and
    step text so a workflow edit cannot move the test onto another step unnoticed."""
    block = job_block(workflow, job_id)
    head = re.search(r"^    steps:\n", block, re.MULTILINE)
    if head is None:
        raise AssertionError(f"job '{job_id}' in {workflow.name} has no steps list")
    for item in re.split(r"^      - ", block[head.end():], flags=re.MULTILINE)[1:]:
        run = re.search(r"^        run: \|\n", item, re.MULTILINE)
        if run is None:
            continue
        script = "\n".join(
            line[10:] if line.startswith(" " * 10) else line
            for line in item[run.end():].split("\n")
        )
        if "cargo mutants --in-place" in script:
            return replace_expressions(script, workflow)
    raise AssertionError(
        f"job '{job_id}' in {workflow.name} has no step running 'cargo mutants --in-place'"
    )


def run_workflow_step(workflow: Path, cargo_exit: int) -> tuple[int, str, str]:
    """One workflow's mutants step under `bash -euo pipefail` from the repository root, with a fake
    cargo first on PATH; returns its exit status, combined output and the recorded arguments."""
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        (tmp / "bin").mkdir()
        (tmp / "bin" / "cargo").write_text(FAKE_CARGO)
        (tmp / "bin" / "cargo").chmod(0o755)
        env = dict(os.environ)
        env.update(
            PATH=f"{tmp / 'bin'}{os.pathsep}{env['PATH']}",
            CARGO_EXIT=str(cargo_exit),
            CARGO_LOG=str(tmp / "cargo.log"),
            RUNNER_TEMP=str(tmp),
            GITHUB_STEP_SUMMARY=str(tmp / "summary.md"),
            SCOPE="thalvi-desktop",  # heavy.yml's mutants step adds --package unless SCOPE=all
        )
        done = subprocess.run(
            ["bash", "-euo", "pipefail", "-c", mutants_step_script(workflow)],
            cwd=REPO, env=env, capture_output=True, text=True,
        )
        return done.returncode, done.stdout + done.stderr, (tmp / "cargo.log").read_text()


def run_mutants_local() -> str:
    """mutants-local with no extra arguments, against a fake cargo that records them."""
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        repo = tmp / "repo"
        (repo / "crates").mkdir(parents=True)
        (repo / "crates" / "lib.rs").write_text("fn base() {}\n")

        def git(*args: str) -> None:
            subprocess.run(["git", "-C", str(repo), *args], check=True, capture_output=True)

        git("init", "-q")
        git("config", "user.email", "test@example.com")
        git("config", "user.name", "test")
        git("add", "-A")
        git("commit", "-q", "-m", "base")
        git("update-ref", "refs/remotes/origin/main", "HEAD")
        (repo / "crates" / "lib.rs").write_text("fn changed() {}\n")
        git("add", "-A")
        git("commit", "-q", "-m", "change")
        (tmp / "bin").mkdir()
        (tmp / "bin" / "cargo").write_text(FAKE_CARGO)
        (tmp / "bin" / "rustc").write_text(FAKE_RUSTC)
        (tmp / "bin" / "uname").write_text(FAKE_UNAME, newline="\n")
        for tool in ("cargo", "rustc", "uname"):
            (tmp / "bin" / tool).chmod(0o755)
        env = dict(os.environ)
        env.update(
            PATH=f"{tmp / 'bin'}{os.pathsep}{env['PATH']}",
            CARGO_LOG=str(tmp / "cargo.log"),
        )
        subprocess.run(
            ["bash", str(SCRIPTS / "mutants-local")],
            cwd=repo, env=env, capture_output=True, text=True, check=True,
        )
        return (tmp / "cargo.log").read_text()


def cargo_mutants_args(caller: str) -> str:
    """The arguments `cargo mutants` receives from one caller, recorded by a fake cargo on PATH."""
    if caller == "mutants-local":
        return run_mutants_local()
    return run_workflow_step(WORKFLOWS / WORKFLOW_OF[caller], 0)[2]


class SharedTimeLimit(unittest.TestCase):
    """PR CI, Heavy and mutants-local each pass cargo mutants an explicit --timeout, the same for
    all three, so a mutant PR CI reports as caught never times out on Heavy (issue #1060)."""

    def test_each_caller_passes_the_same_explicit_timeout(self) -> None:
        seen: dict[str, int] = {}
        for caller in [*WORKFLOW_OF, "mutants-local"]:
            with self.subTest(caller=caller):
                found = TIMEOUT.search(cargo_mutants_args(caller))
                self.assertIsNotNone(
                    found,
                    f"{caller}'s cargo mutants invocation passes no explicit --timeout; "
                    "the three callers must share one per-mutant time limit",
                )
                seconds = int(found.group(1))
                self.assertGreater(
                    seconds, 0, f"{caller}'s --timeout is not a positive number of seconds"
                )
                seen[caller] = seconds
        if len(set(seen.values())) > 1:
            self.fail(f"the callers pass different --timeout values: {seen}")


class TimeoutStatus(unittest.TestCase):
    """A cargo mutants exit 3 (timeouts) still fails each workflow's mutants step."""

    def test_exit_3_fails_the_step_with_the_timeout_error(self) -> None:
        for caller, workflow in WORKFLOW_OF.items():
            with self.subTest(caller=caller):
                code, output, _ = run_workflow_step(WORKFLOWS / workflow, 3)
                self.assertNotEqual(
                    code, 0, f"{caller}'s mutants step accepted a timeouts status (exit 3)"
                )
                self.assertIn("::error::Some mutants timed out", output)


if __name__ == "__main__":
    unittest.main()
