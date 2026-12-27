#!/usr/bin/env python3
"""Exercise the settings and process-exit checks used by the upgrade fixture."""

import importlib.util
import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

E2E = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("upgrade_from_release", E2E / "upgrade-from-release.py")
upgrade = importlib.util.module_from_spec(spec)
spec.loader.exec_module(upgrade)


class UpgradeStop(unittest.TestCase):
    def test_only_listed_published_windows_releases_tolerate_a_timeout_after_engine_stop(self):
        for label, tag, windows, ack, log, exit_code, outcome, late_exit in [
            ("release", "desktop-v0.1.4", True, True, "Stopped.", None, "tolerated_timeout", None),
            ("release", "desktop-v0.1.4", True, True, "Stopped.", 0, "clean", None),
            ("release", "desktop-v0.1.4", True, True, "Stopped.", 1, None, None),
            ("release", "desktop-v0.1.4", True, True, "Stopped.", None, None, 81),
            ("release", "desktop-v0.1.4", True, True, "Stopped.", None, "clean", 0),
            ("release", "desktop-v0.1.4", True, False, "Stopped.", None, None, None),
            ("release", "desktop-v0.1.4", True, True, "  Stopped.", None, None, None),
            ("release", "desktop-v0.1.4", True, True, "", None, None, None),
            ("release", "desktop-v0.1.4", False, True, "Stopped.", None, None, None),
            ("release", "desktop-v0.1.5", True, True, "Stopped.", None, "tolerated_timeout", None),
            ("release", "desktop-v0.1.5", True, True, "Stopped.", 0, "clean", None),
            ("release", "desktop-v0.1.5", True, True, "", None, None, None),
            ("release", "desktop-v0.1.5", True, True, "  Stopped.", None, None, None),
            ("release", "desktop-v0.1.5", True, False, "Stopped.", None, None, None),
            ("release", "desktop-v0.1.5", False, True, "Stopped.", None, None, None),
            ("release", "desktop-v0.1.6", True, True, "Stopped.", None, None, None),
            ("current", None, True, True, "Stopped.", None, None, None),
            ("current", "desktop-v0.1.4", True, True, "Stopped.", None, None, None),
            ("current", "desktop-v0.1.5", True, True, "Stopped.", None, None, None),
            ("current", None, True, True, "Stopped.", 0, "clean", None),
        ]:
            with self.subTest(label=label, tag=tag, windows=windows, ack=ack, log=log, exit_code=exit_code, late_exit=late_exit), \
                    tempfile.TemporaryDirectory() as scratch, patch.object(upgrade, "WINDOWS", windows):
                desktop = object.__new__(upgrade.UpgradeDesktop)
                desktop.out = Path(scratch)
                app = desktop.app = Mock()
                app.poll.return_value = exit_code
                app.returncode = None
                app.kill.side_effect = lambda a=app, le=late_exit: setattr(a, "returncode", le)
                final_code = 1 if late_exit is None else late_exit
                app.wait.side_effect = ([subprocess.TimeoutExpired("thalvi-desktop", 10), final_code]
                                        if exit_code is None else [exit_code])
                desktop.cli = Mock(return_value={"ok": True} if ack else None)
                desktop.windows_stopped = Mock(return_value=True)
                (desktop.out / f"app-{label}.log").write_text(f"{log}\n", encoding="utf-8")
                if outcome is None:
                    with self.assertRaises(RuntimeError):
                        desktop.stop(label, tag)
                    self.assertIs(desktop.app, app, "the driver still owns the process for cleanup")
                else:
                    code = desktop.stop(label, tag)
                    self.assertEqual(code, int(outcome == "tolerated_timeout"))
                    self.assertIsNone(desktop.app)
                    if tag is not None:
                        receipt = json.loads((desktop.out / "release-exit.json").read_text(encoding="utf-8"))
                        self.assertEqual(receipt, {"tag": tag, "code": code, "outcome": outcome})
                    if windows:
                        desktop.windows_stopped.assert_called_once()
                if outcome == "tolerated_timeout" or late_exit is not None:
                    app.kill.assert_called_once()
                    self.assertEqual(app.wait.call_count, 2)
                else:
                    app.kill.assert_not_called()
                    self.assertEqual(app.wait.call_count, int(ack))
                self.assertTrue(all(call.kwargs == {"timeout": 10} for call in app.wait.call_args_list))
                desktop.cli.assert_called_once_with("quit")

    def test_an_app_that_stops_answering_says_whether_it_had_exited(self):
        for stage, exited, message in [
            ("start", 1, r"^The current app exited with code 1 before it answered settings get; see app-current\.log$"),
            ("quit", None, r"^The current app did not acknowledge quit$"),
            ("quit", 1, r"^The current app did not acknowledge quit and had exited with code 1; see app-current\.log$"),
        ]:
            with self.subTest(stage=stage, exited=exited), tempfile.TemporaryDirectory() as scratch, \
                    patch.object(upgrade.subprocess, "Popen") as popen:
                desktop = object.__new__(upgrade.UpgradeDesktop)
                desktop.out, desktop.launch, desktop.env = Path(scratch), "thalvi", {}
                app = desktop.app = popen.return_value
                app.poll.return_value = exited
                desktop.cli = Mock(return_value=None)
                desktop.get = Mock(return_value=None)
                with self.assertRaisesRegex(RuntimeError, message):
                    desktop.start("current") if stage == "start" else desktop.stop("current")
                app.wait.assert_not_called()


class RetiredReportedKeys(unittest.TestCase):
    def test_only_live_words_may_disappear_from_the_settings_report(self):
        current = {"microphone": "USB Mic", "wake": {"capture": {"threshold": 0.6}}}
        before = current | {"live_words": "overlay"}
        for release, after, removed, lost in [
            (before, current, {"live_words"}, []),
            (before, before, set(), []),
            (before, current | {"live_words": "field"}, set(), ["live_words='field', wanted 'overlay'"]),
            (current, current, set(), []),
            (before, {"wake": current["wake"]}, {"live_words"}, ["microphone"]),
            (before, current | {"wake": {"capture": {"threshold": 0.4}}},
             {"live_words"}, ["wake.capture.threshold=0.4, wanted 0.6"]),
        ]:
            with self.subTest(removed=removed, lost=lost):
                differences, retired = upgrade.compare_settings(release, after)
                self.assertEqual(set(retired), removed)
                self.assertEqual(differences, lost)

    def test_start_requires_the_original_file_bytes_including_retired_keys(self):
        on_disk = b'{"live_words":"field","microphone":"USB Mic"}\n'
        with tempfile.TemporaryDirectory() as scratch:
            before = Path(scratch) / "release-desktop.json"
            after = Path(scratch) / "desktop.json"
            before.write_bytes(on_disk)
            after.write_bytes(on_disk)
            upgrade.require_unchanged_config(before, after)
            for changed in (b'{"microphone":"USB Mic"}\n', b'{ "live_words":"field","microphone":"USB Mic"}\n'):
                with self.subTest(changed=changed):
                    after.write_bytes(changed)
                    with self.assertRaisesRegex(RuntimeError, r"changed desktop\.json on upgrade"):
                        upgrade.require_unchanged_config(before, after)

    def test_start_may_only_move_the_lists_and_every_entry_of_them(self):
        def config(**lists):
            return json.dumps({"look": "holo", "stt": {"learn_from_corrections": True, **lists}})

        rule = {"heard": "neon", "written": "Gemini", "app": "T3 Code"}
        record = {"id": "a", "created": 2, "changed": 2, "deleted": False}
        thalvi = record | {"kind": "word", "word": "Thalvi"}
        kubernetes = record | {"id": "b", "created": 1, "kind": "word", "word": "Kubernetes"}
        neon = record | {"id": "c", "kind": "replacement", **rule}
        name = record | {"id": "d", "kind": "app-name", "app": "T3 Code", "class": "t3-code"}
        lists = {"phrases": ["Kubernetes", "Thalvi"], "replacements": [rule]}
        moved = [thalvi, kubernetes, neon, name]
        for after_config, records, problem in [
            (config(), moved, None),
            (config(**lists), moved, r"changed desktop\.json on upgrade"),
            (config().replace("holo", "neon"), moved, r"changed desktop\.json on upgrade"),
            (config(), [thalvi, neon], "other phrases"),
            (config(), [thalvi | {"deleted": True}, kubernetes, neon], "other phrases"),
            (config(), [thalvi, kubernetes, neon | {"written": "Neon"}], "other replacements"),
        ]:
            with self.subTest(problem=problem, records=len(records)), tempfile.TemporaryDirectory() as scratch:
                before = Path(scratch) / "release-desktop.json"
                after = Path(scratch) / "desktop.json"
                before.write_text(config(**lists), encoding="utf-8")
                after.write_text(after_config, encoding="utf-8")
                (Path(scratch) / "words.json").write_text(json.dumps({"records": records}), encoding="utf-8")
                if problem is None:
                    upgrade.require_unchanged_config(before, after)
                    continue
                with self.assertRaisesRegex(RuntimeError, problem):
                    upgrade.require_unchanged_config(before, after)


if __name__ == "__main__":
    unittest.main()
