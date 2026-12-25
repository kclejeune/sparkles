"""Tests of the dependency-advisory policy (scripts/advisories.py). None uses the network."""

import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings

import contextlib
import datetime
import hashlib
import importlib.util
import io
import json
import pathlib
import re
import subprocess
import tarfile
import tempfile
import tomllib
import unittest
from unittest import mock

ROOT = pathlib.Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("advisories", ROOT / "scripts/advisories.py")
advisories = importlib.util.module_from_spec(spec)
spec.loader.exec_module(advisories)

TODAY = datetime.date(2026, 12, 10)
POLICY = """
[policy]
owner = "someone"
cargo-fail = ["vulnerability", "unsound"]
npm-fail = ["moderate", "high", "critical"]
debian-fail = ["fixed"]
max-exception-days = 90
"""
EXCEPTION = """
[[exception]]
id = "RUSTSEC-2026-0001"
package = "example"
lockfiles = ["Cargo.lock"]
owner = "someone"
rationale = "The defect is in a function that no shipped code calls."
added = 2026-12-01
expires = 2026-12-31
"""


def row(advisory, name="example", version="1.0.0"):
    return {"advisory": advisory and {"id": advisory, "title": "a defect", "url": "https://example.org"},
            "versions": {"patched": [">=1.0.1"]}, "package": {"name": name, "version": version}}


def cargo(vulnerabilities=(), **warnings):
    return {"database": {"last-commit": "abc", "last-updated": "2026-12-09T00:00:00Z"},
            "vulnerabilities": {"list": list(vulnerabilities)}, "warnings": warnings}


def npm(severity="high"):
    return {"advisories": {"7": {
        "id": 7, "module_name": "left", "severity": severity, "title": "a defect",
        "url": "https://github.com/advisories/GHSA-aaaa-bbbb-cccc", "patched_versions": ">=2",
        "findings": [{"version": "1.0.0", "paths": ["."]}]}}, "metadata": {}}


def debian(state="fixed", package="libssl3", kind="deb", distro="debian"):
    return {"distro": {"name": distro, "version": "12.15"}, "matches": [{
        "vulnerability": {"id": "CVE-2026-10001", "severity": "High", "dataSource": "https://example.org",
                          "fix": {"state": state, "versions": ["3.0.23-1"] if state == "fixed" else []}},
        "artifact": {"name": package, "version": "3.0.22-1", "type": kind}}]}


# The workflows that publish a package, an image or a release, and those they call.
PUBLISHING = ["python-wheels", "jvm-bindings", "node-packages", "release", "server-artifacts",
              "package-smoke", "release-smoke", "advisories"]


class Advisories(unittest.TestCase):
    def policy(self, text):
        with tempfile.TemporaryDirectory() as d:
            path = pathlib.Path(d) / "exceptions.toml"
            path.write_text(text)
            return advisories.load_policy(path)

    def judge(self, findings, text=POLICY, today=TODAY):
        return advisories.judge(findings, *self.policy(text), today)

    def test_every_tracked_lockfile_is_scanned_or_excused(self):
        tracked = subprocess.run(["git", "ls-files", "*Cargo.lock", "*pnpm-lock.yaml", "*package-lock.json", "*yarn.lock"],
                                 cwd=ROOT, check=True, capture_output=True, text=True).stdout.split()
        # lockfiles under testsuite are fixtures
        tracked = [f for f in tracked if not f.startswith("testsuite/")]
        self.assertEqual(sorted(tracked), sorted([*advisories.CARGO, *advisories.NPM, *advisories.UNSHIPPED]))

    def test_the_tracked_exception_file_is_valid(self):
        advisories.load_policy(ROOT / advisories.EXCEPTIONS)

    def test_the_workflow_scans_without_a_build_and_gates_the_release(self):
        workflow = (ROOT / ".github/workflows/advisories.yml").read_text()
        for path in [*advisories.CARGO, *advisories.NPM, *advisories.BUNDLED.values(), advisories.IMAGE,
                     "vendor/*/Cargo.toml"]:
            self.assertIn(f"- '{path}'", workflow)
        for trigger in ("schedule:", "workflow_dispatch:", "workflow_call:", "pull_request:"):
            self.assertIn(trigger, workflow)
        self.assertNotRegex(workflow, r"(?m)^\s*(- )?run:.*\b(cargo|mbx|install)\b")
        pnpm = re.search(r'^pnpm = "([^"]+)"', (ROOT / "mise.toml").read_text(), re.M).group(1)
        self.assertIn(f"version: {pnpm} ", workflow)
        release = (ROOT / ".github/workflows/release.yml").read_text()
        self.assertIn("uses: ./.github/workflows/advisories.yml", release)
        self.assertIn("needs: [preflight, advisories]", release)

    def test_publishing_a_package_waits_for_the_scan(self):
        for name in ("python-wheels", "jvm-bindings", "node-packages"):
            with self.subTest(name):
                workflow = (ROOT / f".github/workflows/{name}.yml").read_text()
                jobs = dict(re.findall(r"(?ms)^  ([\w-]+):\n(.*?)(?=^  \S|\Z)", workflow.split("\njobs:\n")[1]))
                self.assertIn("uses: ./.github/workflows/advisories.yml", jobs["advisories"])
                self.assertRegex(jobs["publish"], r"(?m)^    needs: \[.*\badvisories\]$")
                # a status function here would let the job run after a failed scan
                condition = re.search(r"(?m)^    if: (.*)$", jobs["publish"]).group(1)
                self.assertNotRegex(condition, r"always|failure|cancelled")
                # the scan runs whenever the publish job can
                scan = re.search(r"(?m)^    if: (.*)$", jobs["advisories"]).group(1)
                self.assertTrue(condition.startswith(scan + " && "), condition)

    def test_the_actions_of_the_publishing_workflows_are_pinned(self):
        files = [ROOT / f".github/workflows/{name}.yml" for name in PUBLISHING]
        files += sorted((ROOT / ".github/actions").glob("*/action.yml"))
        for path in files:
            text = path.read_text()
            uses = re.findall(r"(?m)^\s*(?:- )?uses: *(.*)$", text)
            self.assertEqual(len(uses), len(re.findall(r"\buses:", text)), path.name)
            for ref in uses:
                with self.subTest(f"{path.name}: {ref}"):
                    if ref.startswith("./"):
                        # a called workflow is held to the same rule
                        called = pathlib.PurePosixPath(ref)
                        self.assertTrue(called.stem in PUBLISHING or called.parent.name == "actions", ref)
                    else:
                        self.assertRegex(ref, r"^[\w./-]+@[0-9a-f]{40} # v\d+(\.\d+)*$")

    def test_every_vendored_crate_is_scanned_at_its_version(self):
        tracked = subprocess.run(["git", "ls-files", "vendor/*/Cargo.toml"], cwd=ROOT, check=True,
                                 capture_output=True, text=True).stdout.split()
        self.assertEqual(sorted(tracked), sorted(advisories.VENDORED))
        for manifest in advisories.VENDORED:
            name, lock = advisories.vendored_lockfile((ROOT / manifest).read_text(), manifest)
            self.assertEqual(name, pathlib.Path(manifest).parent.name)
            package = tomllib.loads(lock)["package"][0]
            # the lockfiles hold the same version, without a source for cargo-audit to match
            locked = [p for p in tomllib.loads((ROOT / "Cargo.lock").read_text())["package"] if p["name"] == name]
            self.assertEqual([p["version"] for p in locked], [package["version"]])
            self.assertNotIn("source", locked[0])
            self.assertTrue(package["source"].startswith("registry+"))
        with self.assertRaises(advisories.ScanError):
            advisories.vendored_lockfile("[lib]", "vendor/x/Cargo.toml")
        found = advisories.cargo_findings(cargo([row("RUSTSEC-2026-0001")]), "vendor/spargebra/Cargo.toml")
        self.assertEqual(len(self.judge(found)), 1)

    def test_every_image_starts_from_the_scanned_stage(self):
        stages, parent = {}, None
        for line in (ROOT / advisories.IMAGE).read_text().splitlines():
            if m := re.match(r"FROM (\S+) AS (\S+)$", line):
                parent = m.group(2)
                stages[parent] = (m.group(1), [])
            elif parent and not line.startswith("#"):
                stages[parent][1].append(line)
        self.assertIn(advisories.IMAGE_STAGE, stages)
        # the default image, the OCR image and the two that CI publishes
        for image in ("runtime", "ocr", "distribution", "distribution-ocr"):
            while image != advisories.IMAGE_STAGE:
                self.assertIn(image, stages, "an image that does not start from the scanned stage")
                base, lines = stages[image]
                self.assertNotRegex("\n".join(lines), r"\b(apt|apt-get|dpkg)\b")
                image = base

    def test_the_bundled_packages_are_scanned_with_the_production_ones(self):
        for lock, notices in advisories.BUNDLED.items():
            names = advisories.bundled_packages((ROOT / notices).read_text(), notices)
            self.assertLessEqual({"svelte", "@sveltejs/kit", "devalue", "sigma"}, names)
            self.assertNotIn("Package", names)
            packages = (ROOT / lock).read_text()
            for name in names:
                self.assertRegex(packages, rf"(?m)^  '?{re.escape(name)}@")
        with self.assertRaisesRegex(advisories.ScanError, "names no svelte"):
            advisories.bundled_packages("| sigma | 3.0.3 | MIT | LICENSE |", "x")

        def finding(package, advisory="GHSA-aaaa-bbbb-cccc"):
            return {"id": advisory, "package": package}
        found = advisories.bundled_findings(
            [finding("sigma")], [finding("sigma"), finding("svelte"), finding("typescript")], {"sigma", "svelte"})
        self.assertEqual([f["package"] for f in found], ["sigma", "svelte"])

    def test_debian_packages_fail_once_debian_has_a_fix(self):
        for state, count in (("fixed", 1), ("not-fixed", 0), ("wont-fix", 0), ("unknown", 0)):
            found = advisories.debian_findings(debian(state), "Dockerfile")
            self.assertEqual(len(self.judge(found)), count, state)
            self.assertEqual(found[0]["severity"], "high")
        # files that are not Debian packages belong to the other scanners
        self.assertEqual(advisories.debian_findings(debian(kind="rust-crate"), "Dockerfile"), [])
        for doc in ({}, {"distro": {"name": "debian"}}, debian(distro="alpine"), debian("new-state")):
            with self.assertRaises(advisories.ScanError):
                advisories.debian_findings(doc, "Dockerfile")
        text = POLICY + EXCEPTION.replace("RUSTSEC-2026-0001", "CVE-2026-10001").replace(
            '"example"', '"libssl3"').replace("Cargo.lock", "Dockerfile")
        self.assertEqual(self.judge(advisories.debian_findings(debian(), "Dockerfile"), text), [])
        with self.assertRaisesRegex(advisories.PolicyError, "must be a CVE id"):
            self.policy(POLICY + EXCEPTION.replace("Cargo.lock", "Dockerfile"))

    def test_the_image_scan_needs_a_container_engine_and_a_current_database(self):
        with mock.patch.object(advisories.shutil, "which", return_value=None), \
                self.assertRaisesRegex(advisories.ScanError, "docker or podman"):
            advisories.scan_image(ROOT, pathlib.Path("unused"))

        def scan(status):
            calls = []

            def run(command, *_, **__):
                calls.append(command)
                if "build" in command:
                    (out / "image.id").write_text("sha256:abc\n")
                if "run" in command:
                    return "libssl3 3.0.22-1 amd64\n"
                return json.dumps({**debian("not-fixed"), "descriptor": {"db": {"status": status}}})
            with tempfile.TemporaryDirectory() as d:
                out = pathlib.Path(d)
                with mock.patch.object(advisories, "run", run), \
                        mock.patch.object(advisories, "grype", return_value=pathlib.Path("grype")), \
                        mock.patch.object(advisories.shutil, "which", return_value="/bin/docker"), \
                        mock.patch.object(advisories.subprocess, "run") as cleanup:
                    try:
                        return advisories.scan_image(ROOT, out), calls
                    finally:
                        cleanup.assert_called_once()
                        self.assertEqual(cleanup.call_args.args[0], ["docker", "rmi", "sha256:abc"])

        (found, sources), calls = scan({"built": "2026-12-09T00:00:00Z", "valid": True})
        self.assertEqual(len(found), 1)
        self.assertEqual(sources["Dockerfile"]["packages"], ["libssl3 3.0.22-1 amd64"])
        self.assertIn("--no-cache", calls[0])
        for status in ({}, {"built": "2026-12-09T00:00:00Z", "valid": False}):
            with self.assertRaisesRegex(advisories.ScanError, "no valid database"):
                scan(status)

    def test_every_cargo_scan_fetches_the_database(self):
        # cargo-audit names the database's commit and date only in a scan that fetches it
        commands = []

        def run(command, *_, **__):
            commands.append([str(c) for c in command])
            return json.dumps(cargo())
        with tempfile.TemporaryDirectory() as d, mock.patch.object(advisories, "run", run), \
                mock.patch.object(advisories, "cargo_audit", return_value=pathlib.Path("cargo-audit")):
            _, sources = advisories.scan_cargo(ROOT, pathlib.Path(d))
        self.assertEqual(list(sources), [*advisories.CARGO, *advisories.VENDORED])
        self.assertFalse([c for c in commands if "--no-fetch" in c])

    def test_failing_and_reported_findings(self):
        doc = cargo([row("RUSTSEC-2026-0001")], unsound=[row("RUSTSEC-2026-0002")],
                    unmaintained=[row("RUSTSEC-2026-0003")], yanked=[row(None)])
        findings = advisories.cargo_findings(doc, "Cargo.lock")
        problems = self.judge(findings)
        self.assertEqual([f["status"] for f in findings], ["fail", "fail", "reported", "reported"])
        self.assertEqual(findings[3]["id"], "yanked:example@1.0.0")
        self.assertEqual(len(problems), 2)
        self.assertIn("RUSTSEC-2026-0001", problems[0])
        for severity, count in (("low", 0), ("moderate", 1), ("critical", 1)):
            found = advisories.npm_findings(npm(severity), "ui/pnpm-lock.yaml")
            self.assertEqual(found[0]["id"], "GHSA-aaaa-bbbb-cccc")
            self.assertEqual(len(self.judge(found)), count, severity)

    def test_an_exception_covers_one_lockfile_until_it_expires(self):
        def found(lock):
            return advisories.cargo_findings(cargo([row("RUSTSEC-2026-0001")]), lock)
        text = POLICY + EXCEPTION
        self.assertEqual(self.judge(found("Cargo.lock"), text), [])
        # the last day still counts
        self.assertEqual(self.judge(found("Cargo.lock"), text, datetime.date(2026, 12, 31)), [])
        late = self.judge(found("Cargo.lock"), text, datetime.date(2027, 1, 1))
        self.assertEqual(len(late), 2)
        self.assertIn("expired on 2026-12-31", late[1])
        other = self.judge(found("Cargo.lock") + found("crates/sparkles-py/Cargo.lock"), text)
        self.assertEqual(len(other), 1)
        self.assertIn("crates/sparkles-py/Cargo.lock", other[0])
        self.assertIn("matches nothing", self.judge([], text)[0])

    def test_an_exception_dated_in_the_future_is_refused(self):
        text = POLICY + EXCEPTION
        found = advisories.cargo_findings(cargo([row("RUSTSEC-2026-0001")]), "Cargo.lock")
        early = self.judge(found, text, datetime.date(2026, 11, 30))
        self.assertEqual(found[0]["status"], "fail")
        self.assertEqual(len(early), 2)
        self.assertIn("is dated 2026-12-01, after today", early[1])
        # the first day counts
        self.assertEqual(self.judge(found, text, datetime.date(2026, 12, 1)), [])

    def test_the_offline_check_applies_the_dates(self):
        today = datetime.datetime.now(datetime.timezone.utc).date()

        def status(added, expires):
            day = lambda n: str(today + datetime.timedelta(days=n))
            # each field by name, since one new date can equal the other old one
            text = EXCEPTION.replace("added = 2026-12-01", f"added = {day(added)}")
            text = text.replace("expires = 2026-12-31", f"expires = {day(expires)}")
            with tempfile.TemporaryDirectory() as d:
                root = pathlib.Path(d)
                (root / ".github").mkdir()
                (root / advisories.EXCEPTIONS).write_text(POLICY + text)
                return self.main(root, mock.Mock(side_effect=AssertionError), "--check-policy")

        self.assertEqual(status(-1, 5), 0)
        self.assertEqual(status(2, 5), 1)
        self.assertEqual(status(-5, -2), 1)

    def test_the_policy_names_an_owner(self):
        for owner in ('""', '" "', "7", '["someone"]'):
            with self.subTest(owner), self.assertRaisesRegex(advisories.PolicyError, "owner must not be empty"):
                self.policy(POLICY.replace('"someone"', owner))

    def test_malformed_exceptions_are_refused(self):
        for old, new, why in (
            ('owner = "someone"\nrationale', "rationale", "owner"),
            ("RUSTSEC-2026-0001", "CVE-2026-1", "RUSTSEC or GHSA"),
            ("The defect is in a function that no shipped code calls.", " ", "rationale"),
            ("expires = 2026-12-31", "expires = 2027-12-31", "1 to 90 days"),
            ("expires = 2026-12-31", "expires = 2026-11-30", "1 to 90 days"),
            ("expires = 2026-12-31", 'expires = "2026-12-31"', "must be dates"),
            ('["Cargo.lock"]', '["website/pnpm-lock.yaml"]', "scanned lockfiles"),
            ('["Cargo.lock"]', '["Cargo.lock", "Dockerfile"]', "scanned separately"),
        ):
            with self.subTest(new), self.assertRaisesRegex(advisories.PolicyError, why):
                self.assertIn(old, EXCEPTION)
                self.policy(POLICY + EXCEPTION.replace(old, new))
        with self.assertRaisesRegex(advisories.PolicyError, "second exception"):
            self.policy(POLICY + EXCEPTION + EXCEPTION)

    def test_a_scan_that_did_not_run_is_not_a_clean_scan(self):
        for doc in ({}, {"vulnerabilities": {}}):
            with self.assertRaises(advisories.ScanError):
                advisories.cargo_findings(doc, "Cargo.lock")
        for doc in ({}, {"error": {"code": "ERR_PNPM_AUDIT_BAD_RESPONSE"}}):
            with self.assertRaises(advisories.ScanError):
                advisories.npm_findings(doc, "ui/pnpm-lock.yaml")
        with self.assertRaises(advisories.ScanError):
            advisories.parse_json("network down", "ui/pnpm-lock.yaml")
        failed = subprocess.CompletedProcess([], 2, "", "no database")
        with mock.patch.object(advisories.subprocess, "run", return_value=failed), \
                self.assertRaisesRegex(advisories.ScanError, "no database"):
            advisories.run(["x"], ROOT, "Cargo.lock")

    def test_the_scanner_is_checked_before_it_is_unpacked(self):
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode="w:gz") as tar:
            info = tarfile.TarInfo("cargo-audit-x/cargo-audit")
            info.size = 4
            tar.addfile(info, io.BytesIO(b"tool"))
        with tempfile.TemporaryDirectory() as d:
            dest = pathlib.Path(d) / "tools/cargo-audit"
            with self.assertRaisesRegex(advisories.ScanError, "digest"):
                advisories.unpack(buf.getvalue(), "0" * 64, dest, "cargo-audit")
            self.assertFalse(dest.exists())
            advisories.unpack(buf.getvalue(), hashlib.sha256(buf.getvalue()).hexdigest(), dest, "cargo-audit")
            self.assertEqual(dest.read_bytes(), b"tool")
            self.assertTrue(dest.stat().st_mode & 0o100)
            with self.assertRaisesRegex(advisories.ScanError, "holds no grype"):
                advisories.unpack(buf.getvalue(), hashlib.sha256(buf.getvalue()).hexdigest(), dest, "grype")

    def main(self, root, scan, *args):
        with mock.patch.object(advisories, "ROOT", root), mock.patch.object(advisories, "scan", scan), \
                mock.patch.dict(advisories.os.environ), \
                contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            advisories.os.environ.pop("GITHUB_STEP_SUMMARY", None)
            return advisories.main(list(args))

    def test_exit_status_and_report(self):
        with tempfile.TemporaryDirectory() as d:
            root = pathlib.Path(d)
            (root / ".github").mkdir()
            (root / advisories.EXCEPTIONS).write_text(POLICY)
            report = root / advisories.OUT / "report.json"
            sources = {"Cargo.lock": {"database": {"last-updated": "2026-12-09T00:00:00Z"}}}
            self.assertEqual(self.main(root, lambda *_: ([], sources)), 0)
            self.assertEqual(json.loads(report.read_text())["sources"], sources)
            found = advisories.cargo_findings(cargo([row("RUSTSEC-2026-0001")]), "Cargo.lock")
            self.assertEqual(self.main(root, lambda *_: (found, sources)), 1)
            self.assertEqual(json.loads(report.read_text())["findings"][0]["status"], "fail")
            self.assertEqual(self.main(root, mock.Mock(side_effect=advisories.ScanError("offline"))), 2)
            self.assertFalse(report.exists())


if __name__ == "__main__":
    unittest.main()
