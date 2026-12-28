"""Execute the hosted Linux check sequence without building any Rust code."""
import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class RustJob(unittest.TestCase):
    def test_one_lease_and_unconditional_report_upload(self):
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        clippy = workflow.split("\n  clippy:\n")[1].split("\n  rust:\n")[0]
        rust = workflow.split("\n  rust:\n")[1].split("\n  features:\n")[0]
        self.assertEqual(clippy.count("mbx sparkles-task -- scripts/ci-rust.sh"), 1)
        self.assertIn('CLIPPY: "true"', clippy)
        self.assertIn('TESTS: "false"', clippy)
        self.assertIn('DOCTESTS: "false"', clippy)
        self.assertIn("node github:wasm-bindgen/wasm-bindgen@0.2.130", clippy)
        self.assertEqual(rust.count("mbx sparkles-task -- scripts/ci-rust.sh"), 1)
        self.assertIn('CLIPPY: "false"', rust)
        self.assertNotIn("wasm-bindgen", rust)
        self.assertIn("uses: actions/upload-artifact@v4\n"
                      "        if: ${{ !cancelled() && env.TESTS == 'true' }}", rust)
        self.assertIn("path: ${{ runner.temp }}/reports/*.xml", rust)
        for obsolete in ("nextest-archive", "server-debug", "actions/download-artifact", "shard", "zstd"):
            self.assertNotIn(obsolete, workflow)

    def run_checks(self, *, has_cli=True, **flags):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        (root / "scripts").mkdir()
        for command in ("mbx", "mise", "scripts/test-jena-clients.sh"):
            path = root / command
            path.write_text("""#!/bin/bash
set -eu
echo "${0##*/} $*" >> calls
case "$*" in
  nextest*)
    [[ $* == 'nextest run --locked --workspace --profile ci -E '* ]] || exit 2
    if [[ ${!#} == 'not group(=timing)' ]]; then
      label=ordinary; status=$ORDINARY
    elif [[ $* == *'group(=timing) --test-threads=1' ]]; then
      label=timing; status=$TIMING
    else exit 3; fi
    if [[ $status != 96 ]]; then echo "$label" > target/nextest/ci/junit.xml; fi
    exit "$status" ;;
  build*) exit "$BUILD_STATUS" ;;
  *--doc*) exit "$DOC_STATUS" ;;
  *pkcs11*)
    [[ $SPARKLES_BIN == "$PWD/target/debug/sparkles" && -r $SPARKLES_TEST_SOFTHSM ]]
    if [[ $MARKER == true ]]; then echo 'verified SoftHSM CLI handshake and identity conflict'; fi ;;
  '') [[ $SPARKLES_BIN == "$PWD/target/debug/sparkles" ]]; exit "$JENA_STATUS" ;;
esac
""")
            path.chmod(0o755)
        (root / "target/nextest/ci").mkdir(parents=True)
        (root / "target/nextest/ci/junit.xml").write_text("stale")
        (root / "target/debug").mkdir()
        if has_cli:
            (root / "target/debug/sparkles").touch(mode=0o755)
        env = dict(os.environ, TESTS="true", DOCTESTS="true", CLIPPY="true", RUNNER_TEMP=str(root),
                   SOFTHSM_LIB="/dev/null", PATH=f"{root}:{os.environ['PATH']}", MARKER="true",
                   ORDINARY="0", TIMING="0", DOC_STATUS="0", JENA_STATUS="0", BUILD_STATUS="0")
        result = subprocess.run(["bash", ROOT / "scripts/ci-rust.sh"], cwd=root, env=env | flags,
                                capture_output=True, text=True, timeout=10)
        return result, (root / "calls").read_text(), root / "reports"

    def test_failures_do_not_suppress_later_checks_or_reports(self):
        for flags, expected in (({}, 0), (dict(ORDINARY="100", TIMING="101", DOC_STATUS="5"), 100),
                                (dict(TIMING="101"), 101), (dict(DOC_STATUS="9"), 9),
                                (dict(MARKER="false"), 1), (dict(JENA_STATUS="17"), 17)):
            with self.subTest(flags=flags):
                result, calls, reports = self.run_checks(**flags)
                self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
                stages = ["not group(=timing)", "group(=timing) --test-threads=1", "--doc", "mbx clippy",
                          "wasm_runtime", "sparkles-node/Cargo.toml", "--test pkcs11", "test-jena-clients.sh"]
                positions = [calls.index(stage) for stage in stages]
                self.assertEqual(positions, sorted(positions))
                self.assertEqual(calls.count("mbx clippy"), 8)
                self.assertNotIn("mbx build", calls)
                for label in ("ordinary", "timing"):
                    self.assertEqual((reports / f"{label}.xml").read_text().strip(), label)

    def test_compile_failure_discards_stale_report_and_rebuilds_server(self):
        result, calls, reports = self.run_checks(ORDINARY="96", TIMING="96")
        self.assertEqual(result.returncode, 96)
        self.assertFalse(list(reports.iterdir()))
        self.assertLess(calls.index("mbx build"), calls.index("--test pkcs11"))

    def test_failed_rebuild_preserves_first_error_and_never_runs_a_stale_cli(self):
        result, calls, reports = self.run_checks(ORDINARY="96", TIMING="96", BUILD_STATUS="73")
        self.assertEqual(result.returncode, 96, result.stdout + result.stderr)
        self.assertFalse(list(reports.iterdir()))
        self.assertIn("mbx build", calls)
        self.assertIn("::error::build-cli failed with status 73", result.stdout)
        for name in ("pkcs11", "jena-clients"):
            self.assertNotIn(name, calls)
            self.assertIn(f"::error::{name} blocked", result.stdout)

    def test_missing_cli_after_tests_fails_the_job_and_keeps_both_reports(self):
        for build_status, expected in (("73", 73), ("0", 1)):
            result, calls, reports = self.run_checks(has_cli=False, BUILD_STATUS=build_status)
            self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
            self.assertEqual(sorted(p.name for p in reports.iterdir()), ["ordinary.xml", "timing.xml"])
            self.assertNotIn("pkcs11", calls)
            self.assertNotIn("jena-clients", calls)

    def test_binding_only_selection(self):
        result, calls, reports = self.run_checks(TESTS="false", DOCTESTS="false")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(reports.exists())
        self.assertEqual(calls.count("mbx clippy"), 8)
        for stage in ("nextest", "--doc", "pkcs11", "jena-clients"):
            self.assertNotIn(stage, calls)
