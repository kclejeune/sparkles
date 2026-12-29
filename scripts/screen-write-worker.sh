#!/usr/bin/env bash
# The remote half of scripts/writes-remote.sh: runs on the worker, in the directory
# that holds it, with bash, busybox, Python 3, curl and zstd.
#
#   bash screen-write-worker.sh   (settings come from ./run.env)
#
# Expects bin-<id>.zst (the binaries), data.nt.zst and write-bench next to it. Each binary
# loads its own store from the same data. Then ROUNDS rounds run, in which every variant of
# VARIANTS runs every scenario of SCENARIOS once, each run in a fresh server process pinned
# to SERVER_CPUS on a fresh copy of the variant's store, with the client pinned to
# CLIENT_CPUS. The order of the variants alternates between rounds, and so does the order
# of the scenarios. results/runs.tsv gets one line per run: the round, the variant, the
# scenario and write-bench's JSON. results/metrics-<run>.txt keeps the server's commit
# counters after the run. results/progress.log has the progress and results/done marks the
# end.
set -euo pipefail
cd "$(dirname "$0")"
# shellcheck source=/dev/null
source ./run.env
: "${PORT:=3999}"
R=results
mkdir -p "$R"
NCPU=$(grep -c ^processor /proc/cpuinfo)
ALL=0-$((NCPU - 1))
taskset -cp "${CLIENT_CPUS}" $$ > /dev/null
exec > >(tee -a "$R/progress.log") 2>&1
log() { echo "$(date -u +%H:%M:%S) $*"; }
fail() {
  log "FAILED: $*"
  echo "failed: $*" > "$R/done"
  exit 1
}
trap 'fail "line $LINENO"' ERR

loader() { # <dynamic flag> <path>
  if [ "$1" = 1 ] && [ "${NATIVE:-0}" != 1 ]; then echo "/lib64/ld-linux-x86-64.so.2 $2"; else echo "$2"; fi
}
{
  echo "kernel: $(uname -r)"
  echo "cpu: $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2- | sed 's/^ *//')"
  echo "cpus: $NCPU"
  echo "memory: $(free -m | awk '/Mem:/ {print $2}') MiB"
  [ "${NATIVE:-0}" = 1 ] || echo "loader: $(/lib64/ld-linux-x86-64.so.2 --version | head -1)"
  echo "root file system: $(df -T / | awk 'NR==2 {print $2, $1}')"
} > "$R/env.txt"

log "unpacking"
for f in bin-*.zst; do
  id=${f#bin-}
  id=${id%.zst}
  mkdir -p "$id"
  zstd -q -d -f "$f" -o "$id/sparkles"
  chmod +x "$id/sparkles"
done
zstd -q -d -f data.nt.zst -o data.nt
chmod +x write-bench
log "data: $(wc -l < data.nt) triples"

declare -A LOADED
mkdir -p stores
for v in $VARIANTS; do
  b=V_${v}_BIN
  b=${!b}
  d=DYNAMIC_$b
  if [ -z "${LOADED[$b]:-}" ]; then
    LOADED[$b]=1
    rm -rf "stores/$b"
    # Older comparison arms have no --create flag.
    create=()
    # shellcheck disable=SC2046 # the loader is a command line
    if $(loader "${!d}" "$b/sparkles") load --help | grep -w -- --create > /dev/null; then create=(--create); fi
    # shellcheck disable=SC2046 # the loader is a command line
    taskset -c "$ALL" $(loader "${!d}" "$b/sparkles") load "${create[@]}" --loc "stores/$b" data.nt > "$R/load-$b.log" 2>&1 || fail "load $b, see load-$b.log"
    # shellcheck disable=SC2046 # the loader is a command line
    if [ "${INDEX:-none}" != none ]; then
      if $(loader "${!d}" "$b/sparkles") index --help > /dev/null 2>&1; then
        case $INDEX in
          text) taskset -c "$ALL" $(loader "${!d}" "$b/sparkles") index text build --loc "stores/$b" >> "$R/load-$b.log" 2>&1 ;;
          geo) taskset -c "$ALL" $(loader "${!d}" "$b/sparkles") index geo build --loc "stores/$b" >> "$R/load-$b.log" 2>&1 ;;
          # the endpoint is never called: the servers run with --no-embedding
          embed) taskset -c "$ALL" $(loader "${!d}" "$b/sparkles") index vector create --loc "stores/$b" --name docs \
            --predicate urn:wb:emb --dim 8 --embed-url http://127.0.0.1:9/v1/embeddings --embed-model none \
            --embed-from urn:wb:p >> "$R/load-$b.log" 2>&1 ;;
          *) false ;;
        esac
      else
        case $INDEX in
          text) taskset -c "$ALL" $(loader "${!d}" "$b/sparkles") text-index --loc "stores/$b" >> "$R/load-$b.log" 2>&1 ;;
          geo) taskset -c "$ALL" $(loader "${!d}" "$b/sparkles") geo-index --loc "stores/$b" >> "$R/load-$b.log" 2>&1 ;;
          embed) taskset -c "$ALL" $(loader "${!d}" "$b/sparkles") vector create --loc "stores/$b" --name docs \
            --predicate urn:wb:emb --dim 8 --embed-url http://127.0.0.1:9/v1/embeddings --embed-model none \
            --embed-from urn:wb:p >> "$R/load-$b.log" 2>&1 ;;
          *) false ;;
        esac
      fi || fail "index ${INDEX:-none} on $b, see load-$b.log"
    fi
    # async:N defines N table views over the writers' literal predicate, each its own
    # circuit, which every serial-literal and writers commit touches
    case ${VIEWS:-none} in
      none) ;;
      async:*)
        for i in $(seq "${VIEWS#async:}"); do
          # shellcheck disable=SC2046 # the loader is a command line
          taskset -c "$ALL" $(loader "${!d}" "$b/sparkles") views put --loc "stores/$b" "v$i" \
            "SELECT ?s ?o WHERE { ?s <urn:wb:p> ?o FILTER(?o != \"view $i\") }" --wait 600 \
            >> "$R/load-$b.log" 2>&1 || fail "view v$i on $b, see load-$b.log"
        done
        ;;
      # graph:N defines N graph views over the same predicate, which share one view commit
      # per maintenance round
      graph:*)
        for i in $(seq "${VIEWS#graph:}"); do
          # shellcheck disable=SC2046 # the loader is a command line
          taskset -c "$ALL" $(loader "${!d}" "$b/sparkles") views put --loc "stores/$b" "v$i" --as-graph \
            "CONSTRUCT { ?s <urn:wb:view> ?o } WHERE { ?s <urn:wb:p> ?o FILTER(?o != \"view $i\") }" --wait 600 \
            >> "$R/load-$b.log" 2>&1 || fail "view v$i on $b, see load-$b.log"
        done
        ;;
      # one grouped COUNT view over the same predicate, maintained inside each commit
      commit:count)
        echo '{"query": "SELECT ?o (COUNT(?s) AS ?n) WHERE { ?s <urn:wb:p> ?o } GROUP BY ?o", "maintenance": "commit"}' > "$R/view.json"
        # shellcheck disable=SC2046 # the loader is a command line
        taskset -c "$ALL" $(loader "${!d}" "$b/sparkles") views put --loc "stores/$b" count \
          --def "$R/view.json" --wait 600 >> "$R/load-$b.log" 2>&1 || fail "view count on $b, see load-$b.log"
        ;;
      *) fail "unknown views ${VIEWS}" ;;
    esac
    log "$b loaded, index ${INDEX:-none}, views ${VIEWS:-none}"
  fi
done

# a paced run sends the writers' requests at WRITE_RATE per second in total
: "${WRITE_RATE:=0}"
PACE=
[ "$WRITE_RATE" = 0 ] || PACE="--write-rate $WRITE_RATE"
scenario_args() { # <scenario> -> write-bench arguments
  case $1 in
    serial-literal) echo "serial --op literal --changes $CHANGES" ;;
    serial-iri) echo "serial --op iri --changes $CHANGES" ;;
    serial-delete) echo "serial --op delete --changes $CHANGES" ;;
    writers) echo "writers --clients 4 --changes $WRITER_CHANGES $PACE" ;;
    writers16) echo "writers --clients 16 --changes $WRITER_CHANGES $PACE" ;;
    mixed) echo "mixed --clients 4 --readers 2 --changes $MIXED_CHANGES $PACE" ;;
    serial-message) echo "serial --op literal --message a-commit-message --changes $CHANGES" ;;
    writers-message) echo "writers --clients 4 --message a-commit-message --changes $WRITER_CHANGES $PACE" ;;
    writers16-message) echo "writers --clients 16 --message a-commit-message --changes $WRITER_CHANGES $PACE" ;;
    *) fail "unknown scenario $1" ;;
  esac
}

# A ready response can come from an older server while this one is starting.
# Match the IPv4 listener's socket inode to an open descriptor of our child.
owns_listener() {
  python3 - "$SPID" "$PORT" << 'PY'
import os
from pathlib import Path
import sys

pid, port = sys.argv[1:]
address = f"0100007F:{int(port):04X}"
with open("/proc/net/tcp") as tcp:
    listeners = [row[9] for row in map(str.split, tcp)
                 if row[1] == address and row[3] == "0A"]
if len(listeners) != 1:
    sys.exit(1)
for fd in Path(f"/proc/{pid}/fd").glob("*"):
    try:
        if os.readlink(fd) == f"socket:[{listeners[0]}]":
            sys.exit(0)
    except FileNotFoundError:
        continue  # A short-lived connection closed during the scan.
sys.exit(1)
PY
}

SPID=
trap '[ -n "$SPID" ] && kill "$SPID" 2> /dev/null; true' EXIT
printf 'round\tvariant\tscenario\tresult\n' > "$R/runs.tsv"
run=0
for round in $(seq "$ROUNDS"); do
  order=$VARIANTS
  if [ $((round % 2)) = 0 ]; then
    order=$(echo "$VARIANTS" | tr ' ' '\n' | tac | tr '\n' ' ')
  fi
  for sc in $SCENARIOS; do
    args=$(scenario_args "$sc") || fail "unknown scenario $sc"
    for v in $order; do
      run=$((run + 1))
      b=V_${v}_BIN
      b=${!b}
      f=V_${v}_FLAGS
      flags=
      sflags=
      [ "${INDEX:-none}" = embed ] && sflags=--no-embedding
      venv=()
      # the token delay-us=N adds N microseconds to every sync and write-through write of
      # the store's files (tests/support/iofault.c), standing in for a slower device
      for tok in ${!f}; do
        case $tok in
          delay-us=*) venv=(LD_PRELOAD="$PWD/libiofault.so" SPARKLES_IO_ROOT="$PWD/work" SPARKLES_IO_DELAY_US="${tok#delay-us=}") ;;
          *) flags+=" $tok" ;;
        esac
      done
      d=DYNAMIC_$b
      rm -rf srv work
      mkdir -p work
      cp -r "stores/$b" work/store
      # shellcheck disable=SC2046,SC2086 # the loader and the flags are command lines
      taskset -c "$SERVER_CPUS" env ${venv[@]+"${venv[@]}"} $(loader "${!d}" "$b/sparkles") --result-cache-mb 0 $flags serve --data srv \
        --loc bench=work/store --port "$PORT" --timeout 600 --no-access-log $sflags > "$R/server-$run.log" 2>&1 &
      SPID=$!
      ready=0
      for _ in $(seq 300); do
        curl --noproxy '*' --max-time 1 -sf -o /dev/null "127.0.0.1:$PORT/api/v1/server/ready" && {
          ready=1
          break
        }
        kill -0 "$SPID" 2> /dev/null || fail "server $v exited, see server-$run.log"
        sleep 0.1
      done
      [ "$ready" = 1 ] || fail "server $v did not become ready"
      owns_listener || fail "server $v (pid $SPID) does not own 127.0.0.1:$PORT, see server-$run.log"
      # shellcheck disable=SC2046,SC2086 # scenario_args is a list of arguments
      out=$(taskset -c "$CLIENT_CPUS" $(loader "$DYNAMIC_CLIENT" ./write-bench) --addr "127.0.0.1:$PORT" --ds bench --people "$PEOPLE" $args | tail -1) || {
        log "run $run ($v $sc) FAILED: $out"
        out="{\"error\":true}"
      }
      curl --noproxy '*' -s "127.0.0.1:$PORT/\$/metrics" | grep -E '^sparkles_(group_commit|commit_sync)' > "$R/metrics-$run.txt" || true
      # the server's peak resident memory, which includes the speculative index state
      grep -E '^VmHWM' "/proc/$SPID/status" >> "$R/metrics-$run.txt" 2> /dev/null || true
      kill "$SPID"
      wait "$SPID" 2> /dev/null || true
      SPID=
      printf '%s\t%s\t%s\t%s\n' "$round" "$v" "$sc" "$out" >> "$R/runs.tsv"
      log "round $round $sc $v done"
    done
  done
done
log "finished"
echo ok > "$R/done"
