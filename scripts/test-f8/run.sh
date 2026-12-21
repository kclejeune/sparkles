#!/usr/bin/env bash
# Run from the checkout with a staged server and a new result directory.
set -euo pipefail
bin=${1:?usage: run.sh SERVER OUTPUT_DIRECTORY}
out=${2:?usage: run.sh SERVER OUTPUT_DIRECTORY}
here=$(dirname "$0")
mkdir -p "$(dirname "$out")"
mkdir "$out"
# The replays require Python assertions even on hosts with PYTHONOPTIMIZE set.
unset PYTHONOPTIMIZE
python3 "$here/restore.py" "$bin" | tee "$out/restore.json"
python3 "$here/restore.py" "$bin" --capture-after-jobs | tee "$out/after-jobs.json"
python3 "$here/demo21.py" "$bin" | tee "$out/demo21.log"
python3 "$here/demo24.py" "$bin" | tee "$out/demo24.json"
