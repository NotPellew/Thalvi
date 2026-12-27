#!/usr/bin/env python3
"""Build, serve and exercise signed fixture updates on a private desktop."""

import argparse
import csv
import faulthandler
import hashlib
import json
import os
import re
import shutil
import signal
import subprocess
import tempfile
import time
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Thread, Timer
from urllib.request import Request, urlopen

WINDOWS = os.name == "nt"
VERSION_A = "91.0.0"
VERSION_B = "91.0.1"
LOOK = "holo"
ACCENT = "#6bf8ff"
# Plain, the default look, draws no accent on the App page; its background follows the system light or dark scheme,
# and other looks show a few of these pixels too, so it must fill much of the window.
PLAIN_PIXELS = 100_000
# Both Windows builds bake in this feed address and a later step serves it, so it cannot be a port picked at run
# time; it is below Windows' ephemeral range, so no outgoing connection takes it in between.
WINDOWS_FEED_PORT = 47391
PALETTE_SOURCES = (Path("palette.json"), Path("src/look-plain.css"))
HEX_COLOR = re.compile(r"#[0-9a-fA-F]{6}")


def palette_source():
    """Find the shared palette or Plain stylesheet, either in the checkout or copied into the rig."""
    here = Path(__file__).resolve().parent
    sources = [here / source.name for source in PALETTE_SOURCES]
    if len(here.parents) > 2:
        ui = here.parents[2] / "crates/thalvi-app/ui"
        sources.extend(ui / source for source in PALETTE_SOURCES)
    for source in sources:
        if source.is_file():
            return source
    raise RuntimeError(f"No Plain palette found beside {here} or in the app checkout")


def plain_background(source):
    """Read the Plain Settings background for the light and dark schemes."""
    text = source.read_text(encoding="utf-8")
    if source.name == "palette.json":
        plain = json.loads(text)["plain"]
        colours = [plain[scheme]["background"] for scheme in ("light", "dark")]
    else:
        declaration = re.search(r"^\s*--bg\s*:\s*([^;]+);", text, re.MULTILINE)
        colours = re.findall(r"#[0-9a-fA-F]+", declaration[1]) if declaration else []
    require(len(colours) == 2 and all(HEX_COLOR.fullmatch(colour) for colour in colours),
            f"Expected Plain's light and dark background colors in {source}")
    return colours


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8")


def sha256(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def wait_for(description, read, seconds=60):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        value = read()
        if value:
            return value
        time.sleep(0.25)
    raise RuntimeError(f"Timed out waiting for {description}")


def stage(what, command, seconds, **kwargs):
    """Runs one stage and kills its whole process tree when it overruns: an installer or app left
    running keeps the CI step's output open, and the runner then loses the step's log."""
    print(f"STAGE {what}", flush=True)
    started = time.monotonic()
    process = subprocess.Popen(command, start_new_session=not WINDOWS, **kwargs)
    try:
        code = process.wait(timeout=seconds)
    except subprocess.TimeoutExpired:
        if WINDOWS:
            subprocess.run(["taskkill", "/T", "/F", "/PID", str(process.pid)], check=False)
        else:
            os.killpg(process.pid, signal.SIGKILL)
        process.wait()
        raise RuntimeError(f"{what} did not finish within {seconds} s, so its processes were killed") from None
    require(code == 0, f"{what} failed with exit code {code}")
    print(f"STAGE {what} took {time.monotonic() - started:.0f} s", flush=True)


# Programs the Windows suite starts that can outlive it; one left running keeps the step's output open.
WINDOWS_LEFTOVERS = ("thalvi-desktop.exe", "whisper-server.exe", "Thalvi*")


def end_windows_leftovers():
    for image in WINDOWS_LEFTOVERS:
        subprocess.run(["taskkill", "/F", "/T", "/IM", image], check=False)


def watchdog(seconds):
    """Ends the suite when it overruns: prints where every thread is, then ends what it started."""
    def overrun():
        print(f"The suite did not finish within {seconds} s. Threads:", flush=True)
        faulthandler.dump_traceback(all_threads=True)
        end_windows_leftovers()
        os._exit(1)
    timer = Timer(seconds, overrun)
    timer.daemon = True
    timer.start()
    return timer


def tauri(app, *args, **kwargs):
    cli = app / "ui/node_modules/@tauri-apps/cli/tauri.js"
    return subprocess.run(["node", cli, *args], cwd=app, **kwargs)


def keys(app):
    result = tauri(app, "signer", "generate", "--ci", capture_output=True, text=True)
    require(result.returncode == 0, "Could not generate a fixture signing key")
    lines = result.stdout.splitlines()
    private = next(index for index, line in enumerate(lines) if line.startswith("Private:"))
    public = next(index for index, line in enumerate(lines) if line.startswith("Public:"))
    return lines[private + 1].strip(), lines[public + 1].strip()


def sign(app, key, package):
    env = os.environ | {"TAURI_SIGNING_PRIVATE_KEY": key, "TAURI_SIGNING_PRIVATE_KEY_PASSWORD": ""}
    env.pop("TAURI_SIGNING_PRIVATE_KEY_PATH", None)
    result = tauri(app, "signer", "sign", "--app-version", VERSION_B, package, env=env, capture_output=True)
    require(result.returncode == 0, f"Could not sign {package.name} with the fixture key")
    return package.with_suffix(package.suffix + ".sig").read_text(encoding="utf-8").strip()


def build(app, work, feed, public_key, version):
    bundle = "nsis" if WINDOWS else "appimage"
    target = Path(os.environ.get("CARGO_TARGET_DIR", app.parent.parent / "target")).resolve()
    env = os.environ | {"CARGO_TARGET_DIR": str(target), "THALVI_UPDATE_FIXTURE_FEED": feed}
    for name in ("TAURI_SIGNING_PRIVATE_KEY", "TAURI_SIGNING_PRIVATE_KEY_PATH", "TAURI_SIGNING_PRIVATE_KEY_PASSWORD"):
        env.pop(name, None)
    # A compiler cache does not count the version Tauri's config sets as an input, so the second
    # build would return the first one's object. Empty, not unset: cargo then ignores the wrappers
    # of its config files and CARGO_BUILD_* too.
    env["RUSTC_WRAPPER"] = env["RUSTC_WORKSPACE_WRAPPER"] = ""
    config = work / "tauri.fixture.json"
    write_json(config, {"version": version, "plugins": {"updater": {
        "pubkey": public_key, "dangerousInsecureTransportProtocol": True,
    }}})
    extra = []
    if WINDOWS:
        extra = ["--config", "tauri.webgpu.windows.json"]
    else:
        env["LD_LIBRARY_PATH"] = str(target / "release")
        env["LINUXDEPLOY_EXCLUDED_LIBRARIES"] = "libvulkan.so*"
    stage(f"build package {version}", ["node", app / "ui/node_modules/@tauri-apps/cli/tauri.js", "build", "--ci",
          "--bundles", bundle, "--features", "update-fixture", "--config", config, *extra, "--", "--locked"],
          900, cwd=app, env=env)
    suffix = "x64-setup.exe" if WINDOWS else "amd64.AppImage"
    name = f"Thalvi_{version}_{suffix}"
    return Path(shutil.copy2(target / "release/bundle" / bundle / name, work / name))


class Feed(BaseHTTPRequestHandler):
    def reply(self, code, length=0, content_type="application/octet-stream"):
        self.send_response(code)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(length))
        self.end_headers()

    def do_GET(self):
        if self.path == "/latest.json":
            case = self.server.offer
            offer = self.server.offers.get(case)
            if offer is None:
                self.reply(204)
                return
            platform = "windows-x86_64" if WINDOWS else "linux-x86_64"
            data = json.dumps({"version": VERSION_B, "platforms": {platform: {
                "url": f"{self.server.origin}/package/{case}", "signature": offer[1],
            }}}).encode()
            self.reply(200, len(data), "application/json")
            self.wfile.write(data)
        elif self.path.startswith("/package/") and self.path[9:] in self.server.offers:
            package, _ = self.server.offers[self.path[9:]]
            self.reply(200, package.stat().st_size)
            with package.open("rb") as file:
                shutil.copyfileobj(file, self.wfile)
        else:
            self.reply(404)

    def do_POST(self):
        case = self.path.removeprefix("/offer/")
        if case == "empty" or case in self.server.offers:
            self.server.offer = case
            self.reply(204)
        else:
            self.reply(404)


@contextmanager
def loopback(port=0):
    with ThreadingHTTPServer(("127.0.0.1", port), Feed) as server:
        server.origin = f"http://127.0.0.1:{server.server_port}"
        server.offers = {}
        server.offer = "empty"
        worker = Thread(target=server.serve_forever)
        worker.start()
        try:
            yield server
        finally:
            server.shutdown()
            worker.join()


def run_linux(root, work, package, out, origin):
    rig = root / ".agents/skills/verify-thalvi/scripts/thalvi-desktop-rig"
    env = os.environ | {"THALVI_RIG_BASE": str(work / "rig")}
    output = subprocess.check_output([rig, "up", "--gnome", "--software", "--size", "1280x800"], env=env, text=True)
    run = Path(next(line.removeprefix("RUN_DIR=") for line in output.splitlines() if line.startswith("RUN_DIR=")))
    try:
        shutil.copy2(package, run / "home/Thalvi.AppImage")
        shutil.copy2(__file__, run / "home/update-fixture.py")
        source = palette_source()
        shutil.copy2(source, run / "home" / source.name)
        subprocess.run([rig, "sh", run, "/usr/bin/python3", "/home/rig/update-fixture.py", "drive",
                        "/home/rig/Thalvi.AppImage", "/tmp/out", origin], env=env, check=True)
    finally:
        try:
            for path in (run / "out").iterdir():
                if path.is_file() and path.suffix in {".json", ".jsonl", ".log", ".png"}:
                    shutil.copy2(path, out / path.name)
        finally:
            subprocess.run([rig, "down", run], env=env, check=True)


def fixture_keys(app):
    secret, public = keys(app)
    other, _ = keys(app)
    return {"secret": secret, "other": other, "public": public}


def signed_offers(app, work, out, signing, a, b):
    """Signs what the feed offers in each case and records the packages in the evidence."""
    invalid = work / "invalid-package"
    invalid.write_bytes(b"This signed update payload is not an installer.\n")
    offers = {
        "signature": (b, sign(app, signing["other"], b)),
        "install": (invalid, sign(app, signing["secret"], invalid)),
        "success": (b, sign(app, signing["secret"], b)),
    }
    write_json(out / "packages.json", {
        "a": {"file": a.name, "version": VERSION_A, "sha256": sha256(a)},
        "b": {"file": b.name, "version": VERSION_B, "sha256": sha256(b)},
        "invalid_sha256": sha256(invalid),
    })
    return offers


def windows_stage(name, work, out):
    """One stage of the Windows suite. Each is its own CI step, so a runner that freezes and loses its log
    still shows which stage it was in. The stages share `work`, which is never uploaded."""
    app = Path(__file__).resolve().parents[3] / "crates/thalvi-app"
    work.mkdir(parents=True, exist_ok=True)
    out.mkdir(parents=True, exist_ok=True)
    origin = f"http://127.0.0.1:{WINDOWS_FEED_PORT}"
    feed = f"{origin}/latest.json"
    signing_file = work / "signing.json"
    built_a = work / "built-a.json"
    offers_file = work / "offers.json"
    # A minute over the stage's own limit, so that limit reports first. The last stage starts about 16 minutes into
    # the 30-minute job, so its limit is short enough to fire before the job's.
    timer = watchdog((600 if name == "update" else 900) + 60)
    try:
        if name == "build-a":
            signing = fixture_keys(app)
            write_json(signing_file, signing)
            write_json(built_a, str(build(app, work, feed, signing["public"], VERSION_A)))
        elif name == "build-b":
            signing = json.loads(signing_file.read_text(encoding="utf-8"))
            a = Path(json.loads(built_a.read_text(encoding="utf-8")))
            b = build(app, work, feed, signing["public"], VERSION_B)
            offers = signed_offers(app, work, out, signing, a, b)
            signing_file.unlink()
            write_json(offers_file, {case: [str(package), signature] for case, (package, signature) in offers.items()})
        else:
            a = json.loads(built_a.read_text(encoding="utf-8"))
            offers = json.loads(offers_file.read_text(encoding="utf-8"))
            with loopback(WINDOWS_FEED_PORT) as server:
                server.offers = {case: (Path(package), signature) for case, (package, signature) in offers.items()}
                root = app.parent.parent
                stage("the Windows smoke and update check", ["pwsh", "-NoProfile", "-File",
                      root / ".github/scripts/windows-smoke.ps1", "-Installer", a, "-OutDir", out,
                      "-UpdateFeed", origin, "-ExpectedInstaller", f"Thalvi-{VERSION_B}-installer.exe"], 600)
    finally:
        timer.cancel()
        end_windows_leftovers()


def suite(out):
    """The whole Linux suite; Windows runs it as separate stages."""
    root = Path(__file__).resolve().parents[3]
    app = root / "crates/thalvi-app"
    out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="thalvi-update-", dir="/var/tmp") as scratch, loopback() as server:
        work = Path(scratch)
        signing = fixture_keys(app)
        feed = f"{server.origin}/latest.json"
        a = build(app, work, feed, signing["public"], VERSION_A)
        b = build(app, work, feed, signing["public"], VERSION_B)
        server.offers = signed_offers(app, work, out, signing, a, b)
        del signing
        run_linux(root, work, a, out, server.origin)
        receipt = json.loads((out / "update-receipt.json").read_text(encoding="utf-8"))
        require(receipt["success"]["installed_sha256"] == sha256(b),
                "The updated AppImage does not match package B")


class Desktop:
    def __init__(self, package, out, origin, seed=True):
        self.out = out
        self.origin = origin
        self.env = os.environ.copy()
        self.app = None
        if WINDOWS:
            self.exe = Path(os.environ["LOCALAPPDATA"]) / "Programs/Thalvi/thalvi-desktop.exe"
            self.config = Path(os.environ["APPDATA"]) / "thalvi/desktop.json"
            self.metrics = Path(os.environ["LOCALAPPDATA"]) / "thalvi/recordings/metrics.jsonl"
            require(not self.exe.exists() and not self.config.exists(), "The fixture needs a fresh Windows test account")
            installer = subprocess.run([package, "/S"], timeout=120)
            write_json(out / "initial-installer.json", {"version": VERSION_A, "exit_code": installer.returncode})
            installer.check_returncode()
            self.launch = self.exe
        else:
            self.launch = package
            self.config = Path.home() / ".config/thalvi/desktop.json"
            self.metrics = Path.home() / ".local/share/thalvi/recordings/metrics.jsonl"
            self.env.update(APPIMAGE_EXTRACT_AND_RUN="1", TMPDIR=str(Path.home() / "tmp"))
            Path(self.env["TMPDIR"]).mkdir()
            extracted = Path.home() / "control"
            extracted.mkdir()
            subprocess.run([package, "--appimage-extract"], cwd=extracted, stdout=subprocess.DEVNULL, check=True)
            self.exe = extracted / "squashfs-root/AppRun"
        self.config.parent.mkdir(parents=True, exist_ok=True)
        if seed:
            write_json(self.config, {"wake": {"enabled": False}, "recordings": {"metrics": True}, "stt": {"entries": [
                {"kind": "realtime", "id": "fixture", "name": "Update fixture", "active": True,
                 "address": "ws://127.0.0.1:9", "model": "unused"},
            ]}})

    def publish(self, case):
        with urlopen(Request(f"{self.origin}/offer/{case}", method="POST"), timeout=5) as reply:
            require(reply.status == 204, f"Could not publish {case} fixture")

    def start(self, case):
        self.publish(case)
        with (self.out / f"{case}.log").open("wb") as log:
            self.app = subprocess.Popen([self.launch], stdout=log, stderr=subprocess.STDOUT, env=self.env)
        wait_for(f"{case} app to answer settings get", lambda: self.cli("settings", "get"))

    def cli(self, *args, change=None):
        response = self.reply(*args, change=change)
        return response if response and response.get("ok") else None

    def reply(self, *args, change=None):
        try:
            reply = subprocess.run([self.exe, *args], input=None if change is None else json.dumps(change),
                                   capture_output=True, encoding="utf-8", timeout=15, env=self.env)
        except (PermissionError, subprocess.TimeoutExpired):
            return None
        for line in reversed(reply.stdout.splitlines()):
            if line.startswith("{"):
                return json.loads(line)
        return None

    def save(self, change):
        require(self.cli("settings", "set", "-", change=change), f"Could not save {change}")

    def stop(self):
        if self.cli("quit"):
            wait_for("the current Thalvi to stop", lambda: self.cli("settings", "get") is None)
        app, self.app = self.app, None
        try:
            code = app.wait(timeout=10)
            require(code == 0, f"The original Thalvi process exited with {code}")
        finally:
            if app.poll() is None:
                app.kill()
                app.wait()
        if WINDOWS:
            # A relaunched process can still own Tauri's single-instance lock after IPC closes.
            wait_for("the Windows Thalvi process to exit", self.windows_stopped, 30)
        return code

    def windows_stopped(self):
        listing = subprocess.check_output(["tasklist.exe", "/FI", f"IMAGENAME eq {self.exe.name}",
                                           "/FO", "CSV", "/NH"], text=True, timeout=10)
        return all(row[0].casefold() != self.exe.name.casefold() for row in csv.reader(listing.splitlines()) if row)

    def metric(self, step, outcome, current):
        try:
            lines = self.metrics.read_text(encoding="utf-8").splitlines()
        except FileNotFoundError:
            return None
        for line in lines:
            try:
                event = json.loads(line)
            except json.JSONDecodeError:
                continue
            if (event.get("event"), event.get("step"), event.get("outcome"), event.get("current"), event.get("version")) == (
                "desktop_update", step, outcome, current, VERSION_B,
            ):
                return event
        return None

    def screenshot(self, name, colors, least=12):
        from PIL import Image, ImageGrab

        require(self.cli("show", "app"), "Could not open the App page in Settings")
        path = self.out / f"{name}.png"
        expected = [tuple(bytes.fromhex(color[1:])) for color in colors]

        def rendered():
            if WINDOWS:
                ImageGrab.grab().save(path)
            else:
                subprocess.run(["/tmp/thalvi-gnome-rig.py", "shot", path], stdout=subprocess.DEVNULL, check=True)
            with Image.open(path) as shot:
                counts = {color: count for count, color in shot.convert("RGB").getcolors(shot.width * shot.height)}
            return any(counts.get(color, 0) >= least for color in expected)

        wait_for(f"{name} Settings pixels in one of {', '.join(colors)}", rendered, 30)

    def stored(self):
        return json.loads(self.config.read_text(encoding="utf-8"))

    def setting_intact(self):
        require(self.stored().get("look") == LOOK, f"The saved look changed: {self.stored().get('look')}")
        live = self.cli("settings", "get")
        require(live and live["settings"]["look"] == LOOK, "The running app lost the look")


def drive(package, out, origin):
    plain = plain_background(palette_source())
    desktop = Desktop(package, out, origin)
    receipt = {}
    try:
        desktop.start("empty")
        desktop.screenshot("before-default", plain, PLAIN_PIXELS)
        desktop.save({"look": LOOK})
        desktop.setting_intact()
        desktop.screenshot("before-look", [ACCENT])
        receipt["prepare_exit_code"] = desktop.stop()
        baseline = sha256(desktop.config)
        for case, step, outcome in [("signature", "download", "signature"), ("install", "install", "not_applied")]:
            desktop.start(case)
            event = wait_for(case, lambda s=step, o=outcome: desktop.metric(s, o, VERSION_A), 120)
            desktop.publish("empty")
            wait_for("A to answer after the failure", lambda: desktop.cli("settings", "get"))
            require(case != "signature" or desktop.app.poll() is None, "A exited after rejecting the signature")
            if case == "install":
                require(desktop.metric("download", "ok", VERSION_A), "The invalid installer did not pass verification")
            desktop.setting_intact()
            after = sha256(desktop.config)
            require(after == baseline, f"{case} changed desktop.json")
            exit_code = desktop.stop() if case == "signature" else desktop.app.wait(timeout=10)
            require(exit_code == 0, f"The original Thalvi process exited with {exit_code}")
            receipt[case] = {"update": event, "before_sha256": baseline, "after_sha256": after,
                             "app_exit_code": exit_code}
            write_json(out / "update-receipt.json", receipt)
        desktop.publish("success")
        desktop.save({"update_channel": "development"})
        event = wait_for("B to report a successful install after restart", lambda: desktop.metric("install", "ok", VERSION_B), 180)
        wait_for("B to answer settings get", lambda: desktop.cli("settings", "get"))
        desktop.setting_intact()
        desktop.screenshot("after-update", [ACCENT])
        desktop.save({"look": "plain"})
        require(desktop.stored().get("look") == "plain", "The default look did not save")
        desktop.screenshot("after-default", plain, PLAIN_PIXELS)
        desktop.save({"look": LOOK})
        desktop.save({"overlay": {"draft": False}})
        require(desktop.stored()["overlay"]["draft"] is False, "The unrelated settings save did not land")
        desktop.setting_intact()
        desktop.screenshot("after-unrelated-save", [ACCENT])
        receipt["success"] = {"update": event, "app_exit_code": desktop.stop(), "look": LOOK}
        if not WINDOWS:
            receipt["success"]["installed_sha256"] = sha256(package)
        write_json(out / "update-receipt.json", receipt)
    finally:
        if desktop.app is not None:
            desktop.stop()
        if desktop.metrics.exists():
            shutil.copy2(desktop.metrics, out / "update-metrics.jsonl")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("suite").add_argument("out", type=Path)
    for name in ("build-a", "build-b", "update"):
        staged = commands.add_parser(name)
        staged.add_argument("work", type=Path)
        staged.add_argument("out", type=Path)
    installed = commands.add_parser("drive")
    installed.add_argument("package", type=Path)
    installed.add_argument("out", type=Path)
    installed.add_argument("origin")
    args = parser.parse_args()
    if args.command == "suite":
        suite(args.out.resolve())
    elif args.command != "drive":
        windows_stage(args.command, args.work.resolve(), args.out.resolve())
    else:
        drive(args.package, args.out, args.origin)


if __name__ == "__main__":
    main()
