#!/usr/bin/env bash
# Jena comparison on an admitted Boat worker.
#
#   scripts/jena-remote.sh [options] [-- jena.py options...]
#
# The JVM bindings and their native library are built here, before any instance exists,
# as `mise run bench:jena` builds them. The instance's image has no JDK and no Python, so
# the script ships the bench classpath, the native library with its libgcc_s, a Temurin
# JDK 21 and a standalone CPython from uv, with the jena.py scripts. The JDK is downloaded
# once into $SPARKLES_SCREEN_CACHE/tools (default ~/.cache/sparkles-screen).
#
# The worker stays warm after the run. jena.py runs detached on it with --no-build and the options after
# `--`, so a dropped SSH session loses nothing, and its progress log is polled. Its
# results directory, logs and env.txt (kernel, CPU, memory, Java) are downloaded to OUT.
#
# Options:
#   --executor E        admitted boat:bx_ID
#   --out DIR           results directory (default .artifacts/screen-jena/<UTC time>)
#   --extra-lib PATH    another native library to ship, repeatable. An arm uses it with
#                       -Dsparkles.native.path=@REMOTE@/repo/native/NAME
#   --no-build          ship the bindings as they are built
#
# Example, a feature switch against TDB2 and TIM:
#   scripts/jena-remote.sh -- --arm sparkles=sparkles-mem \
#     --arm "before=sparkles-mem;-Dsparkles.smallQueries=0" --arm tdb2=tdb2 --arm tim=tim
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
CACHE=${SPARKLES_SCREEN_CACHE:-$HOME/.cache/sparkles-screen}
# shellcheck source=scripts/remote-screen.sh
. "$ROOT/scripts/remote-screen.sh"
OUT=
BUILD=1
EXTRA_LIBS=()
POLL=${POLL:-30}
JDK_URL=https://api.adoptium.net/v3/binary/latest/21/ga/linux/x64/jdk/hotspot/normal/eclipse

die() {
  echo "screen-jena: $*" >&2
  exit 1
}
usage() {
  sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'
  exit "${1:-0}"
}
while [ $# -gt 0 ]; do
  case $1 in
    --out) OUT=$2 ;;
    --executor) EXECUTOR=$2 ;;
    --extra-lib) EXTRA_LIBS+=("$(realpath "$2")") ;;
    --no-build)
      BUILD=0
      shift
      continue
      ;;
    -h | --help) usage ;;
    --)
      shift
      break
      ;;
    *) usage 1 ;;
  esac
  shift 2 || usage 1
done
screen_check
for t in zstd uv curl; do command -v "$t" > /dev/null || die "$t is not on PATH"; done
OUT=$(realpath -m "${OUT:-$ROOT/.artifacts/screen-jena/$(date -u +%Y%m%dT%H%M%SZ)}")
mkdir -p "$OUT/logs"

if [ "$BUILD" = 1 ]; then
  echo "building the bindings"
  "$ROOT/scripts/jvm-native.sh" > "$OUT/logs/build.log" 2>&1 || die "the native build failed; see $OUT/logs/build.log"
  (cd "$ROOT/jvm" && ./gradlew --console=plain -q :sparkles-jena:bindingsBenchClasspath) >> "$OUT/logs/build.log" 2>&1 ||
    die "the Gradle build failed; see $OUT/logs/build.log"
fi
LIB=$ROOT/target/release/libsparkles_ffi.so
CLASSPATH_FILE=$ROOT/jvm/sparkles-jena/build/bindings-bench/classpath.txt
[ -e "$LIB" ] && [ -e "$CLASSPATH_FILE" ] || die "no built bindings; run without --no-build"

mkdir -p "$CACHE/tools"
JDK=$CACHE/tools/temurin21.tar.gz
if [ ! -e "$JDK" ]; then
  echo "downloading Temurin 21"
  curl -fsSL -o "$JDK.tmp" "$JDK_URL" && mv "$JDK.tmp" "$JDK"
fi
uv python install --quiet 3.12 > /dev/null 2>&1 || true
PYBIN=$(uv python find --managed-python 3.12) || die "no uv-managed CPython 3.12"
PY=$(dirname "$(dirname "$(readlink -f "$PYBIN")")")

STAGE=$OUT/stage
rm -rf "$STAGE"
mkdir -p "$STAGE/repo/scripts/bench-bindings" "$STAGE/repo/target/release" "$STAGE/repo/cp" \
  "$STAGE/repo/jvm/sparkles-jena/build/bindings-bench" "$STAGE/repo/native"
# the classpath, each entry copied to repo/cp/<n>-<name>
cp_remote=()
i=0
IFS=: read -r -a entries < "$CLASSPATH_FILE"
for e in "${entries[@]}"; do
  [ -e "$e" ] || continue
  n="$i-$(basename "$e")"
  cp -a "$e" "$STAGE/repo/cp/$n"
  cp_remote+=("@REMOTE@/repo/cp/$n")
  i=$((i + 1))
done
bb=$STAGE/repo/jvm/sparkles-jena/build/bindings-bench
(
  IFS=:
  echo "${cp_remote[*]}"
) > "$bb/classpath.txt"
cp "$bb/classpath.txt" "$bb/classpath-calls.txt"
cp "$LIB" "$STAGE/repo/target/release/"
cp "$(ldd "$LIB" | awk '/libgcc_s/ {print $3}')" "$STAGE/repo/native/"
for f in "${EXTRA_LIBS[@]}"; do cp "$f" "$STAGE/repo/native/"; done
cp "$ROOT"/scripts/bench-bindings/{jena.py,bench.py} "$STAGE/repo/scripts/bench-bindings/"
cp "$ROOT"/scripts/{gen-data.py,bench.sh,bench-answers.py} "$STAGE/repo/scripts/"
tar -C "$STAGE" -cf - repo | zstd -q -T0 -3 -o "$STAGE/repo.tar.zst"
tar -C "$(dirname "$PY")" -cf - "$(basename "$PY")" | zstd -q -T0 -3 -o "$STAGE/python.tar.zst"
cp "$JDK" "$STAGE/jdk.tar.gz"
COMMIT=$(git -C "$ROOT" rev-parse --short=12 HEAD)
DIRTY=$(git -C "$ROOT" status --porcelain --untracked-files=no | head -c1)
{
  printf 'BENCH_COMMIT=%q\n' "$COMMIT${DIRTY:+-dirty}"
  printf 'ARGS=('
  printf '%q ' "$@"
  printf ')\n'
} > "$STAGE/run.env"
cat > "$STAGE/remote.sh" << 'EOF'
#!/usr/bin/env bash
set -uo pipefail
cd "$(dirname "$0")"
source ./run.env
mkdir -p work
exec > >(tee -a work/progress.log) 2>&1
zstd -q -d -c repo.tar.zst | tar -xf -
zstd -q -d -c python.tar.zst | tar -xf -
mkdir -p jdk && tar -xzf jdk.tar.gz -C jdk --strip-components=1
export JAVA=$PWD/jdk/bin/java
export LD_LIBRARY_PATH=$PWD/repo/native
export BENCH_COMMIT
for i in "${!ARGS[@]}"; do ARGS[i]=${ARGS[i]//@REMOTE@/$PWD}; done
for classpath in repo/jvm/sparkles-jena/build/bindings-bench/classpath*.txt; do
  sed -i "s|@REMOTE@|$PWD|g" "$classpath"
done
PYBIN=$(ls -d "$PWD"/cpython-*/bin)/python3
{
  echo "kernel: $(uname -r)"
  echo "cpu: $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2- | sed 's/^ *//')"
  echo "cpus: $(grep -c ^processor /proc/cpuinfo)"
  echo "memory: $(free -m | awk '/Mem:/ {print $2}') MiB"
  echo "java: $("$JAVA" -version 2>&1 | head -1)"
} > work/env.txt
"$PYBIN" repo/scripts/bench-bindings/jena.py --no-build --workdir "$PWD/work" "${ARGS[@]}"
echo "exit $?" > work/done
EOF
echo "staged: $(du -ch "$STAGE"/*.zst "$STAGE"/jdk.tar.gz | tail -1 | cut -f1)"

ID=
destroy() {
  [ -n "$ID" ] || return 0
  echo "releasing the screen lock on $ID"
  screen_destroy > "$OUT/logs/destroy.log" 2>&1 || {
    echo "cleanup uncertain; reconcile $OUT/logs/destroy.log and the exact recorded units" >&2
    return 97
  }
  ID=
}
trap destroy EXIT
trap 'exit 130' INT TERM
screen_create || die "executor acquire failed; reconcile $OUT before retrying"
echo "instance $ID"
for f in repo.tar.zst python.tar.zst jdk.tar.gz run.env remote.sh; do
  screen_upload "$STAGE/$f" "$REMOTE/$f" >> "$OUT/logs/upload.log" 2>&1 || die "the upload of $f failed"
done
screen_launch remote.sh nohup.log
seen=0
fails=0
status=
while :; do
  sleep "$POLL"
  if ! r=$(screen_progress work "$((seen + 1))" 2> /dev/null); then
    fails=$((fails + 1))
    [ "$fails" -lt 10 ] || die "lost contact with $ID"
    continue
  fi
  fails=0
  while IFS= read -r line; do
    case $line in
      __DONE__*) status=${line#__DONE__ } ;;
      '') ;;
      *)
        echo "  $line"
        seen=$((seen + 1))
        ;;
    esac
  done <<< "$r"
  [ -z "$status" ] || break
done
screen_exec "cd $REMOTE/work && tar -czf ../results.tgz results logs env.txt progress.log configs" || die "packing Jena results failed"
screen_download "$REMOTE/results.tgz" "$OUT/results.tgz" > "$OUT/logs/download.log" 2>&1 || die "the download failed"
screen_unpack "$OUT/results.tgz" "$OUT" || die "extracting Jena results failed"
destroy
rm -f "$STAGE"/*.zst "$STAGE"/jdk.tar.gz
echo "status: $status; results in $OUT"

case $status in
  'exit 0') ;;
  'exit '*)
    code=${status#exit }
    case $code in '' | *[!0-9]*) die "invalid Jena exit record" ;; esac
    [ "$code" -ge 0 ] && [ "$code" -le 255 ] || die "invalid Jena exit record"
    exit "$code"
    ;;
  *) die "missing Jena exit record" ;;
esac
