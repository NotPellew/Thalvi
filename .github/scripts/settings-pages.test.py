#!/usr/bin/env python3
"""settings-pages reads Settings page titles from settings-pages.ts and fails on any
`Settings → <name>` in README.md or crates/ whose first name is not one of those titles."""

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().with_name("settings-pages")

PAGES = """  const PAGES: readonly (readonly [id: string, title: string, summary: string, items: readonly LayoutItem[]])[] = [
    ["listening", "Listening & keys", "Microphone and keys.", [
      { heading: "Keys", rows: [] },
    ]],
    ["commands", "Paste & actions", "Ending phrases.", [
      { heading: null, rows: [] },
    ]],
    ["providers", "Providers", "Speech servers.", []],
  ];
"""

BASE_FILES = {
    "crates/thalvi-app/ui/src/settings-pages.ts": PAGES,
    "README.md": "# Thalvi\n",
    "crates/app/src/lib.rs": "//! Thalvi\n",
}


def run_tree(files: dict[str, str]) -> subprocess.CompletedProcess[str]:
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        for name, text in files.items():
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")
        return subprocess.run(
            [sys.executable, str(SCRIPT), str(root)],
            capture_output=True,
            text=True,
            encoding="utf-8",
        )


class SettingsPages(unittest.TestCase):
    def test_a_right_name_and_a_right_name_followed_by_a_group_pass(self) -> None:
        files = {
            **BASE_FILES,
            "README.md": "# Thalvi\n\nOpen **Settings → Providers → Add a speech server**.\n",
            "crates/app/src/lib.rs": '// Add an ending in Settings → Paste & actions → Ending phrases.\n',
        }
        done = run_tree(files)
        self.assertEqual(done.returncode, 0, done.stderr + done.stdout)

    def test_a_wrong_name_fails_with_file_and_line_in_a_comment_too(self) -> None:
        for name, text, needle in (
            ("README.md", "# Thalvi\n\nOpen Settings → App & updates → Updates.\n", "README.md:3"),
            ("crates/app/src/lib.rs", "// One row of Settings → Keys.\n", "crates/app/src/lib.rs:1"),
            ("crates/app/src/lib.rs", 'let s = "Settings \\u{2192} Endings.";\n', "crates/app/src/lib.rs:1"),
        ):
            with self.subTest(name=name, text=text):
                done = run_tree({**BASE_FILES, name: text})
                self.assertEqual(done.returncode, 1, done.stderr + done.stdout)
                self.assertIn(needle, done.stderr)

    def test_a_right_page_title_with_wrong_group_is_fine(self) -> None:
        files = {
            **BASE_FILES,
            "README.md": "Settings → Providers → Writing model\n",
        }
        done = run_tree(files)
        self.assertEqual(done.returncode, 0, done.stderr + done.stdout)

    def test_no_page_titles_is_an_error_not_a_pass(self) -> None:
        for pages in (None, "const OTHER = [];\n", "const PAGES = [\n  ];\n"):
            with self.subTest(pages=pages):
                files = dict(BASE_FILES)
                if pages is None:
                    files.pop("crates/thalvi-app/ui/src/settings-pages.ts")
                else:
                    files["crates/thalvi-app/ui/src/settings-pages.ts"] = pages
                done = run_tree(files)
                self.assertEqual(done.returncode, 1, done.stderr + done.stdout)
                self.assertIn("no Settings page titles", done.stderr)


if __name__ == "__main__":
    unittest.main()
