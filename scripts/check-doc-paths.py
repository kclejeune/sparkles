#!/usr/bin/env python3
"""Check documentation `crates/sparkles…` citations and light/dark screenshot parity.

Scans README.md and docs/**/*.md (docs/plans is private and skipped), the
crates' README files, and with --code also the comments of the Rust sources. A path ends
at the first character that cannot be part of one. A trailing `:123` line number and
trailing punctuation are dropped, `…` and globs (`*`) are matched with glob, and
`{a,b}` alternatives are expanded. Paths inside a longer path or a URL, such as
`../../crates/x` or `crates.io/api/v1/crates/x`, are not citations of this repository and
are skipped, and so are the paths in PLANNED.

Also checks 1:1 parity between dark PNG screenshots in `docs/images/` and their
light-mode counterparts in `docs/images/light/`.

Exits 1 and lists `file:line: path` for each path that does not exist or parity mismatch.
"""

import glob
import itertools
import os
import re
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PATH = re.compile(r"(?<![A-Za-z0-9_./-])crates/sparkles[A-Za-z0-9_\-./*{},…]*")

# Files and crates that a spec describes before they are written.
PLANNED = {
    "crates/sparkles-core/src/branch.rs",  # F09
    "crates/sparkles-ffi",  # P04
    "crates/sparkles-fmt/benches",  # X02
    "crates/sparkles-node",  # P05
    "crates/sparkles-py/tests/test_parity.py",  # P06 Phase 1
    "crates/sparkles/bindings.toml",  # P06 Phase 1
    # Roadmap specs (2026-10-12)
    "crates/sparkles-core/src/algo",  # F14
    "crates/sparkles-core/src/batch.rs",  # C23
    "crates/sparkles-core/src/clock.rs",  # F20
    "crates/sparkles-core/src/formats.rs",  # X12
    "crates/sparkles-core/src/incr",  # F13
    "crates/sparkles-core/src/jsonld_frame",  # C24
    "crates/sparkles-core/src/jsonq",  # C24
    "crates/sparkles-core/src/mapping/mod.rs",  # F19
    "crates/sparkles-core/src/migrate",  # X12
    "crates/sparkles-core/src/patterns.rs",  # X11
    "crates/sparkles-core/src/sparql/algosvc.rs",  # F14
    "crates/sparkles-core/src/sparql/plancache.rs",  # X10
    "crates/sparkles-core/src/sparql/pool.rs",  # X08
    "crates/sparkles-core/src/spill",  # X08
    "crates/sparkles-core/src/storage",  # F20
    "crates/sparkles-core/src/storage/mod.rs",  # F20
    "crates/sparkles-core/src/store/derived.rs",  # F16
    "crates/sparkles-core/src/stored_mappings.rs",  # F19
    "crates/sparkles-fmt/src/shaclc",  # X02
    "crates/sparkles-owl",  # F21
    "crates/sparkles-py/src/ontology.rs",  # F21
    "crates/sparkles-reasoner/src/datalog.rs",  # C24
    "crates/sparkles-reasoner/src/demand.rs",  # F17
    "crates/sparkles-reasoner/src/equality.rs",  # F16
    "crates/sparkles-reasoner/src/explain.rs",  # F18
    "crates/sparkles-reasoner/src/facts.rs",  # F16
    "crates/sparkles-reasoner/src/justify.rs",  # F18
    "crates/sparkles-reasoner/src/qlrewrite.rs",  # F17
    "crates/sparkles-reasoner/src/tables.rs",  # F17
    "crates/sparkles-server/src/graphrag",  # C22
    "crates/sparkles-server/src/http/batch.rs",  # C23
    "crates/sparkles-server/src/http/mappings.rs",  # F19
    "crates/sparkles-server/src/http/ontology.rs",  # F21
    "crates/sparkles-server/src/http/views.rs",  # F13
    "crates/sparkles-server/src/map_cmd.rs",  # F19
    "crates/sparkles-server/src/ontology_cmd.rs",  # F21
    "crates/sparkles-server/src/triggers",  # C23
    "crates/sparkles-wasm",  # F20
    "crates/sparkles/src/handles/algorithms.rs",  # F14
    "crates/sparkles/src/handles/ontology.rs",  # F21
    "crates/sparkles/src/handles/views.rs",  # F13
}


def expand(path):
    """The alternatives of `{a,b}` groups."""
    parts = re.split(r"(\{[^{}]*\})", path)
    choices = [p[1:-1].split(",") if p.startswith("{") else [p] for p in parts]
    return ["".join(c) for c in itertools.product(*choices)]


def exists(path):
    if any(path == p or path.startswith(p + "/") for p in PLANNED):
        return True
    path = path.replace("…", "*")
    if "*" in path:
        return bool(glob.glob(os.path.join(ROOT, path), recursive=True))
    return os.path.exists(os.path.join(ROOT, path))


def clean(path):
    # a sentence or list ends with punctuation; `crates/x.rs:12` cites a line
    path = re.sub(r":[0-9][0-9,\-]*$", "", path)
    while path and path[-1] in ".,:;":
        path = path[:-1]
    # an unbalanced brace is the end of a code span such as `{crates/a, crates/b}`
    if path.count("{") != path.count("}"):
        path = path.split("{")[0].rstrip("/")
    return path


def doc_files(with_code):
    files = ["README.md"]
    files += sorted(glob.glob("docs/*.md", root_dir=ROOT))
    # Prune private scratch work before traversal; it can contain complete checkouts.
    for entry in sorted(os.scandir(os.path.join(ROOT, "docs")), key=lambda e: e.name):
        if entry.is_dir() and entry.name != "plans":
            files += sorted(
                glob.glob(f"docs/{entry.name}/**/*.md", root_dir=ROOT, recursive=True)
            )
    files += sorted(glob.glob("crates/*/README.md", root_dir=ROOT))
    files += sorted(glob.glob("crates/*/*/README.md", root_dir=ROOT))
    for name in ("CLAUDE.md", "AGENTS.md"):
        if os.path.exists(os.path.join(ROOT, name)):
            files.append(name)
    if with_code:
        files += sorted(glob.glob("crates/**/*.rs", root_dir=ROOT, recursive=True))
    return [
        f
        for f in files
        if "/target/" not in f and not (f.startswith("docs/benchmarks/") and "/runs/" in f)
    ]


def comment_text(line):
    """The comment part of a Rust line (`//` and `///` and `//!`), or ''."""
    i = line.find("//")
    return line[i:] if i >= 0 else ""


def check_screenshot_parity(root=ROOT):
    """Verify 1:1 parity between docs/images/*.png and docs/images/light/*.png."""
    images_dir = os.path.join(root, "docs", "images")
    light_dir = os.path.join(images_dir, "light")
    if not os.path.isdir(images_dir):
        return []
    dark = {
        entry.name
        for entry in os.scandir(images_dir)
        if entry.is_file() and entry.name.endswith(".png")
    }
    light = (
        {
            entry.name
            for entry in os.scandir(light_dir)
            if entry.is_file() and entry.name.endswith(".png")
        }
        if os.path.isdir(light_dir)
        else set()
    )
    problems = []
    for name in sorted(dark - light):
        problems.append(f"docs/images/{name}: missing light counterpart docs/images/light/{name}")
    for name in sorted(light - dark):
        problems.append(f"docs/images/light/{name}: orphan light screenshot without docs/images/{name}")
    return problems


def main():
    with_code = "--code" in sys.argv[1:]
    missing = []
    for rel in doc_files(with_code):
        is_rust = rel.endswith(".rs")
        with open(os.path.join(ROOT, rel), encoding="utf-8") as f:
            for n, line in enumerate(f, 1):
                text = comment_text(line) if is_rust else line
                for m in PATH.finditer(text):
                    path = clean(m.group(0))
                    if path.endswith("/") and path.count("/") == 1:
                        continue
                    for p in expand(path):
                        if not exists(p):
                            missing.append(f"{rel}:{n}: {p}")
    parity = check_screenshot_parity(ROOT)
    for m in missing:
        print(m)
    for p in parity:
        print(p)
    if missing or parity:
        if missing:
            print(f"{len(missing)} cited paths do not exist", file=sys.stderr)
        if parity:
            print(f"{len(parity)} screenshot light/dark parity issues", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
