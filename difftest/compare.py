#!/usr/bin/env python3
"""Compares two run_cases.py outputs (TypeScript vs Rust).

    compare.py <ts.json> <rust.json> [ts-port rust-port]

Ignored: Date, transfer-encoding/content-length framing (Node streams
proxied bodies chunked), the /docs bodies and the request/error/uptime
counters of the status metrics. The proxies' own ports are normalised.
"""

import json
import re
import sys

FRAMING = {"transfer-encoding", "content-length", "date"}
METRIC_KEYS = ("requests", "errors", "uptime")


def scrub_metrics(value):
    if isinstance(value, dict):
        return {
            key: ("<ignored>" if key in METRIC_KEYS else scrub_metrics(item))
            for key, item in value.items()
        }
    if isinstance(value, list):
        return [scrub_metrics(item) for item in value]
    return value


def normalise(name, result, port):
    if "error" in result and "status" not in result:
        return result
    headers = [
        (key, value.replace(str(port), "<port>"))
        for key, value in result["headers"]
        if key not in FRAMING
    ]
    body = result["body"].replace(str(port), "<port>")
    if name.startswith("docs"):
        body = "<ignored>"
    elif name.startswith("status"):
        try:
            body = json.dumps(scrub_metrics(json.loads(body)), sort_keys=False)
        except ValueError:
            pass
    return {"status": result["status"], "headers": sorted(headers), "body": body}


def main():
    ts_path, rust_path = sys.argv[1], sys.argv[2]
    ts_port, rust_port = (sys.argv[3], sys.argv[4]) if len(sys.argv) > 4 else ("15384", "15385")
    ts = json.load(open(ts_path))
    rust = json.load(open(rust_path))
    mismatches = 0
    for name in ts:
        if name not in rust:
            print(f"MISSING {name}")
            mismatches += 1
            continue
        a = normalise(name, ts[name], ts_port)
        b = normalise(name, rust[name], rust_port)
        if a != b:
            mismatches += 1
            print(f"DIFF {name}")
            for key in ("status", "headers", "body", "error"):
                if a.get(key) != b.get(key):
                    print(f"  {key}:\n    ts:   {a.get(key)!r}\n    rust: {b.get(key)!r}")
    total = len(ts)
    print(f"\n{total - mismatches}/{total} cases match")
    sys.exit(1 if mismatches else 0)


if __name__ == "__main__":
    main()
