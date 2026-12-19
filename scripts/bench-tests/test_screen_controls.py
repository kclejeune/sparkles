"""Host-independent tests of write evidence, execution routing and gate cleanup."""
import git_isolation  # noqa: F401
import importlib.util
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import unittest

from test_request_insn import write_samples

SCRIPTS = Path(__file__).resolve().parents[1]


class ScreenControls(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def test_mise_arguments_are_data_and_keep_boundaries(self):
        args = ["a=path with spaces:--flag value", "b=it's", "*", "$(exit 2)"]
        for flag in ("", "--arm"):
            result = subprocess.check_output(
                [sys.executable, SCRIPTS / "mise-args.py", "usage_list", flag, sys.executable,
                 "-c", "import json,sys; print(json.dumps(sys.argv[1:]))"],
                env=dict(os.environ, usage_list=shlex.join(args)))
            self.assertEqual(json.loads(result), [x for arg in args for x in (flag, arg) if x])

    def test_write_summary_requires_each_round_and_valid_receipts(self):
        d = self.root / "results"
        d.mkdir()
        ok = dict(receipts_contiguous=True, receipts_distinct=True, errors=0, missing_receipts=0,
                  reader_violations=0, tps=1, writers=dict(p50_ms=1, p90_ms=1, p99_ms=1))
        def check(records):
            (d / "runs.tsv").write_text("header\n" + "".join(
                f"{rnd}\t{v}\twriters\t{json.dumps(record)}\n" for rnd, v, record in records))
            return subprocess.run([sys.executable, SCRIPTS / "screen-write-summary.py", self.root, "a", "b"],
                                  env=dict(os.environ, ROUNDS="1", SCENARIOS="writers"),
                                  capture_output=True, timeout=10).returncode
        rows = [(1, "a", ok), (1, "b", ok)]
        self.assertEqual(check(rows), 0)
        self.assertNotEqual(check(rows[:1]), 0)
        self.assertNotEqual(check(rows + rows[:1]), 0)
        for key in ("receipts_distinct", "receipts_contiguous", "errors", "reader_violations", "missing_receipts"):
            self.assertNotEqual(check(rows[:1] + [(1, "b", dict(ok, **{key: int(not ok[key])}))]), 0)

    def test_replayed_counts_cannot_clear_short_queries_or_layout_changes(self):
        spec = importlib.util.spec_from_file_location("kit", SCRIPTS / "timing-kit.py")
        kit = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(kit)
        write_samples(self.root, [([100, 100], [100, 100])] * 3)
        manifest = self.root / "manifest.json"
        manifest.write_text(json.dumps(dict(json.loads(manifest.read_text()), host="stanley")))
        self.assertTrue(kit.replay_counts(self.root, "computation")["intel_required"])
        samples = self.root / "samples.tsv"
        samples.write_text(samples.read_text().replace("\t0.01\t", "\t1.00\t"))
        self.assertFalse(kit.replay_counts(self.root, "computation")["intel_required"])
        self.assertTrue(kit.replay_counts(self.root, "other")["intel_required"])
        samples.write_text(samples.read_text().replace("\t1000\t5\t", "\t90000000\t5\t"))
        self.assertTrue(kit.replay_counts(self.root, "computation")["intel_required"])

    def test_watch_stops_only_its_gate_on_low_or_unreadable_disk(self):
        text = (SCRIPTS / "gate/remote/gate-inner.sh").read_text()
        watch = text[text.index("disk_watch() {"):].split("\n}", 1)[0] + "\n}\n"
        for free in ("123", ""):
            result = subprocess.run(["bash", "-c", watch + """
out=$PWD
name=owned
part=ci
log() { :; }
free_kib() { echo "$FREE"; }
systemctl() { echo "$*"; }
disk_watch
"""], cwd=self.root, env=dict(os.environ, FREE=free), capture_output=True, text=True, timeout=5)
            self.assertEqual(result.stdout.strip(), "--user stop --no-block gate-owned")
            self.assertEqual((self.root / "outcome").read_text().strip(), "disk-below-floor")
            self.assertEqual((self.root / "part.exit").read_text().strip(), "5")
