"""No-build server distribution contract and cleanup regressions."""
import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import importlib.util
import hashlib
import contextlib
import io
import json
import os
from pathlib import Path
import platform
import re
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import textwrap
from types import SimpleNamespace
import unittest
from unittest.mock import patch
import zlib

ROOT = Path(__file__).resolve().parents[2]


def module(name, filename):
    spec = importlib.util.spec_from_file_location(name, ROOT / "scripts" / filename)
    result = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(result)
    return result


artifact = module("artifact_test", "server-artifact.py")
publish = module("publish_test", "server_publish.py")
images = module("image_test", "server_image.py")
preflight = module("preflight_test", "server_preflight.py")
smoke = module("installed_test", "server-installed-smoke.py")


class OpenApiComparison(unittest.TestCase):
    def setUp(self):
        self.source = {"openapi": "3.1.0", "info": {"version": "0.0.0", "title": "Sparkles"},
                       "components": {"schemas": {"A": {"required": ["name"],
                           "properties": {"name": {"$ref": "#/components/schemas/Name"}}}}}}
        self.runtime = json.loads(json.dumps(self.source))
        self.runtime["info"]["version"] = "0.1.0"

    def check(self):
        artifact.check_openapi(json.dumps(self.runtime), json.dumps(self.source), "0.1.0")

    def test_runtime_version_is_the_only_permitted_difference(self):
        before = json.dumps(self.runtime, sort_keys=True)
        self.assertNotEqual(self.runtime, self.source)  # The old direct comparison refused this pair.
        self.check()
        self.assertEqual(json.dumps(self.runtime, sort_keys=True), before)

    def test_wrong_missing_and_nonstring_runtime_version_are_refused(self):
        for value in ("0.0.0", None, 1, True):
            with self.subTest(value=value):
                self.runtime["info"]["version"] = value
                with self.assertRaisesRegex(ValueError, "/info/version"):
                    self.check()
        del self.runtime["info"]["version"]
        with self.assertRaisesRegex(ValueError, "/info/version"):
            self.check()
        del self.runtime["info"]
        with self.assertRaisesRegex(ValueError, "/info/version"):
            self.check()

    def test_wrong_or_missing_source_placeholder_is_refused(self):
        for value in ("0.1.0", None, 1):
            with self.subTest(value=value):
                self.source["info"]["version"] = value
                with self.assertRaisesRegex(ValueError, "/info/version"):
                    self.check()
        del self.source["info"]["version"]
        with self.assertRaisesRegex(ValueError, "/info/version"):
            self.check()
        del self.source["info"]
        with self.assertRaisesRegex(ValueError, "/info/version"):
            self.check()

    def test_other_contract_changes_are_refused_with_json_pointers(self):
        cases = [
            (lambda d: d["info"].update(title="Changed"), "/info/title"),
            (lambda d: d["components"]["schemas"]["A"].update(required=[]), "/components/schemas/A/required"),
            (lambda d: d["components"]["schemas"]["A"]["properties"]["name"].update({"$ref": "#/other"}), "/components/schemas/A/properties/name/$ref"),
        ]
        for change, pointer in cases:
            with self.subTest(pointer=pointer):
                self.runtime = json.loads(json.dumps(self.source))
                self.runtime["info"]["version"] = "0.1.0"
                change(self.runtime)
                with self.assertRaisesRegex(ValueError, re.escape(pointer)):
                    self.check()

class DebugSplitContracts(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="sparkles-debug-split-")
        self.addCleanup(self.temp.cleanup)
        self.work = Path(self.temp.name)

    @unittest.skipUnless(platform.system() == "Linux" and all(shutil.which(t) for t in ("rustc", "objcopy", "readelf")),
                         "real ELF probe needs Linux, rustc and binutils")
    def test_real_rust_elf_old_marker_failure_and_new_separation(self):
        source = self.work / "main.rs"
        source.write_text('fn main() { println!("debug section probe"); }\n')
        original = self.work / "original"
        subprocess.run(["rustc", "-C", "debuginfo=1", source, "-o", original], check=True, capture_output=True)
        expected_debug = self.work / "expected.debug"
        subprocess.run(["objcopy", "--only-keep-debug", original, expected_debug], check=True, capture_output=True)
        old = self.work / "old"
        shutil.copy2(original, old)
        subprocess.run(["objcopy", "--strip-debug", old], check=True, capture_output=True)
        subprocess.run(["objcopy", f"--add-gnu-debuglink={expected_debug}", old], check=True, capture_output=True)
        old_headers = subprocess.run(["readelf", "--wide", "--section-headers", old], check=True, capture_output=True, text=True).stdout
        self.assertIn(".debug_gdb_scripts", artifact.section_summary(old_headers))
        self.assertRegex(old_headers, r"\]\s+\.debug_")
        installed, debug, diagnostics = self.work / "sparkles", self.work / "sparkles.debug", self.work / "diagnostics"
        shutil.copy2(original, installed)
        before = subprocess.run(["readelf", "--wide", "--section-headers", installed], check=True, capture_output=True, text=True).stdout
        with contextlib.redirect_stdout(io.StringIO()):
            artifact.split_debug(installed, debug, diagnostics, before)
        after = (diagnostics / "sections-after.txt").read_text()
        sections = artifact.section_summary(after)
        self.assertIn(".symtab", sections)
        self.assertIn(".gnu_debuglink", sections)
        self.assertFalse([name for name in sections if name.startswith(".debug_")])
        self.assertEqual(debug.read_bytes(), expected_debug.read_bytes())
        self.assertIn(".debug_line", artifact.section_summary((diagnostics / "debug-sections.txt").read_text()))
        self.assertEqual(subprocess.run([installed], check=True, capture_output=True, text=True).stdout.strip(), "debug section probe")
        artifact.check_debuglink((diagnostics / "debuglink").read_bytes(), debug)
        self.assertEqual((diagnostics / "sections-before.txt").read_text(), before)

    def test_tool_failure_retains_stderr_and_before_headers(self):
        diag = self.work / "tool-error"
        def fake_run(args, **kwargs):
            raise subprocess.CalledProcessError(1, args, stderr=b"fixture objcopy failure")
        output = io.StringIO()
        with patch.object(artifact, "run", fake_run), contextlib.redirect_stdout(output):
            with self.assertRaises(subprocess.CalledProcessError):
                artifact.split_debug(self.work / "installed", self.work / "debug", diag, "before headers")
        self.assertEqual((diag / "sections-before.txt").read_text(), "before headers")
        self.assertEqual((diag / "tool-error.txt").read_text(), "fixture objcopy failure")
        self.assertIn("objcopy --only-keep-debug failed", output.getvalue())
        self.assertIn("fixture objcopy failure", output.getvalue())

    def test_unparsed_debug_section_is_still_refused(self):
        headers = "  [ 1] .symtab SYMTAB 0 0 0 00 0 0 1\n  [ 2] .debug_line malformed\n"
        def fake_run(args, **kwargs):
            return headers if str(args[0]) == "readelf" else b""
        with patch.object(artifact, "run", fake_run), contextlib.redirect_stdout(io.StringIO()):
            with self.assertRaisesRegex(ValueError, "unparsed readelf section"):
                artifact.split_debug(self.work / "installed", self.work / "debug", self.work / "unparsed", "before")

    def test_substantive_debug_sections_are_still_rejected_and_reported(self):
        for name in (".debug_line", ".debug_info"):
            with self.subTest(name=name):
                diag = self.work / name[1:]
                headers = f"  [ 1] .symtab SYMTAB 0 0 0 00 0 0 1\n  [ 2] {name} PROGBITS 0 0 0 00 A 0 0 1\n"
                def fake_run(args, **kwargs):
                    return headers if str(args[0]) == "readelf" else b""
                with patch.object(artifact, "run", fake_run), contextlib.redirect_stdout(io.StringIO()):
                    with self.assertRaisesRegex(ValueError, re.escape(name)):
                        artifact.split_debug(self.work / "installed", self.work / "debug", diag, "before")
                self.assertEqual((diag / "sections-after.txt").read_text(), headers)
                self.assertEqual(artifact.section_summary(headers)[name], "A")

class ArchiveContracts(unittest.TestCase):
    def setUp(self):
        self.uid = patch.object(smoke.os, "getuid", return_value=1500)
        self.gid = patch.object(smoke.os, "getgid", return_value=1600)
        self.uid.start()
        self.gid.start()
        self.addCleanup(self.uid.stop)
        self.addCleanup(self.gid.stop)
        self.temp = tempfile.TemporaryDirectory(prefix="server artifact contracts ")
        self.addCleanup(self.temp.cleanup)
        self.work = Path(self.temp.name)
        self.version = "0.1.0"
        self.name = f"sparkles-{self.version}-{artifact.TARGET}"
        self.archive = self.work / (self.name + ".tar.gz")
        self.sums = self.work / "SHA256SUMS"
        self.destination = self.work / "installed"

    def fixture(self, omit=None, extra=(), executable=True, record=None):
        build = {"schema_version": 1, "candidate": True, "attested": False, "version": self.version,
                 "target": artifact.TARGET, "commit": "a" * 40,
                 "binary_sha256": hashlib.sha256(b"fixture\n").hexdigest(),
                 "builder": artifact.IMAGES["builder"], "default_features_requested": True}
        build.update(record or {})
        with tarfile.open(self.archive, "w:gz") as output:
            for name in sorted(artifact.REQUIRED - {omit}):
                content = b"fixture\n"
                if name.endswith("build-record.json"):
                    content = json.dumps(build).encode()
                if name.endswith("openapi.json"):
                    content = b'{"openapi":"3.1.0"}'
                member = tarfile.TarInfo(self.name + "/" + name)
                member.size = len(content)
                member.mode = 0o755 if executable and name == "bin/sparkles" else 0o644
                output.addfile(member, io.BytesIO(content))
            for member in extra:
                output.addfile(member)
        self.sums.write_text(f"{artifact.sha256(self.archive)}  {self.archive.name}\n")

    def verify(self):
        return artifact.verify(self.archive, self.sums, self.destination, self.version)

    def test_valid_distribution_under_path_with_spaces(self):
        self.fixture()
        root, record = self.verify()
        self.assertTrue((root / "bin/sparkles").stat().st_mode & 0o111)
        self.assertEqual(record["commit"], "a" * 40)

    def test_tampered_archive_is_rejected_before_extraction(self):
        self.fixture()
        with self.archive.open("ab") as stream:
            stream.write(b"changed")
        with self.assertRaisesRegex(ValueError, "checksum"):
            self.verify()
        self.assertFalse(self.destination.exists())

    def test_missing_notices_openapi_and_man_page_fail(self):
        for name in (f"{artifact.DOC}/LICENSE", f"{artifact.DOC}/THIRD_PARTY_LICENSES.md",
                     f"{artifact.DOC}/THIRD_PARTY_LICENSES-UI.md", f"{artifact.DOC}/openapi.json",
                     "share/man/man1/sparkles-serve.1"):
            with self.subTest(name=name):
                self.fixture(omit=name)
                with self.assertRaisesRegex(ValueError, "required"):
                    self.verify()
                self.assertFalse(self.destination.exists())

    def test_nonexecutable_and_wrong_identity_fail(self):
        self.fixture(executable=False)
        with self.assertRaisesRegex(ValueError, "executable"):
            self.verify()
        self.fixture(record={"version": "9.9.9"})
        with self.assertRaisesRegex(ValueError, "identity"):
            self.verify()
        self.assertFalse(self.destination.exists())
        self.fixture(record={"schema_version": 99})
        with self.assertRaisesRegex(ValueError, "schema"):
            self.verify()
        self.assertFalse(self.destination.exists())

    def test_extraction_rejects_traversal_absolute_paths_links_and_special_files(self):
        for name, kind in (("../escape", tarfile.REGTYPE), ("/escape", tarfile.REGTYPE),
                           (self.name + "/link", tarfile.SYMTYPE),
                           (self.name + "/hard", tarfile.LNKTYPE),
                           (self.name + "/fifo", tarfile.FIFOTYPE)):
            with self.subTest(name=name, kind=kind):
                member = tarfile.TarInfo(name)
                member.type = kind
                member.linkname = "../../escape"
                self.fixture(extra=[member])
                with self.assertRaisesRegex(ValueError, "unsafe|forbidden"):
                    self.verify()
                self.assertFalse(self.destination.exists())

    def test_duplicate_member_and_checksum_names_fail(self):
        member = tarfile.TarInfo(self.name + "/bin/sparkles")
        self.fixture(extra=[member])
        with self.assertRaisesRegex(ValueError, "duplicate archive"):
            self.verify()
        self.fixture()
        self.sums.write_text(self.sums.read_text() * 2)
        with self.assertRaisesRegex(ValueError, "duplicate checksum"):
            self.verify()

    def test_provenance_claim_and_unsafe_checksum_fail(self):
        self.fixture(record={"attested": True})
        with self.assertRaisesRegex(ValueError, "provenance"):
            self.verify()
        self.assertFalse(self.destination.exists())
        self.sums.write_text("a" * 64 + "  ../candidate\n")
        with self.assertRaisesRegex(ValueError, "checksum"):
            self.verify()

    def test_placeholder_and_missing_wasm_are_rejected(self):
        ui = self.work / "ui/build"
        (ui / "_app").mkdir(parents=True)
        (ui / "index.html").write_text("The UI has not been built")
        with self.assertRaisesRegex(ValueError, "placeholder"):
            artifact.ui_inputs(self.work)
        (ui / "index.html").write_text("<html>production</html>")
        (ui / "_app/version.json").write_text("{}")
        (ui / "_app/app.js").write_text("// application")
        with self.assertRaisesRegex(ValueError, "Wasm"):
            artifact.ui_inputs(self.work)

    def test_ui_evidence_rejects_drift_before_a_native_build(self):
        def command(args, **kwargs):
            return "" if "status" in args else "1.0"

        output = io.StringIO()
        with patch.object(artifact, "run", command), patch.object(artifact, "ui_inputs", return_value={"files": {"a": "hash"}}):
            with contextlib.redirect_stdout(output):
                artifact.check_ui(self.work)
            evidence = dict(line.split("=", 1) for line in output.getvalue().splitlines())
            artifact.check_ui(self.work, evidence["digest"], evidence["tools"])
            with self.assertRaisesRegex(ValueError, "tool versions"):
                artifact.check_ui(self.work, evidence["digest"], "{}")
            with self.assertRaisesRegex(ValueError, "digest"):
                artifact.check_ui(self.work, "")
            with patch.object(artifact, "ui_inputs", return_value={"files": {"b": "hash"}}):
                with self.assertRaisesRegex(ValueError, "digest"):
                    artifact.check_ui(self.work, evidence["digest"])
        with patch.object(artifact, "run", return_value=" M ui/changed.ts"):
            with self.assertRaisesRegex(ValueError, "ui/changed.ts"):
                artifact.check_ui(self.work)

    def test_debuglink_crc_and_name_must_match(self):
        debug = self.work / "sparkles.debug"
        debug.write_bytes(b"separate debug information")
        name = b"sparkles.debug\0"
        section = name + b"\0" * (-len(name) % 4) + struct.pack("<I", zlib.crc32(debug.read_bytes()))
        artifact.check_debuglink(section, debug)
        debug.write_bytes(b"corrupt information")
        with self.assertRaisesRegex(ValueError, "CRC"):
            artifact.check_debuglink(section, debug)
        with self.assertRaisesRegex(ValueError, "another file"):
            artifact.check_debuglink(section, self.work / "other.debug")

    def test_incomplete_pack_does_not_publish_output(self):
        source = self.work / "source"
        source.mkdir()
        (source / "Cargo.toml").write_text('[workspace.package]\nversion="0.1.0"\n')
        output = self.work / "output"

        def fake_run(args, **kwargs):
            if "status" in args:
                return ""
            if "rev-parse" in args:
                return "a" * 40
            if "show" in args:
                return "1000"
            return "sparkles 9.9.9"

        with patch.object(artifact, "run", fake_run):
            with self.assertRaisesRegex(ValueError, "version mismatch"):
                artifact.pack(self.work / "binary", source, output, artifact.IMAGES["builder"])
        self.assertFalse(output.exists())

    def test_pack_keeps_generated_openapi_bytes_after_placeholder_comparison(self):
        source = self.work / "source"
        source.mkdir()
        (source / "docs").mkdir()
        (source / "Cargo.toml").write_text('[workspace.package]\nversion="0.1.0"\n')
        (source / "Cargo.lock").write_text("fixture lock")
        (source / "docs/openapi.json").write_text('{"info":{"version":"0.0.0"}}')
        for name in ("LICENSE", "THIRD_PARTY_LICENSES.md", "THIRD_PARTY_LICENSES-UI.md"):
            (source / name).write_text("fixture notice")
        binary = self.work / "binary"
        binary.write_bytes(b"prebuilt fixture")
        output = self.work / "output"
        generated = b'{ "info": { "version": "0.1.0" } }\n'
        captured = []

        def fake_run(args, **kwargs):
            words = [str(arg) for arg in args]
            if "status" in words:
                return ""
            if "rev-parse" in words:
                return "a" * 40
            if "show" in words:
                return "1000"
            if "--section-headers" in words:
                return "[12] .debug_line PROGBITS"
            if words[1:] == ["tools", "openapi"]:
                return generated
            if words[1:4] == ["tools", "man", "--dir"]:
                tree = Path(words[-1]).parents[2]
                captured.append((tree / artifact.DOC / "openapi.json").read_bytes())
                raise ValueError("stop after capture")
            if words[-1] == "--version":
                return "sparkles 0.1.0" if words[0] == str(binary) else "mbx 1.29.1"
            raise AssertionError(words)

        with patch.object(artifact, "run", fake_run), patch.object(artifact, "ui_inputs", return_value={}), \
                patch.object(artifact, "audit_elf", return_value=({}, {})):
            with self.assertRaisesRegex(ValueError, "stop after capture"):
                artifact.pack(binary, source, output, artifact.IMAGES["builder"])
        self.assertEqual(captured, [generated])
        self.assertFalse(output.exists())

    def test_late_pack_failure_removes_partial_distribution(self):
        source = self.work / "source"
        source.mkdir()
        (source / "docs").mkdir()
        (source / "Cargo.toml").write_text('[workspace.package]\nversion="0.1.0"\n')
        (source / "Cargo.lock").write_text("fixture lock")
        (source / "docs/openapi.json").write_text('{"openapi":"3.1.0"}')
        for name in ("LICENSE", "THIRD_PARTY_LICENSES.md", "THIRD_PARTY_LICENSES-UI.md"):
            (source / name).write_text("fixture notice")
        binary = self.work / "binary"
        binary.write_bytes(b"prebuilt fixture")
        output = self.work / "output"

        def fake_run(args, **kwargs):
            words = [str(arg) for arg in args]
            if "status" in words:
                return ""
            if "rev-parse" in words:
                return "a" * 40
            if "show" in words:
                return "1000"
            if "--section-headers" in words:
                return "[12] .debug_line PROGBITS"
            if words[1:] == ["tools", "openapi"]:
                return b'{"openapi":"outdated"}'
            if words[-1] == "--version":
                return "sparkles 0.1.0" if words[0] == str(binary) else "mbx 1.29.1"
            raise AssertionError(words)

        with patch.object(artifact, "run", fake_run), patch.object(artifact, "ui_inputs", return_value={}), \
                patch.object(artifact, "audit_elf", return_value=({}, {})):
            with self.assertRaisesRegex(ValueError, "OpenAPI differs"):
                artifact.pack(binary, source, output, artifact.IMAGES["builder"])
        self.assertFalse(output.exists())
        self.assertFalse(list(self.work.glob(".server-artifact-*")))

    def test_start_failure_cleans_container_and_records_failure(self):
        self.fixture()
        calls = []

        def execute(command, **kwargs):
            calls.append(command)
            if command[1] == "start":
                raise subprocess.TimeoutExpired(command, 45)
            return subprocess.CompletedProcess(command, 0, "", "")

        with patch.object(smoke.subprocess, "run", execute):
            with self.assertRaises(subprocess.TimeoutExpired):
                smoke.smoke(self.archive, self.sums, self.version, "rocky8", self.work / "evidence")
        self.assertTrue(any(command[1:3] == ["rm", "--force"] for command in calls))
        create = next(command for command in calls if command[1] == "create")
        self.assertIn("--pull=never", create)
        self.assertIn("--read-only", create)
        self.assertIn("127.0.0.1::3030", create)
        self.assertEqual(create[create.index("--user") + 1], "1500:1600")
        self.assertNotIn(str(ROOT), " ".join(create))
        receipt = json.loads((self.work / "evidence/receipt.json").read_text())
        self.assertFalse(receipt["passed"])
        self.assertEqual(receipt["container_user"], {"uid": 1500, "gid": 1600})

    def test_create_timeout_also_cleans_container(self):
        calls = []

        def execute(command, **kwargs):
            calls.append(command)
            if command[1] == "create":
                raise subprocess.TimeoutExpired(command, 45)
            return subprocess.CompletedProcess(command, 0, "", "")

        runtime = smoke.Runtime("image", self.work, self.work, self.work / "logs", execute)
        try:
            with self.assertRaises(subprocess.TimeoutExpired):
                runtime.start()
        finally:
            runtime.cleanup()
        self.assertTrue(any(command[1:3] == ["rm", "--force"] for command in calls))

    def test_killed_shutdown_is_not_success(self):
        def execute(command, **kwargs):
            output = '{"ExitCode":137,"OOMKilled":false}' if command[1] == "inspect" else ""
            return subprocess.CompletedProcess(command, 0, output, "")
        runtime = smoke.Runtime("image", self.work, self.work, self.work / "logs", execute)
        with self.assertRaisesRegex(ValueError, "gracefully"):
            runtime.stop()

    def test_cleanup_failure_is_not_success(self):
        def execute(command, **kwargs):
            return subprocess.CompletedProcess(command, int(command[1] == "rm"), "", "daemon unavailable")
        runtime = smoke.Runtime("image", self.work, self.work, self.work / "logs", execute)
        runtime.created = True
        with self.assertRaisesRegex(ValueError, "remove"):
            runtime.cleanup()
        self.assertTrue(runtime.created)

    def test_root_caller_is_refused_before_docker_creation(self):
        calls = []

        def execute(command, **kwargs):
            calls.append(command)
            raise AssertionError("Docker must not be called for a root caller")

        with patch.object(smoke.os, "getuid", return_value=0), \
                patch.object(smoke.os, "getgid", return_value=0):
            with self.assertRaisesRegex(ValueError, "non-root"):
                smoke.Runtime("image", self.work, self.work, self.work / "logs", execute).start()
        self.assertEqual(calls, [])

    def test_root_group_is_also_refused_before_docker_creation(self):
        def execute(command, **kwargs):
            raise AssertionError("Docker must not be called with root group")

        with patch.object(smoke.os, "getgid", return_value=0):
            with self.assertRaisesRegex(ValueError, "non-root"):
                smoke.Runtime("image", self.work, self.work, self.work / "logs", execute).start()

    def test_root_smoke_records_failure_without_docker_execution(self):
        self.fixture()
        output = self.work / "root-evidence"
        with patch.object(smoke.os, "getuid", return_value=0), \
                patch.object(smoke.os, "getgid", return_value=0), \
                patch.object(smoke.subprocess, "run", side_effect=AssertionError("unexpected Docker")):
            with self.assertRaisesRegex(ValueError, "non-root"):
                smoke.smoke(self.archive, self.sums, self.version, "rocky8", output)
        receipt = json.loads((output / "receipt.json").read_text())
        self.assertFalse(receipt["passed"])
        self.assertEqual(receipt["container_user"], {"uid": 0, "gid": 0})


class RuntimeTrustAndReadiness(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.addCleanup(self.tmp.cleanup)

    def runtime(self, execute):
        return smoke.Runtime("image", self.root, self.root, self.root / "logs", execute, user=(1000, 100))

    def test_startup_reset_then_ready_and_no_other_retry(self):
        calls = []
        def execute(command, **kwargs):
            calls.append(command)
            result = "127.0.0.1:3030" if command[1] == "port" else "true"
            return subprocess.CompletedProcess(command, 0, result, "")
        runtime = self.runtime(execute)
        with patch.object(runtime, "request", side_effect=[ConnectionResetError(), (b"ok", "text/plain")]), \
             patch.object(runtime, "binary", return_value=""), patch.object(smoke.time, "sleep"):
            runtime.start()
        self.assertEqual(sum(c[1] == "inspect" for c in calls), 1)
        runtime = self.runtime(execute)
        with patch.object(runtime, "request", return_value=(b"ok", "text/plain")), \
             patch.object(runtime, "binary", side_effect=RuntimeError("ping failed")):
            with self.assertRaisesRegex(RuntimeError, "ping failed"):
                runtime.start()

    def test_repeated_resets_timeout_and_stopped_container_refuses(self):
        def execute(command, **kwargs):
            return subprocess.CompletedProcess(command, 0, "127.0.0.1:3030" if command[1] == "port" else "true", "")
        runtime = self.runtime(execute)
        with patch.object(runtime, "request", side_effect=ConnectionResetError()), \
             patch.object(smoke.time, "monotonic", side_effect=[0, 0, 121]), patch.object(smoke.time, "sleep"):
            with self.assertRaisesRegex(RuntimeError, "120 seconds"):
                runtime.start()
        def stopped(command, **kwargs):
            return subprocess.CompletedProcess(command, 0, "127.0.0.1:3030" if command[1] == "port" else "false", "")
        runtime = self.runtime(stopped)
        with patch.object(runtime, "request", side_effect=ConnectionResetError()):
            with self.assertRaisesRegex(ValueError, "exited during startup"):
                runtime.start()

    def test_data_requests_do_not_retry_connection_errors(self):
        runtime = self.runtime(lambda *args, **kwargs: None)
        runtime.base = "http://127.0.0.1:1"
        with patch.object(smoke.urllib.request, "urlopen", side_effect=ConnectionResetError()) as call:
            with self.assertRaises(ConnectionResetError): runtime.request("/ds/sparql")
            self.assertEqual(call.call_count, 1)

    def test_smoke_masks_default_store_without_setting_private_trust(self):
        calls = []
        def execute(command, **kwargs):
            calls.append(command)
            return subprocess.CompletedProcess(command, 0, "127.0.0.1:3030", "")
        for name in ("debian11", "alpine", "rocky8"):
            runtime = self.runtime(execute)
            runtime.image = artifact.IMAGES["runtimes"][name]
            calls.clear()
            with patch.object(runtime, "request", return_value=(b"", "")), patch.object(runtime, "binary", return_value=""):
                runtime.start()
            self.assertEqual("/etc/ssl:ro,nosuid,nodev" in calls[0], name != "rocky8")
            self.assertEqual("--otel-logs" in calls[0], name != "rocky8")
            self.assertFalse(any("SSL_CERT_" in arg or "sparkles-trust" in arg for arg in calls[0]))


class ElfContracts(unittest.TestCase):
    def test_linux_candidate_architecture_linkage_and_versions(self):
        header = "ELF64 AArch64 DYN"
        program = "[Requesting program interpreter: /lib/ld-linux-aarch64.so.1]"
        needed = "(NEEDED) Shared library: [libc.so.6]"
        artifact.parse_elf(header, program, needed, "GLIBC_2.28", "aarch64")
        artifact.parse_elf(header, "", needed, "GLIBC_2.17", "aarch64", "jvm")
        artifact.parse_elf(header, "", "", "", "aarch64", "musl")
        for kind, interp, dynamic, versions in (
                ("gnu", "", needed, "GLIBC_2.28"), ("jvm", program, needed, "GLIBC_2.17"),
                ("jvm", "", needed, "GLIBC_2.30"), ("musl", program, "", ""),
                ("musl", "", needed, ""), ("musl", "", "", "GLIBC_2.28")):
            with self.subTest(kind=kind), self.assertRaises(ValueError):
                artifact.parse_elf(header, interp, dynamic, versions, "aarch64", kind)
        with self.assertRaises(ValueError):
            artifact.parse_elf(header, "", "", "", "x86_64", "musl")


    def test_gnu_floor_and_dependency_audit(self):
        header = "ELF64 Advanced Micro Devices X86-64"
        program = "[Requesting program interpreter: /lib64/ld-linux-x86-64.so.2]"
        dynamic = "(NEEDED) Shared library: [libc.so.6]"
        self.assertEqual(artifact.parse_elf(header, program, dynamic, "GLIBC_2.2.5 GLIBC_2.28")["glibc"],
                         ["2.2.5", "2.28"])
        for versions in ("GLIBC_2.29", "GLIBC_PRIVATE", "GLIBC_ABI_DT_RELR"):
            with self.subTest(versions=versions), self.assertRaisesRegex(ValueError, "baseline"):
                artifact.parse_elf(header, program, dynamic, versions)
        for extra in ("(RUNPATH) [/nix/store/x/lib]", "(NEEDED) [libstdc++.so.6]"):
            with self.subTest(extra=extra), self.assertRaises(ValueError):
                artifact.parse_elf(header, program, dynamic + extra, "GLIBC_2.28")


    def test_audit_command_prints_the_report_and_refuses_a_newer_glibc(self):
        report = {"interpreter": "/lib64/ld-linux-x86-64.so.2", "needed": ["libc.so.6"], "glibc": ["2.28"]}
        out = io.StringIO()
        with patch("sys.argv", ["server-artifact.py", "audit", "--binary", "sparkles"]), \
                patch.object(artifact, "audit_elf", return_value=(report, {})), contextlib.redirect_stdout(out):
            artifact.main()
        self.assertEqual(json.loads(out.getvalue()), report)
        with patch("sys.argv", ["server-artifact.py", "audit", "--binary", "sparkles"]), \
                patch.object(artifact, "audit_elf", side_effect=ValueError("requires GLIBC outside 2.28 baseline")), \
                self.assertRaises(ValueError):
            artifact.main()


class ReleasePreflight(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.work = Path(temp.name)
        self.dist = self.work / "dist"
        self.version = "0.1.0"
        self.commit = "f" * 40
        self.lock = hashlib.sha256(b"locked").hexdigest()

    def pack(self, target):
        """Use real assembly, archive extraction, debug hashes and checksums on every target."""
        source = self.work / "source"
        source.mkdir()
        (source / "docs").mkdir()
        (source / "Cargo.toml").write_text('[workspace.package]\nversion="0.1.0"\n')
        (source / "Cargo.lock").write_bytes(b"locked")
        (source / "docs/openapi.json").write_text('{"openapi":"3.1.0","info":{"version":"0.0.0"}}')
        for name in ("LICENSE", "THIRD_PARTY_LICENSES.md", "THIRD_PARTY_LICENSES-UI.md"):
            (source / name).write_text("notice")
        binary = self.work / "sparkles"
        if target == artifact.WINDOWS:
            binary = binary.with_suffix(".exe")
            binary.write_bytes(b"MZ" + bytes(58) + struct.pack("<I", 64) + b"PE\0\0\x64\x86")
            binary.with_suffix(".pdb").write_bytes(b"debug")
        elif target.endswith("darwin"):
            cpu = 0x01000007 if target.startswith("x86") else 0x0100000C
            binary.write_bytes(struct.pack("<II", 0xFEEDFACF, cpu))
            # as Cargo leaves it: a link to the bundle of the binary it linked under a hash
            linked = self.work / "deps/sparkles-0123456789abcdef.dSYM"
            debug = linked / "Contents/Resources/DWARF/sparkles-0123456789abcdef"
            debug.parent.mkdir(parents=True)
            debug.write_bytes(b"debug")
            binary.with_suffix(".dSYM").symlink_to(linked)
        else:
            binary.write_bytes(b"linux")

        def fake_run(args, **kwargs):
            if "status" in args:
                return ""
            if "rev-parse" in args:
                return self.commit
            if "show" in args:
                return "1000"
            if "--section-headers" in args:
                return "[12] .debug_line PROGBITS"
            if args[1:] == ["tools", "openapi"]:
                return b'{"openapi":"3.1.0","info":{"version":"0.1.0"}}'
            if args[1:4] == ["tools", "man", "--dir"]:
                args[-1].mkdir(parents=True)
                for page in ("sparkles.1", "sparkles-serve.1"):
                    (args[-1] / page).write_text(".TH")
                return b""
            if args[1:3] == ["tools", "completions"]:
                return b"completion"
            if args[-1] == "--version":
                return "sparkles 0.1.0"
            if args[0] in ("strip", "codesign"):
                return b""
            raise AssertionError(args)

        def fake_split(installed, debug, diagnostics, sections):
            debug.write_bytes(b"debug")

        with patch.object(preflight.artifact, "run", fake_run), \
                patch.object(preflight.artifact, "ui_inputs", return_value={}), \
                patch.object(preflight.artifact, "split_debug", fake_split):
            preflight.artifact.pack(binary, source, self.dist, artifact.BUILDERS[target], target)

    def check(self, target, commit=None):
        with tempfile.TemporaryDirectory() as tmp:
            return preflight.verify_candidate(self.dist, target, self.version, commit or self.commit,
                                               self.lock, Path(tmp) / "installed")

    def test_missing_windows_build_outputs_name_the_expected_file(self):
        binary = self.work / "sparkles.exe"
        for name in ("sparkles.exe", "sparkles.pdb"):
            with self.assertRaisesRegex(ValueError, f"missing Windows build output: .*{name}"):
                artifact.pack(binary, self.work, self.dist, "windows-2025", artifact.WINDOWS)
            binary.write_bytes(b"MZ")

    def test_windows_launch_error_names_the_program(self):
        with patch.object(subprocess, "run", side_effect=FileNotFoundError("WinError 2")), \
                self.assertRaisesRegex(OSError, "cannot launch sparkles.exe: WinError 2"):
            artifact.run([Path("sparkles.exe"), "--version"])

    def test_windows_packing_keeps_the_binary_and_server_symbols(self):
        workflow = (ROOT / ".github/workflows/server-artifacts.yml").read_text()
        desktop, validation = workflow.split("\n  desktop:\n")[1].split("\n  windows-validation:\n")
        self.assertIn("&windows-build", desktop)
        self.assertIn("*windows-build", validation)
        for setting in ("MBX_TARGET_VIEWS=0", "MBX_GC_MAX_SIZE=2GiB", r"MBX_CACHE_DIR=$env:RUNNER_TEMP\mbx",
                        "CARGO_PROFILE_RELEASE_DEBUG=0", "profile.release.package.sparkles-server.debug=1"):
            self.assertIn(setting, desktop)
        self.assertIn("CARGO_PROFILE_TEST_DEBUG: '0'", validation)

    def test_candidates_require_the_selected_runner_label(self):
        for variable, target in (("SPARKLES_WINDOWS_BUILDER", artifact.WINDOWS),
                                 ("SPARKLES_MACOS_BUILDER", artifact.MACOS)):
            label = "namespace-profile-custom"
            with self.subTest(target=target), tempfile.TemporaryDirectory(dir=self.work) as directory, \
                    patch.object(self, "work", Path(directory)), patch.object(self, "dist", Path(directory) / "dist"):
                with patch.dict(os.environ, {variable: label}):
                    custom = module("custom_builder", "server-artifact.py")
                self.assertEqual(custom.BUILDERS, {**artifact.BUILDERS, target: label})
                with patch.object(preflight, "artifact", custom), patch.dict(artifact.BUILDERS, {target: label}):
                    self.pack(target)
                    self.check(target)
                with self.assertRaisesRegex(ValueError, "provenance"):
                    self.check(target)

    def test_installed_smoke_accepts_the_builder_of_the_attested_archive(self):
        workflow = (ROOT / ".github/workflows/release-smoke.yml").read_text()
        step = workflow.split("- name: Verify release downloads before extraction\n", 1)[1].split("\n      - ", 1)[0]
        script = textwrap.dedent(step.split("run: |\n", 1)[1])
        tools = self.work / "bin"
        tools.mkdir()
        # A refused attestation must stop the step before it reads the archive. REFUSED
        # matches the subjects whose attestation gh rejects.
        for name, body in (("python", f'echo "$*" >> python-calls\nexec "{sys.executable}" "$@"'),
                           ("git", f"echo {self.commit}"),
                           ("gh", '[[ $1 == release ]] && exit\necho "$3" >> gh-calls\n[[ $3 != $REFUSED ]]')):
            (tools / name).write_text(f"#!/usr/bin/env bash\n{body}\n")
            (tools / name).chmod(0o755)
        for system, target, label in (("Windows", artifact.WINDOWS, "windows-2025"),
                                      ("Windows", artifact.WINDOWS, "namespace-profile-windows"),
                                      ("macOS", artifact.MACOS, "macos-15"),
                                      ("macOS", artifact.MACOS, "namespace-profile-macos")):
            with self.subTest(label=label), tempfile.TemporaryDirectory(dir=self.work) as directory:
                run = Path(directory)
                with patch.object(self, "work", run), patch.object(self, "dist", run / "dist"), \
                        patch.dict(artifact.BUILDERS, {target: label}), \
                        patch.dict(preflight.artifact.BUILDERS, {target: label}):
                    self.pack(target)
                for path in (run / "dist").iterdir():
                    shutil.copy(path, run)
                # Run the real smoke script up to the first launch of the packed executable.
                (run / "scripts").mkdir()
                for name in ("server-artifact.py", "server-artifact-images.json", "server-installed-smoke.py"):
                    shutil.copy(ROOT / "scripts" / name, run / "scripts")
                env = {**os.environ, "PATH": f"{tools}{os.pathsep}{os.environ['PATH']}", "RUNNER_OS": system,
                       "RUNTIME": "native", "TARGET": target, "VERSION": self.version,
                       "GITHUB_REPOSITORY": "example/sparkles", "REFUSED": ""}
                # The runner label at verification time may differ from the one that built the archive.
                env.pop("SPARKLES_WINDOWS_BUILDER", None)
                env.pop("SPARKLES_MACOS_BUILDER", None)
                smoke_log = run / ".artifacts/smoke/receipt.json"
                archive = f"sparkles-{self.version}-{target}.{'zip' if system == 'Windows' else 'tar.gz'}"
                self.assertTrue((run / archive).is_file())
                # The checksums can pass while the archive's own attestation is refused.
                for refuse, subjects in (("*", ["SHA256SUMS"]), (archive, ["SHA256SUMS", archive])):
                    refused = subprocess.run(["bash", "-eo", "pipefail", "-c", script], cwd=run, text=True,
                                             capture_output=True, env={**env, "REFUSED": refuse})
                    self.assertNotEqual(refused.returncode, 0)
                    self.assertEqual((run / "gh-calls").read_text().splitlines(), subjects)
                    (run / "gh-calls").unlink()
                    self.assertFalse((run / "python-calls").exists())
                    self.assertFalse(smoke_log.exists())
                result = subprocess.run(["bash", "-eo", "pipefail", "-c", script], cwd=run, text=True,
                                        capture_output=True, env=env)
                self.assertNotIn("wrong builder identity", result.stderr)
                # The receipt gains the commit only after the archive and builder checks pass.
                self.assertEqual(json.loads(smoke_log.read_text()).get("commit"), self.commit, result.stderr)

    def test_zip_pe_and_untrusted_provenance(self):
        self.pack(artifact.WINDOWS)
        archive, debug = self.check(artifact.WINDOWS)
        self.assertEqual(archive.suffix, ".zip")
        self.assertTrue(debug.name.endswith(".debug.tar.gz"))
        with self.assertRaisesRegex(ValueError, "provenance"):
            self.check(artifact.WINDOWS, "a" * 40)
        (self.dist / "unexpected").touch()
        with self.assertRaisesRegex(ValueError, "artifact set"):
            self.check(artifact.WINDOWS)

    def test_apple_symbols_and_machine(self):
        target = "aarch64-apple-darwin"
        self.pack(target)
        _, debug = self.check(target)
        with self.assertRaisesRegex(ValueError, "Mach-O"):
            artifact.audit_binary(self.work / "sparkles", "x86_64-apple-darwin")
        debug.write_bytes(b"replaced")
        with self.assertRaisesRegex(ValueError, "invalid artifact"):
            self.check(target)

    def test_a_dsym_holds_exactly_one_symbol_file(self):
        symbols = self.work / "sparkles.dSYM/Contents/Resources/DWARF"
        symbols.mkdir(parents=True)
        for count in (0, 2):
            for i in range(count):
                (symbols / f"sparkles-{i}").write_bytes(b"debug")
            with self.assertRaisesRegex(ValueError, "one symbol file"):
                artifact.copy_dsym(self.work / "sparkles.dSYM", self.work / f"copy{count}/sparkles.dSYM")

    def test_collector_rechecks_glibc_versions_in_supplied_reports(self):
        target = artifact.TARGET
        reports = dict(header="ELF64 Advanced Micro Devices X86-64",
                       program="[Requesting program interpreter: /lib64/ld-linux-x86-64.so.2]",
                       dynamic="(NEEDED) [libc.so.6]", versions="GLIBC_2.28")
        with patch.object(preflight.artifact, "audit_elf", return_value=(artifact.parse_elf(**reports), reports)):
            self.pack(target)
            self.check(target)
            reports["versions"] = "GLIBC_2.29"
            audit = self.dist / "elf-audit.json"
            audit.write_text(json.dumps(reports))
            sums = self.dist / "SHA256SUMS"
            sums.write_text(re.sub(r"\w+  elf-audit.json", artifact.sha256(audit) + "  elf-audit.json",
                                   sums.read_text()))
            with self.assertRaisesRegex(ValueError, "baseline"):
                self.check(target)

    def test_matrix_and_workflow_contracts(self):
        workflow = (ROOT / ".github/workflows/server-artifacts.yml").read_text()
        self.assertEqual(len(artifact.BUILDERS), 6)
        for target in artifact.BUILDERS:
            self.assertIn(target, workflow)
        for trigger in ("workflow_dispatch:", "workflow_call:", "schedule:", "pull_request:", "Dockerfile"):
            self.assertIn(trigger, workflow)
        with self.assertRaisesRegex(ValueError, "platform matrix"):
            preflight.collect(self.work, self.dist, self.commit)
        with self.assertRaisesRegex(ValueError, "platform"):
            self.check("other")
        release = (ROOT / ".github/workflows/release.yml").read_text()
        for required in ("--draft", "--verify-tag", "merge-base --is-ancestor", "actions/attest@",
                         "push-to-registry: true", "gh attestation verify", "--source-digest",
                         "vars.SERVER_PUBLISH", "needs: [preflight, candidates, advisories]"):
            self.assertIn(required, release)

    def test_all_native_jobs_depend_only_on_the_production_ui(self):
        workflow = (ROOT / ".github/workflows/server-artifacts.yml").read_text()
        producer = workflow.split("\n  production-ui:\n")[1].split("\n  build:\n")[0]
        self.assertIn("SPARKLES_ARTIFACT_STAGE: ui", producer)
        self.assertIn("name: server-ui", producer)
        self.assertNotIn("name: server-candidate-", producer)
        for job in ("build", "linux", "desktop"):
            block = re.split(r"^  [a-z-]+:$", workflow.split(f"\n  {job}:\n")[1], maxsplit=1, flags=re.M)[0]
            self.assertIn("needs: production-ui", block)
            self.assertIn("name: server-ui, path: ui/build", block)
            self.assertIn("needs.production-ui.outputs.digest", block)
            if job == "build":
                self.assertIn("SPARKLES_ARTIFACT_STAGE: native", block)
                self.assertIn("needs.production-ui.outputs.tools", block)
            else:
                self.assertIn('ui --verify "$UI_DIGEST"', block)
        self.assertLess(producer.index("SPARKLES_ARTIFACT_STAGE: ui"),
                        producer.index("Reject changes made by UI generation"))
        self.assertLess(producer.index("Reject changes made by UI generation"), producer.index("name: server-ui"))
        self.assertIn('status=$(git status --porcelain --untracked-files=normal)', producer)

    def test_linux_consumers_wait_only_for_their_producer(self):
        workflow = (ROOT / ".github/workflows/server-artifacts.yml").read_text()
        jobs = dict(re.findall(r"(?ms)^  ([\w-]+):\n(.*?)(?=^  \S|\Z)", workflow.split("\njobs:\n")[1]))
        for producer, suffix, target in [
            ("build", "", "x86_64-unknown-linux-gnu"),
            ("linux", "-arm", "aarch64-unknown-linux-gnu"),
            ("linux-musl-arm", "-musl-arm", "aarch64-unknown-linux-musl"),
            ("linux-musl-x64", "-musl-x64", "x86_64-unknown-linux-musl"),
        ]:
            self.assertIn("needs: production-ui", jobs[producer])
            consumers = ["installed" + suffix]
            if target.endswith("gnu"):
                consumers.append("images" + suffix)
            for name in consumers:
                self.assertIn(f"needs: {producer}\n", jobs[name])
                self.assertIn(f"target: {target}", jobs[name])
        self.assertIn("needs: [installed, installed-arm, installed-musl-x64, installed-musl-arm, "
                      "desktop, windows-validation]", jobs["collect"])
        self.assertIn("needs: release-tag\n", jobs["windows-validation"])
        for command in ("mbx check --locked --workspace", "--lib -- store:: disk::", "--lib catalog::",
                        "-p sparkles-backup --lib"):
            self.assertIn(command, jobs["windows-validation"])
            self.assertNotIn(command, jobs["desktop"])

    def test_images_are_uploaded_and_checked_on_every_supported_base(self):
        workflow = (ROOT / ".github/workflows/server-artifacts.yml").read_text()
        docker, nix = workflow.split("\n  images:\n", 1)[1].split("\n  nix-image:\n", 1)
        # .artifacts is a hidden directory, and the publisher needs these archives
        self.assertRegex(docker, r"path: \.artifacts/image-\*\.tar\n(?: +#.*\n)* +include-hidden-files: true\n")
        self.assertIn("ARG DEBIAN_RELEASE=trixie\n", (ROOT / "Dockerfile").read_text())
        self.assertIn("--build-arg DEBIAN_RELEASE=bookworm", docker)
        # the publisher downloads `server-images-*`, which never holds a Nix image
        self.assertIn("name: nix-images-", nix)
        self.assertNotIn("name: server-", nix)
        for package in ("sparkles", "sparkles-cli", "image", "image-ocr"):
            self.assertRegex(nix, rf"for package in [\w -]*\b{package}\b")

    def test_only_remote_docker_jobs_can_request_namespace_identity(self):
        workflow = (ROOT / ".github/workflows/server-artifacts.yml").read_text()
        jobs = dict(re.findall(r"(?ms)^  ([\w-]+):\n(.*?)(?=^  \S|\Z)", workflow.split("\njobs:\n")[1]))
        docker = jobs["images"]
        self.assertEqual(workflow.count("id-token: write"), 1)
        self.assertIn("contents: read\n      id-token: write", docker)
        self.assertIn("permissions: *builder-oidc", jobs["images-arm"])
        self.assertIn("if: *remote-images", jobs["images-arm"])
        self.assertIn("env: *remote-buildx", jobs["images-arm"])
        for action in ("nscloud-setup", "nscloud-setup-buildx-action"):
            self.assertRegex(docker, rf"namespacelabs/{action}@[0-9a-f]{{40}} # v[.0-9]+\n"
                             r"        if: env.REMOTE_BUILDX == 'true'")
        self.assertIn("if: env.REMOTE_BUILDX != 'true'", docker)
        remote = ("!inputs.github-hosted && (github.event_name == 'release' || "
                  "(github.event_name == 'push' && github.ref_type == 'tag') || "
                  "(github.event_name == 'workflow_dispatch' && inputs.use_namespace_runners)) && "
                  "startsWith(vars.SPARKLES_RUNNER_LARGE, 'namespace-profile-')")
        self.assertIn("if: &remote-images ${{ " + remote + " }}", docker)
        self.assertIn("if: &local-images ${{ !(" + remote + ") }}", jobs["images-local"])
        self.assertIn("if: *local-images", jobs["images-local-arm"])
        for suffix, arch, producer in (("", "amd64", "build"), ("-arm", "arm64", "linux")):
            local = jobs["images-local" + suffix]
            self.assertIn(f"needs: {producer}", local)
            self.assertIn(f"strategy: *images-{arch}", local)
            self.assertIn("steps: *images-steps", local)
            self.assertNotIn("permissions:", local)
            self.assertNotIn("remote-buildx", local)
        self.assertIn("if: github.event_name == 'workflow_dispatch' && inputs.nix-image", jobs["nix-image"])
        self.assertNotIn("schedule", jobs["nix-image"])
        caller = (ROOT / ".github/workflows/release.yml").read_text().split("\n  candidates:\n")[1].split("\n  images:\n")[0]
        self.assertIn("    with:\n      github-hosted: ${{ github.event_name == 'workflow_dispatch' }}\n", caller)
        self.assertIn("id-token: write", caller)

    def test_remote_builder_exports_for_native_smoke_tests(self):
        workflow = (ROOT / ".github/workflows/server-artifacts.yml").read_text()
        docker = workflow.split("\n  images:\n")[1].split("\n  images-arm:\n")[0]
        self.assertEqual(docker.count('docker buildx build --platform "linux/$ARCH"'), 2)
        commands = ['--output "type=oci,dest=$file"', 'skopeo copy "oci-archive:$file" "docker-daemon:sparkles:test$suffix"',
                    'scripts/server_image.py "sparkles:test$suffix"', '--load --tag "sparkles:bookworm$suffix"',
                    'scripts/server_image.py "sparkles:bookworm$suffix"', 'name: server-images-']
        positions = [docker.index(command) for command in commands]
        self.assertEqual(positions, sorted(positions))
        self.assertNotIn("--push", docker)

    def test_cargo_target_caches_are_kept_apart_by_debian_release(self):
        stages = re.split(r"(?m)^FROM ", (ROOT / "Dockerfile").read_text())
        caching = [stage for stage in stages if "id=sparkles-target-" in stage]
        self.assertEqual(len(caching), 3)
        for stage in caching:
            self.assertRegex(stage, r"id=sparkles-target-[\w-]+-\$\{DEBIAN_RELEASE\},")
            # Server variants inherit the ARG from their common input stage.
            parent = next(s for s in stages if s.startswith("sources AS server-inputs"))
            self.assertIn("\nARG DEBIAN_RELEASE\n", parent if stage.startswith("server-inputs AS") else stage)

    def test_default_ocr_image_reuses_the_server(self):
        docker = (ROOT / "Dockerfile").read_text()
        features = tomllib.loads((ROOT / "crates/sparkles-server/Cargo.toml").read_text())["features"]
        self.assertIn("pdf-ocr", features["default"])
        self.assertIn("FROM server${NO_DEFAULT_FEATURES:+-explicit-ocr} AS server-ocr", docker)
        explicit = docker.split("AS server-explicit-ocr\n", 1)[1].split("\nFROM ", 1)[0]
        self.assertIn('--no-default-features --features "pdf-ocr ${FEATURES}"', explicit)
        self.assertIn("COPY --from=server-ocr /out/sparkles", docker)

    def test_candidates_build_daily_and_for_packaging_files_only(self):
        workflow = (ROOT / ".github/workflows/server-artifacts.yml").read_text()
        triggers = workflow.split("\non:\n", 1)[1].split("\npermissions:\n", 1)[0]
        self.assertRegex(triggers, r"schedule:\n    - cron: '\d+ \d+ \* \* \*'\n")
        # pull requests share the list that pushes to main use
        self.assertIn("  pull_request:\n    paths: *paths\n", triggers)
        paths = re.findall(r"^      - '([^']+)'$", triggers.split("paths: &paths\n", 1)[1]
                           .split("  pull_request:\n", 1)[0], re.M)
        self.assertFalse([p for p in paths if "?" in p or "[" in p or p.startswith("!")])

        def starts(name):
            # GitHub's `*` stops at a slash and `**` does not
            return any(re.fullmatch(re.escape(p).replace(r"\*\*", ".*").replace(r"\*", "[^/]*"), name)
                       for p in paths)

        for name in ("mise.toml", "Cargo.toml", "rust-toolchain.toml", "LICENSE", "THIRD_PARTY_LICENSES.md",
                     "THIRD_PARTY_LICENSES-UI.md", "Dockerfile", "deploy/helm/sparkles/Chart.yaml", "flake.lock",
                     "scripts/server-artifact.py", "scripts/server_preflight.py",
                     ".github/workflows/server-artifacts.yml", ".github/workflows/release.yml"):
            self.assertTrue(starts(name), name)
        for name in ("crates/sparkles-core/src/lib.rs", "crates/sparkles-server/Cargo.toml", "Cargo.lock",
                     "ui/src/app.html", "vendor/x/src/lib.rs", "docs/openapi.json", "docs/ROADMAP.md"):
            self.assertFalse(starts(name), name)

    def test_only_pushes_to_main_build_one_target(self):
        workflow = (ROOT / ".github/workflows/server-artifacts.yml").read_text()
        jobs = dict(re.findall(r"(?ms)^  ([\w-]+):\n(.*?)(?=^  \S|\Z)", workflow.split("\njobs:\n")[1]))
        condition = "github.event_name != 'push' || github.ref != 'refs/heads/main'"
        self.assertIn("    if: &every-target ${{ " + condition + " }}\n", jobs["linux"])
        for job in ("linux-musl-arm", "linux-musl-x64", "desktop"):
            self.assertIn("    if: *every-target\n", jobs[job], job)
        self.assertIn("needs.release-tag.outputs.tagged != 'true' && (" + condition + ") }}\n",
                      jobs["windows-validation"])
        for job in ("production-ui", "build", "installed", "images-local"):
            self.assertNotIn("every-target", jobs[job], job)
            self.assertNotIn(condition, jobs[job], job)
        # Skipped builders suppress their checks and the all-target collector.
        for job, builder in (("installed-arm", "linux"), ("images-local-arm", "linux"),
                             ("installed-musl-arm", "linux-musl-arm"), ("installed-musl-x64", "linux-musl-x64")):
            self.assertIn(f"    needs: {builder}\n", jobs[job], job)
        self.assertIn("needs: [installed, installed-arm, installed-musl-x64, installed-musl-arm, desktop, "
                      "windows-validation]\n", jobs["collect"])
        self.assertNotIn("    if:", jobs["collect"])

    def test_release_refuses_version_drift_and_missing_notes(self):
        for relative in ("Cargo.toml", "deploy/helm/sparkles/Chart.yaml", "jvm/gradle.properties",
                         "crates/sparkles-ffi/Cargo.toml", "crates/sparkles-py/Cargo.toml",
                         "crates/sparkles-node/Cargo.toml", "js/engine/package.json"):
            path = self.work / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / relative, path)
        version = preflight.workspace_version(self.work)
        tag = "v" + version
        log = self.work / "CHANGELOG.md"
        log.write_text(f"## {version}\n### Format\nNo changes.\n## Older\n### Compatibility\n")
        with self.assertRaisesRegex(ValueError, "Compatibility"):
            preflight.release_notes(self.work, tag)
        log.write_text(log.read_text().replace("## Older", "### Compatibility\nCompatible.\n## Older"))
        self.assertIn("Compatible.", preflight.release_notes(self.work, tag))
        (self.work / "jvm/gradle.properties").write_text("version=9.9.9")
        with self.assertRaisesRegex(ValueError, "Gradle"):
            preflight.release_notes(self.work, tag)

    def test_release_notes_bounds_oversized_changelog_for_github(self):
        for relative in ("Cargo.toml", "deploy/helm/sparkles/Chart.yaml", "jvm/gradle.properties",
                         "crates/sparkles-ffi/Cargo.toml", "crates/sparkles-py/Cargo.toml",
                         "crates/sparkles-node/Cargo.toml", "js/engine/package.json"):
            path = self.work / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / relative, path)
        version = preflight.workspace_version(self.work)
        tag = "v" + version
        link = f"https://github.com/kclejeune/sparkles/blob/{tag}/CHANGELOG.md"
        log = self.work / "CHANGELOG.md"
        filler = ("- Detailed change entry line for size testing.\n" * 3000)
        self.assertGreater(len(filler), 125_000)
        log.write_text(
            f"# Changelog\n\n## [{version}] - 2026-12-29\n\n"
            f"Overview summary for {version}.\n\n"
            f"### Added\n\n{filler}\n"
            f"### Format\n\nFormat details part one.\n\n"
            f"### Compatibility\n\nCompatibility details here.\n\n"
            f"### Format\n\nFormat details part two.\n"
        )
        bounded = preflight.release_notes(self.work, tag)
        self.assertLessEqual(len(bounded), preflight.MAX_RELEASE_NOTES_CHARS)
        self.assertLess(len(bounded), 125_000)
        self.assertIn(f"## [{version}] - 2026-12-29", bounded)
        self.assertIn(f"Overview summary for {version}.", bounded)
        self.assertIn("### Format", bounded)
        self.assertIn("Format details part one.", bounded)
        self.assertIn("Format details part two.", bounded)
        self.assertIn("### Compatibility", bounded)
        self.assertIn("Compatibility details here.", bounded)
        self.assertIn(link, bounded)

        # Even if Format and Compatibility themselves exceed the budget, output stays bounded.
        huge_format = "Format line entry for truncation check.\n" * 3000
        huge_compat = "Compatibility line entry for truncation check.\n" * 3000
        log.write_text(
            f"# Changelog\n\n## [{version}] - 2026-12-29\n\n"
            f"### Format\n\n{huge_format}\n"
            f"### Compatibility\n\n{huge_compat}\n"
        )
        truncated = preflight.release_notes(self.work, tag)
        self.assertLessEqual(len(truncated), preflight.MAX_RELEASE_NOTES_CHARS)
        self.assertLess(len(truncated), 125_000)
        self.assertIn("### Format", truncated)
        self.assertIn("### Compatibility", truncated)
        self.assertIn(link, truncated)

    def test_rolling_image_tags_never_move_backwards(self):
        self.assertEqual(publish.tags("1.9.2", "-ocr", ["v1.10.0"]), ["1.9.2-ocr", "1.9-ocr"])
        self.assertEqual(publish.tags("1.9.2", "", ["v1.9.10"]), ["1.9.2"])
        self.assertEqual(publish.tags("1.10.0", "", ["v1.9.9"]), ["1.10.0", "1.10", "latest"])
        self.assertEqual(publish.tags("sha-0123456789ab", "", []), ["sha-0123456789ab"])
        with self.assertRaises(ValueError):
            publish.tags("latest", "", [])
        self.assertIn(b"/Count 1", images.pdf())

    def test_image_ocr_smoke_uses_current_cli_flags_and_verifies_page_count(self):
        calls = []

        def fake_run(command, **kwargs):
            calls.append([str(part) for part in command])
            stdout = ""
            if command[1] == "inspect":
                if "--format={{json .State}}" in command:
                    stdout = json.dumps({"Running": True, "Health": {"Status": "healthy"}})
                else:
                    stdout = json.dumps({
                        "User": "10001:10001",
                        "Env": ["PDFIUM_LIB_PATH=/lib/pdfium.so", "ORT_DYLIB_PATH=/lib/ort.so"],
                    })
            elif command[1] == "cp":
                dest = Path(command[-1])
                if not str(dest).startswith("sparkles-image-"):
                    dest.write_bytes(b"lib")
            elif command[1] == "port":
                stdout = "127.0.0.1:3030"
            elif command[1] == "exec" and command[3:] == ["sparkles", "--version"]:
                stdout = "sparkles 0.1.0"
            elif command[1] == "exec" and command[3:5] == ["sparkles", "query"]:
                stdout = json.dumps({"results": {"bindings": [{"pages": {"value": "1"}}]}})
            return subprocess.CompletedProcess(command, 0, stdout, "")

        with patch.object(images.subprocess, "run", side_effect=fake_run), \
                patch.object(images.installed, "Queries") as queries, \
                patch.object(images.installed, "exercise"):
            queries.return_value.request.return_value = (b"", "")
            images.smoke("sparkles:test-ocr", "0.1.0", ocr=True)

        execs = [call[3:] for call in calls if call[1] == "exec"]
        self.assertIn(["sparkles", "load", "--create", "--store", "/tmp/document", "/tmp/init.nt"], execs)
        self.assertIn(["sparkles", "ai", "ingest", "--store", "/tmp/document",
                       "--mode", "auto", "--no-extract", "docs", "/tmp/page.pdf"], execs)
        query_call = next(call for call in execs if call[:2] == ["sparkles", "query"])
        self.assertEqual(query_call[:6], ["sparkles", "query", "--store", "/tmp/document", "--format", "json"])
        self.assertIn("<urn:x-sparkles:pageStart>", query_call[6])
        for retired in ("--json", "--loc", "--data", "--results", "--out", "--global"):
            for call in execs:
                self.assertNotIn(retired, call)

    def test_rolling_tags_wait_for_published_release_and_installed_smokes(self):
        workflow = (ROOT / ".github/workflows/release.yml").read_text()
        early, promote = workflow.split("\n  promote:\n")
        self.assertNotIn("--promote", early)
        self.assertIn("--publish images", early)
        self.assertIn("needs: [preflight, images]", early)
        self.assertLess(early.index('gh attestation verify "oci://'), early.index("  draft:"))
        self.assertLess(early.index("scripts/helm-smoke.sh"), early.index("gh release create"))
        self.assertIn("types: [published]", early)
        self.assertIn("github.event_name == 'release'", early)
        self.assertIn("uses: ./.github/workflows/release-smoke.yml", early)
        self.assertIn("needs: installed", promote)
        self.assertLess(promote.index("cmp tested/"), promote.index("--promote"))
        smoke = (ROOT / ".github/workflows/release-smoke.yml").read_text()
        self.assertLess(smoke.index('gh attestation verify "oci://'), smoke.index("scripts/server_image.py"))
        self.assertLess(smoke.index("scripts/server_image.py"), smoke.index(">> indexes.txt"))

    def test_retry_and_initial_publish_check_both_architectures_and_only_use_immutable_tags(self):
        ids = {"amd64": "sha256:" + "a" * 64, "arm64": "sha256:" + "b" * 64}
        info = [json.dumps({"Os": "linux", "Architecture": arch, "Digest": digest})
                for arch, digest in ids.items()]
        manifests = [{"platform": {"os": "linux", "architecture": arch}, "digest": digest}
                     for arch, digest in ids.items()]
        args = ("example/server", "1.2.3", "-ocr", self.work)
        for existing in (True, False):
            for index in (manifests[:1], [manifests[0], dict(manifests[1], digest=ids["amd64"])], manifests):
                raw = json.dumps({"manifests": index}).encode()
                result = SimpleNamespace(returncode=0 if existing else 1, stdout=raw, stderr=b"manifest unknown")
                with self.subTest(existing=existing, index=index), patch.object(publish, "run", side_effect=info), \
                        patch.object(subprocess, "check_output", return_value=raw), \
                        patch.object(subprocess, "run", return_value=result) as command:
                    if index == manifests:
                        self.assertEqual(publish.publish(*args), "sha256:" + hashlib.sha256(raw).hexdigest())
                    else:
                        with self.assertRaisesRegex(ValueError, "published index"):
                            publish.publish(*args)
                    calls = [call.args[0] for call in command.call_args_list]
                    self.assertIn("inspect", calls[0])
                    self.assertEqual(len(calls), 1 if existing else 4)
                    if not existing:
                        for call, (arch, expected) in zip(calls[1:3], ids.items()):
                            self.assertIn("--preserve-digests", call)
                            self.assertTrue(call[-2].endswith(f"image-{arch}-ocr.tar"))
                            self.assertEqual(call[-1], f"docker://example/server@{expected}")
                        self.assertIn("example/server:1.2.3-ocr", calls[3])

    def test_publisher_fails_before_writes_on_wrong_platform_or_registry_error(self):
        amd = json.dumps({"Os": "linux", "Architecture": "amd64", "Digest": "sha256:" + "a" * 64})
        with patch.object(publish, "run", side_effect=[amd, amd]), patch.object(subprocess, "run") as command:
            with self.assertRaisesRegex(ValueError, "platform"):
                publish.publish("example/server", "1.2.3", "", self.work)
            command.assert_not_called()
        with patch.object(publish, "run", side_effect=[amd, amd.replace("amd64", "arm64")]), \
                patch.object(subprocess, "run", return_value=SimpleNamespace(
                    returncode=1, stderr=b"access denied")) as command:
            with self.assertRaisesRegex(RuntimeError, "access denied"):
                publish.publish("example/server", "1.2.3", "", self.work)
            command.assert_called_once()
            self.assertIn("inspect", command.call_args.args[0])

    def test_promote_uses_verified_digest_and_refuses_unreleased_or_changed_indexes(self):
        digest = "sha256:" + hashlib.sha256(b"tested").hexdigest()
        record = self.work / "indexes.txt"
        args = ("example/server", "1.2.3", "-ocr", record)
        record.write_text(f"example/server:1.2.3-ocr {digest}\n")
        with patch.object(publish, "run", side_effect=["v1.2.2", "v1.2.3", "v1.2.3"]), \
                patch.object(subprocess, "check_output", side_effect=[b"changed", b"tested"]), \
                patch.object(subprocess, "run") as command:
            with self.assertRaisesRegex(ValueError, "not public"):
                publish.promote(*args)
            with self.assertRaisesRegex(ValueError, "changed"):
                publish.promote(*args)
            command.assert_not_called()
            publish.promote(*args)
            self.assertEqual([call.args[0][-2:] for call in command.call_args_list], [
                [f"example/server:{tag}-ocr", f"example/server@{digest}"] for tag in ("1.2", "latest")])


class WorkflowContracts(unittest.TestCase):
    def builder_fixture(self, work):
        source = work / "checked out source"
        (source / "scripts").mkdir(parents=True)
        for name in ("server-artifact-build.sh", "server-artifact-images.json"):
            shutil.copyfile(ROOT / "scripts" / name, source / "scripts" / name)
        env = {key: value for key, value in os.environ.items()
               if not key.startswith("GIT_") and key != "CARGO_TARGET_DIR"}
        env.update({"GIT_CONFIG_GLOBAL": str(work / "gitconfig"), "GIT_CONFIG_NOSYSTEM": "1"})
        for arguments in (("init",), ("add", "."),
                          ("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                           "commit", "-m", "Fixture")):
            subprocess.run(["git", "-C", str(source), *arguments], check=True,
                           capture_output=True, env=env)
        tools = work / "tools"
        tools.mkdir()
        (tools / "mbx").write_text('''#!/bin/bash
echo "$*" >> "$BUILDER_CALLS"
case "$1" in
  --version) echo 'mbx 1.29.1';;
  setup) exit 0;;
  sparkles-task) exit 42;;
  *) exit 99;;
esac
''')
        (tools / "uname").write_text("#!/bin/sh\necho x86_64\n")
        cargo = work / "data/mbx/bin/cargo"
        cargo.parent.mkdir(parents=True)
        cargo.write_text("#!/bin/sh\necho 'fixture Cargo shim'\n")
        for tool in (tools / "mbx", tools / "uname", cargo):
            tool.chmod(0o755)
        env.update({"PATH": f"{tools}:{env['PATH']}", "XDG_DATA_HOME": str(work / "data"),
                    "BUILDER_CALLS": str(work / "builder-calls"),
                    "AUDITWHEEL_POLICY": "manylinux_2_28", "GIT_TEST_ASSUME_DIFFERENT_OWNER": "1",
                    "SPARKLES_ARTIFACT_BUILDER_IMAGE": artifact.IMAGES["builder"],
                    "GITHUB_WORKSPACE": str(source)})
        return source, env

    def run_builder(self, source, env):
        return subprocess.run(["bash", str(source / "scripts/server-artifact-build.sh"),
                               str(source.parent / "output")], env=env, capture_output=True,
                              text=True, timeout=20)

    def trust_workspace(self, source, env):
        workflow = (ROOT / ".github/workflows/server-artifacts.yml").read_text()
        code = textwrap.dedent(workflow.split("# BEGIN SERVER ARTIFACT WORKSPACE TRUST", 1)[1]
                               .split("# END SERVER ARTIFACT WORKSPACE TRUST", 1)[0])
        subprocess.run(["bash", "-euo", "pipefail", "-c", code], env=env, cwd=source,
                       check=True, capture_output=True, text=True, timeout=20)

    def test_untrusted_source_stops_before_any_build(self):
        with tempfile.TemporaryDirectory(prefix="artifact ownership ") as temporary:
            work = Path(temporary)
            source, env = self.builder_fixture(work)
            result = self.run_builder(source, env)
            self.assertIn("dubious ownership", result.stderr)
            self.assertNotEqual(result.returncode, 0)
            self.assertNotEqual(result.returncode, 42, "Git failure must not reach the build lease")
            self.assertNotIn("sparkles-task", (work / "builder-calls").read_text())

    def test_workspace_trust_is_exact_and_preserves_dirty_source_refusal(self):
        for dirty in (None, "tracked", "untracked"):
            with self.subTest(dirty=dirty), \
                    tempfile.TemporaryDirectory(prefix="artifact ownership ") as temporary:
                work = Path(temporary)
                source, env = self.builder_fixture(work)
                self.trust_workspace(source, env)
                safe = subprocess.run(["git", "config", "--global", "--get-all", "safe.directory"],
                                      env=env, check=True, capture_output=True, text=True).stdout
                self.assertEqual(safe.splitlines(), [str(source)])
                if dirty == "tracked":
                    with (source / "scripts/server-artifact-build.sh").open("a") as stream:
                        stream.write("\n# changed tracked source\n")
                elif dirty == "untracked":
                    (source / "untracked-source").write_text("changed\n")
                result = self.run_builder(source, env)
                if dirty:
                    self.assertIn("source must be committed and clean", result.stderr)
                    self.assertNotEqual(result.returncode, 42)
                    self.assertNotIn("sparkles-task", (work / "builder-calls").read_text())
                else:
                    self.assertEqual(result.returncode, 42, result.stderr)

    def preflight(self, total=15 * 1024**3, available=14 * 1024**3,
                  free=24 * 1024**3, cpus=4, missing=(), machine="x86_64"):
        def read_text(path, *args, **kwargs):
            if str(path) == "/proc/meminfo":
                return f"MemTotal: {total // 1024} kB\nMemAvailable: {available // 1024} kB\n"
            if str(path) == "/etc/os-release":
                return 'ID="almalinux"\nVERSION_ID="8"\n'
            raise AssertionError(f"unexpected preflight read: {path}")

        output = io.StringIO()
        failure = None
        with patch.object(Path, "read_text", read_text), \
                patch.object(platform, "system", return_value="Linux"), \
                patch.object(platform, "machine", return_value=machine), \
                patch.object(os, "cpu_count", return_value=cpus), \
                patch.object(shutil, "disk_usage", return_value=SimpleNamespace(free=free)), \
                patch.object(shutil, "which", side_effect=lambda tool: None if tool in missing else f"/bin/{tool}"), \
                contextlib.redirect_stdout(output):
            try:
                preflight.capacity()
            except SystemExit as error:
                failure = str(error)
        return json.loads(output.getvalue()), failure

    def test_preflight_accepts_exact_capacity_boundaries(self):
        record, failure = self.preflight()
        self.assertIsNone(failure)
        self.assertEqual(record["failures"], [])
        self.assertEqual(record["capacity"]["host_memory_total_bytes"], 15 * 1024**3)

    def test_preflight_rejects_insufficient_host_memory_and_storage(self):
        for argument, value, reason in (
            ("total", 15 * 1024**3 - 1024, "physical host memory"),
            ("available", 14 * 1024**3 - 1024, "available host memory"),
            ("free", 24 * 1024**3 - 1, "free workspace storage"),
            ("cpus", 3, "host CPUs"),
        ):
            with self.subTest(argument=argument):
                record, failure = self.preflight(**{argument: value})
                self.assertIn(reason, failure)
                self.assertTrue(record["failures"])

    def test_preflight_rejects_missing_tools_and_wrong_architecture(self):
        record, failure = self.preflight(missing=("cmake", "objcopy"))
        self.assertIn("missing native build tools", failure)
        self.assertEqual(record["capacity"]["missing_tools"], ["cmake", "objcopy"])
        _, failure = self.preflight(machine="aarch64")
        self.assertIn("Linux x86_64", failure)

    def test_hosted_linux_job_limits_and_pinned_smoke_images(self):
        rocky = set()
        with tempfile.TemporaryDirectory() as temp:
            scripts = Path(temp) / "scripts"
            scripts.mkdir()
            for name in ("ci-linux-artifact.sh", "server-artifact-images.json"):
                shutil.copy(ROOT / "scripts" / name, scripts)
            (scripts / "server-artifact.py").touch()
            # Record Docker arguments without executing the build or smoke test.
            (scripts / "docker").write_text("""#!/usr/bin/env python3
import json, sys
from pathlib import Path
print(json.dumps(sys.argv[1:]))
for arg in sys.argv:
    if arg.endswith(":/out"):
        out = Path(arg.removesuffix(":/out"))
        if "kind=server" in sys.argv:
            assert "--out /out/dist" in sys.stdin.read()
            (out / "dist").mkdir()
            (out / "dist/SHA256SUMS").touch()
        (out / "sparkles").touch()
        (out / "libsparkles_ffi.so").touch()
        (out / "libsparkles_node.so").touch()
        (out / "uniffi").mkdir()
""")
            (scripts / "uname").write_text('#!/usr/bin/env bash\necho "$ARCH"\n')
            for tool in ("docker", "uname"):
                (scripts / tool).chmod(0o755)
            for arch in ("x86_64", "aarch64"):
                env = dict(os.environ, ARCH=arch, JVM_PROFILE="dev", SPARKLES_RELEASE_CACHE=temp, SPARKLES_NVME="",
                           PATH=str(scripts) + os.pathsep + os.environ["PATH"])
                wrong_abi = subprocess.run(["bash", scripts / "ci-linux-artifact.sh", "node", "musl"],
                                           env=env, capture_output=True, text=True, timeout=10)
                self.assertEqual(wrong_abi.returncode, 2)
                self.assertFalse(wrong_abi.stdout)
                for kind, abi in (("server", "gnu"), ("server", "musl"), ("jvm", "gnu"), ("node", "gnu")):
                    result = subprocess.run(["bash", scripts / "ci-linux-artifact.sh", kind, abi],
                                            env=env, capture_output=True, text=True, timeout=10)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    calls = [json.loads(line) for line in result.stdout.splitlines()]
                    image = subprocess.check_output(
                        ["bash", scripts / "ci-linux-artifact.sh", kind, abi, "--image"], env=env, text=True).strip()
                    self.assertIn(image, calls[0])
                    self.assertRegex(image, r"@sha256:[0-9a-f]{64}$")
                    self.assertIn(f"{temp}:/cache", calls[0])
                    self.assertNotIn(f"{temp}/target:/build/target", calls[0])
                    arm_musl = (kind, arch, abi) == ("server", "aarch64", "musl")
                    self.assertEqual("MBX_CACHE_DIR=/cache/mbx" in calls[0], kind != "server" or arm_musl)
                    self.assertEqual("MBX_GC_MAX_SIZE=2GiB" in calls[0], arm_musl)
                    if arm_musl:
                        self.assertIn("MBX_CACHE_LINKS=0", calls[0])
                        self.assertNotIn("MBX_CACHE_DIR=/cache/mbx", calls[1])
                    if kind == "server":
                        self.assertNotIn(f"{temp}:/cache", calls[1])
                    self.assertIn("CARGO_BUILD_JOBS=2" if kind != "server" else "CARGO_BUILD_JOBS=1", calls[0])
                    if kind == "node":
                        cpu = "x64" if arch == "x86_64" else "arm64"
                        self.assertTrue((scripts.parent / f"js/engine/native/sparkles.linux-{cpu}-gnu.node").is_file())
                    if kind == "server":
                        runtime = calls[1][-3]
                        if abi == "gnu":
                            self.assertRegex(runtime, r"^docker.io/library/rockylinux@sha256:[0-9a-f]{64}$")
                            rocky.add(runtime)
                        else:
                            self.assertIn(runtime, calls[0])
            # GNU bindings build from an archive in /build, outside the host checkout.
            limits = {"MBX_GC_MAX_SIZE": "21GiB", "MBX_GC_MAX_TOTAL_SIZE": "24GiB"}
            for kind in ("jvm", "node"):
                shutil.rmtree(Path(temp) / f".artifacts/{kind}-x86_64-unknown-linux-gnu")
                cache = f"{temp}/sparkles-{kind}/release-{kind}-gnu"
                result = subprocess.run(["bash", scripts / "ci-linux-artifact.sh", kind, "gnu"],
                                        env=env | {"ARCH": "x86_64", "SPARKLES_NVME": temp, **limits,
                                                   "SPARKLES_RELEASE_CACHE": cache},
                                        capture_output=True, check=True, text=True, timeout=10)
                build = json.loads(result.stdout)
                workdir = Path(build[build.index("-w") + 1])
                self.assertEqual(workdir, Path("/build"))
                self.assertIn(f"{cache}/target:{workdir}/target", build)
            # The large musl builder uses the volume but the smoke image must stay clean.
            shutil.rmtree(Path(temp) / ".artifacts/server-x86_64-unknown-linux-musl")
            result = subprocess.run(["bash", scripts / "ci-linux-artifact.sh", "server", "musl"],
                                    env=env | {"ARCH": "x86_64", "SPARKLES_NVME": temp, **limits},
                                    capture_output=True, check=True, text=True, timeout=10)
            build, smoke = [json.loads(line) for line in result.stdout.splitlines()]
            for arg in ("30g", "34g", "MBX_CACHE_DIR=/cache/mbx", "RUSTUP_HOME=/cache/rustup",
                        "CARGO_HOME=/cache/cargo", f"{temp}:/cache", "MBX_GC_MAX_SIZE=21GiB",
                        "MBX_GC_MAX_TOTAL_SIZE=24GiB", "MBX_INSTALL_DIR=/cache/boxington"):
                self.assertIn(arg, build)
                self.assertNotIn(arg, smoke)
            # Resolve the upload path against the archives the script actually wrote.
            workflow = (ROOT / ".github/workflows/server-artifacts.yml").read_text()
            linux = workflow.split("\n  linux:\n", 1)[1].split("\n  installed:\n", 1)[0]
            upload = linux.split("uses: actions/upload-artifact@", 1)[1]
            self.assertIn("include-hidden-files: true", upload)
            self.assertIn("if-no-files-found: error", upload)
            path = re.search(r"^ +path: (.+)$", upload, re.M).group(1)
            targets = re.findall(r"arch: (\w+),(?: runner: [^,]+,)? abi: (\w+)", linux)
            self.assertEqual(len(targets), 3)
            for arch, abi in targets:
                archive = path.replace("${{ matrix.arch }}", arch).replace("${{ matrix.abi }}", abi)
                self.assertEqual(list(Path(temp).glob(archive)), [
                    Path(temp) / f".artifacts/server-{arch}-unknown-linux-{abi}/dist/SHA256SUMS"])
        self.assertEqual(len(rocky), 2)

    def test_linux_artifact_refuses_redirected_release_cache_sources(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            scripts = root / "scripts"
            scripts.mkdir()
            for name in ("ci-linux-artifact.sh", "server-artifact-images.json"):
                shutil.copy(ROOT / "scripts" / name, scripts)
            (scripts / "server-artifact.py").touch()
            calls = root / "docker-calls"
            (scripts / "docker").write_text(f'#!/bin/sh\necho "$@" >> "{calls}"\nexit 99\n')
            (scripts / "uname").write_text('#!/bin/sh\necho x86_64\n')
            for tool in ("docker", "uname"):
                (scripts / tool).chmod(0o755)
            nvme = root / "nvme"
            nvme.mkdir()
            nvme_alias = root / "nvme-alias"
            nvme_alias.symlink_to(nvme)
            outside = root / "outside"
            outside.mkdir()
            linked_parent = nvme / "linked-parent"
            linked_parent.symlink_to(outside)
            linked_cache = nvme / "linked-cache"
            linked_cache.symlink_to(outside)
            target_link_cache = nvme / "target-link-cache"
            target_link_cache.mkdir()
            (target_link_cache / "target").symlink_to(outside)
            dangling_target_cache = nvme / "dangling-target-cache"
            dangling_target_cache.mkdir()
            (dangling_target_cache / "target").symlink_to(root / "missing")
            cases = (
                ("nvme-symlink", "jvm", str(nvme_alias), str(nvme_alias / "release")),
                ("outside-nvme", "jvm", str(nvme), str(outside)),
                ("dotdot-traversal", "jvm", str(nvme), f"{nvme}/../outside"),
                ("symlinked-ancestor", "jvm", str(nvme), str(linked_parent / "should-not-exist")),
                ("symlinked-cache", "jvm", str(nvme), str(linked_cache)),
                ("symlinked-target", "jvm", str(nvme), str(target_link_cache)),
                ("dangling-target", "node", str(nvme), str(dangling_target_cache)),
            )
            base_env = dict(os.environ, PATH=str(scripts) + os.pathsep + os.environ["PATH"],
                            MBX_GC_MAX_SIZE="21GiB", MBX_GC_MAX_TOTAL_SIZE="24GiB")
            for label, kind, nvme_val, cache_val in cases:
                with self.subTest(case=label):
                    calls.write_text("")
                    res = subprocess.run(
                        ["bash", scripts / "ci-linux-artifact.sh", kind, "gnu"],
                        env=base_env | {"SPARKLES_NVME": nvme_val, "SPARKLES_RELEASE_CACHE": cache_val},
                        capture_output=True, text=True, timeout=10)
                    self.assertNotEqual(res.returncode, 0, res.stdout + res.stderr)
                    self.assertIn("::error::", res.stdout + res.stderr)
                    self.assertEqual(calls.read_text(), "")
            self.assertFalse((outside / "should-not-exist").exists())

    def test_main_ref_and_resource_limits_are_exact_and_precede_builds(self):
        workflow = (ROOT / ".github/workflows/server-artifacts.yml").read_text()
        branches = re.search(r"^    branches: \[([^\]]+)\]$", workflow, re.M).group(1)
        self.assertEqual([value.strip() for value in branches.split(",")], ["main"])
        self.assertIn("  workflow_call:\n    inputs:\n      github-hosted:\n"
                      "        description: Force GitHub runners even when Namespace or a Windows runner is selected\n"
                      "        type: boolean\n        default: false\n", workflow)
        ui, rest = workflow.split("\n  production-ui:\n")[1].split("\n  build:\n")
        build = rest.split("\n  linux:\n")[0]
        hosted = "--cpus 4 --memory 14g --memory-swap 14g --pids-limit 2048"
        self.assertIn("runs-on: ubuntu-24.04\n", ui)
        self.assertIn("options: " + hosted + "\n", ui)
        self.assertIn("CARGO_BUILD_JOBS: '1'", ui)
        self.assertNotIn("namespace", ui)
        # Keep both runner sizes' container limits tied to the runner selection.
        selected = ("!inputs.github-hosted && (github.event_name == 'release' || "
                  "(github.event_name == 'push' && github.ref_type == 'tag') || "
                  "(github.event_name == 'workflow_dispatch' && inputs.use_namespace_runners))")
        large = selected + " && vars.SPARKLES_RUNNER_LARGE"
        self.assertIn("runs-on: &builder-runner ${{ " + large + " || 'ubuntu-24.04' }}", build)
        self.assertIn("options: ${{ " + large + " && '--memory 30g --memory-swap 34g --pids-limit 2048' || '"
                      + hosted + "' }} ${{ " + selected + " && startsWith(vars.SPARKLES_RUNNER_LARGE, 'namespace-profile-')"
                      " && '--volume /cache:/cache --volume /gitmirror:/gitmirror' || '' }}", build)
        self.assertIn("CARGO_BUILD_JOBS: ${{ " + large + " && 'default' || '1' }}", build)
        self.assertEqual(re.findall(r"timeout-minutes: (\d+)", workflow), ["30", "120", "180", "300", "300",
                         "10", "10", "10", "10", "330", "180", "20", "30", "30", "30", "30", "330"])
        self.assertLess(workflow.index("scripts/server_preflight.py capacity"),
                        workflow.index("actions-rust-lang/setup-rust-toolchain"))
        self.assertLess(workflow.index("scripts/server_preflight.py capacity"),
                        workflow.index("mise run server:artifact"))

    def test_outer_artifact_task_activates_the_locked_formatter_tool(self):
        config = tomllib.loads((ROOT / "mise.toml").read_text())
        key = "github:wasm-bindgen/wasm-bindgen"
        formatter_pin = config["tasks"]["ui:wasm"]["tools"][key]
        outer_pin = config["tasks"]["server:artifact"].get("tools", {}).get(key)
        locked = next(package["version"] for package in
                      tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]
                      if package["name"] == "wasm-bindgen")
        self.assertEqual(outer_pin, formatter_pin,
                         "the parent packer must retain the formatter task's tool activation")
        self.assertEqual(outer_pin, locked)

    def test_builder_pin_does_not_drift_from_candidate_configuration(self):
        workflow = (ROOT / ".github/workflows/server-artifacts.yml").read_text()
        self.assertIn("image: &builder-image " + artifact.IMAGES["builder"], workflow)
        self.assertIn("image: *builder-image", workflow)
        self.assertEqual(workflow.count("SPARKLES_ARTIFACT_BUILDER_IMAGE: *builder-image"), 2)
        self.assertNotIn("contents: write", workflow)
        self.assertNotIn("packages: write", workflow)
        self.assertNotIn("CARGO_TARGET_DIR", workflow)
        self.assertNotIn("--target-dir", workflow)
        self.assertIn("backend: local", workflow)
        self.assertIn("version: 2.5.1", workflow)


if __name__ == "__main__":
    unittest.main()
