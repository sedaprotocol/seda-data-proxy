#!/usr/bin/env python3
"""Deterministic upstream used by the differential tests.

Every response is a pure function of the request, so the TypeScript and Rust
proxies can be compared byte for byte (including their signatures).
"""

import gzip
import json
import sys
import time
import zlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit

FIXED = {
    "numbers": b'{"a":1.0,"b":1e21,"c":12345678901234567890,"d":-0,"e":0.1,"f":1E-7,"g":123456789.123456789,"h":5e-324,"i":[1.50,2.0e2],"j":100,"k":-1.25e+3}',
    "intkeys": b'{"b":1,"2":"two","1":"one","a":{"10":1,"9":2,"x":3},"4294967295":5,"4294967294":6,"01":7}',
    "nested": b'{"data":{"price":42.5,"items":[{"id":1,"v":"x"},{"id":2,"v":"y"},{"id":3,"v":"z"}],"name":"Tatooine","flag":true,"none":null},"list":[10,20,30,40,50]}',
    "missing-price": b'[{"symbol":"BTC","__sedaHasPrice":false}]',
    "has-price": b'[{"symbol":"BTC","__sedaHasPrice":true,"price":1}]',
    "text": b"plain text body",
    "empty": b"",
    "bom": b"\xef\xbb\xbf{\"bom\":true}",
    "nonutf8": b'{"x":"\xff\xfe\xc3"}',
    "unicode": '{"emoji":"\U0001F600","esc":"line\\nbreak\\u0001\\u2028","quote":"a\\"b"}'.encode(),
    "array": b"[1,2,3]",
    "string": b'"just a string"',
    "null": b"null",
    "number": b"3.0",
    "dupkeys": b'{"a":1,"b":2,"a":3}',
}


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):  # noqa: N802 - keep quiet
        pass

    def _read_body(self):
        length = self.headers.get("content-length")
        if length is not None:
            return self.rfile.read(int(length))
        if self.headers.get("transfer-encoding", "").lower() == "chunked":
            chunks = []
            while True:
                line = self.rfile.readline().strip()
                size = int(line, 16)
                if size == 0:
                    self.rfile.readline()
                    break
                chunks.append(self.rfile.read(size))
                self.rfile.readline()
            return b"".join(chunks)
        return b""

    def _send(self, status, body, content_type="application/json", extra=None):
        self.send_response(status)
        self.send_header("content-type", content_type)
        self.send_header("x-upstream", "echo")
        self.send_header("x-multi", "one")
        self.send_header("x-multi", "two")
        for key, value in (extra or {}).items():
            self.send_header(key, value)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def _handle(self):
        body = self._read_body()
        parts = urlsplit(self.path)
        segments = [s for s in parts.path.split("/") if s]

        if segments[:1] == ["status"] and len(segments) >= 2:
            code = int(segments[1])
            return self._send(code, json.dumps({"error": f"status {code}"}).encode())

        if segments[:1] == ["fixed"] and len(segments) >= 2:
            name = segments[1]
            if name == "gzip":
                payload = gzip.compress(FIXED["nested"], mtime=0)
                return self._send(200, payload, extra={"content-encoding": "gzip"})
            if name == "deflate":
                payload = zlib.compress(FIXED["nested"])
                return self._send(200, payload, extra={"content-encoding": "deflate"})
            if name == "redirect":
                self.send_response(302)
                self.send_header("location", "/fixed/nested")
                self.send_header("content-length", "0")
                self.end_headers()
                return None
            if name == "slow":
                time.sleep(1.5)
                return self._send(200, FIXED["nested"])
            if name == "textplain":
                return self._send(200, b"hello", content_type="text/plain; charset=utf-8")
            return self._send(200, FIXED[name])

        headers = {}
        for key in self.headers.keys():
            lowered = key.lower()
            values = self.headers.get_all(key)
            headers[lowered] = ", ".join(values) if values else ""
        info = {
            "method": self.command,
            "path": parts.path,
            "query": parts.query,
            "headers": dict(sorted(headers.items())),
            "body": body.decode("utf-8", "replace"),
        }
        return self._send(200, json.dumps(info, sort_keys=True).encode())

    def do_GET(self):  # noqa: N802
        self._handle()

    do_POST = do_GET
    do_PUT = do_GET
    do_PATCH = do_GET
    do_DELETE = do_GET
    do_HEAD = do_GET
    do_OPTIONS = do_GET


def main():
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 7001
    server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    server.daemon_threads = True
    server.serve_forever()


if __name__ == "__main__":
    main()
