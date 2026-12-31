#!/usr/bin/env python3
"""Reject missing CI decisions, unexpected skips and failures in any required job."""

import json
import os
import sys

ALWAYS = ("changes", "checks")
GROUPS = ("tests", "doctests", "clippy")
RUST_GROUPS = ("tests", "doctests")


def problems(needs, *, main_push=False):
    outputs = needs.get("changes", {}).get("outputs", {})
    found = []
    expected = dict.fromkeys(ALWAYS, "success")
    expected["release-tag"] = "success" if main_push else "skipped"
    for group in GROUPS:
        value = outputs.get(group)
        if value not in ("true", "false"):
            found.append(f"changes: the {group} output is {value!r} instead of 'true' or 'false'")
    expected["rust"] = "success" if any(outputs.get(g) == "true" for g in RUST_GROUPS) else "skipped"
    expected["clippy"] = "success" if outputs.get("clippy") == "true" else "skipped"
    for job, result in expected.items():
        actual = needs.get(job, {}).get("result", "missing")
        if actual != result:
            found.append(f"{job}: {actual} instead of {result}")
    for job in needs.keys() - expected.keys():
        found.append(f"{job}: no result rule")
    return found


def main():
    main_push = os.environ["GITHUB_EVENT_NAME"] == "push" and os.environ["GITHUB_REF"] == "refs/heads/main"
    found = problems(json.loads(os.environ["NEEDS"]), main_push=main_push)
    for line in found:
        print(line, file=sys.stderr)
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
