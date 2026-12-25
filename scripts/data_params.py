#!/usr/bin/env python3
"""Records the parameters behind a generated data set, so that a later run reuses the
data only when it would generate the same.

    data_params.py check MANIFEST KEY=VALUE...   exit 0 when MANIFEST records exactly these
    data_params.py write MANIFEST KEY=VALUE...   record them, replacing MANIFEST atomically
    data_params.py lock FD                       lock the file open on descriptor FD

A generator removes the manifest before it touches the data and writes it once the data is
complete. An interrupted generation therefore leaves no manifest, and `check` treats a
missing or unreadable manifest as a difference. A failed check exits with 1 and prints the
reason. Python scripts import `difference` and `write`, and values compare as strings.

A run holds the lock of its work directory from before the check until it no longer reads
the data, so no other run replaces the data under it or writes a manifest for data it did
not make. A shell script opens LOCK_NAME on a descriptor and passes that to `lock`, and
holds the lock until it and every child that keeps the descriptor have exited. Python
scripts use `locked`. Both fail at once when another run holds the lock, and the lock file
stays in place, because removing it would let two runs lock different files.
"""

import contextlib
import fcntl
import json
import os
import sys
import tempfile

VERSION = 1
LOCK_NAME = ".data-params.lock"


class Busy(RuntimeError):
    """Another run holds the lock of the work directory."""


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
    directory, name = os.path.split(os.path.abspath(manifest))
    fd, tmp = tempfile.mkstemp(prefix=f".{name}.", suffix=".tmp", dir=directory)
    try:
        with open(fd, "w", encoding="utf-8") as f:
            os.fchmod(f.fileno(), 0o644)
            json.dump({"version": VERSION, "params": _strings(params)}, f, indent=2, sort_keys=True)
            f.write("\n")
        os.replace(tmp, manifest)
    except BaseException:
        os.unlink(tmp)
        raise


def lock(fd):
    """Lock the file open on FD, or raise Busy. The lock lasts as long as the open file."""
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        raise Busy("another run is using this work directory") from None


@contextlib.contextmanager
def locked(workdir):
    """Hold the lock of WORKDIR, which must exist, or raise Busy."""
    fd = os.open(os.path.join(workdir, LOCK_NAME), os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o644)
    try:
        lock(fd)
        yield
    finally:
        os.close(fd)


def main(argv):
    if len(argv) == 2 and argv[0] == "lock" and argv[1].isdigit():
        try:
            lock(int(argv[1]))
        except (Busy, OSError) as error:
            print(f"data_params: {error}", file=sys.stderr)
            return 1
        return 0
    if len(argv) < 3 or argv[0] not in ("check", "write") or not all("=" in a for a in argv[2:]):
        print("usage: data_params.py check|write MANIFEST KEY=VALUE... | lock FD", file=sys.stderr)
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
