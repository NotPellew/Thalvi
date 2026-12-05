#!/usr/bin/env python3
"""agent-docs caps AGENTS.md at 12,000 bytes and each decisions/*.md at 8,000 bytes, and verifies
the marked routing table in AGENTS.md: every row's code path or glob must match a file, every row's
decisions link must exist, and every decisions/*.md must have a row. Runs against throwaway trees."""

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().with_name("agent-docs")

AGENTS_CAP = 12_000
DECISION_CAP = 8_000

TABLE = """<!-- agent-docs-routing-table -->
| Area | Code | Decisions |
| --- | --- | --- |
| Delivery | src/delivery*, src/host.rs | [delivery](decisions/delivery.md) |
| App | src/app.rs | [app](decisions/app.md) |
<!-- /agent-docs-routing-table -->
"""

BASE_FILES = {
    "AGENTS.md": f"# AGENTS\n\n{TABLE}",
    "decisions/delivery.md": "# Delivery\n",
    "decisions/app.md": "# App\n",
    "src/delivery.rs": "//! delivery\n",
    "src/host.rs": "//! host\n",
    "src/app.rs": "//! app\n",
}


def padded(text: str, size: int) -> str:
    assert len(text.encode()) <= size, f"fixture already over {size} bytes"
    return text + "x" * (size - len(text.encode()))


def run_tree(files: dict[str, str]) -> subprocess.CompletedProcess[str]:
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        (root / "empty-dir").mkdir()
        for name, text in files.items():
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(text.encode())
        return subprocess.run(
            [sys.executable, str(SCRIPT), str(root)],
            capture_output=True,
            text=True,
        )


class ByteCaps(unittest.TestCase):
    def test_agents_md_at_the_cap_passes_and_one_byte_over_fails(self) -> None:
        files = dict(BASE_FILES)
        files["AGENTS.md"] = padded(files["AGENTS.md"] + "é", AGENTS_CAP)
        done = run_tree(files)
        self.assertEqual(done.returncode, 0, done.stderr + done.stdout)
        files["AGENTS.md"] = padded(files["AGENTS.md"], AGENTS_CAP + 1)
        done = run_tree(files)
        self.assertNotEqual(done.returncode, 0)
        for needle in ("AGENTS.md", str(AGENTS_CAP + 1), str(AGENTS_CAP)):
            self.assertIn(needle, done.stderr + done.stdout)

    def test_decisions_file_at_the_cap_passes_and_one_byte_over_fails(self) -> None:
        files = dict(BASE_FILES)
        files["decisions/delivery.md"] = padded(files["decisions/delivery.md"], DECISION_CAP)
        done = run_tree(files)
        self.assertEqual(done.returncode, 0, done.stderr + done.stdout)
        files["decisions/delivery.md"] = padded(files["decisions/delivery.md"], DECISION_CAP + 1)
        done = run_tree(files)
        self.assertNotEqual(done.returncode, 0)
        for needle in ("decisions/delivery.md", str(DECISION_CAP + 1), str(DECISION_CAP)):
            self.assertIn(needle, done.stderr + done.stdout)


class RoutingTable(unittest.TestCase):
    def test_valid_tree_passes(self) -> None:
        done = run_tree(BASE_FILES)
        self.assertEqual(done.returncode, 0, done.stderr + done.stdout)

    def test_row_with_a_missing_path_fails(self) -> None:
        for path in ("src/ghost*", "empty-*"):
            with self.subTest(path=path):
                row = f"| Ghost | {path} | [ghost](decisions/ghost.md) |\n"
                table = TABLE.replace("<!-- /agent-docs-routing-table -->", row + "<!-- /agent-docs-routing-table -->")
                files = {**BASE_FILES, "AGENTS.md": table, "decisions/ghost.md": "# Ghost\n"}
                done = run_tree(files)
                self.assertEqual(done.returncode, 1)
                self.assertIn(f"matches no file: {path}", done.stderr)

    def test_missing_markers_fail(self) -> None:
        files = dict(BASE_FILES)
        files["AGENTS.md"] = "# AGENTS\n\n" + TABLE.replace("<!-- agent-docs-routing-table -->\n", "").replace(
            "<!-- /agent-docs-routing-table -->\n", ""
        )
        done = run_tree(files)
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("routing table", done.stderr + done.stdout)

    def test_broken_table_markup_fails(self) -> None:
        cases = {
            "malformed row": TABLE.replace("| App | src/app.rs | [app](decisions/app.md) |", "| App | src/app |"),
            "malformed separator": TABLE.replace("| --- |", "| -:- |", 1),
            "blank before separator": TABLE.replace("| --- |", "\n| --- |", 1),
            "blank between rows": TABLE.replace("| App |", "\n| App |", 1),
            "code fence": "```markdown\n" + TABLE + "```\n",
        }
        for case, table in cases.items():
            with self.subTest(case=case):
                files = {**BASE_FILES, "AGENTS.md": f"# AGENTS\n\n{table}"}
                done = run_tree(files)
                self.assertEqual(done.returncode, 1)
                self.assertIn("routing", done.stderr)

    def test_closed_code_fence_before_routing_is_allowed(self) -> None:
        files = {**BASE_FILES, "AGENTS.md": "# AGENTS\n\n```markdown\nexample\n```\n\n" + TABLE}
        done = run_tree(files)
        self.assertEqual(done.returncode, 0, done.stderr)

    def test_decisions_file_without_a_row_fails(self) -> None:
        files = {**BASE_FILES, "decisions/extra.md": "# Extra\n"}
        done = run_tree(files)
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("decisions/extra.md", done.stderr + done.stdout)

    def test_row_link_to_a_missing_file_fails(self) -> None:
        table = TABLE.replace("(decisions/app.md)", "(decisions/nope.md)")
        files = {**BASE_FILES, "AGENTS.md": f"# AGENTS\n\n{table}"}
        done = run_tree(files)
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("decisions/nope.md", done.stderr + done.stdout)


if __name__ == "__main__":
    unittest.main()
