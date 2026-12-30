#!/usr/bin/env python3
"""Print the commit that a CI run of a push to main compares against, as `base=SHA`.

    GH_TOKEN=... python3 scripts/ci-main-base.py --repo OWNER/NAME --run-number N --head SHA
        [--accepted SHA | --rust]

A newer push to main replaces the CI run queued behind the running one, so the commit
before a push may have had no run. Comparing with it would miss the API inventory
changes of every replaced push. The base is the head of the newest earlier push run
that finished without cancellation and passed Changes and the API inventory step.
An inventory that a run rejected is never a base. A run whose Rust jobs or other
checks failed still counts, as the commit before a push always has.

The search reads the run history page by page. GitHub lists at most the newest 1,000 runs of
such a query, so a base older than those is not found. When no run counts the script ends with
exit 1, and so does a request that keeps failing, so no push is compared with an unchecked
commit.

--accepted names a commit that a maintainer accepts as a base without a passing run, from the
repository variable CI_MAIN_ACCEPTED_BASE. It serves a repository without a passing run, and
an inventory change that the check rejects by design, such as a new release baseline. The
commit needs no run of its own, since a push can carry several commits. It is the base when it
is HEAD or an ancestor of it, and newer than the commit that the search found, so a newer
passing run takes over from it. A commit of main that HEAD does not contain yet, as in a
rerun of an older push, is ignored, and one that main does not contain is an error. The output then also
holds `accepted=true`.

--rust instead prints `rust_base=SHA` only for a successful ancestor that actually
ran Rust and Clippy. An empty result leaves all Rust checks enabled.
"""
import argparse
from itertools import islice
import json
import re
import subprocess
import sys
import time

ENDED = ("success", "failure")
# Where a head stands from a commit that its history contains.
CONTAINS = ("ahead", "identical")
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


def passing_base(api, repo, run_number):
    """The head of the newest earlier run that counts, or an empty string."""
    for run in earlier_runs(api, repo, run_number):
        if run["conclusion"] in ENDED and checked(
                api(f"repos/{repo}/actions/runs/{run['id']}/jobs?per_page=100")["jobs"]):
            return run["head_sha"]
    return ""


def position(api, repo, base, head):
    """Where HEAD stands from BASE: ahead, behind, identical or diverged."""
    return api(f"repos/{repo}/compare/{base}...{head}?per_page=1")["status"]


def rust_base(api, repo, run_number, head):
    """Look past coalesced pushes and prose skips, but retry a failed build immediately."""
    # Bound the extra job lookups even after a long stretch of documentation edits.
    for run in islice(earlier_runs(api, repo, run_number), 20):
        if run["conclusion"] == "cancelled":
            continue
        if run["conclusion"] != "success":
            return ""
        jobs = api(f"repos/{repo}/actions/runs/{run['id']}/jobs?per_page=100")["jobs"]
        results = {job["name"]: job["conclusion"] for job in jobs}
        if len(results) != len(jobs) or results.get("Changes") != "success":
            return ""
        pair = (results.get("Rust (linux-amd64)"), results.get("Clippy (linux-amd64)"))
        if pair == ("skipped", "skipped"):
            continue
        sha = run["head_sha"]
        if (pair == ("success", "success") and re.fullmatch("[0-9a-f]{40}", sha)
                and position(api, repo, sha, head) == "ahead"):
            return sha
        return ""
    return ""


def find_base(api, repo, run_number, head, accepted=""):
    """The base commit and whether it is only the accepted one. The commit is empty if none counts."""
    found = passing_base(api, repo, run_number)
    if not accepted:
        return found, False
    if position(api, repo, accepted, head) not in CONTAINS:
        # A later commit of main waits for its turn, while one that main lacks is a mistake.
        if position(api, repo, accepted, "main") not in CONTAINS:
            raise SystemExit(f"ci-main-base: CI_MAIN_ACCEPTED_BASE names {accepted}, which is not in the history of "
                             "main. Correct the variable or remove it")
        return found, False
    if found and position(api, repo, found, accepted) in ("identical", "behind"):
        return found, False
    return accepted, True


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--repo", required=True)
    parser.add_argument("--run-number", required=True, type=int)
    parser.add_argument("--head", required=True, help="the commit that the run checks")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--rust", action="store_true", help="find a Rust and Clippy baseline")
    mode.add_argument("--accepted", default="", help="a commit accepted as a base without a passing run")
    args = parser.parse_args()
    if args.rust:
        print(f"rust_base={rust_base(gh_api, args.repo, args.run_number, args.head)}")
        return
    if args.accepted and not re.fullmatch(r"[0-9a-f]{40}", args.accepted):
        parser.error("CI_MAIN_ACCEPTED_BASE must be a full commit hash")
    base, accepted = find_base(gh_api, args.repo, args.run_number, args.head, args.accepted)
    if not base:
        sys.exit("ci-main-base: no earlier push run on main passed the API inventory check. Set the repository "
                 "variable CI_MAIN_ACCEPTED_BASE to the full hash of a reviewed commit to compare with it")
    print(f"base={base}")
    if accepted:
        print("accepted=true")


if __name__ == "__main__":
    main()
