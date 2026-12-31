#!/usr/bin/env python3
"""A chat-completions endpoint on 127.0.0.1:18082 that stands in for a writing or cleanup model.

Without --reply or --echo it answers only the synthetic sentences in features/writing.md, each
prompt with its own reply. The model name `fail` gets a 503. Every request is one JSON line on stdout.
"""

import argparse
import json
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

WORDS = "Please book the green room for Tuesday afternoon."
REPLIES = {
    "Default rule": "Default reply.",
    "Window rule": "Window reply.",
    "Opening rule": "Opening reply.",
    "Cleanup": "Book the green room for Tuesday afternoon.",
}


def log(**line):
    print(json.dumps({"at": round(time.time(), 3), **line}), flush=True)


class Writing(BaseHTTPRequestHandler):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        system, user = body["messages"]
        prompt = system["content"]
        if prompt.startswith("The user message is words they just dictated."):
            prompt = "Cleanup"
        words = user["content"]
        log(prompt=prompt, words=words, model=body["model"], stream=body.get("stream", False))
        reply = words if options.echo else options.reply
        if reply is None and words == WORDS and body["model"] in ("fixture", "fail"):
            reply = REPLIES.get(prompt)
        if self.path != "/v1/chat/completions" or reply is None:
            self.send_error(400, "Unexpected fixture request")
            return
        time.sleep(options.delay)
        if body["model"] == "fail":
            self.send_error(503)
            return
        try:
            self.answer(reply, body.get("stream", False))
        except ConnectionError:
            log(gone=prompt)

    def answer(self, reply, stream):
        if stream:
            data = json.dumps({"choices": [{"delta": {"content": reply}}]})
            kind, content = "text/event-stream", f"data: {data}\n\ndata: [DONE]\n\n"
        else:
            message = {"role": "assistant", "content": reply}
            kind, content = "application/json", json.dumps({"choices": [{"message": message}]})
        self.send_response(200)
        self.send_header("Content-Type", kind)
        self.end_headers()
        self.wfile.write(content.encode())


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--delay", type=float, default=0, help="seconds before each answer")
answers = parser.add_mutually_exclusive_group()
answers.add_argument("--reply", help="the answer to every request")
answers.add_argument("--echo", action="store_true", help="answer with the words as sent")
options = parser.parse_args()

with ThreadingHTTPServer(("127.0.0.1", 18082), Writing) as server:
    print("ready", flush=True)
    server.serve_forever()
