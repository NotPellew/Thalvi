#!/usr/bin/env python3
"""Check the fixture's Plain colours come from the app's palette sources, its build turns compiler
wrappers off so a cache cannot replay one version's object for the other, and its Windows stages hand over state."""

import importlib.util
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

E2E = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("update_fixture", E2E / "update-fixture.py")
update = importlib.util.module_from_spec(spec)
spec.loader.exec_module(update)


def write_css(path, background):
    path.write_text('#settings[data-look="plain"] {\n'
                     + f'  --bg: {background};\n'
                     + '  --surf: #ffffff;\n}\n', encoding="utf-8")


class PlainBackground(unittest.TestCase):
    def test_the_checkout_follows_changes_to_plain_css(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            script = root / ".github/scripts/e2e/update-fixture.py"
            source = root / "crates/thalvi-app/ui/src/look-plain.css"
            source.parent.mkdir(parents=True)
            with patch.object(update, "__file__", script):
                for light, dark in [("#e9eef4", "#14171d"), ("#ffffff", "#000000")]:
                    write_css(source, f"light-dark({light}, {dark})")
                    self.assertEqual(update.plain_background(update.palette_source()), [light, dark])

    def test_the_rig_follows_the_shared_palette_beside_the_driver(self):
        with tempfile.TemporaryDirectory() as scratch:
            home = Path(scratch)
            script = home / "update-fixture.py"
            write_css(home / "look-plain.css", "var(--palette-plain-background)")
            with patch.object(update, "__file__", script):
                for light, dark in [("#e7e8e9", "#141516"), ("#ffffff", "#202122")]:
                    palette = {"plain": {"dark": {"background": dark}, "light": {"background": light}}}
                    (home / "palette.json").write_text(json.dumps(palette), encoding="utf-8")
                    self.assertEqual(update.plain_background(update.palette_source()), [light, dark])


class BuildEnvironment(unittest.TestCase):
    """The fixture builds both packages without a compiler wrapper: a cache does not count the
    version Tauri's config sets as an input, so the second build would return the first's object."""

    def test_build_turns_compiler_wrappers_off(self):
        captured = {}

        def fake_stage(_what, _command, _seconds, **kwargs):
            captured.update(kwargs)

        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            app = root / "crates/thalvi-app"
            app.mkdir(parents=True)
            work = root / "work"
            work.mkdir()
            target = root / "target"
            bundle = "nsis" if update.WINDOWS else "appimage"
            suffix = "x64-setup.exe" if update.WINDOWS else "amd64.AppImage"
            package = target / "release/bundle" / bundle / f"Thalvi_1.0.0_{suffix}"
            package.parent.mkdir(parents=True)
            package.write_text("fake package", encoding="utf-8")
            wrappers = {
                "RUSTC_WRAPPER": "sccache",
                "RUSTC_WORKSPACE_WRAPPER": "sccache",
                "CARGO_BUILD_RUSTC_WRAPPER": "sccache",
                "CARGO_TARGET_DIR": str(target),
            }
            with patch.dict(os.environ, wrappers), patch.object(update, "stage", fake_stage):
                update.build(app, work, "http://feed", "public-key", "1.0.0")
            env = captured["env"]
            # Empty, not absent: only that also overrides a wrapper set in cargo config.
            for name in ("RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER"):
                self.assertEqual(env.get(name), "", name)


class WindowsStages(unittest.TestCase):
    def test_separate_stages_serve_what_was_built_and_signed_at_the_baked_address(self):
        feeds, served = [], {}

        def build(_app, work, feed, public_key, version):
            feeds.append(feed)
            package = work / version
            package.write_text(f"{version} for {public_key}", encoding="utf-8")
            return package

        def smoke(_what, command, _seconds):
            with update.urlopen(update.Request(f"{origin}/offer/success", method="POST"), timeout=5):
                pass
            with update.urlopen(feeds[0], timeout=5) as reply:
                offer = json.load(reply)["platforms"].popitem()[1]
            with update.urlopen(offer["url"], timeout=5) as reply:
                served.update(package=reply.read().decode(), signature=offer["signature"],
                              installer=Path(command[command.index("-Installer") + 1]).name)

        origin = f"http://127.0.0.1:{update.WINDOWS_FEED_PORT}"
        keys = iter([("secret-key", "public-key"), ("other-key", "unused")])
        with tempfile.TemporaryDirectory() as scratch, \
                patch.multiple(update, keys=lambda _app: next(keys), build=build, stage=smoke,
                               sign=lambda _app, key, package: f"{key} signed {package.name}",
                               end_windows_leftovers=lambda: None):
            work, out = Path(scratch) / "work", Path(scratch) / "out"
            for name in ("build-a", "build-b", "update"):
                update.windows_stage(name, work, out)
            self.assertEqual(feeds, [f"{origin}/latest.json"] * 2)
            self.assertEqual(served, {"package": f"{update.VERSION_B} for public-key",
                                      "signature": f"secret-key signed {update.VERSION_B}",
                                      "installer": update.VERSION_A})
            for file in [*work.iterdir(), *out.iterdir()]:
                text = file.read_text(encoding="utf-8")
                self.assertFalse("secret-key\"" in text or "other-key\"" in text, f"{file.name} kept a private key")


if __name__ == "__main__":
    unittest.main()
