# Local fake tracker for timing browser lanes. Loopback only.
# Usage: python fakeapp.py PORT
#   ?delay=ms delays every response.
#   ?log=1 adds a page script that reports every input event (keydown, input, pointer/mouse, click) with the page's
#   Date.now() to POST /log; GET /events returns them and every /search request as JSON, DELETE /events clears them.
#   Used to time Stop (cancel -> last input event) and corrections (did a cancelled search still reach the app?).
import html
import http.server
import json
import sys
import threading
import time
import urllib.parse

TICKETS = {
    "DEMO-105": "Printer queue stuck",
    "DEMO-115": "Backup job fails nightly",
    "DEMO-120": "Backup report email late",
}
PAGE = """<!doctype html><html lang=en><head><meta charset=utf-8><title>{title}</title>{script}</head><body>
<nav aria-label="Main"><a href="/">Home</a></nav><main><h1>{h1}</h1>{body}</main></body></html>"""
FORM = """<form action="/search" role="search"><label for=q>Search tickets</label> <input id=q name=q>
<input type=hidden name=delay value="{d}">{logfield}<button type=submit>Search</button></form>"""
LOG_SCRIPT = """<script>
for (const t of ["keydown", "input", "pointerdown", "pointermove", "click", "wheel"])
  addEventListener(t, e => navigator.sendBeacon("/log", JSON.stringify({t, ts: Date.now(), trusted: e.isTrusted, target: e.target.id || e.target.tagName, x: e.clientX, y: e.clientY})), true);
</script>"""
EVENTS, LOCK = [], threading.Lock()


def record(ev):
    ev["server_ts"] = time.time() * 1000
    with LOCK:
        EVENTS.append(ev)


class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def reply(self, body, ctype="text/html; charset=utf-8", code=200):
        b = body.encode()
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(b)))
        self.end_headers()
        self.wfile.write(b)

    def do_POST(self):
        if self.path == "/log":
            n = int(self.headers.get("Content-Length", 0))
            record(json.loads(self.rfile.read(n) or b"{}"))
        self.reply("ok", "text/plain")

    def do_DELETE(self):
        with LOCK:
            EVENTS.clear()
        self.reply("ok", "text/plain")

    def do_GET(self):
        u = urllib.parse.urlparse(self.path)
        q = urllib.parse.parse_qs(u.query)
        if u.path == "/events":
            with LOCK:
                return self.reply(json.dumps(EVENTS), "application/json")
        d = int(q.get("delay", ["0"])[0])
        log = q.get("log", ["0"])[0] == "1"
        time.sleep(d / 1000)
        script = LOG_SCRIPT if log else ""
        logfield = "<input type=hidden name=log value=1>" if log else ""
        form = FORM.format(d=d, logfield=logfield)
        sfx = f"?delay={d}" + ("&log=1" if log else "")
        if u.path == "/":
            out = PAGE.format(title="Fake tracker", script=script, h1="Fake tracker", body=form)
        elif u.path == "/search":
            words = q.get("q", [""])[0].lower().split()
            if log:
                record({"t": "search", "q": q.get("q", [""])[0]})
            hits = [(k, v) for k, v in TICKETS.items() if words and all(w in v.lower() for w in words)]
            items = "".join(f'<li><a href="/ticket/{k}{sfx}">{k} {html.escape(v)}</a></li>' for k, v in hits)
            out = PAGE.format(
                title="Results",
                script=script,
                h1=f"{len(hits)} results",
                body=form + f'<ul aria-label="Results">{items}</ul>',
            )
        elif u.path.startswith("/ticket/"):
            k = u.path.rsplit("/", 1)[1]
            out = PAGE.format(
                title=k, script=script, h1=f"{k}: {html.escape(TICKETS.get(k, '?'))}", body="<p>Status: open</p>"
            )
        else:
            return self.send_error(404)
        self.reply(out)


http.server.ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), H).serve_forever()
