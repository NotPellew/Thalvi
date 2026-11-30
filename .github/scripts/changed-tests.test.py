#!/usr/bin/env python3
"""Exercise changed-tests against throwaway repositories with a base and a head commit."""

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().with_name("changed-tests")

LIB = """//! A crate.

pub fn add(a: u32, b: u32) -> u32 {
    a + b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_two_numbers() {
        assert_eq!(add(1, 2), 3);
    }

    #[test]
    fn adds_zero() {
        assert_eq!(add(0, 2), 2);
    }
}
"""

TARGET = """#[test]
fn starts() {
    assert!(true);
}
"""

LOOK = "".join(f"it('shows {n}', () => expect({n}).toBe({n}));\n" for n in range(8))

BASE = {
    "crates/demo/src/lib.rs": LIB,
    "crates/demo/tests/start.rs": TARGET,
    "crates/ui/src/look.test.ts": LOOK,
    ".github/scripts/feed.test.sh": "#!/bin/sh\ntest 1 -eq 1\n",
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


def listed(result: subprocess.CompletedProcess[str]) -> list[str]:
    return result.stdout.splitlines()


class Listing(unittest.TestCase):
    def test_lists_only_existing_tests_whose_content_changed(self) -> None:
        cases = [
            ("an untouched tree", {}, None, []),
            (
                "an edited Rust test",
                {"crates/demo/src/lib.rs": LIB.replace("add(1, 2), 3", "add(1, 2), 4 - 1")},
                None,
                ["crates/demo/src/lib.rs: adds_two_numbers"],
            ),
            (
                "a deleted Rust test",
                {"crates/demo/src/lib.rs": LIB.replace("    #[test]\n    fn adds_zero() {\n        assert_eq!(add(0, 2), 2);\n    }\n", "")},
                None,
                ["crates/demo/src/lib.rs: adds_zero"],
            ),
            (
                "a new Rust test",
                {"crates/demo/src/lib.rs": LIB.replace("}\n}\n", "}\n\n    #[test]\n    fn adds_one() {\n        assert_eq!(add(1, 0), 1);\n    }\n}\n")},
                None,
                [],
            ),
            (
                "a change to code outside tests",
                {"crates/demo/src/lib.rs": LIB.replace("a + b", "b + a")},
                None,
                [],
            ),
            (
                "an edited test target",
                {"crates/demo/tests/start.rs": TARGET.replace("true", "1 == 1")},
                None,
                ["crates/demo/tests/start.rs: starts"],
            ),
            (
                "an edited TypeScript test file",
                {"crates/ui/src/look.test.ts": LOOK.replace("toBe(3)", "toBe(4 - 1)")},
                None,
                ["crates/ui/src/look.test.ts: look.test.ts"],
            ),
            (
                "a deleted shell test",
                {".github/scripts/feed.test.sh": None},
                None,
                [".github/scripts/feed.test.sh: feed.test.sh"],
            ),
            ("a new Python test file", {"speech/asr/test_new.py": "def test_x():\n    assert True\n"}, None, []),
            ("a test file moved unchanged", {}, {"crates/ui/src/look.test.ts": "crates/ui/src/views/look.test.ts"}, []),
            (
                "a test file moved and edited",
                {"crates/ui/src/views/look.test.ts": LOOK.replace("toBe(3)", "toBe(4 - 1)")},
                {"crates/ui/src/look.test.ts": "crates/ui/src/views/look.test.ts"},
                ["crates/ui/src/views/look.test.ts: look.test.ts"],
            ),
            (
                "a test file renamed so no runner collects it",
                {},
                {".github/scripts/feed.test.sh": ".github/scripts/feed.sh"},
                [".github/scripts/feed.sh: feed.sh"],
            ),
        ]
        for name, change, renames, expected in cases:
            with self.subTest(name):
                result = run(change, renames)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(listed(result), expected)


EDIT = {
    "crates/demo/src/lib.rs": LIB.replace("add(1, 2), 3", "add(1, 2), 4 - 1"),
    "crates/ui/src/look.test.ts": LOOK.replace("toBe(3)", "toBe(4 - 1)"),
}


class Body(unittest.TestCase):
    def test_passes_only_when_changed_tests_names_each_listed_test(self) -> None:
        cases = [
            ("both named", "## Problem\n\nx\n\n## Changed tests\n\n- `adds_two_numbers`: y\n- look.test.ts: z\n", 0, []),
            ("no section", "## Problem\n\nadds_two_numbers look.test.ts\n", 1, ["adds_two_numbers", "look.test.ts"]),
            ("one missing", "## Changed tests\n\n- adds_two_numbers: y\n", 1, ["look.test.ts"]),
            (
                "named only in a comment",
                "## Changed tests\n\n<!-- adds_two_numbers look.test.ts -->\n",
                1,
                ["adds_two_numbers", "look.test.ts"],
            ),
            (
                "named under a later heading",
                "## Changed tests\n\nn/a\n\n## Verification\n\nadds_two_numbers look.test.ts\n",
                1,
                ["adds_two_numbers", "look.test.ts"],
            ),
            ("a longer name that contains it", "## Changed tests\n\nadds_two_numbers_twice, mylook.test.ts\n", 1, ["adds_two_numbers", "look.test.ts"]),
        ]
        for name, body, code, missing in cases:
            with self.subTest(name):
                result = run(EDIT, body=body)
                self.assertEqual(result.returncode, code, result.stderr)
                reported = [line.rsplit(": ", 1)[-1] for line in result.stderr.splitlines()[1:]]
                self.assertEqual(sorted(reported), missing)


if __name__ == "__main__":
    unittest.main()
