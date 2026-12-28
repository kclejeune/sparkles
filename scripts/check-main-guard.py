#!/usr/bin/env python3
"""Check that nothing follows the `if __name__ == "__main__":` block of a Python file.

    check-main-guard.py [FILE...]

A direct run of a file executes the block before it reaches the statements below it. A
test module whose block calls unittest.main() exits there, so its later test classes never
run. The check reads the given files or scans tracked Python files outside vendored
trees by suffix or interpreter line. It prints `file:line` for each block that something
follows and exits with 1.
"""

import ast
import os
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def is_guard(node):
    if not isinstance(node, ast.If) or not isinstance(node.test, ast.Compare):
        return False
    test = node.test
    if len(test.ops) != 1 or not isinstance(test.ops[0], ast.Eq):
        return False
    sides = (test.left, test.comparators[0])
    return any(isinstance(s, ast.Name) and s.id == "__name__" for s in sides) and any(
        isinstance(s, ast.Constant) and s.value == "__main__" for s in sides
    )


def statement_after_guard(source):
    """The first top-level statement below the block, with the block's line, or None."""
    body = ast.parse(source).body
    for guard, following in zip(body, body[1:]):
        if is_guard(guard):
            return guard.lineno, following.lineno
    return None


def is_python(path):
    if path.endswith(".py"):
        return True
    if "." in os.path.basename(path):
        return False
    with open(path, "rb") as f:
        first = f.readline(200)
    return first.startswith(b"#!") and b"python" in first


def tracked():
    listed = subprocess.run(
        ["git", "ls-files", "-z", "--", ":(exclude)vendor/",
         ":(exclude)crates/sparkles-py/tests/rdflib_upstream/test/",
         ":(exclude)crates/sparkles-py/tests/rdflib_upstream/examples/"],
        cwd=ROOT, capture_output=True, check=True,
    ).stdout
    paths = (os.path.join(ROOT, os.fsdecode(p)) for p in listed.split(b"\0") if p)
    return [p for p in paths if os.path.isfile(p) and is_python(p)]


def main(argv):
    found = 0
    for path in argv or tracked():
        with open(path, "rb") as f:
            source = f.read()
        try:
            lines = statement_after_guard(source)
        except SyntaxError as error:
            print(f"{os.path.relpath(path)}: {error}")
            found += 1
            continue
        if lines:
            print(f"{os.path.relpath(path)}:{lines[0]}: line {lines[1]} follows the __main__ block; move the block to the end")
            found += 1
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
