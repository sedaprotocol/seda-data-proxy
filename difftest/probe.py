#!/usr/bin/env python3
"""Sends raw HTTP/1.1 requests and records the full response.

Used to compare the TypeScript and Rust proxies: both receive the exact same
bytes, and their responses are normalised (only the Date header is dropped).
"""

import json
import socket

IGNORED_HEADERS = {"date", "keep-alive", "connection"}


def raw_request(port, method, target, headers=None, body=None, host="127.0.0.1", timeout=30.0):
    headers = list(headers or [])
    names = {name.lower() for name, _ in headers}
    if "host" not in names:
        headers.insert(0, ("Host", f"{host}:{port}"))
    payload = body.encode() if isinstance(body, str) else body
    if payload is not None and "content-length" not in names and "transfer-encoding" not in names:
        headers.append(("Content-Length", str(len(payload))))
    lines = [f"{method} {target} HTTP/1.1"]
    lines += [f"{name}: {value}" for name, value in headers]
    data = ("\r\n".join(lines) + "\r\n\r\n").encode() + (payload or b"")

    sock = socket.create_connection(("127.0.0.1", port), timeout=timeout)
    try:
        sock.sendall(data)
        return _read_response(sock, method)
    finally:
        sock.close()


def _read_until(sock, buf, marker):
    while marker not in buf:
        chunk = sock.recv(65536)
        if not chunk:
            raise ConnectionError("connection closed before response completed")
        buf += chunk
    return buf


def _read_response(sock, method):
    buf = _read_until(sock, b"", b"\r\n\r\n")
    head, rest = buf.split(b"\r\n\r\n", 1)
    head_lines = head.decode("latin-1").split("\r\n")
    status_line = head_lines[0]
    status = int(status_line.split(" ")[1])
    while status == 100:
        buf = _read_until(sock, rest, b"\r\n\r\n")
        head, rest = buf.split(b"\r\n\r\n", 1)
        head_lines = head.decode("latin-1").split("\r\n")
        status = int(head_lines[0].split(" ")[1])
    headers = []
    for line in head_lines[1:]:
        name, _, value = line.partition(":")
        headers.append((name.strip().lower(), value.strip()))
    header_map = {}
    for name, value in headers:
        header_map.setdefault(name, []).append(value)

    body = b""
    if method == "HEAD" or status in (204, 304) or 100 <= status < 200:
        body = b""
    elif "content-length" in header_map:
        length = int(header_map["content-length"][0])
        while len(rest) < length:
            chunk = sock.recv(65536)
            if not chunk:
                break
            rest += chunk
        body = rest[:length]
    elif header_map.get("transfer-encoding", [""])[0].lower() == "chunked":
        data = rest
        out = b""
        while True:
            data = _read_until(sock, data, b"\r\n")
            line, data = data.split(b"\r\n", 1)
            size = int(line.split(b";")[0], 16)
            if size == 0:
                data = _read_until(sock, data, b"\r\n")
                break
            while len(data) < size + 2:
                chunk = sock.recv(65536)
                if not chunk:
                    raise ConnectionError("chunked body truncated")
                data += chunk
            out += data[:size]
            data = data[size + 2 :]
        body = out
    else:
        while True:
            chunk = sock.recv(65536)
            if not chunk:
                break
            rest += chunk
        body = rest

    return {"status": status, "headers": headers, "body": body}


def normalise(response):
    headers = sorted(
        (name, value) for name, value in response["headers"] if name not in IGNORED_HEADERS
    )
    body = response["body"]
    try:
        text = body.decode("utf-8")
    except UnicodeDecodeError:
        text = "base64:" + __import__("base64").b64encode(body).decode()
    return {"status": response["status"], "headers": headers, "body": text}


if __name__ == "__main__":
    import sys

    port = int(sys.argv[1])
    method = sys.argv[2]
    target = sys.argv[3]
    print(json.dumps(normalise(raw_request(port, method, target)), indent=2))
