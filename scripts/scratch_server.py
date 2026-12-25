"""A temporary directory and the server process that uses it, removed together.

    with ScratchServer("x07-") as s:
        process = s.start(["sparkles", "serve", "--data", s.path], stdout=log)

`start` puts the process in a session of its own. Leaving the block, for whatever reason,
stops that process group and then removes the directory. A process that has already exited
is not an error, so the exception that ended the block is the one the caller sees.

A signal to the script does not reach the server's session. The block therefore turns
SIGTERM and SIGHUP into SystemExit with status 128 plus the signal, so that they leave it
like any other exception, and restores the previous handlers at its end. A signal that
arrives while the server starts or stops takes effect once that step is done. Python runs
handlers only in the main thread, and a block in another thread leaves them alone.
"""

import os
import signal
import subprocess
import sys
import tempfile
import threading
import time

SIGNALS = (signal.SIGTERM, signal.SIGHUP)


class TeardownError(RuntimeError):
    """The server's process group or its directory could not be removed."""


def group_members(pgid):
    """The processes of the group that still run, without zombies.

    An orphan stays a zombie, which killpg still finds, until init reaps it."""
    try:
        os.killpg(pgid, 0)
    except ProcessLookupError:
        return []
    if not os.path.exists("/proc/self/stat"):
        return [pgid]
    members = []
    for name in os.listdir("/proc"):
        if not name.isdigit():
            continue
        try:
            with open(f"/proc/{name}/stat", encoding="utf-8", errors="replace") as f:
                state, _, group = f.read().rpartition(")")[2].split()[:3]
        except (OSError, ValueError):
            continue
        if int(group) == pgid and state not in "ZX":
            members.append(int(name))
    return members


def _signal_group(pgid, number):
    try:
        os.killpg(pgid, number)
    except ProcessLookupError:
        pass


def _wait_group(process, timeout):
    """Wait until the group has ended, and return what still runs after TIMEOUT seconds."""
    deadline = time.monotonic() + timeout
    while True:
        # poll reaps the leader once it has exited
        members = [process.pid] if process.poll() is None else group_members(process.pid)
        if not members or time.monotonic() >= deadline:
            return members
        time.sleep(0.02)


def stop_group(process, timeout, kill_timeout=10):
    """Stop the process group that PROCESS leads, with SIGKILL after TIMEOUT seconds.

    The group can outlive its leader, as when strace ends before the server it traces, so
    this waits for the whole group. It raises TeardownError when a process still runs
    KILL_TIMEOUT seconds after SIGKILL."""
    left = [process.pid]
    try:
        _signal_group(process.pid, signal.SIGTERM)
        left = _wait_group(process, timeout)
    finally:
        # an interrupt during the wait also ends the group
        if left:
            _signal_group(process.pid, signal.SIGKILL)
            left = _wait_group(process, kill_timeout)
    if left:
        raise TeardownError(f"processes {left} of group {process.pid} still run {kill_timeout} s after SIGKILL")


class ScratchServer:
    def __init__(self, prefix, stop_timeout=60, kill_timeout=10):
        self.prefix = prefix
        self.stop_timeout = stop_timeout
        self.kill_timeout = kill_timeout
        self.process = None
        self.path = None
        self._directory = None
        self._handlers = {}
        self._deferring = True
        self._pending = None

    def _on_signal(self, number, _frame):
        if self._deferring:
            self._pending = number
        else:
            # the unwinding that this starts must reach the teardown
            self._deferring = True
            raise SystemExit(128 + number)

    def _restore(self):
        for number, handler in self._handlers.items():
            signal.signal(number, handler)
        self._handlers = {}

    def __enter__(self):
        try:
            if threading.current_thread() is threading.main_thread():
                for number in SIGNALS:
                    previous = signal.getsignal(number)
                    # an ignored signal, as under nohup, stays ignored, and None is a
                    # handler that Python did not install and could not restore
                    if previous not in (signal.SIG_IGN, None):
                        self._handlers[number] = previous
                        signal.signal(number, self._on_signal)
            self._directory = tempfile.TemporaryDirectory(prefix=self.prefix)
        except BaseException:
            self._restore()
            raise
        self.path = self._directory.name
        return self

    def start(self, argv, **popen):
        if self.process is not None:
            raise RuntimeError("the server was already started")
        # signals wait from the start of the block until the process is recorded here
        self.process = subprocess.Popen(argv, start_new_session=True, **popen)
        self._deferring = False
        if self._pending is not None:
            self._deferring = True
            raise SystemExit(128 + self._pending)
        return self.process

    def __exit__(self, kind, _error, _traceback):
        self._deferring = True
        problems = []
        try:
            try:
                if self.process is not None:
                    stop_group(self.process, self.stop_timeout, self.kill_timeout)
            except TeardownError as error:
                problems.append(str(error))
            finally:
                try:
                    self._directory.cleanup()
                except OSError as error:
                    problems.append(f"cannot remove {self.path}: {error}")
        finally:
            self._restore()
        if problems:
            message = "incomplete teardown: " + "; ".join(problems)
            if kind is None and self._pending is None:
                raise TeardownError(message)
            # the exception that ended the block stays the one the caller sees
            print(message, file=sys.stderr)
        if self._pending is not None and kind is not SystemExit:
            raise SystemExit(128 + self._pending)
