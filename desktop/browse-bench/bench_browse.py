# Times the Browse lane against the local fake app (fakeapp.py). Runs on the machine with the browser and relay.
#
# Usage: python bench_browse.py MODE N DELAY_MS OUT.jsonl [ARG]
#   cli         separate CLI calls with snapshots: navigate, snapshot, fill, click Search, snapshot, click result,
#               wait for the heading (what a model-driven loop does without a model)
#   exec        the same flow in one `browse execute` script
#   noop        relay plus CLI overhead: `execute "return 1"` and `tabs`
#   stop        ARG kill|close: cancel a long typing script once the first key reaches the page, by killing the
#               CLI call (kill) or closing its tab (close); reports cancel -> last input event the page saw
#   correction  ARG wait|kill|close: type "printer queue" and search; when the first key reaches the page, correct to
#               "backup": retry a second script on the same tab until it is free (wait; a busy tab refuses a second
#               call), kill the first call's client and reuse the tab (kill), or close the tab and start over (close);
#               reports correction -> verified "2 results", and whether the "printer" search still ran
#   cold        ARG is a JSON array, or a .json file holding one: the command that connects the browser
#               (e.g. ["browse","firefox","--headless"]).
#               Kills this bench's relay first (Windows only), then times connect, status and first
#               navigate. Run with N=1 and repeat; closing the browser in between is the caller's job.
# Environment: BROWSE (browse binary, default "browse"), BROWSE_BROWSER (browser id for new tabs, optional),
#   FAKEAPP (default http://127.0.0.1:18777). Isolate the relay with OPENCODE_BROWSER_HOME, OPENCODE_BROWSER_PORT and
#   OPENCODE_BROWSER_AUTO_UPDATE=off.
import json
import math
import os
import random
import re
import statistics
import subprocess
import sys
import tempfile
import time
import urllib.request

mode, n, delay, out = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4]
arg = sys.argv[5] if len(sys.argv) > 5 else ""
BROWSE = os.environ.get("BROWSE", "browse")
BROWSER = os.environ.get("BROWSE_BROWSER", "")
BASE = os.environ.get("FAKEAPP", "http://127.0.0.1:18777")
CWD = tempfile.gettempdir()
BROWSER_ARGS = ["--browser", BROWSER] if BROWSER else []


def now():
    return time.time() * 1000


def run(*args, check=True):
    t = time.perf_counter()
    p = subprocess.run([BROWSE, *args], check=False, capture_output=True, text=True, encoding="utf-8", cwd=CWD)
    ms = (time.perf_counter() - t) * 1000
    if check and p.returncode:
        raise RuntimeError(f"{args[0]} failed: {p.stderr[:400]} {p.stdout[:400]}")
    return p.stdout, ms


def popen(*args):
    return subprocess.Popen(
        [BROWSE, *args], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, encoding="utf-8", cwd=CWD
    )


def app(method, path):
    with urllib.request.urlopen(urllib.request.Request(BASE + path, method=method), timeout=10) as r:
        return json.loads(r.read() or b"null") if path == "/events" and method == "GET" else None


def events():
    return app("GET", "/events")


def wait_event(kinds, timeout=15):
    end = time.time() + timeout
    while time.time() < end:
        if any(e.get("t") in kinds for e in events()):
            return True
        time.sleep(0.01)
    return False


def ref(snap, role, name):
    m = re.search(rf'{role} "{re.escape(name)}[^"]*" \[ref=(e\d+)\]', snap)
    if not m:
        raise RuntimeError(f"no {role} {name} in {snap[:400]}")
    return m.group(1)


def new_tab(tab_id):
    run("tabs", "--action", "new", "--id", tab_id, *BROWSER_ARGS)


def close_tab(tab_id):
    t = time.perf_counter()
    p = subprocess.run(
        [BROWSE, "tabs", "--action", "close", "--tab", tab_id],
        check=False,
        capture_output=True,
        text=True,
        encoding="utf-8",
        cwd=CWD,
    )
    CLOSED.append((p.stdout + p.stderr).strip()[:200])
    return (time.perf_counter() - t) * 1000


CLOSED = []


def run_when_free(tab_id, code):
    for tries in range(1000):
        p = subprocess.run(
            [BROWSE, "execute", "--tab", tab_id, "--code", code],
            check=False,
            capture_output=True,
            text=True,
            encoding="utf-8",
            cwd=CWD,
        )
        if "is busy" not in p.stdout + p.stderr:
            return p.stdout + p.stderr, tries
        time.sleep(0.02)
    raise RuntimeError("tab stayed busy")


EXEC = """
const T = {}; let t = Date.now(); const lap = (k) => { const n = Date.now(); T[k] = n - t; t = n; };
await page.goto("%s/?delay=%d"); lap("open");
await page.getByLabel("Search tickets").fill("backup job"); lap("find_fill");
await page.getByRole("button", { name: "Search" }).click(); lap("click_search");
await page.getByRole("link", { name: /DEMO-115/ }).click(); lap("find_click_result");
const h = await page.getByRole("heading", { level: 1 }).textContent(); lap("verify");
return { T, ok: h.includes("DEMO-115: Backup job fails nightly") };
"""
LONG_TYPE = """
await page.goto("%s/?delay=%d&log=1");
await page.getByLabel("Search tickets").pressSequentially("backup job fails nightly ".repeat(16));
return "finished";
"""
SEARCH = """
%s
await page.getByLabel("Search tickets").fill("%s");
await page.getByRole("button", { name: "Search" }).click();
await page.waitForURL(/search[?]q=%s/);
return await page.getByRole("heading", { level: 1 }).textContent();
"""
INPUT = {"keydown", "input", "pointerdown", "pointermove", "click", "wheel"}

rows = []
for i in range(n):
    r = {"run": i}
    t0 = time.perf_counter()
    if mode == "cli":
        o, r["open"] = run("navigate", f"{BASE}/?delay={delay}", *BROWSER_ARGS)
        tab = str(json.loads(o)["tab"])
        s, r["snap1"] = run("snapshot", "--tab", tab)
        _, r["fill"] = run("fill", ref(s, "textbox", "Search tickets"), "backup job", "--tab", tab)
        _, r["click_search"] = run("click", ref(s, "button", "Search"), "--tab", tab)
        s, r["snap2"] = run("snapshot", "--tab", tab)
        _, r["click_result"] = run("click", ref(s, "link", "DEMO-115"), "--tab", tab)
        o, r["verify"] = run(
            "wait_for",
            "--tab",
            tab,
            "--json",
            json.dumps({"text": "DEMO-115: Backup job fails nightly", "timeout": 5000}),
        )
        v = json.loads(o)
        r["ok"] = bool(v.get("ok", v.get("met")))
        r["total"] = (time.perf_counter() - t0) * 1000
        close_tab(tab)
    elif mode == "exec":
        # Like a fresh request: page.goto opens the tab (preferred browser: `browse set browser <id>`).
        o, ms = run("execute", "--code", EXEC % (BASE, delay))
        body = json.loads(next(l for l in o.splitlines() if l.startswith("{")))
        r.update(body["T"])
        r["ok"] = body["ok"]
        r["in_script"] = sum(body["T"].values())
        r["total"] = ms
        close_tab(o.split("tab:")[1].split()[0])
    elif mode == "noop":
        _, r["execute_noop"] = run("execute", "--code", "return 1")
        _, r["tabs_list"] = run("tabs")
        r["total"] = r["execute_noop"]
        r["ok"] = True
    elif mode == "stop":
        app("DELETE", "/events")
        tab_id = f"bench-stop-{os.getpid()}-{i}"
        new_tab(tab_id)
        p = popen("execute", "--tab", tab_id, "--timeoutMs", "120000", "--code", LONG_TYPE % (BASE, delay))
        if not wait_event({"keydown"}):
            raise RuntimeError("no keydown reached the page")
        time.sleep(random.uniform(0.3, 0.8))
        t_cancel = now()
        if arg == "kill":
            p.kill()
            r["cancel_call"] = now() - t_cancel
        else:
            r["cancel_call"] = close_tab(tab_id)
            r["close_reply"] = CLOSED[-1]
        time.sleep(10)
        ev = [e["ts"] for e in events() if e.get("t") in INPUT]
        after = [ts for ts in ev if ts > t_cancel]
        r["events_before_cancel"] = len(ev) - len(after)
        r["events_after_cancel"] = len(after)
        r["stop_ms"] = max(after) - t_cancel if after else 0.0
        if p.poll() is None:
            p.kill()
        r["script_result"] = (p.stdout.read() + p.stderr.read())[:300]
        close_tab(tab_id)
        r["ok"] = r["events_before_cancel"] > 0
        r["total"] = r["stop_ms"]
    elif mode == "correction":
        app("DELETE", "/events")
        tab_id = f"bench-corr-{os.getpid()}-{i}"
        new_tab(tab_id)
        goto = f'await page.goto("{BASE}/?delay={delay}&log=1");'
        p = popen("execute", "--tab", tab_id, "--code", SEARCH % (goto, "printer queue", "printer"))
        if not wait_event({"keydown", "input"}):
            raise RuntimeError("no input reached the page")
        t_corr = now()
        if arg == "wait":  # the tab is busy until the first script ends: retry until it is free
            o, r["retries"] = run_when_free(tab_id, SEARCH % (goto, "backup", "backup"))
        elif arg == "kill":  # end the first call's client, then reuse the tab
            p.kill()
            o, r["retries"] = run_when_free(tab_id, SEARCH % (goto, "backup", "backup"))
        else:  # close the tab and start over in a new one
            r["close_call"] = close_tab(tab_id)
            p.kill()
            tab_id += "-b"
            new_tab(tab_id)
            o, _ = run("execute", "--tab", tab_id, "--code", SEARCH % (goto, "backup", "backup"))
        r["correction_ms"] = now() - t_corr
        r["ok"] = "2 results" in o
        if not r["ok"]:
            r["reply"] = o[:300]
        searches = [e["q"] for e in events() if e.get("t") == "search"]
        r["searches"] = searches
        r["printer_search_ran"] = any("printer" in q for q in searches)
        r["total"] = r["correction_ms"]
        if p.poll() is None:
            p.kill()
        close_tab(tab_id)
    elif mode == "cold":
        # Only this bench's relay: the account may run its own browse.
        subprocess.run(
            [
                "powershell",
                "-NoProfile",
                "-Command",
                f"Get-Process browse -ErrorAction SilentlyContinue | Where-Object {{ $_.Path -eq '{BROWSE}' }} | Stop-Process -Force",
            ],
            check=False,
            capture_output=True,
        )
        time.sleep(1)
        if arg.endswith(".json"):
            with open(arg) as f:
                cmd = json.load(f)
        else:
            cmd = json.loads(arg)
        t = time.perf_counter()
        # Not captured: the relay and browser started here inherit the handles, so a pipe would never close.
        subprocess.run(
            [BROWSE if cmd[0] == "browse" else cmd[0], *cmd[1:]],
            check=False,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            cwd=CWD,
        )
        r["connect"] = (time.perf_counter() - t) * 1000
        st, r["status"] = run("status", "--json")
        o, r["first_navigate"] = run("navigate", f"{BASE}/?delay={delay}", *BROWSER_ARGS)
        r["total"] = r["connect"] + r["status"] + r["first_navigate"]  # without the kill and settle time
        r["ok"] = True
        close_tab(str(json.loads(o)["tab"]))
    rows.append(r)

with open(out, "w") as f:
    for r in rows:
        f.write(json.dumps(r) + "\n")


def pct(v, q):
    s = sorted(v)
    return s[max(0, math.ceil(q * len(s)) - 1)]


print(mode, arg, f"delay={delay}", f"n={n}", "ok", sum(bool(r.get("ok")) for r in rows), "/", n)
for k in rows[0]:
    v = [r[k] for r in rows if isinstance(r.get(k), (int, float)) and not isinstance(r.get(k), bool)]
    if k == "run" or not v:
        continue
    print(f"  {k:24} p50 {statistics.median(v):7.0f}  p95 {pct(v, 0.95):7.0f}  range {min(v):6.0f}-{max(v):6.0f} ms")
