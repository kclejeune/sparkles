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
    for group, jobs in GROUPS.items():
        value = outputs.get(group)
        if value not in ("true", "false"):
            found.append(f"changes: the {group} output is {value!r} instead of 'true' or 'false'")
        expected.update(dict.fromkeys(jobs, "skipped" if value == "false" else "success"))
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
