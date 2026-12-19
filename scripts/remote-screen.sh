#!/usr/bin/env bash
# Shared screen provider boundary. Workload scripts and summaries remain unchanged.
# Boat workers are admitted once by the lifecycle owner and reused without starts.
# shellcheck source=scripts/remote-executor.sh
. "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/remote-executor.sh"
EXECUTOR=
SCREEN_UNIT=
SCREEN_LOCK=
REMOTE=
SCREEN_RUN=0

# screen_expiry: the Unix time by which a Boat screen's units have stopped, their stop
# included. It is 960 seconds before the admitted lifetime ends, ahead of the closure watch's
# 900-second lead, so that a unit that its cleanup cannot reach is gone when the watch checks
# closure. The worker enforces it on its own clock, which must agree with this one.
screen_expiry() {
  local left
  left=$(rx_runtime "$OUT/admission.json" --reserve 960) || return
  echo $(($(date +%s) + left))
}

# screen_expiry_guard UNIT EXPIRY: shell text that a unit runs first. It refuses with 75 when
# the unit begins within 30 seconds of EXPIRY, and otherwise leaves a watchdog in the unit
# that stops it 30 seconds before EXPIRY, however late the unit began.
screen_expiry_guard() {
  echo "left=\$(($2 - 30 - \$(date +%s))); if [ \"\$left\" -le 0 ]; then echo 'the unit $1 began after its expiry' >&2; exit 75; fi; setsid bash -c 'sleep \"\$1\"; systemctl --user stop --no-block \"\$2\"' watchdog \"\$left\" $1 < /dev/null > /dev/null 2>&1 &"
}

screen_check() {
  case $EXECUTOR in
    boat:*)
      command -v boat > /dev/null || die 'boat is not on PATH'
      python3 "$RX_DIR/remote-executor.py" admit "$EXECUTOR" --minimum "${SPARKLES_REMOTE_MIN_LIFETIME:-1800}" > /dev/null || die 'Boat admission failed'
      ;;
    *) die '--executor requires an admitted boat:bx_ID' ;;
  esac
}

screen_create() {
  local ttl token dir expiry
  rx_admit "$EXECUTOR" --minimum "${SPARKLES_REMOTE_MIN_LIFETIME:-1800}" > "$OUT/admission.json" || return
  # The lock ends by the screen's expiry (screen_expiry). Its RuntimeMaxSec bounds it from
  # its activation. When it begins, the lock refuses within 30 seconds of the expiry and
  # otherwise starts a watchdog that stops it 30 seconds before the expiry, before it opens
  # the readiness FIFO, whose writes are bounded, so it ends in time however late it began
  # and whether or not anyone reads its answer.
  expiry=$(screen_expiry) || return
  ttl=$((expiry - 30 - $(date +%s)))
  [ "$ttl" -gt 0 ] || return
  token=$(python3 -c 'import secrets;print(secrets.token_hex(12))')
  SCREEN_LOCK=sparkles-screen-lock-$token
  ID=${EXECUTOR#boat:}
  printf '%s\n' "$ID" > "$OUT/instance.id"
  printf '%s\n' "$SCREEN_LOCK" > "$OUT/lock-unit"
  printf '%s\n' "$token" > "$OUT/acquire-intent"
  # One lock covers the entire comparison, collection and rerun. FIFO readiness
  # acknowledges actual lock acquisition rather than systemd request submission.
  dir=$(rx_exec "$EXECUTOR" "set -e
    mkdir -p \"\$HOME/lanes/remote-screens\"
    d=\$(mktemp -d \"\$HOME/lanes/remote-screens/$token.XXXXXXXX\")
    mkfifo \"\$d/ready\"
    systemd-run --user --unit=$SCREEN_LOCK --collect -q -p RuntimeMaxSec=$ttl -p TimeoutStopSec=30 \
      bash -c 'left=\$((\$2 - 30 - \$(date +%s))); [ \$left -gt 0 ] || exit 75; setsid bash -c \"sleep \\\$1; systemctl --user stop --no-block \\\$2\" watchdog \$left \$3 < /dev/null > /dev/null 2>&1 & exec 9>\"\$HOME/lanes/.heavy.lock\"; if ! flock -n 9; then timeout 15 tee \"\$1/ready\" > /dev/null <<< busy; exit 75; fi; timeout 15 tee \"\$1/ready\" > /dev/null <<< ready || exit 75; exec sleep \$left' bash \"\$d\" $expiry $SCREEN_LOCK
    test \"\$(timeout 15 cat \"\$d/ready\")\" = ready
    rm \"\$d/ready\"
    printf '%s\\n' \"\$d\"") || return
  [[ $dir =~ ^/[A-Za-z0-9._/-]+/lanes/remote-screens/$token\.[A-Za-z0-9]+$ ]] || return 97
  REMOTE=$dir
  ID=${EXECUTOR#boat:}
  printf '%s\n' "$ID" > "$OUT/instance.id"
  printf '%s\n' "$REMOTE" > "$OUT/remote-root"
  printf '%s\n' "$SCREEN_LOCK" > "$OUT/lock-unit"
  printf '{"provider":"boat","id":"%s","app_url":"warm worker; lifecycle owned externally"}\n' "$ID" > "$OUT/instance.json"
}

screen_exec() {
  rx_exec "$EXECUTOR" "$1"
}
screen_upload() {
  python3 "$RX_DIR/remote-executor.py" put "$EXECUTOR" "$1" "$2"
}
screen_download() {
  python3 "$RX_DIR/remote-executor.py" get "$EXECUTOR" "$1" "$2"
}
screen_unpack() {
  python3 - "$RX_DIR" "$1" "$2" << 'PY'
import sys
sys.path.insert(0,sys.argv[1])
from importlib.machinery import SourceFileLoader
rx=SourceFileLoader('remote_executor',sys.argv[1]+'/remote-executor.py').load_module()
with open(sys.argv[2],'rb') as f:rx.extract(f,sys.argv[3])
PY
}
# Start once. A lost response is uncertain acceptance, never a reason to relaunch.
screen_launch() {
  local script=$1 logfile=$2 prepare=${3:-:} text expiry
  text="cd $REMOTE && $prepare && exec bash $script > $logfile 2>&1"
  SCREEN_RUN=$((SCREEN_RUN + 1))
  SCREEN_UNIT=${SCREEN_LOCK/lock-/run-}-$SCREEN_RUN
  printf '%s\n' "$SCREEN_UNIT" >> "$OUT/workload-units"
  # An empty RuntimeMaxSec would mean no limit, so an exhausted lifetime stops here. The
  # unit's guard holds it to the screen's expiry however late it began.
  local runtime
  expiry=$(screen_expiry) || return
  runtime=$((expiry - 30 - $(date +%s)))
  [ "$runtime" -gt 0 ] || return
  text="$(screen_expiry_guard "$SCREEN_UNIT" "$expiry") $text"
  # The cap is the job that qualification admits, BOAT_JOB_MEMORY_GIB in
  # scripts/boat/metadata-probe.py.
  screen_exec "systemctl --user is-active --quiet $SCREEN_LOCK && systemd-run --user --unit=$SCREEN_UNIT --collect -q -p MemoryMax=12G -p MemorySwapMax=2G -p OOMPolicy=continue -p RuntimeMaxSec=$runtime -p TimeoutStopSec=30 bash -c $(printf '%q' "$text")"
}
# A transport or manager failure cannot prove that a unit is gone.
screen_stop() {
  screen_exec "systemctl --user stop $1 2>/dev/null || true
    state=\$(systemctl --user show $1 -p ActiveState --value) || exit 97
    case \$state in inactive|failed) ;; *) exit 97 ;; esac"
}

screen_progress() {
  local dir=$1 first=$2
  # Check the marker after observing an inactive unit, so a fast normal
  # exit between two probes cannot be mistaken for a lost worker.
  screen_exec "tail -n +$first $REMOTE/$dir/progress.log 2>/dev/null || true
    state=\$(systemctl --user show $SCREEN_UNIT -p ActiveState --value) || exit 97
    if [ -s $REMOTE/$dir/done ]; then echo __DONE__ \$(cat $REMOTE/$dir/done)
    elif [ \"\$state\" != active ] && [ \"\$state\" != activating ]; then
      echo __DONE__ worker stopped without a result
    fi"
}

screen_destroy() {
  # Stop each exact named workload and confirm quiescence before releasing its
  # host lock. Keep source/results for inspection, including interrupted runs.
  local unit failed=0
  if [ -f "$OUT/workload-units" ]; then
    while read -r unit; do
      [[ $unit == "${SCREEN_LOCK/lock-/run-}-"* && ${unit##*-} =~ ^[0-9]+$ ]] || return 97
      screen_stop "$unit" < /dev/null || failed=1
    done < "$OUT/workload-units"
  fi
  [ "$failed" = 0 ] || {
    echo "Boat workload outcome uncertain; retaining $SCREEN_LOCK and $REMOTE" >&2
    return 97
  }
  [ -z "$SCREEN_LOCK" ] || screen_stop "$SCREEN_LOCK" || return 97
  echo "Boat worker $ID retained warm; owned results at $REMOTE"
}
