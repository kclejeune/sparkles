"""A temporary directory and the server process that uses it, removed together.

    with ScratchServer("x07-") as s:
        process = s.start(["sparkles", "serve", "--data", s.path], stdout=log)

`start` puts the process in a session of its own. Leaving the block, for whatever reason,
stops that process group and then removes the directory. A process that has already exited
is not an error, so the exception that ended the block is the one the caller sees.
"""

import os
import signal
import subprocess
import tempfile
import time


def _signal_group(pgid, number):
    """Signal the group, and return whether it still has a process."""
    try:
        os.killpg(pgid, number)
    except ProcessLookupError:
        return False
    return True


def stop_group(process, timeout):
    """Stop the process group that PROCESS leads, with SIGKILL after TIMEOUT seconds.

    The group can outlive its leader, as when strace ends before the server it traces, so
    this waits for the whole group."""
    deadline = time.monotonic() + timeout
    alive = _signal_group(process.pid, signal.SIGTERM)
    try:
        while alive and time.monotonic() < deadline:
            # poll reaps the leader, which counts as a member of the group until then
            process.poll()
            alive = _signal_group(process.pid, 0)
            if alive:
                time.sleep(0.02)
    finally:
        # an interrupt during the wait also ends the group
        if alive:
            _signal_group(process.pid, signal.SIGKILL)
        process.wait()


class ScratchServer:
    def __init__(self, prefix, stop_timeout=60):
        self.stop_timeout = stop_timeout
        self.process = None
        self._directory = tempfile.TemporaryDirectory(prefix=prefix)
        self.path = self._directory.name

    def start(self, argv, **popen):
        if self.process is not None:
            raise RuntimeError("the server was already started")
        self.process = subprocess.Popen(argv, start_new_session=True, **popen)
        return self.process

    def __enter__(self):
        return self

    def __exit__(self, *_):
        try:
            if self.process is not None:
                stop_group(self.process, self.stop_timeout)
        finally:
            self._directory.cleanup()
