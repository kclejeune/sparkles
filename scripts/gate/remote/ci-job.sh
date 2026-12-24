#!/usr/bin/env bash
# Runs inside the systemd user unit gate-NAME on a gate host or Boat worker, started by
# scripts/remote-ci.sh. Everything the job does happens inside the unit, its preparation
# included, so the unit's RuntimeMaxSec ends all of it, and a cleanup of finished work
# (scripts/boat/disk_clean.py) never takes its worktree while the unit is active.
#
# The unit's environment names the job: NAME, FULL (the commit), BASE (the base commit for
# ci), MODE (ci, premerge or cmd), CMD_B64 (the base64 of a cmd job's command) and END (Unix
# seconds by which the job has ended). It holds
# ~/gate/.lock, the host's heavy lock, while it builds, so one heavy job runs at a time and
# others wait in their own units.
#
# The unit's RuntimeMaxSec counts from its activation, so the job also bounds itself by END.
# A watchdog stops the unit at END, every wait and step takes its limit from END, and the
# unit's TimeoutStopSec bounds the shutdown. The worktree is created under the cleanup's
# lock ~/gate/.disk-clean.lock, so a cleanup whose list of active units predates this unit
# has finished before the worktree exists, and a later one sees the unit.
#
# A job that ends for want of disk writes disk-below-floor to $out/outcome, and its exit is
# 4 at admission and 5 during the run. Under the heavy lock the job needs NEED_GIB free. A
# Boat worker frees finished work with scripts/boat/disk_clean.py first. An ssh host runs
# `mbx gc` with gc.min_free_size raised to NEED_GIB, which evicts managed targets and
# cache objects until that much is free, and removes nothing else. On an ssh host a watch
# reads the free space every WATCH_SECONDS while the run goes, 30 by default, and once more
# when a failed run ends, and stops or marks the run when it is under RUN_FLOOR_GIB, 4 by
# default, so tests do not fail against the server's own free-disk reserve for a reason
# that is not theirs. The run's TMPDIR there is a new ~/gate/tmp-NAME.XXXXXX beside the job's
# worktree, which the job creates and removes, so its temporary files go with it.
set -uo pipefail
umask 022
G=$HOME/gate
# The run's TMPDIR, set only once this start has created it.
tmpd=
out=$G/out/$NAME
wt=$G/wt-$NAME
log() { echo "$(date -u +%FT%TZ) $*" >> "$out/progress.log"; }
# The watchdog stays up through the cleanup, which is bounded too, and finish() ends it last.
finish() {
  local code=$1 keep=0
  # A run still alive, as after a stop of the unit, is ended first. When its processes
  # cannot be shown gone, the worktree stays for a later cleanup and the job exits 6.
  if [ -n "${cpid:-}" ] && [ "${settled:-0}" != 1 ] && ! settle_run; then
    log "the run's processes could not be shown ended; the worktree stays for a later cleanup" 2> /dev/null || true
    keep=1
    code=6
  fi
  # The exit's reserve goes first, so the records below fit on a disk the run filled.
  rm -f "$out/.reserve-exit"
  echo "$code" > "$out/ci.exit"
  date +%s > "$out/done_at"
  log "end exit=$code"
  if [ "$keep" = 0 ] && cd "$G"; then
    timeout --kill-after=10s 120 rm -rf "$wt"
    # Only the TMPDIR that this start created goes, so a refused or Boat job removes none.
    [ -z "${tmpd:-}" ] || timeout --kill-after=10s 120 rm -rf "$tmpd"
    timeout --kill-after=10s 60 git -C "$G/repo.git" worktree prune
  fi
  [ -z "${dw:-}" ] || kill "$dw" 2> /dev/null
  [ -z "${wd:-}" ] || kill "$wd" 2> /dev/null
  exit "$code"
}
until_end() { echo $((END - $(date +%s) - $1)); }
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
mkdir -p "$out"
# The start's id comes first, so that the waiter takes only this start's results.
[ -z "${RUN_ID:-}" ] || echo "$RUN_ID" > "$out/run-id"
log "queued $MODE $FULL base ${BASE:-none} host $(hostname)"
# A job whose end has passed has created nothing yet, so it records its exit and stops.
[ "$(until_end 120)" -gt 0 ] || {
  log "the job's end has passed"
  echo 3 > "$out/ci.exit"
  date +%s > "$out/done_at"
  exit 3
}
# The watchdog stops the unit at END whatever the job is doing. finish() ends it, and when
# the job's main process exits systemd ends the rest of the unit's processes with it.
(
  trap 'kill "$s" 2> /dev/null; exit 0' TERM
  sleep "$(until_end 0)" &
  s=$!
  wait "$s"
  echo "$(date -u +%FT%TZ) the job's end passed; stopping gate-$NAME" >> "$out/progress.log"
  systemctl --user stop --no-block "gate-$NAME"
) &
wd=$!
# A stop of the unit, by its watchdog, the disk cleanup's hard limit or an operator, still
# records an exit and removes the worktree.
trap 'log "stopped by a signal"; finish 143' TERM
if [ -x "$G/bin/disk_clean.py" ] || [ -f "$G/bin/disk_clean.py" ]; then
  python3 -I "$G/bin/disk_clean.py" --if-above 90 --deadline-seconds 240 --log "$G/disk-clean.jsonl" > "$out/disk-clean-start.json" 2>&1 || true
fi
exec 9> "$G/.lock"
# A small job (SMALL_GIB, from REMOTE_CI_MEMORY_GIB) shares the heavy lock with other small
# jobs, as many as fit in the host's memory and at most two. Every other holder of the lock,
# such as a gate or a timing run, takes it exclusively, so no small job runs beside one. The
# exclusive jobs of this script hold the turn lock while they wait, and a small job passes
# through it first, so a stream of small jobs cannot keep an exclusive one waiting.
# shellcheck disable=SC2329 # called by take_small
small_slots() {
  awk -v gib="$1" '/^MemTotal/ { n = int(($2 / 1048576 - 4) / gib); print (n < 1 ? 1 : n > 2 ? 2 : n) }' /proc/meminfo
}
# take_small SECONDS: share the heavy lock and hold one of the small slots.
# shellcheck disable=SC2329 # called through $take
take_small() {
  local until=$(($(date +%s) + $1)) slots i
  slots=$(small_slots "$SMALL_GIB")
  exec 5>> "$G/.lock-turn"
  flock -s -w "$1" 5 || return 1
  exec 5>&-
  while :; do
    for ((i = 1; i <= slots; i++)); do
      exec 4>> "$G/.lock-small-$i"
      if flock -n 4; then
        i=$((until - $(date +%s)))
        [ "$i" -gt 0 ] && flock -s -w "$i" 9
        return
      fi
      exec 4>&-
    done
    [ "$(date +%s)" -lt "$until" ] || return 1
    sleep 2
  done
}
# take_exclusive SECONDS: hold the heavy lock alone, keeping new small jobs back meanwhile.
# shellcheck disable=SC2329 # called through $take
take_exclusive() {
  exec 5>> "$G/.lock-turn"
  flock -w "$1" 5 && flock -w "$1" 9 || return 1
  exec 5>&-
}
log "waiting for the heavy lock"
w=$(until_end 120)
take=take_exclusive
[ -z "${SMALL_GIB:-}" ] || take=take_small
if [ "$w" -le 0 ] || ! "$take" "$w"; then
  log "the heavy lock did not come free before the job's end"
  finish 3
fi
log "lock acquired"
# The admission check runs under the heavy lock, so no other job's build grows meanwhile. A
# disk with under NEED_GIB free after the cleanup refuses the job rather than fill up.
need=${NEED_GIB:-85}
if [ "${SPARKLES_REMOTE_EXECUTOR:-ssh}" = boat ]; then
  if [ ! -f "$G/bin/disk_clean.py" ]; then
    log "no ~/gate/bin/disk_clean.py for the admission check; run scripts/gate/setup-host.sh"
    finish 4
  fi
  if ! python3 -I "$G/bin/disk_clean.py" --need-free-gib "$need" --deadline-seconds 240 --log "$G/disk-clean.jsonl" > "$out/disk-clean-admit.json" 2>&1; then
    log "host disk below floor: under $need GiB free after the cleanup; not starting"
    echo disk-below-floor > "$out/outcome"
    finish 4
  fi
else
  w=$(until_end 600)
  [ "$w" -le 240 ] || w=240
  if [ "$w" -le 0 ]; then
    log "too little time is left before the job's end for the disk check and the run"
    finish 3
  fi
  if ! ssh_admit "$need" "$w"; then
    echo disk-below-floor > "$out/outcome"
    finish 4
  fi
fi
date +%s > "$out/started_at"
exec 7>> "$G/.disk-clean.lock"
flock -w 300 7 || {
  log "a disk cleanup held its lock for 300 s"
  finish 3
}
git -C "$G/repo.git" worktree prune
rm -rf "$wt"
timeout 300 git -C "$G/repo.git" worktree add -q --detach "$wt" "$FULL" || finish 2
exec 7>&-
cd "$wt" || finish 2
mise trust -q . > /dev/null 2>&1 || true
left=$(until_end 60)
[ "$left" -gt 60 ] || {
  log "only $left s left before the job's end"
  finish 3
}
# Match the batch gate's test profile to keep the server test link within its memory cap.
export CARGO_PROFILE_TEST_DEBUG=${CARGO_PROFILE_TEST_DEBUG:-0}
case $MODE in
  ci) run=(scripts/ci.sh --fast --changed "$BASE") ;;
  premerge) run=(scripts/premerge.sh) ;;
  cmd)
    # A lane's command runs with the commit's pinned compiler and the tools of its
    # mise.toml, and its log names both, so it matches a local run of the same command.
    cmd=$(printf '%s' "${CMD_B64:-}" | base64 -d) || finish 2
    [ -n "$cmd" ] || finish 2
    tc=$(sed -n 's/^channel *= *"\([^"]*\)".*/\1/p' rust-toolchain.toml 2> /dev/null | head -n 1)
    [ -z "$tc" ] || export RUSTUP_TOOLCHAIN=$tc
    # Startup files can reset the PATH that mise selected, in either shell.
    # shellcheck disable=SC2016
    run=(mise exec -- env -u BASH_ENV bash --noprofile --norc -c '
      echo "remote-ci: $1"
      echo "remote-ci: RUSTUP_TOOLCHAIN=${RUSTUP_TOOLCHAIN:-unset}"
      echo "remote-ci: $(rustc --version 2>&1)"
      echo "remote-ci: $(mbx --version 2>&1)"
      exec bash --noprofile --norc -c "$1"
    ' remote-ci "$cmd")
    log "running the command with ${RUSTUP_TOOLCHAIN:-the default toolchain}"
    ;;
  *) finish 2 ;;
esac
# On an ssh host, where other lanes' jobs share the disk, the run's temporary files live in
# a directory of this start's own beside its worktree, and a watch stops the run when the
# disk falls under the run floor. A Boat
# worker keeps its own timer's hard limit instead.
watch=0
if [ "${SPARKLES_REMOTE_EXECUTOR:-ssh}" = ssh ]; then
  watch=1
  tmpd=$(mktemp -d "$G/tmp-$NAME.XXXXXX") || {
    tmpd=
    log "could not create the run's temporary directory; not starting"
    finish 2
  }
  export TMPDIR=$tmpd
fi
floor_kib=$((${RUN_FLOOR_GIB:-4} * 1048576))
# is_below: 0 when the disk is under the run floor or its free space cannot be read.
is_below() {
  free_now=$(free_kib)
  [ "${free_now:-0}" -lt "$floor_kib" ]
}
# note_below NOTE: say that the disk is under the floor. A write that a full disk refuses
# changes nothing, since the watch reports a breach by its exit status.
note_below() {
  log "host disk below floor: $((${free_now:-0} / 1024)) MiB free $1, under the ${RUN_FLOOR_GIB:-4} GiB floor" 2> /dev/null || true
}
# Two reserves of a MiB each are set aside before the run. The job gives back the first just
# before it writes the outcome and finish() the second just before the exit record, so both
# fit on a disk the run filled and the copy of the run's logs between them uses neither.
for r in outcome exit; do
  head -c 1048576 /dev/zero > "$out/.reserve-$r" 2> /dev/null || {
    rm -f "$out/.reserve-$r"
    log "could not set aside the $r record's reserve"
  }
done
# On an ssh host the unit is delegated, and the run goes into the child cgroup run, so that
# a stop ends every process the run started, those in other process groups or sessions and
# those reparented away included. A unit without a writable cgroup of its own, as in a
# test, stops the run's process group instead.
# CI_JOB_CGROUP, which only the tests set, names a stand-in for the unit's cgroup.
runcg=
cg=${CI_JOB_CGROUP:-/sys/fs/cgroup$(cut -d: -f3 < /proc/self/cgroup 2> /dev/null)}
unitcg=$cg
[ -z "${CI_JOB_CGROUP:-}" ] || unitcg=/gate-$NAME.service
case $unitcg in */gate-"$NAME".service)
  if [ "$watch" = 1 ] && mkdir -p "$cg/run" 2> /dev/null && [ -w "$cg/run/cgroup.procs" ] && [ -e "$cg/run/cgroup.kill" ]; then runcg=$cg/run; fi
  ;;
esac
# settle_run: succeed when no process of the run is left, ending any that are.
settle_run() {
  if [ -n "$runcg" ]; then
    grep -qx 'populated 0' "$runcg/cgroup.events" 2> /dev/null && return 0
  else
    kill -0 -- "-$cpid" 2> /dev/null || return 0
  fi
  stop_run || return 1
  log "ended the processes the run left in its ${runcg:+cgroup}${runcg:-process group}" 2> /dev/null || true
}
# stop_run: end every process of the run and wait, up to 30 s, until none is left.
stop_run() {
  local _
  if [ -n "$runcg" ]; then
    echo 1 > "$runcg/cgroup.kill" 2> /dev/null
    for _ in $(seq 30); do
      grep -qx 'populated 0' "$runcg/cgroup.events" 2> /dev/null && return 0
      sleep 1
    done
    log "the run's cgroup still had processes 30 s after the kill"
    return 1
  fi
  kill -0 -- "-$cpid" 2> /dev/null || return 0
  kill -TERM -- "-$cpid" 2> /dev/null
  for _ in $(seq 10); do
    kill -0 -- "-$cpid" 2> /dev/null || return 0
    sleep 1
  done
  kill -KILL -- "-$cpid" 2> /dev/null
  for _ in $(seq 10); do
    kill -0 -- "-$cpid" 2> /dev/null || return 0
    sleep 1
  done
  return 1
}
# timeout leads its own process group and passes a TERM it receives to the whole group, so
# the disk watch stops the run gracefully by signalling timeout. A process that escapes the
# group is ended by stop_run afterwards.
if [ -n "$runcg" ]; then
  # shellcheck disable=SC2016
  timeout --signal=TERM --kill-after=30s "$left" bash -c 'echo $$ > "$1/cgroup.procs" && shift && exec "$@"' join "$runcg" "${run[@]}" > "$out/ci.log" 2>&1 &
else
  timeout --signal=TERM --kill-after=30s "$left" "${run[@]}" > "$out/ci.log" 2>&1 &
fi
cpid=$!
if [ "$watch" = 1 ]; then
  (
    trap 'kill "$ds" 2> /dev/null; exit 0' TERM
    ds=
    while kill -0 "$cpid" 2> /dev/null; do
      if is_below; then
        # The stop comes before any write, which a full disk can refuse, and the watch
        # reports the breach by its exit status 7, which the job reads when the run ends.
        trap '' TERM
        kill -TERM "$cpid" 2> /dev/null
        note_below "during the run"
        log "stopped the run" 2> /dev/null || true
        exit 7
      fi
      sleep "${WATCH_SECONDS:-30}" &
      ds=$!
      wait "$ds"
    done
  ) &
  dw=$!
fi
wait "$cpid"
c=$?
breach=0
if [ -n "${dw:-}" ]; then
  kill "$dw" 2> /dev/null
  wait "$dw"
  [ $? != 7 ] || breach=1
fi
dw=
# timeout exits once its own child has, so a process that ignored the stop, or that left
# the group, can still run. It is ended before the results are copied and the worktree goes,
# and when it cannot be, finish() keeps the worktree and exits 6.
settle_run || finish 6
# finish() then knows that the run has ended, whatever becomes of its cgroup.
settled=1
[ -z "$runcg" ] || rmdir "$runcg" 2> /dev/null || true
# A disk that fell under the floor between the last sample and the run's end still marks a
# failed run.
if [ "$watch" = 1 ] && [ "$breach" = 0 ] && [ "$c" != 0 ] && is_below; then
  note_below "when the run ended"
  breach=1
fi
if [ "$breach" = 1 ]; then
  rm -f "$out/.reserve-outcome"
  echo disk-below-floor > "$out/outcome" || log "could not write the outcome record"
  c=5
fi
rm -f "$out/.reserve-outcome"
for d in ci premerge; do [ ! -d ".artifacts/$d" ] || cp -r ".artifacts/$d" "$out/$d"; done
finish "$c"
