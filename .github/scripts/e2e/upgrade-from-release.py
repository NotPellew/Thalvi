#!/usr/bin/env python3
"""Start the current package on a profile the last published release wrote.

Regression tests: python3 .github/scripts/e2e/upgrade-from-release.test.py
"""

import argparse
import hashlib
import importlib.util
import json
import math
import os
import shutil
import subprocess
import tempfile
from copy import deepcopy
from pathlib import Path

E2E = Path(__file__).resolve().parent
ROOT = E2E.parents[2]
spec = importlib.util.spec_from_file_location("e2e_update_fixture", E2E / "update-fixture.py")
update = importlib.util.module_from_spec(spec)
spec.loader.exec_module(update)

WINDOWS = update.WINDOWS
REPO = os.environ.get("GH_REPO", "NotPellew/Thalvi")
ASSET = "*x64-setup.exe" if WINDOWS else "*amd64.AppImage"
FOLDER_MODEL = "thalvi-upgrade-model"
QUIT_WAIT = 10
# Published Windows releases that can stay alive after their engine logs `Stopped.`.
# Add a release by hand with its reason; `current` and later releases must exit within QUIT_WAIT.
IMMUTABLE_RELEASES = {
    "desktop-v0.1.4": "#923: stayed alive after its engine logged `Stopped.`",
    "desktop-v0.1.5": "#1157: stayed alive after its engine logged `Stopped.` in 2 of 68 runs",
}

# The published release reports live_words even when desktop.json elides the default.
RETIRED_SETTINGS = {
    "live_words": "#984: live dictation now stays in the overlay",
}

# Values the latest published release can store. Settings needs a real folder to save a folder model.
SETTINGS = {
    "wake": {
        "capture": {"model": "hey_jarvis", "threshold": 0.6},
        "enabled": False,
    },
    "cues": {"wake": False, "provisional": False, "cancelled": True, "accepted": False, "error": True},
    "ending_pause": {"paste": 0.5, "submit": 3.0, "task": 1.5},
    "capture_limits": {"idle": 120, "max": 900},
    "endings": {
        "finish dictation": "paste", "scratch that": "scratch", "write it out": "write",
        "forget it": "cancel", "paste it": "paste", "send it": "submit", "do it": "task",
    },
    "stt": {
        "entries": [
            {"kind": "on_device", "id": "dev", "name": "On this computer", "active": False,
             "model": "parakeet_tdt_v3"},
            {"kind": "on_device", "id": "folder", "name": "My model", "active": False, "model": None},
            {"kind": "on_device", "id": "whisper", "name": "Whisper", "active": False,
             "model": "whisper_turbo_vulkan"},
            {"kind": "realtime", "id": "rt", "name": "Realtime", "active": False,
             "address": "ws://127.0.0.1:9/v1/realtime", "model": "rt-model", "api_key": "rt-key"},
            {"kind": "open_ai", "id": "chat", "name": "Chat audio", "active": True,
             "address": "http://127.0.0.1:9/v1", "model": "audio-model", "api_key": "oa-key",
             "request": "chat", "language": "de"},
            {"kind": "open_ai", "id": "tx", "name": "Transcriptions", "active": False,
             "address": "http://127.0.0.1:9/v1", "model": "whisper-1", "api_key": "",
             "request": "transcriptions", "language": ""},
        ],
        "phrases": ["Thalvi", "Kubernetes"],
        "replacements": [{"heard": "get hub", "written": "GitHub"}],
        "learn_from_corrections": True,
    },
    "apps": {
        "browser": {"classes": ["firefox"], "executables": [], "input_keys": []},
        "editor": {"classes": ["code"], "executables": ["code.exe"], "input_keys": ["ctrl", "shift", "p"]},
    },
    "scripts": [
        {"phrase": "open docs", "action": "open_url", "destination": "https://docs.example.com/", "label": "Docs"},
        {"phrase": "go to editor", "action": "focus_app", "destination": "editor", "label": "go to editor"},
    ],
    "overlay": {"show": False, "draft": False},
    "microphone": "USB Mic",
    "look": "holo",
    "update_channel": "development",
    "recordings": {"metrics": True, "text": True, "audio": True},
    "history": {"enabled": False, "limit": 50},
    "start_at_login": True,
    "show_in_menu": True,
    "keys": [
        {"action": "dictate", "mode": "hold", "key": "F8"},
        {"action": "dictate", "mode": "toggle", "key": "F9"},
        {"action": "write", "mode": "start", "key": "F10"},
        {"action": "write", "mode": "stop", "key": "F11"},
    ],
    "writing": {
        "url": "http://127.0.0.1:9/v1", "model": "writer", "api_key": "w-key", "local": True,
        "chat_build": "cpu", "prompt": "Write it well.",
        "openings": [{"phrase": "email", "prompt": "Write an email."}],
        "apps": [{"app": "thunderbird", "title": "Compose", "prompt": "Mail tone."},
                 {"app": "code", "prompt": "Code comments."}],
        "clean_dictation": True, "numbers_as_digits": False,
    },
}

def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8")


def sha256(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def differences(actual, expected, at=""):
    """Keys of `expected` that `actual` lost or changed, with their paths."""
    if isinstance(expected, dict):
        require(isinstance(actual, dict), f"{at} became {actual!r}")
        found = []
        for key, value in expected.items():
            where = f"{at}.{key}" if at else key
            if key not in actual:
                found.append(where)
            else:
                found.extend(differences(actual[key], value, where))
        return found
    if isinstance(expected, list):
        require(isinstance(actual, list) and len(actual) == len(expected),
                f"{at} became {actual!r}")
        return [item for index, (got, want) in enumerate(zip(actual, expected, strict=False))
                for item in differences(got, want, f"{at}[{index}]")]
    if isinstance(expected, float) and isinstance(actual, (int, float)):
        return [] if math.isclose(actual, expected, abs_tol=1e-5) else [f"{at}={actual!r}, wanted {expected!r}"]
    return [] if actual == expected else [f"{at}={actual!r}, wanted {expected!r}"]


def compare_settings(before, after):
    """Compare the reports, allowing only known retired keys to disappear."""
    retired = {key: source for key, source in RETIRED_SETTINGS.items() if key in before and key not in after}
    expected = {key: value for key, value in before.items() if key not in retired}
    return differences(after, expected), retired


def moved_lists(config, words):
    """Takes the lists out of the config, after checking that words.json has every entry in order."""
    lists = {name: config["stt"].pop(name) for name in ("phrases", "replacements") if name in config["stt"]}
    if not lists:
        return False
    live = sorted((record for record in json.loads(words.read_bytes())["records"] if not record["deleted"]),
                  key=lambda record: (record["created"], record["id"]))
    fields = ("heard", "written", "app")
    moved = {
        "phrases": [record["word"] for record in live if record["kind"] == "word"],
        "replacements": [{field: record[field] for field in fields if field in record}
                         for record in live if record["kind"] == "replacement"],
    }
    for name, entries in moved.items():
        require(entries == lists.get(name, []), f"words.json holds other {name} than desktop.json did: {entries}")
    return True


def require_only_keys_moved(before, after):
    """Whether the API keys moved to the credential store; else only the lists may leave the file.

    Windows always has a store. The Linux rig may have none, and then the rest of the file stays.
    """
    expected = json.loads(before.read_text(encoding="utf-8"))
    actual = json.loads(after.read_text(encoding="utf-8"))
    same = actual == expected if moved_lists(expected, after.parent / "words.json") else before.read_bytes() == after.read_bytes()
    if not WINDOWS and same:
        return False
    for holder in [*expected["stt"]["entries"], expected["writing"]]:
        if holder.get("api_key"):
            del holder["api_key"]
            holder["key"] = "keyring"
    require(actual == expected,
            "The current package changed more than the API keys in desktop.json on upgrade")
    return True


def subset(actual, expected):
    """The form shows keys as booleans or adds defaults; compare only what was set."""
    if isinstance(expected, dict):
        if not isinstance(actual, dict):
            return False
        return all(
            actual.get("has_key") == bool(value) if key == "api_key"
            else key in actual and subset(actual[key], value)
            for key, value in expected.items()
        )
    if isinstance(expected, list):
        return (isinstance(actual, list) and len(actual) == len(expected)
                and all(subset(got, value) for got, value in zip(actual, expected, strict=False)))
    if isinstance(expected, float):
        return isinstance(actual, (int, float)) and math.isclose(actual, expected, abs_tol=1e-5)
    return actual == expected


class UpgradeDesktop(update.Desktop):
    def __init__(self, package, out):
        # The release writes its own file: a first start makes the defaults, then Settings saves.
        super().__init__(package, out, "", seed=False)

    def start(self, label):
        path = self.out / f"app-{label}.log"
        with path.open("wb") as log:
            self.app = subprocess.Popen([self.launch], stdout=log, stderr=subprocess.STDOUT, env=self.env)

        def answered():
            code = self.app.poll()
            require(code is None, f"The {label} app exited with code {code} before it answered settings get; see {path.name}")
            return self.get()

        update.wait_for(f"{label} to answer settings get", answered)

    def get(self):
        reply = self.reply("settings", "get")
        return reply["settings"] if reply and reply.get("ok") else None

    def stop(self, label, release_tag=None):
        app = self.app
        if not self.cli("quit"):
            exited = app.poll()
            raise RuntimeError(f"The {label} app did not acknowledge quit" + (
                "" if exited is None else f" and had exited with code {exited}; see app-{label}.log"))
        forced = False
        try:
            code = app.wait(timeout=QUIT_WAIT)
        except subprocess.TimeoutExpired as error:
            log = self.out / f"app-{label}.log"
            if not (WINDOWS and label == "release" and release_tag in IMMUTABLE_RELEASES
                    and app.poll() is None and log.is_file()
                    and "Stopped." in log.read_text(encoding="utf-8", errors="replace").splitlines()):
                raise RuntimeError(f"The {label} app did not exit within {QUIT_WAIT} s of quit") from error
            app.kill()
            # Windows kill sets returncode itself if the process exited before termination.
            forced = app.returncode is None
            code = app.wait(timeout=QUIT_WAIT)
            if forced:
                print(f"The published {release_tag} engine stopped, but its process needed to be terminated", flush=True)
        require(forced or code == 0, f"The {label} app exited with code {code}")
        if WINDOWS:
            # The installer needs the process and its single-instance lock to be gone.
            update.wait_for("the Windows Thalvi process to exit", self.windows_stopped, 30)
        self.app = None
        if release_tag is not None:
            write_json(self.out / "release-exit.json", {
                "tag": release_tag, "code": code, "outcome": "tolerated_timeout" if forced else "clean",
            })
        return code

    def swap(self, package):
        if WINDOWS:
            installer = subprocess.run([package, "/S"], timeout=180, check=False)
            require(installer.returncode == 0, f"The current installer exited with {installer.returncode}")
            return
        home = Path.home()
        image = home / "next.AppImage"
        shutil.copy2(package, image)
        image.chmod(0o755)
        folder = home / "next"
        folder.mkdir(exist_ok=True)
        subprocess.run([image, "--appimage-extract"], cwd=folder, stdout=subprocess.DEVNULL, check=True)
        self.launch = image
        self.exe = folder / "squashfs-root/AppRun"


def drive(old, current, out, tag=""):
    model = Path(tempfile.gettempdir()) / FOLDER_MODEL / "mine"
    model.mkdir(parents=True, exist_ok=True)
    for name in ("encoder.int8.onnx", "decoder.int8.onnx", "joiner.int8.onnx", "tokens.txt"):
        (model / name).write_bytes(b"")
    settings = deepcopy(SETTINGS)
    settings["stt"]["entries"][1]["model"] = str(model)

    desktop = UpgradeDesktop(old, out)
    try:
        desktop.start("release")
        for key, value in settings.items():
            # The Windows installer owns the app-menu entry, so the app refuses this switch there.
            if WINDOWS and key == "show_in_menu":
                continue
            require(desktop.cli("settings", "set", "-", change={key: value}),
                    f"The published release refused {key}: {desktop.reply('settings', 'set', '-', change={key: value})}")
            got = desktop.get() or {}
            require(subset(got, {key: value}),
                    f"The published release did not save {key}: {json.dumps(got.get(key))}")
        before = desktop.get()
        write_json(out / "release-settings.json", before)
        shutil.copy2(desktop.config, out / "release-desktop.json")
        desktop.stop("release", tag)

        desktop.swap(current)
        desktop.start("current")
        after = desktop.get()
        write_json(out / "current-settings.json", after)
        lost, retired = compare_settings(before, after)
        require(not lost, "The current package lost settings the release wrote: " + ", ".join(lost))
        keys_moved = require_only_keys_moved(out / "release-desktop.json", desktop.config)
        receipt = {
            "extra_keys_in_current": sorted(set(after) - set(before)),
            "cleanup": {},
            "retired_settings": retired,
            "settings_kept": not lost,
            "keys_moved": keys_moved,
        }
        # The current package must quit cleanly within the same budget before this reports success.
        receipt["current_exit_code"] = desktop.stop("current")
        write_json(out / "upgrade-receipt.json", receipt)
        write_json(out / "last-app-exit.json", {"code": receipt["current_exit_code"]})
        print("upgrade from release passed", flush=True)
    finally:
        app, desktop.app = desktop.app, None
        if app is not None:
            if app.poll() is None:
                app.kill()
            code = app.wait(timeout=QUIT_WAIT)
            write_json(out / "last-app-exit.json", {"code": code})


def copy_evidence(run, out):
    for path in (run / "out").iterdir():
        if path.is_file() and path.suffix in {".json", ".jsonl", ".log", ".txt"}:
            shutil.copy2(path, out / path.name)


def suite(out, current):
    out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="thalvi-upgrade-", dir=None if WINDOWS else "/var/tmp") as scratch:
        work = Path(scratch)
        tag = subprocess.check_output(["gh", "api", f"repos/{REPO}/releases/latest", "--jq", ".tag_name"],
                                      text=True).strip()
        require(tag.startswith("desktop-v"), f"releases/latest named {tag!r}")
        subprocess.run(["gh", "release", "download", tag, "--repo", REPO, "--pattern", ASSET,
                        "--dir", str(work)], check=True)
        releases = list(work.glob(ASSET))
        require(len(releases) == 1, f"Expected one {ASSET} in {tag}, found {len(releases)}")
        old = releases[0]
        write_json(out / "packages.json", {
            "release": tag, "old_asset": old.name, "old_sha256": sha256(old),
            "current_package": current.name, "current_sha256": sha256(current),
        })
        if WINDOWS:
            drive(old.resolve(), current.resolve(), out, tag)
            return
        rig = ROOT / ".agents/skills/verify-thalvi/scripts/thalvi-desktop-rig"
        env = os.environ | {"THALVI_RIG_BASE": str(work / "rig")}
        # Saving the Development channel can start a live self-update during the settings round trip.
        run_path = subprocess.check_output([rig, "up", "--gnome", "--software", "--offline", "--size", "1280x800"],
                                           env=env, text=True)
        run = Path(next(line.removeprefix("RUN_DIR=") for line in run_path.splitlines()
                        if line.startswith("RUN_DIR=")))
        try:
            shutil.copy2(old, run / "home/release.AppImage")
            shutil.copy2(current, run / "home/current.AppImage")
            (run / "home/release.AppImage").chmod(0o755)
            (run / "home/current.AppImage").chmod(0o755)
            e2e = run / "home/e2e"
            e2e.mkdir()
            for name in ("upgrade-from-release.py", "update-fixture.py"):
                shutil.copy2(E2E / name, e2e / name)
            subprocess.run([rig, "sh", run, "/usr/bin/python3", "/home/rig/e2e/upgrade-from-release.py",
                            "drive", "/home/rig/release.AppImage", "/home/rig/current.AppImage", "/tmp/out", tag],
                           env=env, check=True)
        finally:
            try:
                copy_evidence(run, out)
            finally:
                subprocess.run([rig, "down", run], env=env, check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    all_suite = commands.add_parser("suite")
    all_suite.add_argument("out", type=Path)
    all_suite.add_argument("current", type=Path)
    installed = commands.add_parser("drive")
    installed.add_argument("old", type=Path)
    installed.add_argument("current", type=Path)
    installed.add_argument("out", type=Path)
    installed.add_argument("tag", nargs="?", default="",
                           help="the release tag `old` was downloaded from; scopes the quit tolerance")
    args = parser.parse_args()
    if args.command == "suite":
        suite(args.out.resolve(), args.current.resolve())
    else:
        drive(args.old, args.current, args.out, args.tag)


if __name__ == "__main__":
    main()
