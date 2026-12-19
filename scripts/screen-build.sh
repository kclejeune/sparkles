#!/usr/bin/env bash
# Build a native release server and copy it while its managed target is leased.
set -euo pipefail

if [ "$#" -lt 1 ]; then
  echo 'usage: screen-build.sh OUTPUT [native release cargo flags...]' >&2
  exit 2
fi
output=$(realpath -m "$1")
shift
if [ -n "${CARGO_BUILD_TARGET:-}" ]; then
  echo 'screen-build: CARGO_BUILD_TARGET is unsupported; supply a prebuilt binary instead' >&2
  exit 2
fi
need_features=
for arg in "$@"; do
  if [ -n "$need_features" ]; then
    if [ -z "$arg" ] || [[ "$arg" == -* ]]; then
      echo 'screen-build: --features requires a value' >&2
      exit 2
    fi
    need_features=
    continue
  fi
  case "$arg" in
    --features | -F) need_features=1 ;;
    --features=?* | -F?* | --no-default-features | --all-features | --locked | --offline | --frozen) ;;
    *)
      echo 'screen-build: only feature and dependency-resolution flags are supported; supply a prebuilt binary for other settings' >&2
      exit 2
      ;;
  esac
done
if [ -n "$need_features" ]; then
  echo 'screen-build: --features requires a value' >&2
  exit 2
fi
# Each archived source tree uses its own default target. Boxington normalizes that
# workspace/target pair while sharing immutable compiler results across revisions.
unset CARGO_TARGET_DIR
# A timed binary is built without learned incremental reuse, which can compile one side
# of an A/B pair differently and make it measurably slower.
export MBX_LEARNED_INCREMENTAL=false
exec mbx sparkles-task -- bash -euo pipefail -s -- "$output" "$@" << 'BUILD'
output=$1
shift
mbx build --release -p sparkles-server "$@"
mkdir -p "$(dirname "$output")"
# A private temporary name keeps overlapping builds of one output from clobbering each other.
tmp=$output.tmp.$$
cp target/release/sparkles "$tmp"
mv "$tmp" "$output"
BUILD
