#!/usr/bin/env python3
"""Exercise guard-changes against throwaway repositories with a base and a head commit."""

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().with_name("guard-changes")

CARGO = """[workspace]
members = ["crates/*"]

[workspace.lints.rust]
unsafe_code = "forbid"

[workspace.dependencies]
serde = "1.0.0"
"""

BASE = {
    "Cargo.toml": CARGO,
    "deny.toml": "a = 1\n",
    ".github/workflows/ci.yml": "name: ci\n",
    ".githooks/pre-push": "#!/bin/sh\n",
    ".github/scripts/gates": "#!/bin/bash\n",
    ".agents/skills/formal-demo/model.tla": "---- MODULE m ----\n",
    ".agents/skills/formal-demo/model.cfg": "SPECIFICATION Spec\n",
    ".agents/skills/formal-demo/scripts/check.py": "print('ok')\n",
    ".agents/skills/formal-demo/source.json": "{}\n",
    "crates/demo/src/lib.rs": "pub fn f() {}\n",
}


def git(root: Path, *args: str) -> None:
    subprocess.run(["git", *args], cwd=root, check=True, capture_output=True)


def commit(root: Path, files: dict[str, str | None]) -> None:
    for name, text in files.items():
        path = root / name
        if text is None:
            path.unlink()
            continue
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    git(root, "add", "-A")
    git(root, "-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-q", "--allow-empty", "-m", "c")


def run(change: dict[str, str | None], renames: dict[str, str] | None = None, body: str | None = None):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        git(root, "init", "-q", "-b", "main")
        commit(root, BASE)
        git(root, "branch", "base")
        for old, new in (renames or {}).items():
            (root / new).parent.mkdir(parents=True, exist_ok=True)
            git(root, "mv", old, new)
        commit(root, change)
        args = [sys.executable, str(SCRIPT)]
        if body is not None:
            (root / "body.md").write_text(body, encoding="utf-8")
            args += ["--body", str(root / "body.md")]
        return subprocess.run([*args, "base", "HEAD"], cwd=root, capture_output=True, text=True)


class Listing(unittest.TestCase):
    def test_lists_exactly_the_changed_guard_files(self) -> None:
        cases = [
            ("an untouched tree", {}, None, []),
            ("a configuration file", {"deny.toml": "a = 2\n"}, None, ["deny.toml"]),
            (
                "the file size limits",
                {".github/scripts/file-sizes.toml": '"crates/demo/src/lib.rs" = 2000\n'},
                None,
                [".github/scripts/file-sizes.toml"],
            ),
            ("a new workflow", {".github/workflows/new.yml": "name: n\n"}, None, [".github/workflows/new.yml"]),
            (
                "a shared action",
                {".github/actions/setup/action.yml": "name: s\n"},
                None,
                [".github/actions/setup/action.yml"],
            ),
            ("a hook", {".githooks/pre-push": "#!/bin/sh\nexit 0\n"}, None, [".githooks/pre-push"]),
            ("a checker script", {".github/scripts/gates": "#!/bin/bash\nset -e\n"}, None, [".github/scripts/gates"]),
            ("the before-push script", {".github/scripts/before-push": "#!/usr/bin/env python3\n"}, None, [".github/scripts/before-push"]),
            ("the before-push test", {".github/scripts/before-push.test.py": "import unittest\n"}, None, [".github/scripts/before-push.test.py"]),
            ("the CI checks list", {".github/scripts/ci-checks.txt": "semantic-title|before push||@title\n"}, None, [".github/scripts/ci-checks.txt"]),
            ("the quick-checks script", {".github/scripts/quick-checks": "#!/bin/sh\n"}, None, [".github/scripts/quick-checks"]),
            (
                "a formal model, its configuration and its checker",
                {
                    ".agents/skills/formal-demo/model.tla": "x\n",
                    ".agents/skills/formal-demo/model.cfg": "y\n",
                    ".agents/skills/formal-demo/scripts/check.py": "print('no')\n",
                },
                None,
                [
                    ".agents/skills/formal-demo/model.cfg",
                    ".agents/skills/formal-demo/model.tla",
                    ".agents/skills/formal-demo/scripts/check.py",
                ],
            ),
            ("a deleted guard file", {".github/workflows/ci.yml": None}, None, [".github/workflows/ci.yml"]),
            (
                "a renamed guard file",
                {},
                {"deny.toml": "config/deny.toml", ".github/workflows/ci.yml": ".github/workflows/main.yml"},
                [".github/workflows/ci.yml", ".github/workflows/main.yml", "deny.toml"],
            ),
            (
                "a changed lint table",
                {"Cargo.toml": CARGO.replace('"forbid"', '"deny"')},
                None,
                ["Cargo.toml"],
            ),
            (
                "a dependency and version change",
                {"Cargo.toml": CARGO.replace('"1.0.0"', '"1.0.1"') + '\n[workspace.package]\nversion = "2.0.0"\n'},
                None,
                [],
            ),
            ("an unreadable Cargo.toml", {"Cargo.toml": "[workspace\n"}, None, ["Cargo.toml"]),
            ("a source map", {".agents/skills/formal-demo/source.json": '{"a": 1}\n'}, None, []),
            ("an ordinary source file", {"crates/demo/src/lib.rs": "pub fn g() {}\n"}, None, []),
        ]
        for name, change, renames, expected in cases:
            with self.subTest(name):
                result = run(change, renames)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.splitlines(), expected)

    def test_fails_on_a_comparison_it_cannot_read(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            git(root, "init", "-q", "-b", "main")
            commit(root, BASE)
            result = subprocess.run([sys.executable, str(SCRIPT), "missing", "HEAD"], cwd=root, capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("guard-changes:", result.stderr)


class Description(unittest.TestCase):
    def test_passes_only_when_guard_changes_names_each_listed_file(self) -> None:
        change = {"deny.toml": "a = 2\n", ".github/scripts/gates": "#!/bin/bash\nset -e\n"}
        cases = [
            ("both named", "## Guard changes\n\n- `deny.toml`: x\n- `.github/scripts/gates`: y\n", 0, []),
            ("no section", "## Change\n\ndeny.toml .github/scripts/gates\n", 1, [".github/scripts/gates", "deny.toml"]),
            ("one missing", "## Guard changes\n\n- deny.toml: x\n", 1, [".github/scripts/gates"]),
            (
                "named only in a comment",
                "## Guard changes\n\n<!-- deny.toml .github/scripts/gates -->\n",
                1,
                [".github/scripts/gates", "deny.toml"],
            ),
            (
                "named only in a code fence",
                "## Guard changes\n\n```\ndeny.toml\n.github/scripts/gates\n```\n",
                1,
                [".github/scripts/gates", "deny.toml"],
            ),
            (
                "named under another heading",
                "## Guard changes\n\nn/a\n\n## Verification\n\ndeny.toml .github/scripts/gates\n",
                1,
                [".github/scripts/gates", "deny.toml"],
            ),
            (
                "named only inside a longer path",
                "## Guard changes\n\nconfig/deny.toml, .github/scripts/gates.test.sh\n",
                1,
                [".github/scripts/gates", "deny.toml"],
            ),
        ]
        for name, body, code, missing in cases:
            with self.subTest(name):
                result = run(change, body=body)
                self.assertEqual(result.returncode, code, result.stderr)
                self.assertEqual(sorted(line.strip() for line in result.stderr.splitlines()[1:]), missing)

    def test_passes_without_a_section_when_no_guard_file_changed(self) -> None:
        for body in ("## Change\n\nx\n", "## Guard changes\n\nn/a\n"):
            with self.subTest(body):
                result = run({"crates/demo/src/lib.rs": "pub fn g() {}\n"}, body=body)
                self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main()
