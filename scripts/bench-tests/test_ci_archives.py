"""Check the manifest and the filters that consume each CI archive."""
import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
from collections import Counter
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class ArchiveTest(unittest.TestCase):
    def test_rest_manifest_is_exhaustive_and_disjoint(self):
        suites = {}
        expected = []
        for i in range(137):
            binary = f"sparkles::test_{i}"
            cases = {}
            for j in range(i % 9):
                name = "why_not_a3" if j == 1 else f"case_{j}"
                timing = i in (5, 17) and j == 2
                cases[name] = {"ignored": j == 7, "filter-match": {
                    "status": "matches" if timing else "mismatch"}}
                if j != 7:
                    expected.append((binary, name, timing))
            suites[binary] = {"status": "listed", "testcases": cases}
        with tempfile.TemporaryDirectory() as out:
            subprocess.run([sys.executable, "scripts/ci-rest-shards.py", out], cwd=ROOT,
                           input=json.dumps({"rust-suites": suites}), text=True, check=True)
            groups = {}
            for label in ["rest-1", "rest-2", "rest-3", "timing"]:
                parts = (Path(out) / f"{label}.filter").read_text().strip().split(" | ")
                groups[label] = [re.fullmatch(r"binary_id\(=(.+)\)", part)[1] for part in parts]
        self.assertCountEqual(groups["timing"], ["sparkles::test_5", "sparkles::test_17"])
        self.assertCountEqual([b for k, group in groups.items() if k != "timing" for b in group],
                              list(suites))
        actual = Counter()
        for label, group in groups.items():
            for binary in group:
                for name, case in suites[binary]["testcases"].items():
                    timing = case["filter-match"]["status"] == "matches"
                    if not case["ignored"] and timing == (label == "timing"):
                        actual[binary, name, timing] += 1
        self.assertEqual(actual, Counter(expected))

    def test_rest_downloads_its_own_archive_without_another_partition(self):
        ci = (ROOT / ".github/workflows/ci.yml").read_text()
        self.assertIn("shard: [1, 2, 3]", ci)
        for label in ["rest-1", "rest-2", "rest-3", "timing"]:
            self.assertIn(f"name: nextest-archive-{label}\n          path: ${{{{ runner.temp }}}}/rest/{label}", ci)
        self.assertIn("format('rest-{0}', matrix.shard)", ci)
        self.assertIn("select=(-E 'group(=timing)')", ci)
        self.assertIn("select=(-E 'not group(=timing)')", ci)
        self.assertIn("-E 'group(=timing)'", (ROOT / "scripts/ci-test-archive.sh").read_text())

    @unittest.skipUnless(shutil.which("zstd"), "requires zstd for the debug server archive")
    def test_direct_rest_keeps_both_reports_and_server_on_failure(self):
        for ordinary, timing in ((100, 0), (0, 101), (100, 101), (0, 0), (96, 96)):
            with self.subTest(ordinary=ordinary, timing=timing), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                scripts = root / "scripts"
                scripts.mkdir()
                script = shutil.copy(ROOT / "scripts/ci-test-archive.sh", scripts)
                mbx = scripts / "mbx"
                mbx.write_text("""#!/usr/bin/env bash
set -eu
mkdir -p target/nextest/ci target/debug
echo server > target/debug/sparkles
case "${!#}" in
  'not group(=timing)') label=rest; status=$ORDINARY ;;
  --test-threads=1) label=timing; status=$TIMING ;;
  *) exit 2 ;;
esac
# Simulate a failed compile with a stale debug executable and no test report.
if [ "$status" != 96 ]; then echo "$label" > target/nextest/ci/junit.xml; fi
exit "$status"
""")
                mbx.chmod(0o755)
                env = dict(os.environ, DIRECT="true", ORDINARY=str(ordinary), TIMING=str(timing),
                           PATH=str(scripts) + os.pathsep + os.environ["PATH"])
                out = root / "out"
                result = subprocess.run(["bash", script, "rest", out], env=env, capture_output=True, text=True)
                self.assertEqual(result.returncode, ordinary or timing, result.stderr)
                if ordinary == 96:
                    self.assertFalse((out / "server").exists())
                    continue
                for label in ("rest", "timing"):
                    self.assertEqual((out / "reports" / f"{label}.xml").read_text().strip(), label)
                archive = out / "server/sparkles.tar.zst"
                self.assertEqual(subprocess.check_output(["tar", "--zstd", "-xOf", archive,
                                                          "target/debug/sparkles"]), b"server\n")

    def test_windows_shards_share_one_archive_and_the_same_filter(self):
        workflow = (ROOT / ".github/workflows/windows-storage.yml").read_text()
        build, tests = workflow.split("\n  test-storage:\n")
        self.assertEqual(build.count("mbx nextest archive"), 1)
        self.assertNotIn("-E 'package", build)
        self.assertIn('shard: ["1/2", "2/2"]', tests)
        self.assertIn('--partition "count:$SHARD"', tests)
        self.assertIn("package(sparkles-backup) | (package(sparkles-core) & (test(~store::) | "
                      "test(~disk::))) | (package(sparkles) & test(~catalog::))", tests)
        self.assertEqual(workflow.count("name: windows-storage-tests"), 2)
        config = (ROOT / ".config/nextest.toml").read_text()
        windows = config.split("platform = 'cfg(windows)'")[1].split("priority = 100")[0]
        self.assertIn("a_partial_compaction_too_large_for_its_limit_falls_back_to_a_full_build", windows)
        self.assertIn("a21_random_histories_follow_the_three_way_rule", windows)
