#!/usr/bin/env python3
"""Assign whole nextest binaries to three rest archives and isolate the timing group."""
import json
from pathlib import Path
import re
import sys
import tomllib


def priorities(config):
    # The CI slow-test tiers are anchored test-name regexes. Other override
    # forms affect nextest scheduling only, never membership in a shard.
    for rule in config["profile"]["default"]["overrides"]:
        match = re.fullmatch(r"test\(/(.+)/\)", rule["filter"])
        if match and rule.get("priority", 0) > 0:
            yield re.compile(match[1]), rule["priority"]


def partition(suites, tiers):
    weights = {}
    timing = []
    for binary, suite in suites.items():
        if suite["status"] != "listed" or not re.fullmatch(r"[\w.:/-]+", binary):
            raise ValueError(f"unexpected nextest suite {binary}: {suite['status']}")
        weight = 0
        for name, case in suite["testcases"].items():
            if case["ignored"]:
                continue
            if case["filter-match"]["status"] == "matches":
                if binary not in timing:
                    timing.append(binary)
            else:
                # Use priority as a relative weight for known long tests.
                weight += next((p for regex, p in tiers if regex.search(name)), 1)
        weights[binary] = weight

    if not timing:
        raise ValueError("no runnable timing tests")
    shards = [[], [], []]
    loads = [0, 0, 0]
    for binary in sorted(weights, key=lambda b: (-weights[b], b)):
        index = min(range(3), key=lambda i: (loads[i], len(shards[i])))
        shards[index].append(binary)
        loads[index] += weights[binary]
    if not all(loads):
        raise ValueError("empty rest shard")
    return {**{f"rest-{i}": group for i, group in enumerate(shards, 1)}, "timing": timing}


if __name__ == "__main__":
    config = tomllib.loads(Path(".config/nextest.toml").read_text())
    groups = partition(json.load(sys.stdin)["rust-suites"], list(priorities(config)))
    for label, binaries in groups.items():
        print(f"{label}: {len(binaries)} binaries")
        expression = " | ".join(f"binary_id(={name})" for name in binaries)
        (Path(sys.argv[1]) / f"{label}.filter").write_text(expression + "\n")
