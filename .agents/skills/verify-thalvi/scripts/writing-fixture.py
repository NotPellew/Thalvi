#!/usr/bin/env python3
"""Stream distinct replies for the synthetic sentences in features/writing.md."""

import json
from http.server import BaseHTTPRequestHandler, HTTPServer

WORDS = "Please book the green room for Tuesday afternoon."
REPLIES = {
    "Default rule": "Default reply.",
    "Window rule": "Window reply.",
    "Opening rule": "Opening reply.",
    "Cleanup": "Book the green room for Tuesday afternoon.",
}


class Writing(BaseHTTPRequestHandler):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        system, user = body["messages"]
        prompt = system["content"]
        if prompt.startswith("The user message is words they just dictated."):
            prompt = "Cleanup"
        if not (
            self.path == "/v1/chat/completions"
            and body["stream"] is True
            and body["model"] in ("fixture", "fail")
            and system["role"] == "system"
            and prompt in REPLIES
            and user == {"role": "user", "content": WORDS}
        ):
            self.send_error(400, "Unexpected fixture request")
            return
        print(prompt, flush=True)
        if body["model"] == "fail":
            self.send_error(503)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        delta = {"content": REPLIES[prompt]}
        data = json.dumps({"choices": [{"delta": delta}]})
        self.wfile.write(f"data: {data}\n\ndata: [DONE]\n\n".encode())


with HTTPServer(("127.0.0.1", 18082), Writing) as server:
    print("ready", flush=True)
    server.serve_forever()
