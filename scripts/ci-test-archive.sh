#!/usr/bin/env bash
# Build one part of the workspace's tests into nextest archives for CI's test shards
# (.github/workflows/ci.yml, docs/DEVELOPMENT.md "Continuous integration").
#
# The unit-test harnesses of sparkles-core and sparkles-owl take minutes to compile and use
# most of a runner's memory, so in one job they compile one after the other. Each has a job
# of its own, and a third job builds every other package:
#
#   core   sparkles-core, with the features that the whole workspace enables on it
#   owl    sparkles-owl
#   rest   every other package, the debug server binary and the timing tests' archive
#
# The parts are disjoint and cover the workspace, since `rest` excludes exactly the packages
# of the other two.
#
# Usage: scripts/ci-test-archive.sh core|owl|rest OUT_DIR
#   rest reads TIMING_BINARIES, a nextest filter for the timing tests' binaries.
set -euo pipefail

cd "$(dirname "$0")/.."
part=${1:?expected core, owl or rest}
out=${2:?expected an output directory}
mkdir -p "$out/tests"

case $part in
  core)
    # Alone, sparkles-core builds with fewer features than beside the packages that use it.
    # The build takes the features the workspace gives it, so the same tests compile.
    features=$(mbx tree --locked --workspace -e normal,build,dev --prefix none -f '{p}|{f}' \
      | sed -n 's/^sparkles-core v[^|]*|\([^ ]*\).*/\1/p' | sort -u)
    if [ -z "$features" ] || [ "$(wc -l <<< "$features")" -ne 1 ]; then
      echo "expected one feature set for sparkles-core in the workspace, got: '$features'" >&2
      exit 1
    fi
    packages=(-p sparkles-core --features "$features")
    ;;
  owl) packages=(-p sparkles-owl) ;;
  rest) packages=(--workspace --exclude sparkles-core --exclude sparkles-owl) ;;
  *)
    echo "unknown part '$part'" >&2
    exit 2
    ;;
esac

echo "$part: tests from $(date -u +%H:%M:%S)"
mbx nextest archive --locked "${packages[@]}" --zstd-level -7 --archive-file "$out/raw.tar.zst"
if [ "$part" = rest ]; then
  echo "$part: timing archive and server from $(date -u +%H:%M:%S)"
  mkdir -p "$out/timing" "$out/server"
  mbx nextest archive --locked "${packages[@]}" -E "${TIMING_BINARIES:?}" --zstd-level 3 \
    --archive-file "$out/timing/tests.tar.zst"
  tar --zstd -cf "$out/server/sparkles.tar.zst" target/debug/sparkles
fi
