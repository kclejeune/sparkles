#!/usr/bin/env bash
# Check, in minutes, the generated and copied files that merged lanes most often leave out
# of step, before a batch gate spends an hour finding them.
#
# It runs these checks, each with its log in .artifacts/premerge/<check>.log, and prints a
# line for each and the fix for each failure:
#   client-ts     the TypeScript client's OpenAPI types match docs/openapi.json and the
#                 explanation contract type-checks (node:client:check)
#   client-rust   the Rust client's OpenAPI models match docs/openapi.json (client:types:check)
#   lock-py, lock-node, lock-ffi
#                 each binding workspace's Cargo.lock resolves as it is (`mbx metadata
#                 --locked`), which fails when the root Cargo.lock changed without it
#   py-parity     every `planned:` Python entry of crates/sparkles/bindings.toml is in the
#                 DEFERRED set of crates/sparkles-py/tests/test_parity.py, every `skip:` entry
#                 is one the test allows, and no DEFERRED key is stale
#   nix-pins      the Nix packages evaluate against Cargo.lock, which fails when a lock
#                 refresh moves a crate that a Nix file pins, such as wasm-bindgen in
#                 nix/fmt-wasm.nix
#   doc-paths     cited source paths and documentation entry-page links (lint:doc-paths)
#   licenses      the third-party licence files match the Cargo locks (licenses:rust:check)
#   bench-scripts the script unit tests, which include the CI task-profile test, and the
#                 crash harness's tests (test:bench-scripts)
#
# Before the checks, a `target` link that Boxington's collection left dangling is repaired
# by placing a fresh managed target with `mbx sparkles-task`.
#
# Usage: scripts/premerge.sh [--fix] [--jobs N] [check...]
#   --fix   regenerate what can be regenerated (client:gen, client:types, py:lock, node:lock,
#           jvm:lock and licenses) before checking, and list the files that changed, to commit
#   --jobs N   run up to N independent checks together (default 2)
#   check   run only these checks
set -euo pipefail

# Keep each command and nested mise task in one private process group. Bash
# handles a trapped signal immediately during wait, unlike a foreground command.
run_group() {
  local pid status=0 cancel=0
  trap 'cancel=130' INT
  trap 'cancel=143' TERM
  set -m
  MISE_TASK_PGID_MANAGED=1 "$@" &
  pid=$!
  set +m
  trap 'stop_group "$pid"' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  # A signal might have arrived between starting the group and saving its pid.
  [ "$cancel" -eq 0 ] || exit "$cancel"
  wait "$pid" || status=$?
  trap - EXIT INT TERM
  return "$status"
}

stop_group() {
  trap '' INT TERM
  # The leader can exit before the checks. Drain the whole group under the
  # checkout lock, including tasks which ignore TERM, then reap the leader.
  kill -TERM -- "-$1" 2> /dev/null || true
  python3 - "$1" << 'PY'
import os, signal, sys, time

group = int(sys.argv[1])
try:
    for delay in (2, 3):
        deadline = time.monotonic() + delay
        while time.monotonic() < deadline:
            os.killpg(group, 0)
            time.sleep(0.025)
        os.killpg(group, signal.SIGKILL)
except ProcessLookupError:
    pass
PY
  wait "$1" 2> /dev/null || true
}

main() {
  cd "$(dirname "$0")/.."
  all=(client-ts client-rust lock-py lock-node lock-ffi nix-pins py-parity doc-paths licenses bench-scripts)
  out=.artifacts/premerge
  if [ "${1:-}" = --record ]; then
    # Only the leased supervisor creates the run directory. A missing receipt,
    # including a task that mise never started, must fail the whole run.
    local name=$2 task=$3
    [[ " ${all[*]} " == *" $name "* && -d $out/state ]] || return 2
    if mise run "$task" > "$out/$name.log" 2>&1; then
      echo "$SECONDS" > "$out/state/$name"
      printf 'PASS %-14s %4ds\n' "$name" "$SECONDS"
    else
      printf 'FAIL %-14s %4ds  log: %s\n' "$name" "$SECONDS" "$out/$name.log"
      return 1
    fi
    return 0
  fi

  jobs=2
  fix=
  checks=()
  while [ $# -gt 0 ]; do
    case $1 in
      --fix) fix=1 ;;
      --jobs)
        jobs=${2:?--jobs needs a positive integer}
        [[ $jobs =~ ^[1-9][0-9]*$ ]] || return 2
        shift
        ;;
      -h | --help)
        sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'
        exit 0
        ;;
      -*)
        echo "premerge.sh: unknown option $1" >&2
        exit 2
        ;;
      *) checks+=("$1") ;;
    esac
    shift
  done
  graph=()
  if [ ${#checks[@]} -eq 0 ]; then
    checks=("${all[@]}")
    graph=(_premerge:checks)
  else
    for c in "${checks[@]}"; do
      [ ${#graph[@]} -eq 0 ] || graph+=(:::)
      graph+=("_premerge:$c")
    done
  fi
  for c in "${checks[@]}"; do
    [[ " ${all[*]} " == *" $c "* ]] || {
      echo "premerge.sh: unknown check $c (one of: ${all[*]})" >&2
      exit 2
    }
  done

  mkdir -p .artifacts
  exec 9> .artifacts/premerge.lock
  # The parent holds fd 9 across repairs and checks. macOS has no flock command.
  python3 -c 'import fcntl; fcntl.flock(9, fcntl.LOCK_EX | fcntl.LOCK_NB)' 2> /dev/null || {
    echo "another premerge is active in this checkout" >&2
    return 1
  }
  rm -rf "$out"
  mkdir -p "$out/state"
  start=$SECONDS
  repair_target || return 1

  if [ -n "$fix" ]; then
    local fix_failed=0
    before=$(git status --porcelain)
    for t in node:client:gen client:types py:lock node:lock jvm:lock licenses; do
      echo "fix: mise run $t"
      if ! run_group mise run "$t" > "$out/fix-${t//:/_}.log" 2>&1; then
        echo "fix: $t failed, see $out/fix-${t//:/_}.log"
        fix_failed=1
      fi
    done
    after=$(git status --porcelain)
    if [ "$before" != "$after" ]; then
      echo "fix: these files changed and need a commit:"
      # diff exits 1 when the lists differ, which is the expected case here
      { diff <(echo "$before") <(echo "$after") || [ $? -eq 1 ]; } | sed -n 's/^> /  /p'
    else
      echo "fix: nothing changed"
    fi
    [ "$fix_failed" -eq 0 ] || return 1
  fi

  local status=0
  PATH="$PWD/scripts:$PATH" run_group mbx sparkles-task -- mise run --output interleave --continue-on-error \
    --jobs "$jobs" "${graph[@]}" || status=$?
  failed=()
  for c in "${checks[@]}"; do
    if [ ! -s "$out/state/$c" ]; then
      failed+=("$c")
      [ -f "$out/$c.log" ] || echo "check did not run" > "$out/$c.log"
    fi
  done
  if [ ${#failed[@]} -eq 0 ]; then
    if [ "$status" -ne 0 ]; then
      echo "premerge graph failed with status $status" >&2
      return 1
    fi
    echo "premerge passed in $((SECONDS - start))s"
    return 0
  fi
  for c in "${failed[@]}"; do
    printf '\n==== %s: %s\n' "$c" "$(hint "$c")"
    tail -n 20 "$out/$c.log"
  done
  printf '\npremerge failed: %s\n' "${failed[*]}"
  return 1
}

# Boxington collects a whole managed target whose lease no command holds, and it can leave
# `target` as a link to a directory that no longer exists. A step that writes under it then
# fails with "File exists" or "Not a directory". `mbx sparkles-task` places a fresh target
# before it runs its command, so an empty command under it repairs the link.
repair_target() {
  [ -L target ] && [ ! -e target ] || return 0
  echo "premerge: target links to a collected directory, placing a fresh one with mbx sparkles-task"
  if PATH="$PWD/scripts:$PATH" run_group mbx sparkles-task -- true > "$out/repair-target.log" 2>&1 && [ -e target ]; then
    return 0
  fi
  echo "premerge: could not repair the dangling target link, see $out/repair-target.log" >&2
  return 1
}

hint() {
  case $1 in
    client-ts) echo "run 'mise run node:client:gen' (or premerge.sh --fix) and commit js/client/src/openapi.d.ts, or fix js/scripts/explanation-contract.ts" ;;
    client-rust) echo "run 'mise run client:types' (or premerge.sh --fix) and commit crates/sparkles-client/src/types/generated.rs" ;;
    lock-py) echo "run 'mise run py:lock' (or premerge.sh --fix) and commit crates/sparkles-py/Cargo.lock" ;;
    lock-node) echo "run 'mise run node:lock' (or premerge.sh --fix) and commit crates/sparkles-node/Cargo.lock" ;;
    lock-ffi) echo "run 'mise run jvm:lock' (or premerge.sh --fix) and commit crates/sparkles-ffi/Cargo.lock" ;;
    py-parity) echo "add the Python binding, or the key to DEFERRED in crates/sparkles-py/tests/test_parity.py with the reason in bindings.toml, or drop a stale DEFERRED key" ;;
    nix-pins) echo "update the version and hashes in the Nix file that the log names to match Cargo.lock" ;;
    doc-paths) echo "fix the cited paths or links that the log names" ;;
    licenses) echo "run 'mise run licenses' (or premerge.sh --fix) and commit the THIRD_PARTY_LICENSES.md files it changes" ;;
    bench-scripts) echo "fix the failing script test that the log names (scripts/bench-tests)" ;;
  esac
}

main "$@"
