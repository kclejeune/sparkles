#!/usr/bin/env bash
# Check the bounded state space, its negative control and fresh store traces.
set -euo pipefail
cd "$(dirname "$0")/.."

if [[ $(everystate --version) != "everystate 0.4.13" ]]; then
  echo "Install everystate 0.4.13 as described in formal/README.md" >&2
  exit 1
fi

mkdir -p .artifacts
out=$(mktemp -d "$PWD/.artifacts/commit-recovery.XXXXXXXX")
echo "Saving model results and traces in $out"
spec=formal/CommitRecovery.tla
everystate -json "$spec" | tee "$out/model.json"

status=0
everystate -json -config formal/EarlyAck.cfg "$spec" > "$out/fault.json" || status=$?
cat "$out/fault.json"
if [[ $status != 12 ]]; then
  echo "Expected a safety violation from EarlyAck.cfg, got exit $status" >&2
  exit 1
fi
python3 - "$out/fault.json" << 'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as stream:
    fault = json.load(stream)
actions = [step["action"] for step in fault["trace"]]
if (fault["status"] != "invariant" or fault["name"] != "Acknowledged"
        or actions != [None, "Write", "AckBeforeSync", "Crash", "Recover"]):
    sys.exit("Expected a lost acknowledgement after recovery")
PY

SPARKLES_TLA_TRACE_DIR="$out" mbx test -p sparkles-core --features failpoints \
  --test wal_mvcc_model_check -- commit_recovery::live_commit_recovery --exact
for cut in Torn Dirty Sync Record Publish Ack; do
  test -s "$out/$cut.jsonl"
  everystate conform -trace "$out/$cut.jsonl" "$spec"
done
