"""Check scripts/scratch_server.py and the x07 scripts that use it: the temporary directory
goes away with the server's process group, also when the server has already exited."""

import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import contextlib
import io
import os
import process_checks
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))

import scratch_server  # noqa: E402
from scratch_server import ScratchServer, TeardownError  # noqa: E402


def group_exists(pgid):
    try:
        os.killpg(pgid, 0)
    except ProcessLookupError:
        return False
    return True


class Scratch(unittest.TestCase):
    def test_a_running_server_and_its_directory_are_removed(self):
        with ScratchServer("scratch-test-") as s:
            process = s.start(["sleep", "60"])
            self.assertTrue(os.path.isdir(s.path))
        self.assertEqual(process.returncode, -signal.SIGTERM)
        self.assertFalse(os.path.exists(s.path))

    def test_an_exited_server_keeps_the_original_error(self):
        with self.assertRaisesRegex(RuntimeError, "server exited"):
            with ScratchServer("scratch-test-") as s:
                s.start(["false"]).wait()
                raise RuntimeError("server exited")
        self.assertFalse(os.path.exists(s.path))

    def test_a_command_that_does_not_start_leaves_no_directory(self):
        with self.assertRaises(FileNotFoundError):
            with ScratchServer("scratch-test-") as s:
                s.start(["/nonexistent/server"])
        self.assertFalse(os.path.exists(s.path))

    def test_a_group_that_ignores_term_is_killed(self):
        with ScratchServer("scratch-test-", stop_timeout=0.2) as s:
            process = s.start(["sh", "-c", 'trap "" TERM; : > "$0/up"; while :; do sleep 0.05; done', s.path])
            deadline = time.monotonic() + 10
            while not os.path.exists(f"{s.path}/up") and time.monotonic() < deadline:
                time.sleep(0.01)
        self.assertEqual(process.returncode, -signal.SIGKILL)
        self.assertFalse(os.path.exists(s.path))

    def test_a_member_that_outlives_its_leader_is_stopped(self):
        with ScratchServer("scratch-test-") as s:
            process = s.start(["sh", "-c", "sleep 60 & exit 0"])
            process.wait()
            self.assertTrue(group_exists(process.pid))
        self.assertEqual(scratch_server.group_members(process.pid), [])
        self.assertFalse(os.path.exists(s.path))

    @unittest.skipUnless(os.path.exists("/proc/self/stat"), "needs /proc")
    def test_an_orphan_zombie_is_not_waited_for(self):
        # The leader's child moves to a group of its own and never reaps its own child,
        # which stays in the leader's group as a zombie.
        code = """
import os, sys, time
leader = os.getpid()
if os.fork():
    while not os.path.exists(sys.argv[1] + "/parent"):
        time.sleep(0.01)
    os._exit(0)
child = os.fork()
if not child:
    os._exit(0)
os.setpgid(0, 0)
os.waitid(os.P_PID, child, os.WEXITED | os.WNOWAIT)
with open(sys.argv[1] + "/tmp", "w") as f:
    f.write(str(os.getpid()))
os.rename(sys.argv[1] + "/tmp", sys.argv[1] + "/parent")
time.sleep(60)
"""
        with ScratchServer("scratch-test-", stop_timeout=30) as s:
            process = s.start([sys.executable, "-c", code, s.path])
            process.wait(timeout=30)
            parent = int(Path(s.path, "parent").read_text())
            self.addCleanup(os.kill, parent, signal.SIGKILL)
            self.assertTrue(group_exists(process.pid))
            started = time.monotonic()
        self.assertLess(time.monotonic() - started, 10)
        self.assertTrue(group_exists(process.pid), "the zombie was still there")

    def test_survivors_of_sigkill_are_reported_within_the_bound(self):
        paths = []

        def leave(error):
            with mock.patch.object(scratch_server, "group_members", return_value=[4242]):
                with ScratchServer("scratch-test-", stop_timeout=0.1, kill_timeout=0.1) as s:
                    paths.append(s.path)
                    s.start(["true"])
                    if error:
                        raise error

        started = time.monotonic()
        with self.assertRaisesRegex(TeardownError, r"processes \[4242\] .* after SIGKILL"):
            leave(None)
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr), self.assertRaisesRegex(ValueError, "original"):
            leave(ValueError("original"))
        self.assertIn("incomplete teardown: processes [4242]", stderr.getvalue())
        self.assertEqual([os.path.exists(p) for p in paths], [False, False])
        self.assertLess(time.monotonic() - started, 10)


class Signals(unittest.TestCase):
    """SIGTERM and SIGHUP end the block like an exception."""

    def setUp(self):
        # a runner under nohup ignores SIGHUP, which the block would leave ignored
        for number in scratch_server.SIGNALS:
            self.addCleanup(signal.signal, number, signal.signal(number, signal.SIG_DFL))

    def handlers(self):
        return [signal.getsignal(n) for n in scratch_server.SIGNALS]

    def test_a_signal_stops_the_server_and_the_handlers_come_back(self):
        before = self.handlers()
        for number in scratch_server.SIGNALS:
            with self.assertRaises(SystemExit) as raised:
                with ScratchServer("scratch-test-") as s:
                    process = s.start(["sleep", "60"])
                    self.assertNotEqual(self.handlers(), before)
                    os.kill(os.getpid(), number)
                    time.sleep(10)
                    self.fail("the signal did not end the block")
            self.assertEqual(raised.exception.code, 128 + number)
            self.assertEqual(process.returncode, -signal.SIGTERM)
            self.assertFalse(os.path.exists(s.path))
            self.assertEqual(self.handlers(), before)

    def test_a_signal_during_the_start_or_the_teardown_waits_for_it(self):
        before = self.handlers()
        popen, stop = subprocess.Popen, scratch_server.stop_group

        def signalled(step):
            def call(*args, **kw):
                os.kill(os.getpid(), signal.SIGTERM)
                return step(*args, **kw)
            return call

        for name, owner, step in (("Popen", scratch_server.subprocess, popen), ("stop_group", scratch_server, stop)):
            with mock.patch.object(owner, name, signalled(step)), self.assertRaises(SystemExit) as raised:
                with ScratchServer("scratch-test-") as s:
                    s.start(["sleep", "60"])
            self.assertEqual(raised.exception.code, 143, name)
            self.assertEqual(s.process.returncode, -signal.SIGTERM, name)
            self.assertFalse(os.path.exists(s.path), name)
            self.assertEqual(self.handlers(), before, name)

    def test_an_ignored_signal_stays_ignored(self):
        previous = signal.signal(signal.SIGHUP, signal.SIG_IGN)
        self.addCleanup(signal.signal, signal.SIGHUP, previous)
        with ScratchServer("scratch-test-") as s:
            s.start(["sleep", "60"])
            os.kill(os.getpid(), signal.SIGHUP)
        self.assertEqual(signal.getsignal(signal.SIGHUP), signal.SIG_IGN)


class X07Scripts(unittest.TestCase):
    """A server that exits at once is the reported error, and nothing is left behind."""

    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        for name in ("tmp", "db", "queries"):
            (self.root / name).mkdir()
        (self.root / "queries" / "q.rq").write_text("ASK {}")
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            self.port = str(s.getsockname()[1])

    def terminate_script(self, name, *args):
        """SIGTERM to the script while it waits for its server ends both."""
        pid_file = self.root / "server.pid"
        binary = self.root / "server"
        binary.write_text(f'#!/bin/sh\necho $$ > {pid_file}.tmp && mv {pid_file}.tmp {pid_file}\nexec sleep 60\n')
        binary.chmod(0o755)
        script = subprocess.Popen(
            [sys.executable, str(ROOT / "scripts" / name), "--bin", str(binary), "--port", self.port, *args],
            env=dict(os.environ, TMPDIR=str(self.root / "tmp")), stderr=subprocess.PIPE, text=True)
        try:
            deadline = time.monotonic() + 30
            while not pid_file.exists() and time.monotonic() < deadline:
                time.sleep(0.02)
            server = int(pid_file.read_text())
            script.terminate()
            _, stderr = script.communicate(timeout=30)
        finally:
            script.kill()
            script.wait()
        self.assertEqual(script.returncode, 143, stderr)
        self.assertTrue(process_checks.ended(server))
        self.assertEqual(list((self.root / "tmp").iterdir()), [])

    def test_sigterm_ends_the_server_of_concurrent_cold(self):
        self.terminate_script("x07-concurrent-cold.py", "--db", str(self.root / "db"),
                              "--out", str(self.root / "a6.json"))

    @unittest.skipUnless(shutil.which("taskset"), "needs taskset")
    def test_sigterm_ends_the_server_of_warm_insns(self):
        self.terminate_script("x07-warm-insns.py", "--store", str(self.root / "db"), "--server-cpu", "0",
                              "--queries", str(self.root / "queries"), "--out", str(self.root / "out"))

    def run_script(self, name, *args):
        r = subprocess.run(
            [sys.executable, str(ROOT / "scripts" / name), "--bin", shutil.which("false"), "--port", self.port, *args],
            env=dict(os.environ, TMPDIR=str(self.root / "tmp")), capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertRegex(r.stderr.strip().splitlines()[-1], "^RuntimeError: server exited with 1")
        self.assertNotIn("ProcessLookupError", r.stderr)
        self.assertEqual(list((self.root / "tmp").iterdir()), [])

    def test_concurrent_cold(self):
        self.run_script("x07-concurrent-cold.py", "--db", str(self.root / "db"), "--out", str(self.root / "a6.json"))

    @unittest.skipUnless(shutil.which("taskset"), "needs taskset")
    def test_warm_insns(self):
        self.run_script("x07-warm-insns.py", "--store", str(self.root / "db"), "--server-cpu", "0",
                        "--queries", str(self.root / "queries"), "--out", str(self.root / "out"))


if __name__ == "__main__":
    unittest.main()
