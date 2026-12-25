"""Check scripts/data_params.py, and that scripts/bench-vector.sh and
scripts/rl-reference/bench.sh reuse generated data only for the parameters that made it."""

import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "scripts"
sys.path.insert(0, str(SCRIPTS))

import data_params  # noqa: E402

# A shell function that tells whether the work directory $1 is locked.
PROBE = f"""lock_state() {{
  {sys.executable} -I {SCRIPTS / "data_params.py"} lock 8 8> "$1/.data-params.lock" 2> /dev/null && echo free || echo held
}}
"""


class Fixture(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name).resolve()

    def program(self, path, text):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        path.chmod(0o755)
        return path


class Manifest(Fixture):
    def cli(self, *args):
        return subprocess.run([sys.executable, "-I", str(SCRIPTS / "data_params.py"), *map(str, args)],
                              capture_output=True, text=True)

    def test_only_the_same_parameters_match(self):
        m = self.root / "p.json"
        data_params.write(m, {"n": 5, "seed": "a=b"})
        self.assertIsNone(data_params.difference(m, {"seed": "a=b", "n": "5"}))
        self.assertEqual(data_params.difference(m, {"seed": "a=b", "n": 6}), "n is 5, not 6")
        self.assertEqual(data_params.difference(m, {"n": 5}), "seed is a=b, not recorded")
        self.assertEqual(data_params.difference(m, {"n": 5, "seed": "a=b", "k": 1}), "k is not recorded, not 1")
        self.assertEqual([p.name for p in self.root.iterdir()], ["p.json"])

    def test_a_missing_or_unknown_manifest_differs(self):
        m = self.root / "p.json"
        self.assertIn("missing", data_params.difference(m, {}))
        for text in ("", "[]", "{}", '{"version": 2, "params": {}}', '{"version": 1, "params": 3}'):
            m.write_text(text)
            self.assertIsNotNone(data_params.difference(m, {}), text)

    def test_concurrent_writers_leave_one_whole_manifest(self):
        m = self.root / "p.json"
        failures = []

        def writer(n):
            try:
                for _ in range(50):
                    data_params.write(m, {f"k{i}": n for i in range(50)})
            except BaseException as error:
                failures.append(error)

        threads = [threading.Thread(target=writer, args=(n,)) for n in range(8)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(failures, [])
        self.assertEqual(len(set(json.loads(m.read_text())["params"].values())), 1)
        self.assertEqual([p.name for p in self.root.iterdir()], ["p.json"])

    def test_a_failed_write_keeps_the_old_manifest(self):
        m = self.root / "p.json"
        data_params.write(m, {"n": 1})
        with mock.patch.object(data_params.os, "replace", side_effect=OSError("full")), self.assertRaises(OSError):
            data_params.write(m, {"n": 2})
        self.assertIsNone(data_params.difference(m, {"n": 1}))
        self.assertEqual([p.name for p in self.root.iterdir()], ["p.json"])

    def test_one_run_at_a_time_holds_the_lock(self):
        def cli_lock():
            with open(self.root / data_params.LOCK_NAME, "w") as f:
                return subprocess.run([sys.executable, "-I", str(SCRIPTS / "data_params.py"), "lock", str(f.fileno())],
                                      pass_fds=[f.fileno()], capture_output=True, text=True)

        with data_params.locked(self.root):
            with self.assertRaises(data_params.Busy), data_params.locked(self.root):
                pass
            r = cli_lock()
            self.assertEqual((r.returncode, r.stderr), (1, "data_params: another run is using this work directory\n"))
        self.assertEqual(cli_lock().returncode, 0)

    def test_the_command_line(self):
        m = self.root / "p.json"
        self.assertEqual(self.cli("check", m, "n=1").returncode, 1)
        self.assertEqual(self.cli("write", m, "n=1", "s=a=b").returncode, 0)
        self.assertEqual(self.cli("check", m, "n=1", "s=a=b").returncode, 0)
        r = self.cli("check", m, "n=2", "s=a=b")
        self.assertEqual((r.returncode, r.stderr), (1, "data_params: n is 1, not 2\n"))
        for bad in (("check", m), ("read", m, "n=1"), ("check", m, "n")):
            self.assertEqual(self.cli(*bad).returncode, 2)


class BenchVector(Fixture):
    """Runs the script up to its data section. A python3 stand-in writes the generator's
    arguments instead of vectors, and a du stand-in ends the run after the section."""

    def setUp(self):
        super().setUp()
        self.program(self.root / "bin" / "python3", f"""#!/bin/sh
{PROBE}
if [ "$1" = - ]; then
  lock_state . >> locks
  shift
  [ -z "$FAIL_GENERATION" ] || {{ echo partial | tee data.nt > queries.jsonl; exit 1; }}
  echo "$*" | tee data.nt > queries.jsonl
else
  exec {sys.executable} "$@"
fi
""")
        self.program(self.root / "bin" / "du", f"#!/bin/sh\n{PROBE}\nlock_state . >> locks\nexit 1\n")
        self.work = self.root / "w" / "10x4"

    def bench(self, **env):
        base = {k: v for k, v in os.environ.items() if k not in ("QUERIES", "SEED", "CLUSTERS", "SKIP_LOAD")}
        return subprocess.run(
            ["bash", str(SCRIPTS / "bench-vector.sh"), "10", "4", str(self.root / "w")],
            env=dict(base, PATH=f"{self.root / 'bin'}:{os.environ['PATH']}", SPARKLES="/nonexistent/sparkles",
                     FAIL_GENERATION=env.pop("fail", ""), **env),
            capture_output=True, text=True, timeout=60)

    def data(self):
        return (self.work / "data.nt").read_text().split()[:5]

    def test_changed_parameters_generate_the_data_again(self):
        self.assertIn("-- generating data", self.bench().stdout)
        self.assertEqual(self.data(), ["10", "4", "1000", "42", "1000"])
        (self.work / "db").mkdir()
        self.assertNotIn("-- generating data", self.bench().stdout)
        self.assertTrue((self.work / "db").is_dir())
        for env, want in (({"SEED": "7"}, ["10", "4", "1000", "7", "1000"]),
                          ({"CLUSTERS": "3"}, ["10", "4", "1000", "42", "3"]),
                          ({"QUERIES": "50"}, ["10", "4", "50", "42", "1000"])):
            (self.work / "db").mkdir(exist_ok=True)
            self.assertIn("-- generating data", self.bench(**env).stdout)
            self.assertEqual(self.data(), want)
            self.assertFalse((self.work / "db").exists())

    def test_a_run_holds_the_lock_and_a_second_run_stops(self):
        self.bench()
        self.bench()
        # during the generation and after the section of the first run, then on reuse
        self.assertEqual((self.work / "locks").read_text().split(), ["held"] * 3)
        with data_params.locked(self.work):
            r = self.bench(SEED="7")
        self.assertEqual(r.returncode, 1)
        self.assertIn("cannot lock", r.stderr)
        self.assertEqual(self.data()[3], "42")

    def test_an_interrupted_generation_is_not_reused(self):
        self.bench()
        self.bench(SEED="7", fail="1")
        self.assertFalse((self.work / "data-params.json").exists())
        self.assertIn("-- generating data", self.bench(SEED="7").stdout)

    def test_skip_load_refuses_a_store_of_other_data(self):
        self.bench()
        (self.work / "db").mkdir()
        r = self.bench(SEED="7", SKIP_LOAD="1")
        self.assertIn("SKIP_LOAD=1 cannot reuse it", r.stderr)
        self.assertTrue((self.work / "db").is_dir())
        self.assertEqual(self.data()[3], "42")
        self.assertNotIn("cannot reuse", self.bench(SKIP_LOAD="1").stderr)


class RlReference(Fixture):
    """Runs the script in a copy of the tree with stand-ins for the suite scripts and
    Sparkles. It stops after the data section, because the copy has no rl_terms.py."""

    GENERATE = """#!/bin/bash
{probe}
mkdir -p "$2"
lock_state "$2/.." >> "$2/../locks"
mkdir -p "$2/gen" && cd "$2" || exit 1
want="{suite} $1"
[ ! -f gen/params ] || [ "$(cat gen/params)" = "$want" ] || exit 1
[ -f base.nt ] || echo "$want" > base.nt
echo "$want" > gen/params
"""
    SPARKLES = """#!/bin/bash
case $1 in
  load) mkdir base.db && cp data/base.nt base.db/ ;;
  dump) cp base.db/base.nt base.nt ;;
esac
"""

    def setUp(self):
        super().setUp()
        scripts = self.root / "scripts"
        (scripts / "rl-reference").mkdir(parents=True)
        shutil.copy(SCRIPTS / "rl-reference" / "bench.sh", scripts / "rl-reference")
        for name in ("bench-tools.sh", "data_params.py"):
            shutil.copy(SCRIPTS / name, scripts)
        for suite in ("lubm", "owl2bench"):
            self.program(scripts / f"bench-{suite}.sh", self.GENERATE.format(suite=suite, probe=PROBE))
        self.sparkles = self.program(self.root / "bin" / "sparkles", self.SPARKLES)
        self.program(self.root / "bin" / "gtime", "#!/bin/sh\n")
        self.work = self.root / "w"

    def bench(self, suite, scale):
        r = subprocess.run(
            ["bash", str(self.root / "scripts" / "rl-reference" / "bench.sh"), suite, scale, str(self.work)],
            env=dict(os.environ, PATH=f"{self.root / 'bin'}:{os.environ['PATH']}", SPARKLES=str(self.sparkles),
                     NMO="/bin/false", PYTHON=sys.executable),
            capture_output=True, text=True, timeout=60)
        self.assertNotEqual(r.returncode, 0)
        return r.stderr

    def base(self):
        return (self.work / "base.nt").read_text().strip()

    def test_other_data_is_refused(self):
        self.assertIn("generating lubm(1)", self.bench("lubm", "1"))
        self.assertEqual(json.loads((self.work / "data-params.json").read_text())["params"],
                         {"suite": "lubm", "scale": "1"})
        self.assertNotIn("generating", self.bench("lubm", "1"))
        for suite, scale in (("lubm", "10"), ("owl2bench", "1")):
            self.assertIn(f"holds other data than {suite}({scale})", self.bench(suite, scale))
        self.assertEqual(self.base(), "lubm 1")

    def test_a_run_holds_the_lock_and_a_second_run_stops(self):
        self.bench("lubm", "1")
        self.assertEqual((self.work / "locks").read_text().split(), ["held"])
        with data_params.locked(self.work):
            self.assertIn("cannot lock", self.bench("lubm", "1"))

    def test_unrecorded_data_is_checked_by_its_own_suite(self):
        self.bench("lubm", "1")
        (self.work / "data-params.json").unlink()
        (self.work / "base.nt").write_text("stale\n")
        self.assertIn("generating the data failed", self.bench("lubm", "10"))
        self.assertFalse((self.work / "data-params.json").exists())
        self.bench("lubm", "1")
        self.assertTrue((self.work / "data-params.json").exists())
        self.assertEqual(self.base(), "lubm 1")

    def test_unrecorded_data_without_generator_parameters_is_made_again(self):
        self.bench("lubm", "1")
        (self.work / "data-params.json").unlink()
        (self.work / "data" / "gen" / "params").unlink()
        self.bench("lubm", "10")
        self.assertEqual(self.base(), "lubm 10")


if __name__ == "__main__":
    unittest.main()
