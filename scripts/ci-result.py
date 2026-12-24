#!/usr/bin/env python3
"""Fail unless every job of the CI workflow that had to run succeeded.

GitHub reports a skipped job as a success, so a run whose Rust jobs were all skipped by
mistake would be green. The `result` job of ci.yml runs this script after the others with
the `needs` context as JSON in NEEDS. The Changes job must succeed and say `true` or
`false` for the Rust jobs. With `true` every job must succeed. With `false` the Rust jobs
must be skipped, and Checks must still succeed.
"""

import json
import os
import sys

ALWAYS = ("changes", "checks")


def problems(needs):
    """One line for each job whose result does not fit the Changes job's answer."""
    rust = needs["changes"].get("outputs", {}).get("rust")
    found = []
    if rust not in ("true", "false"):
        found.append(f"changes: the rust output is {rust!r} instead of 'true' or 'false'")
    for job, state in needs.items():
        expected = "skipped" if rust == "false" and job not in ALWAYS else "success"
        if state["result"] != expected:
            found.append(f"{job}: {state['result']} instead of {expected}")
    return found


def main():
    found = problems(json.loads(os.environ["NEEDS"]))
    for line in found:
        print(line, file=sys.stderr)
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
