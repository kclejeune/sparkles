#!/usr/bin/env bash
# Fuzz the Bolt codec and state machine: each target in turn for a time budget, at low
# priority, with libFuzzer's fork mode so one crash does not end the run. Needs a nightly
# toolchain and cargo-fuzz (README.md).
#
# Usage: run.sh [--time SECONDS] [--jobs N] [target...]
#   --time  seconds per target (default 1800)
#   --jobs  fuzzing processes per target (default 2; the machine is often shared)
#   target  bolt_chunks, bolt_packstream, bolt_state (default: all three)
# Opt-in (`mise run bolt:fuzz`), not part of `mise run ci`.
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
[ ${#targets[@]} -gt 0 ] || targets=(bolt_chunks bolt_packstream bolt_state)

if ! cargo +nightly fuzz --version > /dev/null 2>&1; then
  echo "run.sh: needs a nightly toolchain and cargo-fuzz:" >&2
  echo "  rustup toolchain install nightly --profile minimal" >&2
  echo "  cargo install cargo-fuzz --locked" >&2
  exit 2
fi

cd "$fuzz"
# seeds: a RUN, a HELLO and two chunks, which the fuzzer varies
for target in "${targets[@]}"; do
  mkdir -p "corpus/$target"
  case "$target" in
    bolt_chunks) printf '\003\000\002\260\017\000\000\000\000' > "corpus/$target/seed" ;;
    bolt_packstream)
      printf '\263\020\210RETURN 1\242\201a\221\001\201b\264\112\001\002\003\004\240' \
        > "corpus/$target/seed"
      ;;
    bolt_state)
      printf '\000\046\002\261\001\242\212user_agent\201a\212bolt_agent\241\207product\201a\017\002\261\152\241\206scheme\204none\015\002\263\020\210RETURN 1\240\240\006\001\261\077\241\201n\001\002\002\260\017' \
        > "corpus/$target/seed"
      ;;
  esac
done

found=0
for target in "${targets[@]}"; do
  echo "== $target: ${time}s, $jobs jobs"
  nice -n 19 cargo +nightly fuzz run -a "$target" -- \
    -fork="$jobs" -ignore_crashes=1 -ignore_timeouts=1 -ignore_ooms=1 \
    -max_total_time="$time" -max_len=4096 -timeout=10 -rss_limit_mb=2048 ||
    found=1
done

echo "artifacts (crashes, timeouts, out of memory):"
find artifacts -type f 2> /dev/null || true
# with ignored crashes libFuzzer ends well, so what it kept decides
[ -z "$(find artifacts -type f -print -quit 2> /dev/null)" ] || found=1
exit "$found"
