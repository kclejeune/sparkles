#!/usr/bin/env bash
# Build one part of the workspace's tests and run in place or archive for CI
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
set -euo pipefail

cd "$(dirname "$0")/.."
part=${1:?expected core, owl or rest}
out=${2:?expected an output directory}
mkdir -p "$out"

case $part in
  core)
    # Alone, sparkles-core builds with fewer features than beside the packages that use it.
    # The build takes the features the workspace gives it, so the same tests compile.
    features=$(mbx tree --locked --workspace -e normal,build,dev --prefix none -f '{p}|{f}' |
      sed -n 's/^sparkles-core v[^|]*|\([^ ]*\).*/\1/p' | sort -u)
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
test_status=0
if [ "${DIRECT:-false}" = true ]; then
  # Keep both reports outside the managed target, including on test failure.
  mkdir -p "$out/reports"
  run_tests() {
    local label=$1 status=0
    shift
    rm -f target/nextest/ci/junit.xml
    mbx nextest run --locked "${packages[@]}" --profile ci "$@" || status=$?
    if [ -f target/nextest/ci/junit.xml ]; then
      mv target/nextest/ci/junit.xml "$out/reports/$label.xml"
    fi
    # Defer the first failure until the other suite and packaging finish.
    if [ "$test_status" -eq 0 ]; then
      test_status=$status
    fi
  }
  if [ "$part" = rest ]; then
    run_tests rest -E 'not group(=timing)'
    run_tests timing -E 'group(=timing)' --test-threads=1
    # When neither invocation reached the test runner, a cached executable
    # could belong to an earlier build.
    if [ "$test_status" -ne 0 ] && [ ! -f "$out/reports/rest.xml" ] && [ ! -f "$out/reports/timing.xml" ]; then
      exit "$test_status"
    fi
  else
    run_tests "$part"
  fi
elif [ "$part" = rest ]; then
  # List once under the same lease as all four filtered archive writes. The
  # group filter marks matching cases without dropping the other test names.
  mbx nextest list --locked "${packages[@]}" --profile ci --message-format json -E 'group(=timing)' |
    python3 scripts/ci-rest-shards.py "$out"
  for shard in rest-{1..3} timing; do
    mkdir -p "$out/$shard"
    mbx nextest archive --locked "${packages[@]}" -E "$(< "$out/$shard.filter")" \
      --zstd-level 1 --archive-file "$out/$shard/tests.tar.zst"
  done
else
  mkdir -p "$out/tests"
  mbx nextest archive --locked "${packages[@]}" --zstd-level -7 --archive-file "$out/raw.tar.zst"
fi
if [ "$part" = rest ]; then
  # The upload also runs after failures. Expose only a completed archive.
  tar --zstd -cf "$out/sparkles.tar.zst" target/debug/sparkles
  mkdir -p "$out/server"
  mv "$out/sparkles.tar.zst" "$out/server/"
fi
exit "$test_status"
