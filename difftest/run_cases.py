#!/usr/bin/env python3
"""Runs a case list against one proxy and writes the normalised responses.

    run_cases.py <port> <cases-module> <output.json>
"""

import importlib
import json
import sys

from probe import normalise, raw_request


def main():
    port = int(sys.argv[1])
    module = importlib.import_module(sys.argv[2])
    out_path = sys.argv[3]
    results = {}
    for name, method, target, headers, body in module.CASES:
        try:
            results[name] = normalise(raw_request(port, method, target, headers, body))
        except Exception as error:  # noqa: BLE001 - recorded for comparison
            results[name] = {"error": f"{type(error).__name__}: {error}"}
    with open(out_path, "w") as handle:
        json.dump(results, handle, indent=2, ensure_ascii=False)


if __name__ == "__main__":
    main()
