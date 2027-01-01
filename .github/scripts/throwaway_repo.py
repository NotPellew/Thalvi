"""Throwaway repository harness shared by script tests."""

import subprocess
import sys
import tempfile
from pathlib import Path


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


def run(
    script: Path,
    base: dict[str, str | None],
    change: dict[str, str | None],
    renames: dict[str, str] | None = None,
    body: str | None = None,
):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        git(root, "init", "-q", "-b", "main")
        commit(root, base)
        git(root, "branch", "base")
        for old, new in (renames or {}).items():
            (root / new).parent.mkdir(parents=True, exist_ok=True)
            git(root, "mv", old, new)
        commit(root, change)
        args = [sys.executable, str(script)]
        if body is not None:
            (root / "body.md").write_text(body, encoding="utf-8")
            args += ["--body", str(root / "body.md")]
        return subprocess.run([*args, "base", "HEAD"], cwd=root, capture_output=True, text=True)
