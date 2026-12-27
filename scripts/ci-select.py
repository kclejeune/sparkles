#!/usr/bin/env python3
"""Only pull requests narrow the ordinary Rust jobs against the merge's base."""
import importlib.util
import os
from pathlib import Path
import re
import subprocess
import sys

ALL = {"core", "owl", "rest", "doctests", "clippy"}
PART = {"sparkles-core": "core", "sparkles-owl": "owl"}
BINDINGS = {"sparkles-node", "sparkles-py", "sparkles-ffi"}


def select(files, cc):
    """Only narrow changes whose inputs are known. Manifests can change feature unification."""
    jobs = set()
    crates = set()
    inputs = []
    for path in files:
        if path.startswith("crates/"):
            parts = path.split("/", 2)
            if len(parts) != 3 or parts[2] in ("Cargo.toml", "Cargo.lock", "build.rs"):
                return ALL
            if parts[1] in BINDINGS:
                # Clippy also checks the excluded binding workspaces.
                jobs.add("clippy")
                continue
            crates.add(parts[1])
        elif path.startswith(("js/engine/src/", "jvm/sparkles-jena/src/main/kotlin/")):
            # The facade checks named bindings against their source.
            jobs.add("rest")
            continue
        elif path.startswith(("js/", "jvm/", "website/", "deploy/", "nix/", "docs/images/", "docs/benchmarks/")):
            continue
        elif path.startswith("docs/") and path.endswith(".md") and path != "docs/API.md":
            continue
        elif path.startswith("ui/"):
            # The Rust jobs use a placeholder UI. Two tests read the source JSON.
            if path.startswith("ui/build/") or path.endswith(".json"):
                jobs.add("rest")
            continue
        else:
            # Shared roots, workflows, scripts, API inputs and unknown files.
            return ALL
        inputs.append(path)

    if inputs:
        # Use the lane selector's reverse dependencies, including dev dependencies
        # and literal cross-crate reads. Never silently ignore an unknown crate.
        chosen, _ = cc.choose(None, files=inputs)
        if not isinstance(chosen, list) or not chosen or not crates.issubset(chosen):
            return ALL
        jobs.add("clippy")
        jobs.update(PART.get(name, "rest") for name in chosen)
        if cc.LIBS.intersection(chosen):
            jobs.add("doctests")
    return jobs


def selection(base):
    if not re.fullmatch("[0-9a-f]{40}", base):
        return ALL
    try:
        # Compare endpoints directly. HEAD is the merge tested on a pull request.
        # Shallow checkouts need only the two trees.
        if subprocess.run(["git", "cat-file", "-e", base + "^{commit}"], capture_output=True).returncode:
            subprocess.run(["git", "fetch", "--no-tags", "--depth=1", "origin", base], check=True)
        diff = subprocess.check_output(["git", "diff", "--name-only", "--no-renames", "-z", base, "HEAD"])
        spec = importlib.util.spec_from_file_location("changed_crates", Path(__file__).with_name("changed-crates.py"))
        cc = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cc)
        return select(diff.decode().split("\0")[:-1], cc)
    except Exception as error:  # Any failure to prove a narrower selection runs everything.
        print(f"ci-select: running all Rust jobs ({error})", file=sys.stderr)
        return ALL


if __name__ == "__main__":
    chosen = selection(sys.argv[1]) if os.environ.get("GITHUB_EVENT_NAME") == "pull_request" else ALL
    for group in sorted(ALL):
        print(f"{group}={'true' if group in chosen else 'false'}")
