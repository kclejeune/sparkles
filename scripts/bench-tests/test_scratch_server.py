"""Check scripts/scratch_server.py and the x07 scripts that use it: the temporary directory
goes away with the server's process group, also when the server has already exited."""

import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))

from scratch_server import ScratchServer  # noqa: E402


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
        self.assertFalse(group_exists(process.pid))
        self.assertFalse(os.path.exists(s.path))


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
