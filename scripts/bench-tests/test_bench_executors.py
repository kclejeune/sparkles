"""Tests of scripts/bench-executors.sh and its arms through scripts/screen-query-worker.sh,
with a stub server in place of sparkles, and of `bench-gate.py compare --best-of`.

    python3 -m unittest discover -s scripts/bench-tests -p test_bench_executors.py
"""

import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent.parent
STUB = Path(__file__).resolve().parent / "fixtures" / "stub-sparkles.py"


def free_port():
    """A port no other test or run holds, so that suites can run side by side."""
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]
GATE = SCRIPTS / "bench-gate.py"
NEEDS = ("taskset", "zstd", "curl")


def stub(d, identity, exec_ms=1.0):
    path = Path(d) / identity / "sparkles"
    path.parent.mkdir(parents=True)
    path.write_text(STUB.read_text().replace('IDENTITY = "stub"', f'IDENTITY = "{identity}"')
                    .replace("EXEC_MS = 1.0", f"EXEC_MS = {exec_ms}"))
    path.chmod(0o755)
    return path


def gate(*args):
    return subprocess.run([sys.executable, str(GATE), *map(str, args)], capture_output=True, text=True)


def executors(d, *args, port):
    return subprocess.run(
        ["bash", str(SCRIPTS / "bench-executors.sh"), "--force", "--scales", "10", "--threads", "2",
         "--reps", "2", "--warmup", "1", "--queries", "count-all", "--data-dir", str(Path(d) / "data"),
         "--port", str(port), *map(str, args)],
        capture_output=True, text=True, timeout=300)


def epochs(cell):
    """The variant of each server process, in order."""
    seen = {}
    for line in (cell / "results" / "samples.tsv").read_text().splitlines()[1:]:
        p = line.split("\t")
        seen.setdefault(int(p[1]), p[2])
    return [seen[e] for e in sorted(seen)]


@unittest.skipUnless(all(shutil.which(t) for t in NEEDS) and (os.cpu_count() or 1) >= 3,
                     "needs taskset, zstd, curl and three CPUs")
class ExecutorsTests(unittest.TestCase):
    def test_four_arms_interleave_two_binaries_with_a_store_each(self):
        with tempfile.TemporaryDirectory() as d:
            base, tip = stub(d, "base"), stub(d, "tip")
            out = Path(d) / "out"
            r = executors(d, "--out", out, "--rounds", "2", "--commit", "t1", "--build-config", "{}",
                          "--base", base, "--base-commit", "b1", "--base-build-config", "{}", tip,
                          port=free_port())
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            cell = out / "people-10-threads-2"
            # the binaries alternate, and the second round starts with the tip
            self.assertEqual(epochs(cell), list("ABCDDCBA") + list("BADCCDAB"))
            # every arm ran its own binary and mode, and each binary served its own store
            seen = set()
            for line in (cell / "requests.tsv").read_text().splitlines():
                identity, owner, store, mode, _ = line.split("\t")
                seen.add((store, identity, owner, mode))
            self.assertEqual(seen, {("stores/A", "base", "base", "eager"),
                                    ("stores/B", "tip", "tip", "-"),
                                    ("stores/C", "base", "base", "streaming"),
                                    ("stores/D", "tip", "tip", "streaming")})
            # only the two binaries loaded a store
            loads = (cell / "results" / "load.tsv").read_text().splitlines()
            self.assertEqual([l.split("\t")[0] for l in loads], ["A", "B"])
            rec = json.loads((out / "record.json").read_text())
            keys = {m["key"] for m in rec["metrics"]}
            for arm in ("base-eager", "base-streaming", "tip-default", "tip-streaming"):
                self.assertIn(f"0.000105m-2t/{arm}/count-all/exec", keys)
            self.assertEqual(rec["manifest"]["base_binary_commit"], "b1")
            self.assertEqual(rec["manifest"]["binary_commit"], "t1")
            checks = {c["name"]: c for c in rec["checks"]}
            self.assertTrue(checks["0.000105m-2t/count-all/answers"]["ok"])
            self.assertEqual(set(checks["0.000105m-2t/count-all/answers"]["detail"]),
                             {"base-eager", "base-streaming", "tip-default", "tip-streaming"})
            self.assertIn("tip-default / best base", (out / "summary.md").read_text())
            # a stub is no ELF binary, so its compilers are unknown, which compare refuses
            c = gate("compare", out / "record.json", "--best-of", "base-eager,base-streaming")
            self.assertEqual(c.returncode, 2, c.stdout + c.stderr)
            c = gate("compare", out / "record.json", "--best-of", "base-eager,base-streaming", "--allow-different",
                     "--keys", "/exec$")
            self.assertEqual(c.returncode, 0, c.stdout + c.stderr)
            self.assertIn("0.000105m-2t/tip-default/count-all/exec", c.stdout)
            self.assertIn("0.000105m-2t/tip-streaming/count-all/exec", c.stdout)
            self.assertNotIn("/base-eager/count-all/exec |", c.stdout)

    def test_one_binary_keeps_the_eager_and_streaming_record(self):
        with tempfile.TemporaryDirectory() as d:
            tip = stub(d, "tip")
            out = Path(d) / "out"
            r = executors(d, "--out", out, "--rounds", "2", "--build-config", "{}", tip, port=free_port())
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            cell = out / "people-10-threads-2"
            self.assertEqual(epochs(cell), list("ABBA") * 2)
            modes = {(l.split("\t")[2], l.split("\t")[3]) for l in (cell / "requests.tsv").read_text().splitlines()}
            self.assertEqual(modes, {("stores/A", "eager"), ("stores/B", "streaming")})
            rec = json.loads((out / "record.json").read_text())
            # the settings that compare matches against earlier records are unchanged
            self.assertEqual(rec["settings"]["variants"],
                             "A execution=eager, B execution=streaming, one binary and one shared store")
            self.assertIn("2 rounds of A,B,B,A,", rec["settings"]["run"])
            self.assertIn("rounds of A,B,B,A,", (cell / "manifest.txt").read_text())
            self.assertIn("execution eager,streaming", (cell / "manifest.txt").read_text())
            self.assertEqual({m["key"].split("/")[1] for m in rec["metrics"]}, {"eager", "streaming"})
            self.assertNotIn("base_binary", rec["manifest"])
            self.assertIn("| query | eager ms | streaming ms | streaming / eager |", (out / "summary.md").read_text())

    def test_other_modes_of_one_binary_run_in_order_and_reverse(self):
        with tempfile.TemporaryDirectory() as d:
            tip = stub(d, "tip")
            out = Path(d) / "out"
            r = executors(d, "--out", out, "--rounds", "1", "--modes", "eager streaming collect", tip, port=free_port())
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            cell = out / "people-10-threads-2"
            self.assertEqual(epochs(cell), list("ABCCBA"))
            rec = json.loads((out / "record.json").read_text())
            self.assertEqual({m["key"].split("/")[1] for m in rec["metrics"]}, {"eager", "streaming", "collect"})
            # one binary has one toolchain, so its arms compare without --allow-different
            c = gate("compare", out / "record.json", "--best-of", "eager", "--arms", "collect", "--keys", "/exec$")
            self.assertEqual(c.returncode, 0, c.stdout + c.stderr)

    def test_a_default_mode_first_keeps_its_empty_field(self):
        with tempfile.TemporaryDirectory() as d:
            base, tip = stub(d, "base"), stub(d, "tip")
            out = Path(d) / "out"
            r = executors(d, "--out", out, "--rounds", "2", "--base-modes", "default streaming", "--base", base, tip,
                          port=free_port())
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            cell = out / "people-10-threads-2"
            self.assertIn("EXECUTION=,,streaming,streaming\n", (cell / "run.env").read_text())
            modes = {(l.split("\t")[2], l.split("\t")[3]) for l in (cell / "requests.tsv").read_text().splitlines()}
            self.assertEqual(modes, {("stores/A", "-"), ("stores/B", "-"), ("stores/C", "streaming"),
                                     ("stores/D", "streaming")})
            out = Path(d) / "out2"
            r = executors(d, "--out", out, "--rounds", "1", "--modes", "default streaming", tip, port=free_port())
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            cell = out / "people-10-threads-2"
            modes = {(l.split("\t")[2], l.split("\t")[3]) for l in (cell / "requests.tsv").read_text().splitlines()}
            self.assertEqual(modes, {("stores/A", "-"), ("stores/B", "streaming")})

    def test_refusals(self):
        with tempfile.TemporaryDirectory() as d:
            base, tip = stub(d, "base"), stub(d, "tip")
            r = executors(d, "--out", Path(d) / "o0", "--base-modes", "eager", "--base", base, tip, port=free_port())
            self.assertIn("as many modes", r.stderr)
            r = executors(d, "--out", Path(d) / "o1", "--rounds", "1", "--base", base, tip, port=free_port())
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("must be even", r.stderr)
            r = executors(d, "--out", Path(d) / "o2", "--modes", "eager eager", tip, port=free_port())
            self.assertIn("named twice", r.stderr)
            r = executors(d, "--out", Path(d) / "o3", "--base-commit", "x", tip, port=free_port())
            self.assertIn("need --base", r.stderr)


class RemoteRunnerTests(unittest.TestCase):
    def runner(self, env):
        d = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, d, True)
        shutil.copy(SCRIPTS / "screen-query-worker.sh", d)
        (d / "queries").mkdir()
        (d / "run.env").write_text("SERVER_CPU=0\nCLIENT_CPU=0\nSPIN=0\nDYNAMIC_A=0\nDYNAMIC_B=0\n" + env)
        (d / "bin-A").write_text("a\n")
        (d / "bin-B").write_text("b\n")
        (d / "data.nt.zst").write_text("")
        subprocess.run(["bash", str(d / "screen-query-worker.sh")], capture_output=True, text=True, timeout=60)
        return (d / "results" / "done").read_text() if (d / "results" / "done").exists() else ""

    def test_the_runner_refuses_inconsistent_arms(self):
        self.assertIn("EXECUTION has 3 modes for 2 variants", self.runner("EXECUTION=a,b,c\n"))
        self.assertIn("leaves out B", self.runner('ORDERS="A A"\n'))
        self.assertIn("not a variant with its own binary",
                      self.runner('VARIANTS="A B C"\nBINARY_OF_B=C\nBINARY_OF_C=A\n'))
        self.assertIn("ORDERS names Z", self.runner('ORDERS="A B Z"\n'))

    def test_three_variants_with_their_own_stores_load_each(self):
        d = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, d, True)
        shutil.copy(SCRIPTS / "screen-query-worker.sh", d)
        (d / "queries").mkdir()
        (d / "queries" / "q.rq").write_text("SELECT (COUNT(*) AS ?c) WHERE { ?s ?p ?o }")
        (d / "run.env").write_text('SERVER_CPU=0\nCLIENT_CPU=0\nSPIN=0\nDYNAMIC_A=0\nDYNAMIC_B=0\nDYNAMIC_C=0\n'
                                   'VARIANTS="A B C"\nORDERS="A B C C B A"\nROUNDS=1\nREPS=1\nWARMUP=0\nPORT=' + str(free_port()) + '\n')
        for v in "ABC":
            (d / f"bin-{v}").write_text(STUB.read_text().replace('IDENTITY = "stub"', f'IDENTITY = "{v}"'))
        subprocess.run(["zstd", "-q", "-o", str(d / "data.nt.zst")], input=b"", check=True)
        subprocess.run(["bash", str(d / "screen-query-worker.sh")], capture_output=True, text=True, timeout=120)
        self.assertEqual((d / "results" / "done").read_text().strip(), "ok")
        loads = [l.split("\t")[0] for l in (d / "results" / "load.tsv").read_text().splitlines()]
        self.assertEqual(loads, ["A", "B", "C"])


@unittest.skipUnless(all(shutil.which(t) for t in NEEDS), "needs taskset, zstd and curl")
class RequestClientTests(unittest.TestCase):
    """REQUEST_CLIENT=persistent writes what the curl loop writes, over fewer connections."""

    def run_client(self, client, extra="", close_every=0):
        d = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, d, True)
        shutil.copy(SCRIPTS / "screen-query-worker.sh", d)
        (d / "queries").mkdir()
        (d / "queries" / "count.rq").write_text("SELECT (COUNT(*) AS ?c) WHERE { ?s ?p ?o }\n")
        (d / "queries" / "ask.rq").write_text("ASK { ?s <http://e/p> \"a b&c=d+é\" }\n")
        digest = d / "digest.sh"
        digest.write_text('#!/bin/sh\nshift\nfor f; do if [ -f "$f" ]; then wc -c < "$f"; else echo missing; fi; done\n')
        digest.chmod(0o755)
        (d / "run.env").write_text(
            "SERVER_CPU=0\nCLIENT_CPU=0\nSPIN=0\nDYNAMIC_A=0\nDYNAMIC_B=0\nROUNDS=2\nREPS=3\nWARMUP=2\n"
            f"EXECUTION=,streaming\nREQUEST_CLIENT={client}\nWARM_DIGEST={digest}\nPORT={free_port()}\n" + extra)
        for v in "AB":
            (d / f"bin-{v}").write_text(STUB.read_text().replace('IDENTITY = "stub"', f'IDENTITY = "{v}"')
                                        .replace("EXEC_MS = 1.0", "EXEC_MS = 2.5")
                                        .replace("CLOSE_EVERY = 0", f"CLOSE_EVERY = {close_every}"))
        subprocess.run(["zstd", "-q", "-o", str(d / "data.nt.zst")], input=b"", check=True)
        r = subprocess.run(["bash", str(d / "screen-query-worker.sh")], capture_output=True, text=True, timeout=120)
        self.assertEqual((d / "results" / "done").read_text().strip(), "ok", r.stdout + r.stderr)
        return d

    def test_persistent_matches_curl(self):
        c, p = self.run_client("curl"), self.run_client("persistent")

        def samples(d):
            rows = [l.split("\t") for l in (d / "results" / "samples.tsv").read_text().splitlines()]
            for r in rows[1:]:
                float(r[6])
            return [r[:6] for r in rows]

        self.assertEqual(samples(c), samples(p))
        self.assertEqual(len(samples(p)), 1 + 2 * 4 * 2 * 3)
        self.assertTrue(all(r[5] == "2.5" for r in samples(p)[1:]))
        for f in ("answers.tsv", "warm-answers.tsv"):
            self.assertEqual((c / "results" / f).read_text(), (p / "results" / f).read_text(), f)
        self.assertNotIn("missing", (p / "results" / "warm-answers.tsv").read_text())
        # the server saw the same requests, with the same form fields and Accept headers
        self.assertEqual((c / "requests.tsv").read_text(), (p / "requests.tsv").read_text())
        self.assertIn("request client: A=persistent(gap 0 ms) B=persistent(gap 0 ms) Python", (p / "results" / "env.txt").read_text())
        # curl opens a connection per request, the persistent client one per server process
        # beside the answer checks, which run once per variant with curl
        log = lambda d: [l.split("\t") for l in (d / "connections.tsv").read_text().splitlines()]
        self.assertEqual([b for _, b in log(c)], [b for _, b in log(p)])
        self.assertIn("query=ASK+%7B+%3Fs+%3Chttp%3A%2F%2Fe%2Fp%3E+%22a+b%26c%3Dd%2B%C3%A9%22+%7D%0A",
                      {b for _, b in log(p)})
        conns = lambda d: len({port for port, _ in log(d)})
        requests = 2 * 4 * 2 * (2 + 3)
        self.assertEqual(conns(c), requests + 2 * 2)
        self.assertEqual(conns(p), 2 * 4 + 2 * 2)

    def test_an_unknown_client_is_refused(self):
        d = self.run_client("persistent")
        (d / "results" / "done").unlink()
        (d / "run.env").write_text((d / "run.env").read_text() + "REQUEST_CLIENT=wget\n")
        subprocess.run(["bash", str(d / "screen-query-worker.sh")], capture_output=True, text=True, timeout=60)
        self.assertIn("REQUEST_CLIENT is curl or persistent, not wget for A", (d / "results" / "done").read_text())

    def test_a_connection_the_server_closed_is_reopened(self):
        d = self.run_client("persistent", close_every=3)
        rows = [l.split("\t") for l in (d / "results" / "samples.tsv").read_text().splitlines()[1:]]
        self.assertEqual(len(rows), 2 * 4 * 2 * 3)
        self.assertNotIn("error", {r[5] for r in rows})
        # each request reached the server once
        self.assertEqual(len((d / "requests.tsv").read_text().splitlines()), 2 * 4 * 2 * (2 + 3) + 2 * 2)

    def test_timeouts_and_a_missing_digest_command_match_curl(self):
        extra = "MAX_TIME=1\nWARM_DIGEST=/nonexistent/digest\n"
        runs = {}
        for client in ("curl", "persistent"):
            d = self.run_client(client, extra)
            # the answer checks use curl in both runs, so only the timed loop differs
            runs[client] = d
        for d in runs.values():
            rows = [l.split("\t") for l in (d / "results" / "samples.tsv").read_text().splitlines()[1:]]
            self.assertTrue(all(r[5] == "2.5" for r in rows))
            self.assertEqual({l.split("\t")[4] for l in (d / "results" / "warm-answers.tsv").read_text().splitlines()},
                             {"no digest"})

    def test_a_request_past_max_time_is_an_error_and_is_not_retried(self):
        runs = {}
        for client in ("curl", "persistent"):
            d = Path(tempfile.mkdtemp())
            self.addCleanup(shutil.rmtree, d, True)
            shutil.copy(SCRIPTS / "screen-query-worker.sh", d)
            (d / "queries").mkdir()
            (d / "queries" / "slow.rq").write_text("SELECT * WHERE { ?s ?p ?o } #sleep\n")
            (d / "run.env").write_text("SERVER_CPU=0\nCLIENT_CPU=0\nSPIN=0\nDYNAMIC_A=0\nDYNAMIC_B=0\nROUNDS=1\n"
                                       f"REPS=2\nWARMUP=0\nMAX_TIME=1\nREQUEST_CLIENT={client}\nPORT={free_port()}\n")
            for v in "AB":
                (d / f"bin-{v}").write_text(STUB.read_text().replace('IDENTITY = "stub"', f'IDENTITY = "{v}"'))
            subprocess.run(["zstd", "-q", "-o", str(d / "data.nt.zst")], input=b"", check=True)
            r = subprocess.run(["bash", str(d / "screen-query-worker.sh")], capture_output=True, text=True, timeout=120)
            self.assertEqual((d / "results" / "done").read_text().strip(), "ok", r.stdout + r.stderr)
            runs[client] = d
        for client, d in runs.items():
            rows = [l.split("\t") for l in (d / "results" / "samples.tsv").read_text().splitlines()[1:]]
            self.assertEqual([r[5:] for r in rows], [["error", "error"]] * 8, client)
        self.assertEqual((runs["curl"] / "requests.tsv").read_text(), (runs["persistent"] / "requests.tsv").read_text())

    def test_one_variant_per_client(self):
        d = self.run_client("persistent", "REQUEST_CLIENT_A=curl\nREQUEST_GAP_MS_B=1.5\n")
        self.assertIn("request client: A=curl B=persistent(gap 1.5 ms) Python", (d / "results" / "env.txt").read_text())
        rows = [l.split("\t") for l in (d / "connections.tsv").read_text().splitlines()]
        # A's 20 requests per server process each open a connection, B's share one
        self.assertEqual(len({port for port, _ in rows}), 4 * 2 * (2 + 3) + 4 + 2 * 2)


class ScriptedServer:
    """A raw HTTP server whose answers a test scripts byte by byte.

    Each accepted connection serves requests in turn. For the n-th request over all
    connections, `answer(n)` gives a list of (delay seconds, bytes) steps to send, and a
    final None step closes the connection. The server counts the requests it read."""

    def __init__(self, answer):
        import threading
        self.answer, self.requests = answer, 0
        self.sock = socket.socket()
        self.sock.bind(("127.0.0.1", 0))
        self.sock.listen()
        self.port = self.sock.getsockname()[1]
        self.lock = threading.Lock()
        threading.Thread(target=self.serve, daemon=True).start()

    def serve(self):
        import threading
        while True:
            try:
                c, _ = self.sock.accept()
            except OSError:
                return
            threading.Thread(target=self.connection, args=(c,), daemon=True).start()

    def connection(self, c):
        import time
        f = c.makefile("rb")
        try:
            while True:
                length = None
                line = f.readline()
                if not line:
                    return
                while line not in (b"\r\n", b""):
                    if line.lower().startswith(b"content-length:"):
                        length = int(line.split(b":")[1])
                    line = f.readline()
                f.read(length or 0)
                with self.lock:
                    self.requests += 1
                    n = self.requests
                for step in self.answer(n):
                    if step is None:
                        c.close()
                        return
                    delay, data = step
                    time.sleep(delay)
                    c.sendall(data)
        except OSError:
            return
        finally:
            c.close()

    def close(self):
        self.sock.close()


def answer(body=b'{"execMs":1.5}', headers=b"", trickle=None, delay=0.0):
    """The steps of one answer: its headers then its body, optionally trickled one byte at a
    time with `trickle` seconds between bytes, into "head" or "body"."""
    head = b"HTTP/1.1 200 OK\r\nContent-Length: %d\r\n" % len(body) + headers + b"\r\n"
    steps = [(delay, b"")]
    for part, name in ((head, "head"), (body, "body")):
        if trickle and trickle[0] == name:
            steps += [(trickle[1], part[i:i + 1]) for i in range(len(part))]
        else:
            steps.append((0, part))
    return steps


class RequestClientDeadlineTests(unittest.TestCase):
    """The persistent client of screen-query-worker.sh, run directly against scripted servers."""

    # Runs the client with a threading.Timer whose callbacks never fire on their own. Each
    # new timer first runs every earlier timer's callback, cancelled or not, as a watchdog
    # that passed its cancellation check and was then delayed would.
    LATE_WATCHDOGS = """import runpy, sys, threading
made = []
class Timer:
    def __init__(self, interval, fn):
        self.fn = fn
        self.daemon = False
    def start(self):
        for t in list(made):
            t.fn()
        made.append(self)
    def cancel(self):
        pass
threading.Timer = Timer
sys.argv = sys.argv[1:]
runpy.run_path(sys.argv[0], run_name="__main__")
"""

    def client(self, server, max_time, reps=1, late_watchdogs=False):
        d = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, d, True)
        text = (SCRIPTS / "screen-query-worker.sh").read_text()
        start = text.index("cat > bench-client.py << 'PY'\n") + len("cat > bench-client.py << 'PY'\n")
        (d / "bench-client.py").write_text(text[start:text.index("\nPY\n", start) + 1])
        (d / "late.py").write_text(self.LATE_WATCHDOGS)
        (d / "queries").mkdir()
        (d / "queries" / "q.rq").write_text("SELECT * WHERE { ?s ?p ?o }\n")
        import time
        t0 = time.monotonic()
        subprocess.run([sys.executable] + (["late.py"] if late_watchdogs else []) + ["bench-client.py", "--port", str(server.port), "--round", "1", "--epoch", "1",
                        "--variant", "A", "--warmup", "0", "--reps", str(reps), "--max-time", str(max_time),
                        "--samples", "samples.tsv", "--warm-answers", "warm.tsv", "q"],
                       cwd=d, check=True, timeout=60)
        rows = [l.split("\t") for l in (d / "samples.tsv").read_text().splitlines()]
        return [r[5] for r in rows], time.monotonic() - t0

    def serve(self, fn):
        s = ScriptedServer(fn)
        self.addCleanup(s.close)
        return s

    def test_an_answer_that_closes_its_connection_is_kept(self):
        s = self.serve(lambda n: answer(headers=b"Connection: close\r\n") + [None])
        rows, _ = self.client(s, 5, reps=3)
        self.assertEqual(rows, ["1.5"] * 3)
        self.assertEqual(s.requests, 3)
        # an answer without a length that ends when the server closes is kept too
        s = self.serve(lambda n: [(0, b'HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{"execMs":2}'), None])
        rows, _ = self.client(s, 5, reps=2)
        self.assertEqual(rows, ["2"] * 2)

    def test_trickled_headers_and_bodies_end_at_the_deadline(self):
        for part in ("head", "body"):
            # each byte arrives well inside any one read's timeout, and the whole answer
            # would take several seconds
            s = self.serve(lambda n: answer(body=b'{"execMs":1.5}' + b" " * 40, trickle=(part, 0.1)))
            rows, took = self.client(s, 0.5, reps=2)
            self.assertEqual(rows, ["error"] * 2, part)
            self.assertLess(took, 3, part)
            # a timed-out request is not sent again
            self.assertEqual(s.requests, 2, part)

    def test_no_max_time_waits_for_a_slow_answer(self):
        s = self.serve(lambda n: answer(trickle=("body", 0.05), delay=0.3))
        rows, took = self.client(s, 0)
        self.assertEqual(rows, ["1.5"])
        self.assertGreater(took, 0.3)

    def test_a_late_watchdog_does_not_reach_the_retry(self):
        # the server closes each connection after one answer, so every second request finds
        # a stale connection and is retried on a new one, whose watchdog the first try's
        # late callback must leave alone
        s = self.serve(lambda n: answer() + [None])
        rows, _ = self.client(s, 30, reps=4, late_watchdogs=True)
        self.assertEqual(rows, ["1.5"] * 4)
        self.assertEqual(s.requests, 4)

    def test_a_timeout_on_a_reused_connection_is_sent_once(self):
        # the first request answers at once, and the second, on the same connection, stalls
        s = self.serve(lambda n: answer() if n == 1 else answer(delay=3))
        rows, took = self.client(s, 0.5, reps=2)
        self.assertEqual(rows, ["1.5", "error"])
        self.assertEqual(s.requests, 2)
        self.assertLess(took, 2.5)


class TimedDigestTests(unittest.TestCase):
    def run_dir(self, d, warm):
        root = Path(d) / "run"
        res = root / "people-100000-threads-1" / "results"
        res.mkdir(parents=True)
        (root / "manifest.txt").write_text("host: atlas\narms: A=base-eager B=tip-default\n")
        lines = ["round\tepoch\tvariant\tquery\trep\texec_ms\twall_ms"]
        for e, v in ((1, "A"), (2, "B")):
            for rep in (1, 2):
                lines.append(f"1\t{e}\t{v}\tq\t{rep}\t1\t2")
        res.joinpath("samples.tsv").write_text("\n".join(lines) + "\n")
        res.joinpath("answers.tsv").write_text("A\tq\t1\tx\nB\tq\t1\tx\n")
        res.joinpath("warm-answers.tsv").write_text("".join("\t".join(r) + "\n" for r in warm))
        out = Path(d) / "record.json"
        r = gate("executors", root, "--out", out)
        self.assertEqual(r.returncode, 0, r.stderr)
        return {c["name"]: c["ok"] for c in json.loads(out.read_text())["checks"]}

    def test_every_timed_request_needs_its_own_digest(self):
        with tempfile.TemporaryDirectory() as d:
            full = [(str(e), v, "q", str(rep), "1 rows, h") for e, v in ((1, "A"), (2, "B")) for rep in (1, 2)]
            self.assertTrue(self.run_dir(d, full)["1.05m-1t/q/timed-answers"])
        with tempfile.TemporaryDirectory() as d:
            # one digest per server process does not cover its requests
            checks = self.run_dir(d, [("1", "A", "q", "1 rows, h"), ("2", "B", "q", "1 rows, h")])
            self.assertFalse(checks["1.05m-1t/q/timed-answers"])
            self.assertFalse(checks["1.05m-1t/warm-answers"])
        with tempfile.TemporaryDirectory() as d:
            checks = self.run_dir(d, full[:3])
            self.assertFalse(checks["1.05m-1t/q/timed-answers"])
        with tempfile.TemporaryDirectory() as d:
            checks = self.run_dir(d, full + [("1", "A", "other", "1", "1 rows, h")])
            self.assertFalse(checks["1.05m-1t/warm-answers"])
        with tempfile.TemporaryDirectory() as d:
            # a sixth field cannot stand in for the digest
            checks = self.run_dir(d, [(e, v, q, rep, "no digest", "1 rows, h") for e, v, q, rep, _ in full])
            self.assertFalse(checks["1.05m-1t/q/timed-answers"])
            self.assertFalse(checks["1.05m-1t/warm-answers"])


class LegacyDigestTests(unittest.TestCase):
    def test_malformed_rows_of_an_older_run_fail_and_short_rows_do_not_crash(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d) / "run"
            res = root / "people-100000-threads-1" / "results"
            res.mkdir(parents=True)
            (root / "manifest.txt").write_text("host: forge\n")
            res.joinpath("samples.tsv").write_text("round\tepoch\tvariant\tquery\trep\texec_ms\twall_ms\n"
                                                   "1\t1\tA\tq\t1\t1\t2\n1\t2\tB\tq\t1\t1\t2\n")
            res.joinpath("answers.tsv").write_text("A\tq\t1\tx\nB\tq\t1\tx\n")
            out = Path(d) / "record.json"
            for extra, failed in (("", False), ("3\tA\tq\n", True), ("3\tA\n", True)):
                res.joinpath("warm-answers.tsv").write_text("1\tA\tq\t1 rows, h\n2\tB\tq\t1 rows, h\n" + extra)
                r = gate("executors", root, "--out", out)
                self.assertEqual(r.returncode, 0, r.stderr)
                checks = {c["name"]: c["ok"] for c in json.loads(out.read_text())["checks"]}
                self.assertEqual("1.05m-1t/warm-answers" in checks, failed, extra)


class BestOfTests(unittest.TestCase):
    def record(self, d, name, metrics, manifest=None):
        manifest = dict(manifest or {"compilers": "rustc 1", "build_config": "{}", "base_compilers": "rustc 1",
                                     "base_build_config": "{}", "base_binary": "base/sparkles"})
        manifest.setdefault("arms", sorted({k.split("/")[1] for k in metrics}))
        rec = {"gate_record": 1, "gate": "executors", "kind": "gate-record", "suite": "synthetic", "scale": "s",
               "host": {"name": "atlas"},
               "manifest": manifest,
               "settings": {"threshold": 0.05, "short_below": 0.3, "short_threshold": 0.0},
               "metrics": [{"key": k, "value": v, "unit": "ms", "better": "lower"} for k, v in metrics.items()],
               "checks": []}
        path = Path(d) / f"{name}.json"
        path.write_text(json.dumps(rec))
        return path

    def test_each_tip_arm_is_scored_against_the_faster_base_arm(self):
        with tempfile.TemporaryDirectory() as d:
            rec = self.record(d, "r", {"c/base-eager/q/exec": 10.0, "c/base-streaming/q/exec": 20.0,
                                       "c/tip-default/q/exec": 10.4, "c/tip-streaming/q/exec": 11.0})
            r = gate("compare", rec, "--best-of", "base-eager,base-streaming")
            self.assertEqual(r.returncode, 1, r.stdout)
            self.assertIn("| c/tip-default/q/exec | 10 | 10.4 | 1.040 |  | base-eager |", r.stdout)
            self.assertIn("| c/tip-streaming/q/exec | 10 | 11 | 1.100 | slower | base-eager |", r.stdout)
            self.assertEqual(gate("compare", rec, "--best-of", "base-eager,base-streaming",
                                  "--arms", "tip-default").returncode, 0)

    def test_short_queries_use_the_faster_base_value(self):
        with tempfile.TemporaryDirectory() as d:
            rec = self.record(d, "r", {"c/base-eager/q/exec": 0.2, "c/base-streaming/q/exec": 0.4,
                                       "c/tip-default/q/exec": 0.21})
            r = gate("compare", rec, "--best-of", "base-eager,base-streaming")
            self.assertEqual(r.returncode, 1)
            self.assertIn("slower, short", r.stdout)

    def test_a_missing_base_arm_fails(self):
        with tempfile.TemporaryDirectory() as d:
            rec = self.record(d, "r", {"c/base-eager/q/exec": 1.0, "c/tip-default/q/exec": 1.0})
            r = gate("compare", rec, "--best-of", "base-eager,base-streaming")
            self.assertEqual(r.returncode, 2)
            self.assertIn("no arm base-streaming", r.stderr)
            # an arm the run had but whose metric for a query is gone
            rec = self.record(d, "r", {"c/base-eager/q/exec": 1.0, "c/tip-default/q/exec": 1.0},
                              {"compilers": "rustc 1", "build_config": "{}", "base_compilers": "rustc 1",
                               "base_build_config": "{}", "base_binary": "b",
                               "arms": ["base-eager", "base-streaming", "tip-default"]})
            r = gate("compare", rec, "--best-of", "base-eager,base-streaming")
            self.assertEqual(r.returncode, 1)
            self.assertIn("baseline lacks base-streaming", r.stdout)

    def test_coverage_holes_and_empty_selections_fail(self):
        with tempfile.TemporaryDirectory() as d:
            m = {"compilers": "rustc 1", "build_config": "{}", "base_compilers": "rustc 1",
                 "base_build_config": "{}", "base_binary": "b",
                 "arms": ["base-eager", "base-streaming", "tip-default", "tip-streaming"]}
            full = {"c/base-eager/q/exec": 1.0, "c/base-streaming/q/exec": 1.0,
                    "c/tip-default/q/exec": 1.0, "c/tip-streaming/q/exec": 1.0}
            # a tip query that no base arm measured
            rec = self.record(d, "r", full | {"c/tip-default/extra/exec": 1.0}, m)
            r = gate("compare", rec, "--best-of", "base-eager,base-streaming")
            self.assertEqual(r.returncode, 1)
            self.assertIn("c/tip-default/extra/exec", r.stdout)
            # a whole tip arm gone
            rec = self.record(d, "r", {k: v for k, v in full.items() if "tip-streaming" not in k}, m)
            r = gate("compare", rec, "--best-of", "base-eager,base-streaming")
            self.assertEqual(r.returncode, 1)
            self.assertIn("| c/tip-streaming/q/exec | 1 |  |  | missing |", r.stdout)
            rec = self.record(d, "r", full, m)
            r = gate("compare", rec, "--best-of", "base-eager,base-streaming", "--keys", "/nothing$")
            self.assertEqual(r.returncode, 1)
            self.assertIn("No metric was scored", r.stdout)
            self.assertEqual(gate("compare", rec, "--best-of", ",").returncode, 2)
            self.assertEqual(gate("compare", rec, "--best-of", "base-eager", "--arms", ",").returncode, 2)
            self.assertEqual(gate("compare", rec, "--best-of", "base-eager,base-streaming").returncode, 0)

    def test_a_mapped_metric_of_another_unit_is_refused(self):
        with tempfile.TemporaryDirectory() as d:
            m = {"compilers": "rustc 1", "build_config": "{}"}
            old = self.record(d, "old", {"c/eager/q/exec": 1.0, "c/streaming/q/exec": 1.0}, m)
            new = Path(d) / "new.json"
            rec = json.loads(self.record(d, "new", {"c/eager/q/exec": 1.0}, m).read_text())
            rec["metrics"][0]["unit"] = "s"
            new.write_text(json.dumps(rec))
            r = gate("compare", old, new, "--best-of", "eager,streaming", "--allow-different")
            self.assertEqual(r.returncode, 2)
            self.assertIn("against the baseline's ms/lower", r.stderr)

    def test_across_records_the_base_arms_toolchain_counts(self):
        with tempfile.TemporaryDirectory() as d:
            four = self.record(d, "four", {"c/base-eager/q/exec": 1.0, "c/base-streaming/q/exec": 1.0},
                               {"compilers": "rustc 1", "build_config": "{}", "base_compilers": "rustc 2",
                                "base_build_config": "{}", "base_binary": "b"})
            later = self.record(d, "later", {"c/eager/q/exec": 1.0}, {"compilers": "rustc 1", "build_config": "{}"})
            r = gate("compare", four, later, "--best-of", "base-eager,base-streaming")
            self.assertEqual(r.returncode, 2)
            self.assertIn("the arms differ", r.stderr)

    def test_a_missing_tip_metric_fails(self):
        with tempfile.TemporaryDirectory() as d:
            rec = self.record(d, "r", {"c/base-eager/q/exec": 1.0, "c/base-streaming/q/exec": 1.0,
                                       "c/tip-default/q/exec": 1.0, "c/base-eager/p/exec": 1.0,
                                       "c/base-streaming/p/exec": 1.0})
            r = gate("compare", rec, "--best-of", "base-eager,base-streaming")
            self.assertEqual(r.returncode, 1)
            self.assertIn("| c/tip-default/p/exec | 1 |  |  | missing |", r.stdout)

    def test_two_binaries_of_other_toolchains_are_refused(self):
        with tempfile.TemporaryDirectory() as d:
            rec = self.record(d, "r", {"c/base-eager/q/exec": 1.0, "c/tip-default/q/exec": 1.0},
                              {"compilers": "rustc 2", "build_config": "{}", "base_compilers": "rustc 1",
                               "base_build_config": "{}", "base_binary": "base/sparkles"})
            r = gate("compare", rec, "--best-of", "base-eager")
            self.assertEqual(r.returncode, 2)
            self.assertIn("manifest compilers", r.stderr)

    def test_a_later_record_is_scored_against_both_modes_of_a_baseline(self):
        with tempfile.TemporaryDirectory() as d:
            m = {"compilers": "rustc 1", "build_config": "{}"}
            old = self.record(d, "old", {"c/eager/q/exec": 5.0, "c/streaming/q/exec": 4.0}, m)
            new = self.record(d, "new", {"c/eager/q/exec": 4.1, "c/streaming/q/exec": 4.0}, m)
            r = gate("compare", old, new, "--best-of", "eager,streaming")
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            self.assertIn("| c/eager/q/exec | 4 | 4.1 | 1.025 |  | streaming |", r.stdout)
            new = self.record(d, "new", {"c/eager/q/exec": 4.3, "c/streaming/q/exec": 4.0}, m)
            self.assertEqual(gate("compare", old, new, "--best-of", "eager,streaming").returncode, 1)

    def test_across_records_only_the_scored_arms_toolchains_count(self):
        with tempfile.TemporaryDirectory() as d:
            four = self.record(d, "four", {"c/base-eager/q/exec": 1.0, "c/base-streaming/q/exec": 1.0},
                               {"compilers": "rustc 2", "build_config": "{}", "base_compilers": "rustc 1",
                                "base_build_config": "{}", "base_binary": "b",
                                "arms": ["base-eager", "base-streaming", "tip-default"]})
            later = self.record(d, "later", {"c/eager/q/exec": 1.0}, {"compilers": "rustc 1", "build_config": "{}"})
            r = gate("compare", four, later, "--best-of", "base-eager,base-streaming", "--arms", "eager")
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_compare_without_a_candidate_needs_best_of(self):
        with tempfile.TemporaryDirectory() as d:
            rec = self.record(d, "r", {"c/eager/q/exec": 1.0})
            r = gate("compare", rec)
            self.assertEqual(r.returncode, 2)
            self.assertEqual(gate("compare", rec, rec).returncode, 0)


if __name__ == "__main__":
    unittest.main()
