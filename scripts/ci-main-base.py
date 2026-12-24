#!/usr/bin/env python3
"""Print the commit that a CI run of a push to main compares against, as `base=SHA`.

    GH_TOKEN=... python3 scripts/ci-main-base.py --repo OWNER/NAME --run-number N [--accepted SHA]

A newer push to main replaces the CI run queued behind the running one, so the commit
before a push may have had no run. Comparing with it would skip the Rust jobs, and the
comparison of the API inventory, for the changes of every replaced push. The base is
instead the head of the newest earlier push run that ended without being cancelled, chose
its Rust jobs and passed the API inventory step, so each run covers everything pushed since
that one. An inventory that a run rejected is never a base. A run whose Rust jobs or other
checks failed still counts, as the commit before a push always has.

The search reads every page of the run history. When no run counts it ends with exit 1, and
so does a request that keeps failing, so no push is compared with an unchecked commit.

--accepted names a commit that a maintainer accepts as a base without a passing run, from the
repository variable CI_MAIN_ACCEPTED_BASE. It serves a repository without a passing run, and
an inventory change that the check rejects by design, such as a new release baseline. It
applies when the search reaches that commit's own run or finds nothing, so a newer passing
run takes over from it. The output then also holds `accepted=true`, and the workflow runs the
Rust jobs whatever changed, since nothing shows that they ran for that commit.
"""
import argparse
import json
import re
import subprocess
import sys
import time

ENDED = ("success", "failure")
API_STEP = "API compatibility inventory and fixtures"
PER_PAGE = 100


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
    """Whether a run's jobs show that it chose its Rust jobs and accepted the API inventory."""
    jobs = {job["name"]: job for job in jobs}
    steps = {s["name"]: s["conclusion"] for s in jobs.get("Checks", {}).get("steps") or []}
    return jobs.get("Changes", {}).get("conclusion") == "success" and steps.get(API_STEP) == "success"


def earlier_runs(api, repo, run_number):
    """The completed push runs on main before RUN_NUMBER, newest first."""
    page = 1
    while True:
        runs = api(f"repos/{repo}/actions/workflows/ci.yml/runs?branch=main&event=push"
                   f"&status=completed&per_page={PER_PAGE}&page={page}")["workflow_runs"]
        yield from (r for r in sorted(runs, key=lambda r: r["run_number"], reverse=True)
                    if r["run_number"] < run_number)
        if len(runs) < PER_PAGE:
            return
        page += 1


def find_base(api, repo, run_number, accepted=""):
    """The base commit and whether it is only the accepted one. The commit is empty if none counts."""
    for run in earlier_runs(api, repo, run_number):
        if run["conclusion"] in ENDED and checked(
                api(f"repos/{repo}/actions/runs/{run['id']}/jobs?per_page=100")["jobs"]):
            return run["head_sha"], False
        if run["head_sha"] == accepted:
            break
    return accepted, bool(accepted)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--repo", required=True)
    parser.add_argument("--run-number", required=True, type=int)
    parser.add_argument("--accepted", default="", help="a commit accepted as a base without a passing run")
    args = parser.parse_args()
    if args.accepted and not re.fullmatch(r"[0-9a-f]{40}", args.accepted):
        parser.error("CI_MAIN_ACCEPTED_BASE must be a full commit hash")
    base, accepted = find_base(gh_api, args.repo, args.run_number, args.accepted)
    if not base:
        sys.exit("ci-main-base: no earlier push run on main passed the API inventory check. Set the repository "
                 "variable CI_MAIN_ACCEPTED_BASE to the full hash of a reviewed commit to compare with it")
    print(f"base={base}")
    if accepted:
        print("accepted=true")


if __name__ == "__main__":
    main()
