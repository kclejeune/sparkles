#!/usr/bin/env bash
# Invoke under an mbx sparkles-task lease from each source checkout. Use the
# exact rlib and native search paths reported by this build, never a glob.
set -euo pipefail
out=$(realpath -m "${1:?output binary}")
mkdir -p "$(dirname "$out")"
mbx build --locked --release -p sparkles-core --lib --message-format=json-render-diagnostics > "$out.build.jsonl"
python3 - "$out" "$(dirname "$0")/execution-window.rs" << 'PY'
import json, pathlib, subprocess, sys
out, driver = sys.argv[1:]
lib = None
paths = []
for line in open(out + ".build.jsonl"):
    record = json.loads(line)
    if record["reason"] == "build-script-executed":
        for path in record["linked_paths"]:
            paths.extend(["-L", path])
    if record["reason"] == "compiler-artifact" and record["target"]["name"] == "sparkles_core":
        lib, = [f for f in record["filenames"] if f.endswith(".rlib")]
if not lib:
    sys.exit("missing sparkles_core artifact")
subprocess.run(["rustc", "--edition=2024", "-O", driver, "--extern", "sparkles_core=" + lib,
                "-L", "dependency=" + str(pathlib.Path(lib).parent / "deps"), *paths, "-o", out], check=True)
PY
