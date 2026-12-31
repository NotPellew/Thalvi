#!/usr/bin/env python3
"""Check real nightly and local cargo-mutants arguments, and distinguish findings from failures."""

import os
import re
import subprocess
import tempfile
import textwrap
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
NIGHTLY = SCRIPTS.parent / "workflows/nightly-mutants.yml"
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


def run_workflow_step(cargo_exit: int, finding: str = "") -> tuple[int, str]:
    """Run the nightly shard command with isolated result files and a local cargo stand-in."""
    steps = re.findall(r"^        run: \|\n((?:          .*\n)+)", NIGHTLY.read_text(), re.MULTILINE)
    script = textwrap.dedent(next(step for step in steps if "cargo mutants --in-place" in step))
    script = script.replace("${{ matrix.shard }}", "0").replace("${{ needs.plan.outputs.shards }}", "1")
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        (tmp / "cargo").write_text(FAKE_CARGO)
        (tmp / "cargo").chmod(0o755)
        scripts = tmp / ".github/scripts"
        scripts.mkdir(parents=True)
        (scripts / "mutants-timeout").write_text((SCRIPTS / "mutants-timeout").read_text())
        if finding:
            (tmp / "mutants.out").mkdir()
            (tmp / "mutants.out" / finding).write_text("crates/app.rs:1:5: delete ! in check\n")
        env = os.environ | {
            "PATH": f"{tmp}{os.pathsep}{os.environ['PATH']}",
            "CARGO_EXIT": str(cargo_exit),
            "CARGO_LOG": str(tmp / "cargo.log"),
            "RUNNER_TEMP": str(tmp),
        }
        done = subprocess.run(
            ["bash", "-euo", "pipefail", "-c", script],
            cwd=tmp, env=env, capture_output=True, text=True,
        )
        return done.returncode, (tmp / "cargo.log").read_text()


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


class SharedTimeLimit(unittest.TestCase):
    def test_each_caller_passes_the_same_explicit_timeout(self) -> None:
        code, nightly = run_workflow_step(0)
        self.assertEqual(code, 0)
        shared = TIMEOUT.search(nightly)
        self.assertIsNotNone(shared)
        self.assertGreater(int(shared[1]), 0)
        self.assertEqual(TIMEOUT.findall(run_mutants_local()), [shared[1]])


class TimeoutStatus(unittest.TestCase):
    def test_only_completed_shards_pass_findings_to_reporting(self) -> None:
        for code, result in [(2, "missed.txt"), (3, "timeout.txt")]:
            with self.subTest(code=code):
                self.assertEqual(run_workflow_step(code, result)[0], 0)
                self.assertNotEqual(run_workflow_step(code)[0], 0)
        for code in (1, 4, 70, 143):
            with self.subTest(code=code):
                self.assertEqual(run_workflow_step(code, "missed.txt")[0], code)


if __name__ == "__main__":
    unittest.main()
