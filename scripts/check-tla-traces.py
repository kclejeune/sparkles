"""Require complete live scenarios before asking everystate to match their steps."""

import json
from pathlib import Path
import subprocess
import sys


def scenarios():
    commit = "Write Sync Record Publish Ack".split()
    for cut, length in zip(("Torn", "Dirty", "Sync", "Record", "Publish", "Ack"), (1, 1, 2, 3, 4, 5)):
        prefix = [1] if cut == "Torn" else [1, 2]
        yield "CommitRecovery", cut, commit + commit[:length] + ["Crash", "Recover"], {
            "visible": prefix, "seals": prefix, "catalog": prefix,
        }

    for cut, batch, recovered in [
        ("Overlap", "Write Sync Publish Ack Handoff Publish Ack Publish Ack", [1, 2, 3]),
        ("Short", "PartialWrite Publish Ack", [1, 2]),
        ("FailedSync", "Write SyncError Publish Ack", [1, 2, 3]),
        ("LostSync", "Write SyncError Publish Ack", [1]),
    ]:
        overlap = "Enqueue Seal Write Sync Handoff Enqueue Enqueue Seal"
        actions = f"{overlap} {batch} Crash Recover".split()
        yield "GroupCommit", cut, actions, {"visible": recovered}

    yield "BackupGC", "LostSweep", (
        "Upload AdmitPublish Publish Upload AdmitPublish Publish Upload AdmitPublish Publish "
        "Prune Prune Mark Acquire Relist "
        "Retire Admit Complete Break Upload AdmitPublish Publish Abort"
    ).split(), {"blobs": [1, 2]}
    yield "BackupGC", "DelayedDelete", (
        "Upload AdmitPublish Publish Prune Mark Acquire Relist Retire Admit Break "
        "Upload AdmitPublish Publish Retry Complete Abort"
    ).split(), {"blobs": [4]}
    yield "BackupGC", "DelayedPublish", (
        "Upload AdmitPublish Publish Prune Upload AdmitPublish LoseWriter "
        "Mark Acquire Relist Finish Publish"
    ).split(), {"retained": [2]}


def complete(steps, actions, outcome):
    if [step["action"] for step in steps] != actions or steps[-1]["state"] != outcome:
        return False
    for step in steps:
        state = step.get("state")
        if not state:
            return False
        if step["action"] in ("PartialWrite", "SyncError"):
            if state.get("refused") != [2, 3] or state.get("visible") != []:
                return False
        if step["action"] == "Break" and state.get("ttl") != 0:
            return False
    return True


def main(directory):
    rejected = 0
    for model, cut, actions, outcome in scenarios():
        path = directory / f"{cut}.jsonl"
        steps = [json.loads(line) for line in path.read_text().splitlines()]
        if not complete(steps, actions, outcome):
            sys.exit(f"{path} missing required actions or outcome {outcome}")
        # Conformance alone accepts valid prefixes, even those before the fault.
        for length in range(len(steps)):
            if complete(steps[:length], actions, outcome):
                sys.exit(f"{cut} accepted a truncated trace of {length} observations")
            rejected += 1
        if complete([*steps[:-1], dict(steps[-1], state={"wrong": True})], actions, outcome):
            sys.exit(f"{cut} accepted an incorrect outcome")
        subprocess.run(["everystate", "conform", "-trace", path, f"formal/{model}.tla"], check=True)
    print(f"Rejected {rejected} truncated traces and every incorrect terminal state")


if __name__ == "__main__":
    main(Path(sys.argv[1]))
