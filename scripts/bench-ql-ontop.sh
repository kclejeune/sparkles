#!/usr/bin/env bash
# Run a fresh, memory-capped comparison. See scripts/ql-compare/README.md.
#   SPARKLES=/path/to/sparkles scripts/bench-ql-ontop.sh smoke [--rl]
#   scripts/bench-ql-ontop.sh npd|lubm|owl2bench-1|owl2bench-5 [--queries q1 q2 ...] [--rl]
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
WORK=${QL_WORK:-$ROOT/.artifacts/bench-ql}
mkdir -p "$WORK/cache" "$WORK/gcroots"
WORK=$(cd "$WORK" && pwd)
SPARKLES=${SPARKLES:-$ROOT/target/release/sparkles}
SPARKLES=$(command -v "$SPARKLES") || {
  echo "Set SPARKLES to a reasoning-enabled binary" >&2
  exit 1
}
SPARKLES=$(realpath "$SPARKLES")
ENGINES=sparkles
# shellcheck source=scripts/bench-lib.sh
source "$ROOT/scripts/bench-lib.sh"
case ${1:-} in
  smoke) ;;
  npd) fetch_pinned "$ROOT/scripts/ql-compare/pins.tsv" npd.tar.gz "$WORK/cache/npd.tar.gz" ;;
  lubm | owl2bench-1 | owl2bench-5)
    pins=$ROOT/scripts/bench-"${1%-*}"/pins.tsv
    while read -r name; do
      fetch_pinned "$pins" "$name" "$WORK/cache/$name"
    done < <(awk '!/^#/ && NF {print $1}' "$pins")
    if [[ $1 == owl2bench-* && -z ${JAVA8:-} ]]; then
      nix build --no-update-lock-file --inputs-from "$ROOT" nixpkgs#jdk8_headless --out-link "$WORK/gcroots/jdk8"
    fi
    ;;
  *)
    echo "usage: $0 smoke|npd|lubm|owl2bench-1|owl2bench-5 [--queries q1 q2 ...] [--rl]" >&2
    exit 2
    ;;
esac
if [[ -z ${ONTOP_HOME:-} ]]; then
  nix build --no-update-lock-file "$ROOT#ontop-cli" --out-link "$WORK/gcroots/ontop-cli"
  ONTOP_HOME=$WORK/gcroots/ontop-cli
fi
ONTOP_HOME=$(realpath "$ONTOP_HOME")
if [[ $1 == owl2bench-* ]]; then
  JAVA8=$(realpath "${JAVA8:-$WORK/gcroots/jdk8/bin/java}")
  export JAVA8
fi
export ONTOP_HOME
run=$(mktemp -d "$WORK/$1-$(date -u +%Y%m%dT%H%M%SZ)-XXXXXXXX")
echo "$run" >&2
cd "$run"
export ONTOP_JAVA_ARGS=-Xmx6g RAYON_NUM_THREADS=4 TZ=UTC
exec systemd-run --user --scope --unit="ontop-${run##*/}" \
  -p MemoryMax=12G -p MemorySwapMax=2G -p OOMPolicy=continue \
  python3 -I "$ROOT/scripts/ql-compare/run.py" "$SPARKLES" "$@"
