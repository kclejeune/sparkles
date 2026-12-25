#!/usr/bin/env bash
# Runs inside the systemd user unit gate-<name> on a gate host, creating the worktree under
# the heavy lock. Holds ~/gate/.lock, a symlink to ~/lanes/.heavy.lock, for the whole run, so
# gates and lane heavy runs on the same host take turns.
#
# Usage: gate-inner.sh <full-sha> <name> <all|ci|conformance|link> <ci-jobs>
#
# A whole gate (part all) writes gate.exit. A half (part ci or conformance) writes
# part.exit instead, and scripts/gate/gate.sh on the laptop merges both halves and writes
# gate.exit, since the gate hosts cannot reach each other.
#
# GATE_BASE, when set, names the commit the batch is compared with. The run then chooses
# its checks with the commit's scripts/gate/select-checks.py and writes the choice to
# selection.txt, and the task cache of mise skips a check whose inputs already passed.
# GATE_FULL=1 runs every check with --force, as the nightly gate does. A commit without
# the selection script, or a run without a base, runs every check without --force.
#
# Part link runs one step, the server artifact link check, which builds the server in the
# pinned manylinux_2_28 image with podman. It needs neither mise nor the selection, and the
# nightly gate runs it beside the full gate (scripts/gate/nightly.sh).
set -uo pipefail
full=$1
name=$2
part=$3
jobs=$4
G=$HOME/gate
wt=$G/wt-$name
out=$G/out/$name
host=$(hostname)
mkdir -p "$out"
log() { echo "$(date -u +%FT%TZ) $*" >> "$out/progress.log"; }
# The same functions as in ci-job.sh, which a test keeps identical.
# free_kib prints the KiB free on the filesystem of the home, or nothing when df fails.
free_kib() {
  local f
  f=$(df -Pk "$HOME" 2> /dev/null | awk 'NR == 2 { print $4 }')
  case $f in '' | *[!0-9]*) ;; *) echo "$f" ;; esac
}
# ssh_admit NEED_GIB SECONDS: succeed when NEED_GIB are free, after an `mbx gc` bounded by
# SECONDS that frees the shortfall when they are not. An unreadable disk counts as full.
ssh_admit() {
  local need=$1 f c
  f=$(free_kib)
  [ "${f:-0}" -lt $((need * 1048576)) ] || return 0
  log "$((${f:-0} / 1048576)) GiB free and the job needs $need GiB, so mbx gc frees the shortfall"
  MBX_GC_MIN_FREE_SIZE=${need}GiB timeout --kill-after=10s "$2" mbx gc > "$out/gc-admit.log" 2>&1
  c=$?
  [ "$c" = 0 ] || log "mbx gc exited $c"
  f=$(free_kib)
  [ "${f:-0}" -lt $((need * 1048576)) ] || return 0
  log "host disk below floor: $((${f:-0} / 1048576)) GiB free after mbx gc, under the $need GiB floor; not starting"
  return 1
}

exec 9> "$G/.lock"
log "waiting for lock $(readlink -f "$G/.lock")"
flock 9 || exit 3
log "lock acquired"
date +%s > "$out/started_at"

# Memory watcher, every 30 s. memory.peak counts page cache, so with a tight cap it reaches
# the cap during the Rust tests while reclaim keeps the run going. anon is the process
# memory, and anonmax its highest sample.
cg=/sys/fs/cgroup$(cut -d: -f3 < /proc/self/cgroup)
(
  amax=0
  while sleep 30; do
    anon=$(awk '$1 == "anon" { print $2 }' "$cg/memory.stat" 2> /dev/null)
    file=$(awk '$1 == "file" { print $2 }' "$cg/memory.stat" 2> /dev/null)
    [ "${anon:-0}" -gt "$amax" ] && amax=$anon
    echo "$(date -u +%FT%TZ) peak=$(cat "$cg/memory.peak" 2> /dev/null) current=$(cat "$cg/memory.current" 2> /dev/null) anon=$anon file=$file anonmax=$amax swap=$(cat "$cg/memory.swap.current" 2> /dev/null) oom_kill=$(awk '$1 == "oom_kill" { print $2 }' "$cg/memory.events" 2> /dev/null)" >> "$out/mempeak.log"
  done
) &
watcher=$!
disk_watcher=
stop_watchers() {
  kill "$watcher" 2> /dev/null || true
  if [ -n "$disk_watcher" ]; then
    kill "$disk_watcher" 2> /dev/null || true
    wait "$disk_watcher" 2> /dev/null || true
    disk_watcher=
    rm -f "$out/.reserve"
  fi
}
trap stop_watchers EXIT

finish() {
  local code=$1
  stop_watchers
  trap - EXIT
  if [ -f "$out/disk-breach" ]; then
    echo disk-below-floor > "$out/outcome"
    code=5
  fi
  date +%s > "$out/done_at"
  if [ "$part" = all ] || [ "$part" = link ]; then echo "$code" > "$out/gate.exit"; else echo "$code" > "$out/part.exit"; fi
  exit "$code"
}

# On a Boat worker the start checked the free space before the gate queued, and another build
# may have used it since, so the check runs again under the heavy lock before the build.
if [ "${SPARKLES_REMOTE_EXECUTOR:-ssh}" = boat ] &&
  ! python3 -I "$(dirname "$0")/disk_clean.py" --need-free-gib "${GATE_MIN_FREE_GIB:-110}" --deadline-seconds 240 --log "$G/disk-clean.jsonl" > "$out/disk-clean-admit.json" 2>&1; then
  log "host disk below floor: under ${GATE_MIN_FREE_GIB:-110} GiB free after the cleanup; not starting"
  echo disk-below-floor > "$out/outcome"
  finish 4
fi
# An ssh host runs no disk cleanup, so under the heavy lock it runs `mbx gc` to free the
# shortfall when it has less than the floor free, and refuses the gate when it stays short.
if [ "${SPARKLES_REMOTE_EXECUTOR:-ssh}" = ssh ] && ! ssh_admit "${GATE_MIN_FREE_GIB:-110}" 240; then
  echo disk-below-floor > "$out/outcome"
  finish 4
fi

# The worker's independent timer is a last resort. Check the gate filesystem
# throughout this unit, including checkout, installs and long-running steps.
disk_watch() {
  local free
  while :; do
    free=$(free_kib)
    if [ "${free:-0}" -lt 4194304 ]; then
      rm -f "$out/.reserve"
      echo "${free:-unknown}" > "$out/disk-breach"
      log "disk below 4 GiB or unreadable during gate, stopping gate-$name"
      echo disk-below-floor > "$out/outcome"
      date +%s > "$out/done_at"
      if [ "$part" = all ] || [ "$part" = link ]; then echo 5 > "$out/gate.exit"; else echo 5 > "$out/part.exit"; fi
      systemctl --user stop --no-block "gate-$name" || kill -TERM "$$"
      return
    fi
    sleep 5
  done
}
if [ "${SPARKLES_REMOTE_EXECUTOR:-ssh}" = boat ]; then
  dd if=/dev/zero of="$out/.reserve" bs=1M count=1 status=none || finish 4
  disk_watch 9>&- &
  disk_watcher=$!
fi

# A cleanup that listed active units before this one started must finish
# before the checkout appears. Subsequent cleanups see the active unit.
exec 7>> "$G/.disk-clean.lock" || finish 3
flock -w 300 7 || finish 3
if [ -d "$wt" ]; then
  git -C "$G/repo.git" worktree remove --force "$wt" || rm -rf "$wt" || finish 3
fi
git -C "$G/repo.git" worktree prune || finish 3
git -C "$G/repo.git" worktree add -q --detach "$wt" "$full" || finish 3
exec 7>&-
cd "$wt" || {
  log "no worktree $wt"
  finish 3
}
test "$(git rev-parse HEAD)" = "$full" || {
  echo "HEAD is not $full" > "$out/abort"
  log abort
  finish 3
}
export PATH="$G/py-venv/bin:$HOME/.local/bin:$PATH"
export CARGO_BUILD_JOBS=${GATE_CARGO_JOBS:-4}
export CARGO_INCREMENTAL=0
# The server test binary can exhaust linker memory with full debug info.
export CARGO_PROFILE_TEST_DEBUG=${CARGO_PROFILE_TEST_DEBUG:-0}
# A batch gate builds the JVM and Node addons in the dev profile, as GitHub does for a push.
# Release builds of both took 10 to 20 minutes of the ci half. The nightly gate, which
# checks everything, keeps them, and so do the release workflows.
if [ "${GATE_FULL:-0}" != 1 ]; then
  export JVM_PROFILE=${JVM_PROFILE:-dev} NODE_PROFILE=${NODE_PROFILE:-dev}
fi
# py:test fails, and does not skip, the stub test on the oldest supported Python without uv.
export SPARKLES_PY_OLDEST=required
set -a
# shellcheck disable=SC1091
source "$G/conformance.env"
set +a

step() {
  local name=$1 t0 c
  shift
  log "start $name"
  t0=$SECONDS
  "$@" > "$out/$name.log" 2>&1
  c=$?
  echo "$c" > "$out/$name.exit"
  log "end $name exit=$c secs=$((SECONDS - t0))"
  printf '%-20s exit=%-3s %6ss  %s\n' "$name" "$c" "$((SECONDS - t0))" "$host" >> "$out/steps.txt"
}

if [ "$part" = link ]; then
  echo "the server artifact link check only" > "$out/selection.txt"
  {
    echo "host=$host commit=$full part=$part"
    podman --version 2> /dev/null
    python3 --version
  } > "$out/env.txt" 2>&1
  step server-link scripts/server-artifact-link-check.sh
  fail=0
  [ "$(cat "$out/server-link.exit")" = 0 ] || fail=1
  cat "$cg/memory.peak" > "$out/mempeak.final" 2> /dev/null
  log "done fail=$fail peak=$(cat "$out/mempeak.final" 2> /dev/null)"
  cd "$G" || finish 3
  rm -rf "$wt/target" "$wt/.artifacts/server-link-check"
  if [ $fail = 0 ]; then
    git -C "$G/repo.git" worktree remove --force "$wt" && log "worktree removed"
  else
    log "worktree sources kept at $wt"
  fi
  finish $fail
fi

# The repo's mise tools (node, pnpm, java 17 and 21, gradle, nextest, shfmt and others).
# A conformance half names its install step apart, so the merged out directory keeps both.
mise trust -q "$wt" > /dev/null 2>&1 || true
if [ "$part" = conformance ]; then mi=mise-install-conf; else mi=mise-install; fi
if [ "${SPARKLES_REMOTE_EXECUTOR:-ssh}" = boat ]; then
  # Admission pins the physical tools. Do not reinstall or retarget them per job.
  step "$mi" mise ls --installed
else
  step "$mi" mise install
  eval "$(mise env -s bash)"
fi
# The venv's pytest first, as on the laptop.
export PATH="$G/py-venv/bin:$PATH"
{
  echo "host=$host commit=$full part=$part jobs=$jobs"
  rustc -V 2> /dev/null
  mbx --version 2> /dev/null
  mise --version 2> /dev/null | head -1
  node --version
  java -version 2>&1 | head -1
  python3 --version
} > "$out/env.txt" 2>&1

# skip NAME REASON: record a step that the selection left out.
skip() {
  log "skip $1 ($2)"
  printf '%-20s skipped        %s\n' "$1" "$2" >> "$out/steps.txt"
}

# The checks to run. Every check by default; a selection narrows them.
force=()
ci_args=()
conf="w3c shacl shex"
spill="plain encrypted"
if [ "${GATE_FULL:-0}" = 1 ]; then
  force=(--force)
  echo "every check with --force (full gate)" > "$out/selection.txt"
elif [ -z "${GATE_BASE:-}" ]; then
  echo "every check: no base commit was given" > "$out/selection.txt"
elif [ ! -f scripts/gate/select-checks.py ]; then
  echo "every check: this commit has no scripts/gate/select-checks.py" > "$out/selection.txt"
else
  # The conformance half needs no package selection, which reads cargo metadata.
  only=()
  [ "$part" != conformance ] || only=(--paths-only)
  if python3 scripts/gate/select-checks.py --base "$GATE_BASE" "${only[@]}" > "$out/selection.txt" 2> "$out/selection.log"; then
    tasks=$(sed -n 's/^ci //p' "$out/selection.txt")
    conf=$(sed -n 's/^conformance *//p' "$out/selection.txt")
    spill=$(sed -n 's/^spill *//p' "$out/selection.txt")
    pkgs=$(sed -n 's/^packages //p' "$out/selection.txt")
    if [ "$tasks" != all ]; then
      read -ra ci_args <<< "$tasks"
    fi
    # ci.sh --changed recomputes the same packages from the clean worktree.
    if [ -n "$pkgs" ] && [ "$pkgs" != all ]; then
      ci_args=(--changed "$GATE_BASE" "${ci_args[@]}")
    fi
  else
    log "select-checks.py failed, so every check runs; see selection.log"
    echo "every check: select-checks.py failed" > "$out/selection.txt"
  fi
fi
log "selection: $(tr '\n' ';' < "$out/selection.txt")"

if [ "$part" != conformance ]; then
  # A forgiveness belongs to the run that wrote it, never to a later run of the same name.
  rm -rf "$out/ci.forgiven" "$out/test-retry.exit" "$out/test-retry.txt" "$out/test-retry"
  # The host-timing test group of .config/nextest.toml asserts wall-clock bounds, so it
  # leaves the pass/fail run and runs alone afterwards (mise run test:timing-cohort).
  # A commit whose changed-crates.py predates the variable runs the group as before.
  export SPARKLES_TEST_EXCLUDE_GROUP=host-timing
  step ci env SPARKLES_CI_GATE_RUN="$name" scripts/ci.sh "${force[@]}" --jobs "$jobs" "${ci_args[@]}"
  # New CI revisions retain actual JUnit under their original lease. Copy only that
  # retained evidence here, after ci.sh has returned; never recover it from a target.
  # shellcheck disable=SC2329 # step invokes the function passed as its command.
  retain_ci_receipts() {
    mkdir "$out/ci-receipts" || return
    if [ -d .artifacts/ci ]; then
      cp -a .artifacts/ci/. "$out/ci-receipts/" || return
    else
      cp -a target/ci/. "$out/ci-receipts/" || return
    fi
    if [ -f scripts/ci-retain-junit.py ]; then
      SPARKLES_CI_GATE_RUNS="$G/out" python3 scripts/ci-retain-junit.py verify --directory "$out/ci-receipts/junit"
    else
      echo 'legacy source does not provide JUnit retention' > "$out/ci-receipts/junit-unsupported.txt"
    fi
  }
  step ci-receipts retain_ci_receipts
  # A failed ci step whose only failure is the test task's, with a few failed tests, gets
  # one rerun of each failed test alone (test_retry.py). The rerun holds one lease on the
  # managed target for all its commands. A pass of every rerun and of the doctests writes
  # ci.forgiven, and the verdict below then skips ci.exit, which keeps its first result.
  if [ "$(cat "$out/ci.exit")" != 0 ] && [ "$(cat "$out/ci-receipts.exit")" = 0 ] &&
    [ -f "$(dirname "$0")/test_retry.py" ] && [ -x scripts/cargo-sparkles-task ]; then
    step test-retry env PATH="$wt/scripts:$PATH" mbx sparkles-task -- python3 -I "$(dirname "$0")/test_retry.py" \
      --out "$out" --commit "$full" --max-failures "${GATE_RETRY_MAX_FAILURES:-8}" --seconds "${GATE_RETRY_SECONDS:-2400}"
    if [ "$(cat "$out/test-retry.exit")" = 0 ] && [ -s "$out/ci.forgiven" ]; then
      log "ci forgiven: $(wc -l < "$out/ci.forgiven") flaky tests passed alone"
      printf '%-20s FLAKY          %s\n' ci "$(tr '\n' ';' < "$out/ci.forgiven")" >> "$out/steps.txt"
    fi
  fi
  # The full gate also runs the script tests serially and fails when that verdict or its
  # counts differ from the parallel runner's, since the runner rests on assumptions about
  # the tests that it does not check. A commit without the comparison skips it.
  if [ "${GATE_FULL:-0}" = 1 ] && [ -f scripts/unittest-compare.py ]; then
    step bench-scripts-compare mise run test:bench-scripts:compare
  fi
fi
if [ "$part" != ci ]; then
  for t in w3c shacl shex; do
    if [[ " $conf " == *" $t "* ]]; then
      step "$t" mise run "${force[@]}" "test:$t"
    else
      skip "$t" "no change to the code its suite checks"
    fi
  done
  # The cursor batch sizes are separate tests, which run in parallel. Each query has its
  # own spill directory and budget.
  for m in plain encrypted; do
    if [[ " $spill " == *" $m "* ]]; then
      step "w3c-spill-$m" env SPARKLES_W3C_SPILL=$m mbx test -p sparkles-core --test w3c sparql_query_cursors -- --nocapture
    else
      skip "w3c-spill-$m" "no change to the streaming executor or spill"
    fi
  done
fi

fail=0
for f in "$out"/*.exit; do
  # A ci step that the rerun forgave counts as passed. ci.forgiven exists only when every
  # failed test passed alone and the doctests passed, and test-retry.exit is then 0.
  if [ "${f##*/}" = ci.exit ] && [ -s "$out/ci.forgiven" ] && [ "$(cat "$out/test-retry.exit" 2> /dev/null)" = 0 ]; then
    continue
  fi
  [ "$(cat "$f")" = 0 ] || fail=1
done
cat "$cg/memory.peak" > "$out/mempeak.final" 2> /dev/null
log "done fail=$fail peak=$(cat "$out/mempeak.final" 2> /dev/null) $(tail -n1 "$out/mempeak.log" 2> /dev/null | grep -o 'anonmax=[0-9]*')"

# Free the build dirs and keep the out dir. A passing run drops the whole worktree, and a
# failing one keeps its sources for inspection.
cd "$G" || finish 3
rm -rf "$wt/target" "$wt/jvm/build" "$wt/jvm/.gradle" "$wt/jvm/"*/build
find "$wt" -name node_modules -type d -prune -exec rm -rf {} + 2> /dev/null
if [ $fail = 0 ]; then
  git -C "$G/repo.git" worktree remove --force "$wt" && log "worktree removed"
else
  log "worktree sources kept at $wt"
fi
# On a Boat worker the run leaves the disk below the provider's 90% warning when it can.
if [ "${SPARKLES_REMOTE_EXECUTOR:-ssh}" = boat ]; then
  python3 -I "$(dirname "$0")/disk_clean.py" --if-above 90 --log "$G/disk-clean.jsonl" > "$out/disk-clean-end.json" 2>&1 || true
fi
finish $fail
