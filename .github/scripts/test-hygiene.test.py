#!/usr/bin/env python3
"""Exercise the test-hygiene command against isolated tracked trees."""

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().with_name("test-hygiene")
UI = "crates/thalvi-app/ui/src"
# Built by concatenation so this test file's own text never holds a contiguous paid URL,
# which the check scans for in tracked test files.
OPENAI = "https://api." + "openai.com"
ANTHROPIC = "wss://api." + "anthropic.com"
LLAMA = "https://api." + "llama.com"
GRAPH = "https://graph." + "facebook.com"
FAKE_HOST = "https://fakeapi." + "openai.com"


def run_check(files: dict[str, str]) -> subprocess.CompletedProcess[str]:
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        for name, text in files.items():
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")
        subprocess.run(["git", "init", "-q"], cwd=root, check=True)
        subprocess.run(["git", "add", "-A"], cwd=root, check=True)
        return subprocess.run([sys.executable, SCRIPT], cwd=root, capture_output=True, text=True)


def rust(*tests: str) -> str:
    return "".join(f"#[test]\nfn t{n}() {{\n{body}\n}}\n" for n, body in enumerate(tests))


class TestHygiene(unittest.TestCase):
    def test_a_test_file_must_be_named_elsewhere_or_sit_where_a_runner_collects_it(self):
        for files, finding in (
            ({"a/x.test.sh": "true\n"}, "a/x.test.sh:1"),
            ({"a/x.test.sh": "true\n", "a/gates": "a/x.test.sh\n"}, None),
            ({"a/x.test.sh": "true\n", "a/gates": "bx.test.sh\n"}, "a/x.test.sh:1"),
            ({"a/x.test.sh": "true\n", "NOTES.md": "x.test.sh\n"}, "a/x.test.sh:1"),
            ({"a/x.test.sh": "x.test.sh\n"}, "a/x.test.sh:1"),
            ({f"{UI}/deep/x.test.ts": "\n"}, None),
            ({"speech/asr/test_x.py": "\n"}, None),
            ({"speech/other/test_x.py": "\n"}, "speech/other/test_x.py:1"),
        ):
            with self.subTest(files=files):
                result = run_check(files)
                if finding is None:
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                else:
                    self.assertEqual(result.returncode, 1, result.stderr)
                    self.assertIn(finding, result.stdout)

    def test_a_rust_test_must_not_skip_itself_with_return(self):
        skip = 'if !available() { eprintln!("skipped"); return; }'
        for body, finding in (
            ("let Some(x) = maybe() else { return; };", "crates/a.rs:3"),
            (skip, "crates/a.rs:3"),
            ("return Ok(());", "crates/a.rs:3"),
            ("let x = match maybe() { Some(x) => x, None => return };", "crates/a.rs:3"),
            ("let f = |x: u8| { return x; };\nasync fn n() { return; }\nlet a = async { return 1; };\nf(1);", None),
            ('// return;\nlet s = "if x { return; }";', None),
            ("if child() {\n    assert!(works());\n    return;\n}\nrun();", None),
        ):
            with self.subTest(body=body):
                result = run_check({"crates/a.rs": rust(body)})
                if finding is None:
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                else:
                    self.assertEqual(result.returncode, 1, result.stderr)
                    self.assertIn(finding, result.stdout)

    def test_no_two_test_bodies_are_identical(self):
        for files, finding in (
            ({"crates/a.rs": "#[test]\nfn one() { check(1); /* c */ }\n#[tokio::test]\nasync fn two() {\n check(1);\n}\n"}, "crates/a.rs:4: same body as crates/a.rs:2 one"),
            ({"crates/a.rs": rust("check(1);", "check(2);", 'check("1");')}, None),
            ({f"{UI}/a.test.ts": 'it("one", () => {\n  run(1); // c\n});\ntest("two", async () => { run(1); });\n'}, f"{UI}/a.test.ts:4: same body as {UI}/a.test.ts:1 one"),
            ({f"{UI}/a.test.ts": 'it("one", () => { run("a"); });\nit("two", () => { run("b"); });\n'}, None),
        ):
            with self.subTest(files=files):
                result = run_check(files)
                if finding is None:
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                else:
                    self.assertEqual(result.returncode, 1, result.stderr)
                    self.assertIn(finding, result.stdout)

    def test_fixed_sleeps_are_rejected_unless_paused_or_polling(self):
        for files, finding in (
            ({"crates/a.rs": rust("std::thread::sleep(Duration::from_millis(50));")}, "sleeps for a fixed time"),
            ({"crates/a.rs": rust("loop { if ready() { break; } std::thread::sleep(Duration::from_millis(10)); }")}, None),
            ({"crates/a.rs": rust("while !ready() { tokio::time::sleep(Duration::from_millis(5)).await; }")}, None),
            ({"crates/a.rs": rust("tokio::time::sleep(Duration::from_secs(1)).await;")}, "sleeps for a fixed time"),
            ({"crates/a.rs": "#[tokio::test]\nasync fn t() { tokio::time::sleep(Duration::from_secs(1)).await; }\n"}, "sleeps for a fixed time"),
            ({"crates/a.rs": "#[tokio::test(start_paused = true)]\nasync fn t() { tokio::time::sleep(Duration::from_secs(1)).await; }\n"}, None),
            ({"crates/a.rs": "#[tokio::test]\nasync fn t() { tokio::time::pause(); tokio::time::sleep(Duration::from_secs(1)).await; }\n"}, None),
            ({"crates/a.rs": "#[tokio::test(start_paused = true)]\nasync fn t() { tokio::time::resume(); tokio::time::sleep(Duration::from_secs(1)).await; }\n"}, "sleeps for a fixed time"),
            ({"crates/a.rs": "use std::thread::sleep;\n" + rust("sleep(Duration::from_millis(10));")}, "sleeps for a fixed time"),
            ({"crates/a.rs": "use tokio::time::sleep;\n#[tokio::test(start_paused = true)]\nasync fn t() { sleep(Duration::from_secs(1)).await; }\n"}, None),
            ({"crates/a.rs": "mod virtual_time { use tokio::time::sleep;\n"
              "#[tokio::test(start_paused = true)]\nasync fn t() { sleep(Duration::from_secs(1)).await; } }\n"
              "fn blocking_retry() { use std::thread::sleep; sleep(Duration::from_millis(10)); }\n"}, None),
            ({"crates/a.rs": "use tokio::time::sleep;\n"
              "#[tokio::test(start_paused = true)]\nasync fn t() { use std::thread::sleep; sleep(Duration::from_millis(10)); }\n"}, "sleeps for a fixed time"),
            ({"crates/a.rs": rust("// std::thread::sleep(Duration::from_secs(9));")}, None),
            ({"crates/a.rs": rust('let s = "std::thread::sleep(Duration::from_secs(9))";')}, None),
            ({f"{UI}/a.test.ts": 'it("slow", async () => { await new Promise((r) => setTimeout(r, 250)); });\n'}, "fixed setTimeout(250ms)"),
            ({f"{UI}/a.test.ts": 'it("yield", async () => { await new Promise((r) => setTimeout(r, 0)); });\n'}, None),
            ({f"{UI}/a.test.ts": 'it("fake", async () => { vi.useFakeTimers(); await new Promise((r) => setTimeout(r, 250)); });\n'}, None),
            ({f"{UI}/a.test.ts": 'it("real", () => { setTimeout(() => send(a, b), 500); });\n'}, "fixed setTimeout(500ms)"),
            ({f"{UI}/a.test.ts": 'it("fake", () => { vi.useFakeTimers(); setTimeout(run, 250); });\n'
              'it("real", () => { setTimeout(run, 500); });\n'}, "fixed setTimeout(500ms)"),
            ({f"{UI}/a.test.ts": 'it("real", () => { vi.useFakeTimers(); vi.useRealTimers(); setTimeout(run, 500); });\n'}, "fixed setTimeout(500ms)"),
            ({f"{UI}/a.test.ts": 'it("polls", async () => { const deadline = Date.now() + 500; '
              'while (!ready() && Date.now() < deadline) { await new Promise((r) => setTimeout(r, 5)); } });\n'}, None),
            ({f"{UI}/a.test.ts": 'it("polls", async () => { const deadline = Date.now() + 500; '
              'while ((!ready() || pending()) && (Date.now() < deadline)) { await new Promise((r) => setTimeout(r, 5)); } });\n'}, None),
            ({f"{UI}/a.test.ts": 'it("exceeds the deadline", async () => { const deadline = Date.now() + 500; '
              'while (!ready() || Date.now() < deadline) { await new Promise((r) => setTimeout(r, 5)); } });\n'}, "fixed setTimeout(5ms)"),
            ({f"{UI}/a.test.ts": 'it("unbounded", async () => { while (!ready()) { '
              'await new Promise((r) => setTimeout(r, 5)); } });\n'}, "fixed setTimeout(5ms)"),
            ({f"{UI}/a.test.ts": 'beforeEach(() => vi.useFakeTimers()); afterEach(() => vi.useRealTimers());\n'
              'it("uses the hook clock", () => { setTimeout(run, 100); });\n'}, None),
            ({f"{UI}/a.test.ts": 'describe("clock", () => { beforeEach(() => vi.useFakeTimers()); '
              'it("inherits the clock", () => { setTimeout(run, 100); }); });\n'
              'it("still uses a real clock", () => { setTimeout(run, 250); });\n'}, "fixed setTimeout(250ms)"),
            ({f"{UI}/a.test.ts": 'describe.each(["slow", "fast"])("%s clock", () => { beforeEach(() => vi.useFakeTimers()); '
              'it("inherits the clock", () => { setTimeout(run, 100); }); });\n'
              'describe("real clock", () => { it("uses real time", () => { setTimeout(run, 250); }); });\n'}, "fixed setTimeout(250ms)"),
            ({f"{UI}/a.test.ts": 'it("c", async () => { /* setTimeout(r, 500) */ run(); });\n'}, None),
            *(({f"{UI}/a.test.ts": f'it("a", () => {{ {line} setTimeout(run, 500); }});\n'},
               "fixed setTimeout(500ms)") for line in (
                "expect(text).toMatch(/doesn't/g);",
                r"expect(text).toMatch(/[/']/);",
                r"expect(text).toMatch(/\/'/);",
                r"expect(text).toMatch(/[\]/']/);",
                "return /`/.test(text);",
                "if (ready) /'/.test(text);\n",
                'const x = width / 2 + "/".length;',
                'const x = (a) / 2 + "/".length;',
                'const x = b[0] / 2 + "/".length;',
                'const x = c! / 2 + "/".length;',
                'const x = d++ / 2 + "/".length;',
            )),
        ):
            with self.subTest(files=files):
                result = run_check(files)
                if finding is None:
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                else:
                    self.assertEqual(result.returncode, 1, result.stderr)
                    self.assertIn(finding, result.stdout)

                    self.assertEqual(len(result.stdout.splitlines()), 1, result.stdout)

    def test_forbidden_artifacts_and_paid_api_urls_are_rejected(self):
        for files, finding in (
            ({"model.onnx": "fake"}, "forbidden tracked artifact (.onnx)"),
            ({"shots/pr.png": "fake"}, "forbidden tracked artifact (.png)"),
            ({"logs/run.log": "fake"}, "forbidden tracked artifact (.log)"),
            ({"caps/clip.webm": "fake"}, "forbidden tracked artifact (.webm)"),
            ({"crates/thalvi-app/icons/icon.png": "fake"}, None),
            ({"crates/thalvi-app/tests/goldens/plain-dark-done.png": "fake"}, None),
            ({"crates/thalvi-app/tests/shot.png": "fake"}, "forbidden tracked artifact (.png)"),
            ({".github/scripts/e2e/fixtures/dictation-feed.wav": "fake"}, None),
            ({"crates/a.rs": rust(f'let _ = "{OPENAI}/v1/audio";')}, "embeds a paid API URL"),
            ({"crates/a.rs": rust(f'let _ = "{ANTHROPIC}/v1/messages";')}, "embeds a paid API URL"),
            ({"crates/tests/helper.rs": f'fn h() {{ let _ = "{GRAPH}/v1/me"; }}\n'}, "live paid API URL"),
            ({".github/workflows/ci.yml": f"run: curl {LLAMA}/v1/chat\n"}, "live paid API URL"),
            ({".github/workflows/ci.yml": f"run: |\n  curl -H 'X-Test-Case: run #1' {OPENAI}/v1/models\n"}, "live paid API URL"),
            ({"crates/a.rs": rust(f'let _ = "{OPENAI}.evil.example/v1";')}, None),
            ({"crates/a.rs": rust(f'let _ = "{FAKE_HOST}/v1";')}, None),
            ({"crates/a.rs": rust('let _ = "http://127.0.0.1:8080/v1/audio";')}, None),
            ({"crates/a.rs": rust(f"// see {ANTHROPIC}/v1\nlet x = 1;")}, None),
            ({".github/workflows/ci.yml": f"# see {OPENAI}/docs\nrun: echo hi\n"}, None),
        ):
            with self.subTest(files=files):
                result = run_check(files)
                if finding is None:
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                else:
                    self.assertEqual(result.returncode, 1, result.stderr)
                    self.assertIn(finding, result.stdout)

    def test_a_paid_url_in_a_rust_test_is_reported_once(self):
        result = run_check({"crates/tests/x.rs": rust(f'let _ = "{OPENAI}/v1/audio";')})
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(result.stdout.count("crates/tests/x.rs:3:"), 1, result.stdout)

    def test_empty_tracked_files_are_rejected(self):
        for files, finding in (
            ({"STABLE_FEED,": ""}, "STABLE_FEED,:1: empty tracked file"),
            ({"desktop_cue,": ""}, "desktop_cue,:1: empty tracked file"),
            ({"README.md": ""}, "README.md:1: empty tracked file"),
            ({"a/b.txt": ""}, "a/b.txt:1: empty tracked file"),
            ({"README.md": "content\n"}, None),
            ({"a/b.txt": "content\n"}, None),
        ):
            with self.subTest(files=files):
                result = run_check(files)
                if finding is None:
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                else:
                    self.assertEqual(result.returncode, 1, result.stderr)
                    self.assertIn(finding, result.stdout)


if __name__ == "__main__":
    unittest.main()
