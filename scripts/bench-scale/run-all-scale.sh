#!/usr/bin/env bash
# Unified driver for the 1B-10B+ scale and honest-comparison benchmark suites.
#
# Runs the selected harnesses sequentially against a single memory-capped
# output tree (designed for `stanley`: 32 GiB RAM, 2 TB NVMe, MemoryMax=28G).
#
# Usage:
#   scripts/bench-scale/run-all-scale.sh [options]
#
# Options:
#   --scale smoke|10m|100m|1b|10b  Dataset scale preset (default: smoke)
#   --out <dir>                    Output root directory (default: .artifacts/bench-scale-10b/all-<scale>-<utc>)
#   --binary <path>                Path to sparkles binary (default: target/release/sparkles)
#   --memory-cap-gb <N>            systemd MemoryMax cap in GiB (default: 28)
#   --suite all|scale|honest|<id>  Select all, original 8 scale, 9 honest, or one suite name
#   --suites <list>                Comma-separated subset of suite names
#   --no-systemd                   Disable systemd-run MemoryMax wrapping
#   --allow-uncapped               Allow running uncapped when systemd-run user scope is unavailable
#   --keep-data                    Keep generated data and stores in each suite directory
#   --dry-run                      Validate harnesses and emit dry-run manifest/record files
#   -h, --help                     Show this help message
set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)

SCALE_SUITES="core,text,graphrag,geo,graph,reasoning,incremental,concurrency"
HONEST_SUITES="wdbench,write_churn,timetravel_acl,multitenant,streaming,shacl_shex,recovery_rto,rdfstar,update_federation"

SCALE="smoke"
OUT_DIR=""
BINARY="${SPARKLES:-$REPO_ROOT/target/release/sparkles}"
MEMORY_CAP_GB="28"
SUITES="$SCALE_SUITES"
NO_SYSTEMD=0
ALLOW_UNCAPPED=0
KEEP_DATA=0
DRY_RUN=0

usage() {
  sed -n '2,22p' "$0" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
  case "$1" in
    --scale)
      SCALE="$2"
      shift 2
      ;;
    --out)
      OUT_DIR="$2"
      shift 2
      ;;
    --binary)
      BINARY="$2"
      shift 2
      ;;
    --memory-cap-gb)
      MEMORY_CAP_GB="$2"
      shift 2
      ;;
    --suite)
      case "$2" in
        all) SUITES="${SCALE_SUITES},${HONEST_SUITES}" ;;
        scale) SUITES="$SCALE_SUITES" ;;
        honest) SUITES="$HONEST_SUITES" ;;
        *) SUITES="$2" ;;
      esac
      shift 2
      ;;
    --suites)
      SUITES="$2"
      shift 2
      ;;
    --no-systemd)
      NO_SYSTEMD=1
      shift 2
      ;;
    --allow-uncapped)
      ALLOW_UNCAPPED=1
      shift 2
      ;;
    --keep-data)
      KEEP_DATA=1
      shift 2
      ;;
    --dry-run)
      DRY_RUN=1
      shift 2
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

case "$SCALE" in
  smoke | 10m | 100m | 1b | 10b) ;;
  *)
    echo "error: --scale must be one of smoke, 10m, 100m, 1b, 10b (got: $SCALE)" >&2
    exit 2
    ;;
esac

if [ -z "$OUT_DIR" ]; then
  STAMP=$(date -u +"%Y%m%dT%H%M%SZ")
  OUT_DIR="$REPO_ROOT/.artifacts/bench-scale-10b/all-${SCALE}-${STAMP}"
fi
mkdir -p "$OUT_DIR"

COMMON_ARGS=(
  --scale "$SCALE"
  --binary "$BINARY"
  --memory-cap-gb "$MEMORY_CAP_GB"
)
if [ "$NO_SYSTEMD" -eq 1 ]; then
  COMMON_ARGS+=(--no-systemd)
fi
if [ "$ALLOW_UNCAPPED" -eq 1 ]; then
  COMMON_ARGS+=(--allow-uncapped)
fi
if [ "$KEEP_DATA" -eq 1 ]; then
  COMMON_ARGS+=(--keep-data)
fi
if [ "$DRY_RUN" -eq 1 ]; then
  COMMON_ARGS+=(--dry-run)
fi

IFS=',' read -r -a SUITE_ARR <<< "$SUITES"
FAILED=0
PORT_BASE=29100

for suite in "${SUITE_ARR[@]}"; do
  suite="${suite//[[:space:]]/}"
  [ -z "$suite" ] && continue
  script="$SCRIPT_DIR/scale_${suite}.py"
  if [ ! -f "$script" ]; then
    echo "error: unknown suite '$suite' (missing $script)" >&2
    exit 2
  fi
  echo "=== running scale suite: $suite (scale=$SCALE, cap=${MEMORY_CAP_GB}G) ==="
  suite_out="$OUT_DIR/$suite"
  if ! python3 "$script" "${COMMON_ARGS[@]}" --port-base "$PORT_BASE" --out "$suite_out"; then
    echo "warning: suite '$suite' exited non-zero" >&2
    FAILED=1
  fi
  PORT_BASE=$((PORT_BASE + 20))
done

echo "=== finished scale run: $OUT_DIR ==="
exit "$FAILED"
