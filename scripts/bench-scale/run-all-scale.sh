#!/usr/bin/env bash
# Unified driver for the 1B-10B+ scale stress-test benchmark suite.
#
# Runs all eight scale harnesses sequentially against a single memory-capped
# output tree (designed for `stanley`: 32 GiB RAM, 2 TB NVMe, MemoryMax=28G).
#
# Usage:
#   scripts/bench-scale/run-all-scale.sh [options]
#
# Options:
#   --scale smoke|100m|1b|10b   Dataset scale preset (default: smoke)
#   --out <dir>                 Output root directory (default: .artifacts/bench-scale-10b/all-<scale>-<utc>)
#   --binary <path>             Path to sparkles binary (default: target/release/sparkles)
#   --memory-cap-gb <N>         systemd MemoryMax cap in GiB (default: 28)
#   --suites <list>             Comma-separated subset (default: core,text,graphrag,geo,graph,reasoning,incremental,concurrency)
#   --no-systemd                Disable systemd-run MemoryMax wrapping
#   --allow-uncapped            Allow running uncapped when systemd-run user scope is unavailable
#   --keep-data                 Keep generated data and stores in each suite directory
#   --dry-run                   Validate harnesses and emit dry-run manifest/record files
#   -h, --help                  Show this help message
set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)

SCALE="smoke"
OUT_DIR=""
BINARY="${SPARKLES:-$REPO_ROOT/target/release/sparkles}"
MEMORY_CAP_GB="28"
SUITES="core,text,graphrag,geo,graph,reasoning,incremental,concurrency"
NO_SYSTEMD=0
ALLOW_UNCAPPED=0
KEEP_DATA=0
DRY_RUN=0

usage() {
  sed -n '2,21p' "$0" | sed 's/^# \{0,1\}//'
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
    --suites)
      SUITES="$2"
      shift 2
      ;;
    --no-systemd)
      NO_SYSTEMD=1
      shift
      ;;
    --allow-uncapped)
      ALLOW_UNCAPPED=1
      shift
      ;;
    --keep-data)
      KEEP_DATA=1
      shift
      ;;
    --dry-run)
      DRY_RUN=1
      shift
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
  smoke | 100m | 1b | 10b) ;;
  *)
    echo "error: --scale must be one of smoke, 100m, 1b, 10b (got: $SCALE)" >&2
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
