#!/usr/bin/env python3
"""Records the parameters behind a generated data set, so that a later run reuses the
data only when it would generate the same.

    data_params.py check MANIFEST KEY=VALUE...   exit 0 when MANIFEST records exactly these
    data_params.py write MANIFEST KEY=VALUE...   record them, replacing MANIFEST atomically

A generator removes the manifest before it touches the data and writes it once the data is
complete. An interrupted generation therefore leaves no manifest, and `check` treats a
missing or unreadable manifest as a difference. A failed check exits with 1 and prints the
reason. Python scripts import `difference` and `write`, and values compare as strings.
"""

import json
import os
import sys

VERSION = 1


def _strings(params):
    return {str(k): str(v) for k, v in params.items()}


def difference(manifest, params):
    """Why the data MANIFEST describes was not made with PARAMS, or None when it was."""
    name = os.path.basename(manifest)
    try:
        with open(manifest, encoding="utf-8") as f:
            record = json.load(f)
    except FileNotFoundError:
        return f"{name} is missing, so the parameters of the data are not known"
    except (OSError, ValueError) as error:
        return f"{name} is not readable: {error}"
    if not isinstance(record, dict) or record.get("version") != VERSION or not isinstance(record.get("params"), dict):
        return f"{name} is not a version {VERSION} parameter manifest"
    have, want = record["params"], _strings(params)
    changed = [
        f"{k} is {have.get(k, 'not recorded')}, not {want.get(k, 'recorded')}"
        for k in sorted(have.keys() | want.keys())
        if have.get(k) != want.get(k)
    ]
    return ", ".join(changed) or None


def write(manifest, params):
    """Record PARAMS in MANIFEST. Call it only once the data is complete."""
    tmp = f"{manifest}.tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump({"version": VERSION, "params": _strings(params)}, f, indent=2, sort_keys=True)
        f.write("\n")
    os.replace(tmp, manifest)


def main(argv):
    if len(argv) < 3 or argv[0] not in ("check", "write") or not all("=" in a for a in argv[2:]):
        print("usage: data_params.py check|write MANIFEST KEY=VALUE...", file=sys.stderr)
        return 2
    action, manifest = argv[:2]
    params = dict(a.split("=", 1) for a in argv[2:])
    if action == "write":
        write(manifest, params)
        return 0
    reason = difference(manifest, params)
    if reason:
        print(f"data_params: {reason}", file=sys.stderr)
    return 1 if reason else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
