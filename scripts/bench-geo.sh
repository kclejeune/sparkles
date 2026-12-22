#!/usr/bin/env bash
# GeoSPARQL benchmark: Sparkles with its spatial index against Sparkles without it, on
# the synthetic dataset of scripts/gen-geo.py, via hyperfine.
#
#   scripts/bench-geo.sh [N] [WORKDIR]
#
# Steps: generate N point features (plus lines, polygons and the administrative
# hierarchy) and the queries over them; load; time the index build (`sparkles index geo build`);
# serve the database with the index and time Q1-Q9; serve it again without the index
# (disabled) and time the same queries (Q10 is Q1 there; the spatial joins Q5 and Q6 pack
# their own trees there); then serve it with the index but the spatial join and
# nearest-neighbour rewrites switched off (SPARKLES_DISABLE_OPTIMIZATIONS) and time the
# PLAIN_QUERIES. Before timing, every server's answers to every query are fingerprinted
# with scripts/bench-answers.py (geometries compared by coordinates): neither the index
# nor the rewrites may change an answer. Results go to WORKDIR/results/geo-*.json and
# WORKDIR/results/geo-summary.md.
#
# Env: WARMUP (default 2), RUNS (default 10), ADMIN (administrative levels, default 3),
# SKIP_LOAD=1 to reuse the database, QUERIES="geo-q1-within …" to run a subset,
# PLAIN_QUERIES (default "geo-q7-knn"; the plain plans of Q5 and Q6 are cross products of
# 1M x 1,600 and 64k x 64k geometries, hours at N = 1M), PORT (default 3941), SPARKLES
# (default target/release/sparkles), SPARKLES_ARGS (extra `serve` flags), MAX_TIME
# (seconds per request, default 300), EXECUTION (eager, streaming or auto; empty by
# default) for the `execution` parameter of every query request, the answer checks and
# the timed requests alike.
set -euo pipefail

N=${1:-100000}
WORK=${2:-/tmp/sparkles-geo-bench}
WARMUP=${WARMUP:-2}
RUNS=${RUNS:-10}
ADMIN=${ADMIN:-3}
PLAIN_QUERIES=${PLAIN_QUERIES:-geo-q7-knn}
PORT=${PORT:-3941}
ROOT=$(cd "$(dirname "$0")/.." && pwd)
SPARKLES=${SPARKLES:-$ROOT/target/release/sparkles}
SPARKLES_ARGS=${SPARKLES_ARGS:-}
mkdir -p "$WORK/results" "$WORK/queries"
WORK=$(cd "$WORK" && pwd)
# A binary in the managed target runs as a copy, which collection cannot remove.
# shellcheck source=scripts/bench-tools.sh
source "$ROOT/scripts/bench-tools.sh"
SPARKLES=$(stage_binary "$SPARKLES")
cd "$WORK"
DB=$WORK/geo.db

if [ ! -f geo.nt ]; then
  echo "generating dataset ($N points, $ADMIN administrative levels)…"
  python3 "$ROOT/scripts/gen-geo.py" "$N" --admin "$ADMIN" --queries queries > geo.nt
fi
echo "dataset: $(wc -l < geo.nt) triples"

# merge <new.json> <dest.json>: replace/add hyperfine results by command name, in the
# hyperfine 1 layout (scripts/bench_hyperfine.py)
merge() {
  python3 "$ROOT/scripts/bench_hyperfine.py" merge "$1" "$2"
  rm -f "$1"
}

if [ -z "${SKIP_LOAD:-}" ]; then
  rm -rf "$DB"
  hyperfine --shell=sh --runs 1 --style basic --command-name load "$SPARKLES load --create --loc $DB geo.nt" \
    --export-json results/geo-load.new.json
  merge results/geo-load.new.json results/geo-load.json
  # the index build, from a disabled index each time
  hyperfine --shell=sh --runs 1 --style basic --prepare "$SPARKLES index geo disable --loc $DB" \
    --command-name build "$SPARKLES index geo build --loc $DB" --export-json results/geo-build.new.json
  merge results/geo-build.new.json results/geo-build.json
fi
"$SPARKLES" index geo build --loc "$DB" > /dev/null
"$SPARKLES" index geo status --loc "$DB" > results/geo-status.json

SPID=
# The server holds the store until its process exits, which can be after its port closes,
# and `index geo` refuses a store in use, so stop() waits for the server it started.
stop() {
  [ -n "$SPID" ] && { kill "$SPID" 2> /dev/null || true; }
  [ -n "$SPID" ] && { wait "$SPID" 2> /dev/null || true; }
  pid=$(ss -ltnp 2> /dev/null | grep ":$PORT " | sed -n 's/.*pid=\([0-9]*\).*/\1/p' | head -1 || true)
  [ -n "$pid" ] && { kill "$pid" 2> /dev/null || true; }
  for _ in $(seq 1 100); do
    ss -ltn 2> /dev/null | grep -q ":$PORT " || break
    sleep 0.1
  done
  SPID=
}
trap stop EXIT
serve() { # serve <log name> <flags…>: the database on $PORT
  local log=$1
  shift
  # shellcheck disable=SC2086 # SPARKLES_ARGS is a list of flags
  "$SPARKLES" --result-cache-mb 0 serve --data server --loc bench="$DB" --port "$PORT" --timeout 600 "$@" $SPARKLES_ARGS > "$log.log" 2>&1 &
  SPID=$!
  for _ in $(seq 1 600); do
    if curl -sf "localhost:$PORT/\$/geo/bench" > /dev/null 2>&1; then return 0; fi
    sleep 0.5
  done
  echo "timeout waiting for the server" >&2
  exit 1
}

mapfile -t NAMES < <(find queries -name '*.rq' -printf '%f\n' | sed 's|\.rq$||' | sort)
selected() { [ -z "${QUERIES:-}" ] || [[ " $QUERIES " == *" $1 "* ]]; }
ENDPOINT="localhost:$PORT/bench/sparql${EXECUTION:+?execution=$EXECUTION}"
q() { echo "curl -sf --max-time ${MAX_TIME:-300} -o /dev/null -H 'Accept: text/tab-separated-values' --data-urlencode query@queries/$1.rq '$ENDPOINT'"; }

# run <engine>: the answer check and the timings against the running server
run() {
  local engine=$1
  for n in "${NAMES[@]}"; do
    selected "$n" || continue
    r=$(python3 "$ROOT/scripts/bench-answers.py" "$ENDPOINT" "queries/$n.rq" results/geo-answers.json "$n" "$engine")
    printf '%-20s %-14s %s rows\n' "$n" "$engine" "$r"
  done
  for n in "${NAMES[@]}"; do
    selected "$n" || continue
    hyperfine --shell=sh --warmup "$WARMUP" --runs "$RUNS" --style basic --ignore-failure \
      --command-name "$engine" "$(q "$n")" --export-json "results/$n.new.json"
    merge "results/$n.new.json" "results/$n.json"
  done
}

# with the index
serve sparkles --geo bench
run sparkles
stop
# without it (the spatial index disabled, then enabled again for the next run)
"$SPARKLES" index geo disable --loc "$DB" > /dev/null
serve sparkles-scan
run sparkles-scan
stop
"$SPARKLES" index geo build --loc "$DB" > /dev/null
# with the index, the spatial join and nearest-neighbour rewrites off
if [ -n "$PLAIN_QUERIES" ]; then
  QUERIES_ALL=${QUERIES:-}
  QUERIES=$PLAIN_QUERIES
  SPARKLES_DISABLE_OPTIMIZATIONS=spatial_join,spatial_knn serve sparkles-plain --geo bench
  run sparkles-plain
  stop
  QUERIES=$QUERIES_ALL
fi

PYTHONPATH="$ROOT/scripts" python3 - "$WORK/results" "${NAMES[@]}" << 'EOF'
import json, os, sys
import bench_hyperfine
d, names = sys.argv[1], sys.argv[2:]
def load(f):
    return bench_hyperfine.by_command(f)
answers = json.load(open(f"{d}/geo-answers.json")) if os.path.exists(f"{d}/geo-answers.json") else {}
def ms(r):
    if any(e != 0 for e in r.get("exit_codes", [])):
        return "error"
    return f"{r['mean'] * 1000:.1f} ± {(r['stddev'] or 0) * 1000:.1f}"
out = ["| query | rows | with the index (ms) | without (ms) | speedup | rewrites off (ms) | same answer |",
       "|---|---:|---:|---:|---:|---:|:-:|"]
for n in names:
    rs, an = load(f"{d}/{n}.json"), answers.get(n, {})
    a, b, c = rs.get("sparkles"), rs.get("sparkles-scan"), rs.get("sparkles-plain")
    x, y, z = an.get("sparkles", {}), an.get("sparkles-scan", {}), an.get("sparkles-plain")
    same = "yes" if x and x.get("value") == y.get("value") and x.get("rows") != "error" else "**no**"
    if z is not None and z.get("value") != x.get("value"):
        same = "**no**"
    speed = f"{b['mean'] / a['mean']:.1f}×" if a and b and ms(a) != "error" and ms(b) != "error" else "—"
    out.append(f"| {n} | {x.get('rows', '—')} | {ms(a) if a else '—'} | {ms(b) if b else '—'} | {speed} | {ms(c) if c else '—'} | {same} |")
for f, label in (("geo-load", "load"), ("geo-build", "index build")):
    r = load(f"{d}/{f}.json")
    for v in r.values():
        out.append(f"\n{label}: {v['mean']:.2f} s")
if os.path.exists(f"{d}/geo-status.json"):
    s = json.load(open(f"{d}/geo-status.json"))
    if s.get("enabled"):
        m = s["memory"]
        out.append(f"\nindex: {s['rows']['base']} rows, {s['literals']} literals, "
                   f"{(m['treeBytes'] + m['geometryBytes']) / 2**20:.1f} MiB (tree {m['treeBytes'] / 2**20:.1f}, geometries {m['geometryBytes'] / 2**20:.1f})")
open(f"{d}/geo-summary.md", "w").write("\n".join(out) + "\n")
print("\n".join(out))
EOF
