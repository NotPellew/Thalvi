#!/usr/bin/env python3
"""Stream server errors for the checks in features/recognition.md."""

from http.server import BaseHTTPRequestHandler, HTTPServer


def event(payload):
    return f"data: {payload}\n\n".encode()


class StreamError(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(length).decode("latin-1")
        marker = 'name="model"\r\n\r\n'
        model = body.split(marker, 1)[1].split("\r\n", 1)[0] if marker in body else ""
        delta = event('{"type":"transcript.text.delta","delta":"The blue"}')
        error_object = event('{"error":{"message":"SECRET-WORDS server failed"}}')
        typed_error = event('{"type":"error","message":"SECRET-WORDS typed failure"}')
        unknown = event('{"type":"other","delta":"ignored"}')
        done = event("[DONE]")
        if model == "first":
            payload = error_object + done
        elif model == "after":
            payload = delta + error_object + done
        elif model == "typed":
            payload = delta + typed_error + done
        elif model == "unknown":
            payload = unknown + delta + done
        else:
            payload = done
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


with HTTPServer(("127.0.0.1", 18083), StreamError) as server:
    print("ready", flush=True)
    server.serve_forever()
