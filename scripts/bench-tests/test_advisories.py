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
        for lock in [*advisories.CARGO, *advisories.NPM]:
            self.assertIn(f"- '{lock}'", workflow)
        for trigger in ("schedule:", "workflow_dispatch:", "workflow_call:", "pull_request:"):
            self.assertIn(trigger, workflow)
        self.assertNotRegex(workflow, r"(?m)^\s*(- )?run:.*\b(cargo|mbx|install)\b")
        for ref in re.findall(r"uses: \S+@(\S+)", workflow):
            self.assertRegex(ref, r"^[0-9a-f]{40}$")
        pnpm = re.search(r'^pnpm = "([^"]+)"', (ROOT / "mise.toml").read_text(), re.M).group(1)
        self.assertIn(f"version: {pnpm} ", workflow)
        release = (ROOT / ".github/workflows/release.yml").read_text()
        self.assertIn("uses: ./.github/workflows/advisories.yml", release)
        self.assertIn("needs: [preflight, advisories]", release)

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
                advisories.unpack(buf.getvalue(), "0" * 64, dest)
            self.assertFalse(dest.exists())
            advisories.unpack(buf.getvalue(), hashlib.sha256(buf.getvalue()).hexdigest(), dest)
            self.assertEqual(dest.read_bytes(), b"tool")
            self.assertTrue(dest.stat().st_mode & 0o100)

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
