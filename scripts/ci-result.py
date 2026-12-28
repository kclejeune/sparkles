#!/usr/bin/env python3
"""Reject missing CI decisions, unexpected skips and failures in any required job."""

import json
import os
import sys

ALWAYS = ("changes", "checks")
GROUPS = {
    "core": ("build-core", "test-core"),
    "owl": ("build-owl", "test-owl"),
    "rest": ("build-rest", "test-rest", "test-timing", "pkcs11", "jena-clients"),
    "doctests": ("doctests",),
    "clippy": ("clippy",),
}


def problems(needs):
    outputs = needs.get("changes", {}).get("outputs", {})
    found = []
    expected = dict.fromkeys(ALWAYS, "success")
    direct = outputs.get("direct")
    if direct not in ("true", "false"):
        found.append(f"changes: the direct output is {direct!r} instead of 'true' or 'false'")
    for group, jobs in GROUPS.items():
        value = outputs.get(group)
        if value not in ("true", "false"):
            found.append(f"changes: the {group} output is {value!r} instead of 'true' or 'false'")
        for job in jobs:
            archived = job.startswith("test-")
            skip = value == "false" or (direct == "true" and archived)
            expected[job] = "skipped" if skip else "success"
    for job, result in expected.items():
        actual = needs.get(job, {}).get("result", "missing")
        if actual != result:
            found.append(f"{job}: {actual} instead of {result}")
    for job in needs.keys() - expected.keys():
        found.append(f"{job}: no result rule")
    return found


def main():
    found = problems(json.loads(os.environ["NEEDS"]))
    for line in found:
        print(line, file=sys.stderr)
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
