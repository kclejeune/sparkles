#!/usr/bin/env python3
"""Print the commit that a CI run of a push to main compares against, as `base=SHA`.

    GH_TOKEN=... python3 scripts/ci-main-base.py --repo OWNER/NAME --run-number N

A newer push to main replaces the CI run queued behind the running one, so the commit
before a push may have had no run. Comparing with it would skip the Rust jobs, and the
comparison of the API inventory, for the changes of every replaced push. The base is
instead the head of the newest earlier push run that finished its Changes and Checks jobs
without being cancelled, so each run covers everything pushed since that one.

A run whose Rust jobs failed still counts, as the commit before a push always has. The
output is `base=` when no earlier run counts, and the workflow then runs every job. A
request that keeps failing ends the script with exit 1 rather than with a guess.
"""
import argparse
import json
import subprocess
import sys
import time

FINISHED = ("success", "failure")


def gh_api(path, attempts=3, pause=5):
    """The JSON that GitHub's API returns for PATH."""
    for attempt in range(1, attempts + 1):
        r = subprocess.run(["gh", "api", path], capture_output=True, text=True)
        if r.returncode == 0:
            return json.loads(r.stdout)
        print(f"ci-main-base: {path}: {r.stderr.strip()}", file=sys.stderr)
        if attempt < attempts:
            time.sleep(pause)
    raise SystemExit(1)


def checked(jobs):
    """Whether a run's jobs show that it chose its Rust jobs and ran the checks."""
    ended = {job["name"]: job["conclusion"] for job in jobs}
    return ended.get("Changes") == "success" and ended.get("Checks") in FINISHED


def find_base(api, repo, run_number):
    """The head of the newest push run on main before RUN_NUMBER that ran the checks."""
    runs = api(f"repos/{repo}/actions/workflows/ci.yml/runs"
               "?branch=main&event=push&status=completed&per_page=100")["workflow_runs"]
    for run in sorted(runs, key=lambda r: r["run_number"], reverse=True):
        if run["run_number"] >= run_number or run["conclusion"] not in FINISHED:
            continue
        if checked(api(f"repos/{repo}/actions/runs/{run['id']}/jobs?per_page=100")["jobs"]):
            return run["head_sha"]
    return ""


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--repo", required=True)
    parser.add_argument("--run-number", required=True, type=int)
    args = parser.parse_args()
    print(f"base={find_base(gh_api, args.repo, args.run_number)}")


if __name__ == "__main__":
    main()
