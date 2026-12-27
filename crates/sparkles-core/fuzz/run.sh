#!/usr/bin/env bash
# Fuzz the index, vocabulary, log and record decoders: each target in turn for a time budget, at low
# priority, with libFuzzer's fork mode so one crash does not end the run. Needs a nightly
# toolchain and cargo-fuzz (README.md).
#
# Usage: run.sh [--time SECONDS] [--jobs N] [target...]
#   --time  seconds per target (default 1800)
#   --jobs  fuzzing processes per target (default 2; the machine is often shared)
#   target  core_index, core_meta, core_wal, core_records or core_database (default: all five)
# Opt-in (`mise run core:fuzz`), not part of `mise run ci`.
set -euo pipefail

fuzz="$(cd "$(dirname "$0")" && pwd)"
time=1800
jobs=2
targets=()
while [ $# -gt 0 ]; do
  case "$1" in
    --time)
      time="$2"
      shift 2
      ;;
    --jobs)
      jobs="$2"
      shift 2
      ;;
    -h | --help)
      sed -n '2,10p' "$0"
      exit 0
      ;;
    *)
      targets+=("$1")
      shift
      ;;
  esac
done
[ ${#targets[@]} -gt 0 ] || targets=(core_index core_meta core_wal core_records core_database)

if ! cargo +nightly fuzz --version > /dev/null 2>&1; then
  echo "run.sh: needs a nightly toolchain and cargo-fuzz:" >&2
  echo "  rustup toolchain install nightly --profile minimal" >&2
  echo "  cargo install cargo-fuzz --locked" >&2
  exit 2
fi

# cargo-fuzz compiles each crate as one unit, for which the instrumented sparkles-core needs
# more than 12 GiB of memory. With more units and two jobs it needs about 6 GiB. The flags
# of the environment come after cargo-fuzz's own.
export RUSTFLAGS="-Ccodegen-units=64 ${RUSTFLAGS:-}"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"

cd "$fuzz"
found=0
for target in "${targets[@]}"; do
  echo "== $target: ${time}s, $jobs jobs"
  mkdir -p "corpus/$target"
  # new inputs go to the first directory, and the tracked seeds stay as they are
  nice -n 19 cargo +nightly fuzz run -a "$target" "corpus/$target" "seeds/$target" -- \
    -fork="$jobs" -ignore_crashes=1 -ignore_timeouts=1 -ignore_ooms=1 \
    -max_total_time="$time" -max_len=65536 -timeout=10 -rss_limit_mb=2048 ||
    found=1
done

echo "artifacts (crashes, timeouts, out of memory):"
find artifacts -type f 2> /dev/null || true
# with ignored crashes libFuzzer ends well, so what it kept decides
[ -z "$(find artifacts -type f -print -quit 2> /dev/null)" ] || found=1
exit "$found"
