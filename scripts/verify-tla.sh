#!/usr/bin/env bash
# Check each bounded state space, its negative control and fresh store traces.
set -euo pipefail
cd "$(dirname "$0")/.."

if [[ $(everystate --version) != "everystate 0.4.13" ]]; then
  echo "Install everystate 0.4.13 as described in formal/README.md" >&2
  exit 1
fi

mkdir -p .artifacts
out=$(mktemp -d "$PWD/.artifacts/tla.XXXXXXXX")
echo "Saving model results and traces in $out"
python3 scripts/check-tla.py "$out" "${TLA2TOOLS:-.artifacts/tla2tools.jar}"

export SPARKLES_TLA_TRACE_DIR="$out"
mbx test -p sparkles-core --features failpoints --test wal_mvcc_model_check -- \
  commit_recovery::live_commit_recovery group_commit::live_group_commit --exact
mbx test -p sparkles-backup --test gc_lease

conform() {
  local spec=$1 cut
  shift
  for cut in "$@"; do
    test -s "$out/$cut.jsonl"
    everystate conform -trace "$out/$cut.jsonl" "formal/$spec.tla"
  done
}
conform CommitRecovery Torn Dirty Sync Record Publish Ack
conform BackupGC LostSweep
conform GroupCommit Overlap Short FailedSync LostSync
