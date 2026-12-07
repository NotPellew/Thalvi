#!/usr/bin/env python3
"""Check the fixture reads the Plain look's colours from the app's own palette sources."""

import importlib.util
import json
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


if __name__ == "__main__":
    unittest.main()
