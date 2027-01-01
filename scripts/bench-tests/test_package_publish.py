"""Registry reconciliation and release matrix tests without credentials or a build."""

import git_isolation  # noqa: F401, before importing any release scripts
import base64
import contextlib
import hashlib
from http.client import IncompleteRead, RemoteDisconnected
import io
import json
import os
import re
import subprocess
from pathlib import Path
import sys
import tarfile
import tempfile
import textwrap
import unittest
from unittest.mock import patch
from urllib.error import HTTPError, URLError
import zipfile

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import package_publish as pub

sys.path.pop(0)

VERSION = pub.workspace_version()
PYPI_VERSION = pub.pypi_version(VERSION)


def tar(path, files):
    with tarfile.open(path, "w:gz") as archive:
        for name, data in files.items():
            info = tarfile.TarInfo(name)
            info.size = len(data)
            archive.addfile(info, io.BytesIO(data))


def native_jar(path, platforms, data=b"native", checksum=None):
    with zipfile.ZipFile(path, "w") as jar:
        for platform in platforms:
            name = f"io/github/kclejeune/sparkles/native/{platform}/{pub.JVM[platform]}"
            jar.writestr(name, data)
            jar.writestr(name + ".sha256", checksum or hashlib.sha256(data).hexdigest())


class Packages(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.summary = self.root / "summary.md"
        self.enterContext(patch.dict(os.environ, GITHUB_STEP_SUMMARY=str(self.summary)))
        self.source = self.root / "candidates"
        self.build = self.source / "build"
        self.build.mkdir(parents=True)
        self.dist = self.root / "dist"

    def collect(self, registry):
        pub.collect(registry, self.source, self.dist, VERSION)
        pub.check_manifest(self.dist)

    def python(self, version=VERSION):
        py_version = pub.pypi_version(version)
        for os_tag in (
            "win_arm64",
            "win_amd64",
            "macosx_11_0_arm64",
            "manylinux_2_28_x86_64",
            "manylinux_2_28_aarch64",
            "musllinux_1_2_x86_64",
            "musllinux_1_2_aarch64",
        ):
            wheel = self.build / f"sparkles_db-{py_version}-cp310-abi3-{os_tag}.whl"
            with zipfile.ZipFile(wheel, "w") as z:
                z.writestr(
                    f"sparkles_db-{py_version}.dist-info/METADATA", f"Name: sparkles-db\nVersion: {py_version}\n"
                )
                for entry in ("py.typed", "_sparkles.pyi", "aio.pyi"):
                    z.writestr("sparkles/" + entry, b"stub")
                ext = ".pyd" if os_tag.startswith("win_") else ".abi3.so"
                z.writestr("sparkles/_sparkles" + ext, b"native")
        tar(
            self.build / f"sparkles_db-{py_version}.tar.gz",
            {
                f"sparkles_db-{py_version}/" + path: b"source"
                for path in (
                    "sparkles-py/Cargo.toml",
                    "sparkles-py/Cargo.lock",
                    "python/sparkles/aio.pyi",
                    "vendor/spargebra/Cargo.toml",
                    "vendor/oxrdfxml/Cargo.toml",
                )
            }
            | {f"sparkles_db-{py_version}/PKG-INFO": f"Name: sparkles-db\nVersion: {py_version}\n".encode()},
        )

    def test_python_matrix_duplicates_and_manifest(self):
        self.python()
        path = next(self.build.glob("*arm64.whl"))
        data = path.read_bytes()
        path.unlink()
        with self.assertRaisesRegex(ValueError, "incomplete"):
            self.collect("pypi")
        path.write_bytes(data)
        other = self.source / "second"
        other.mkdir()
        (other / path.name).write_bytes(data)
        with self.assertRaisesRegex(ValueError, "duplicate"):
            self.collect("pypi")
        (other / path.name).unlink()
        self.collect("pypi")
        (self.dist / "extra.whl").touch()
        with self.assertRaisesRegex(ValueError, "manifest"):
            pub.check_manifest(self.dist)

    def test_macos_releases_require_apple_silicon(self):
        self.python()
        wheel = next(self.build.glob("*macosx*.whl"))
        wheel.rename(wheel.with_name(wheel.name.replace("arm64", "x86_64")))
        with self.assertRaisesRegex(ValueError, "unexpected wheel platform"):
            self.collect("pypi")
        self.assertEqual([p for p in pub.PLATFORMS if p.startswith("darwin-")], ["darwin-arm64"])
        self.assertEqual([p for p in pub.JVM if p.startswith("macos-")], ["macos-aarch64"])

    def test_source_metadata_rejects_a_relabelled_version(self):
        path = self.build / f"sparkles_db-{PYPI_VERSION}.tar.gz"
        tar(path, {f"sparkles_db-{PYPI_VERSION}/PKG-INFO": b"Name: sparkles-db\nVersion: 99.0.1\n"})
        with self.assertRaisesRegex(ValueError, "metadata"):
            self.collect("pypi")

    def test_pypi_version_maps_rc_to_pep440(self):
        self.assertEqual(pub.pypi_version("0.1.0"), "0.1.0")
        self.assertEqual(pub.pypi_version("0.1.0-rc.1"), "0.1.0rc1")
        self.assertEqual(pub.pypi_version("0.1.0-rc.12"), "0.1.0rc12")
        self.python("0.1.0-rc.1")
        pub.collect("pypi", self.source, self.dist, "0.1.0-rc.1")
        pub.check_manifest(self.dist)
        with patch.object(pub, "remote", return_value=None) as remote:
            pending = pub.missing("pypi", self.dist, "0.1.0-rc.1")
        self.assertEqual(len(pending), 8)
        remote.assert_called_once_with("https://pypi.org/pypi/sparkles-db/0.1.0rc1/json")

    def test_python_resume_and_conflict(self):
        self.python()
        self.collect("pypi")
        wheel = next(self.dist.glob("*.whl"))
        entry = {
            "filename": wheel.name,
            "digests": {"sha256": pub.digest(wheel).hexdigest()},
            "yanked": False,
        }
        with patch.object(pub, "remote", return_value={"urls": [entry]}):
            pending = pub.missing("pypi", self.dist, VERSION)
            self.assertEqual(len(pending), 7)
            self.assertNotIn(wheel, pending)
            for change in (
                {"yanked": True},
                {"yanked": False, "digests": {"sha256": "wrong"}},
                {"filename": "unknown"},
            ):
                entry.update(change)
                with self.assertRaisesRegex(ValueError, "conflict"):
                    pub.missing("pypi", self.dist, VERSION)

    def pypi_release(self):
        self.python()
        self.collect("pypi")
        return [
            {"filename": path.name, "digests": {"sha256": pub.digest(path).hexdigest()}, "yanked": False}
            for path in self.dist.iterdir() if path.name != "SHA256SUMS"
        ]

    def test_pypi_verify_waits_for_every_wheel_and_sdist_on_simple(self):
        entries = self.pypi_release()
        wheel = next(self.dist.glob("*.whl")).name
        sdist = next(self.dist.glob("*.tar.gz")).name
        omissions = iter([wheel, sdist, None])

        def registry(request, *, timeout):
            if request == f"https://pypi.org/pypi/sparkles-db/{PYPI_VERSION}/json":
                return io.BytesIO(json.dumps({"urls": entries}).encode())
            self.assertEqual(request.full_url, "https://pypi.org/simple/sparkles-db/")
            self.assertEqual(request.get_header("Accept"), "application/vnd.pypi.simple.v1+json")
            omitted = next(omissions)
            files = [{"filename": e["filename"]} for e in entries if e["filename"] != omitted]
            files.append({"filename": "sparkles_db-0.0.0.tar.gz", "yanked": True})
            return io.BytesIO(json.dumps({"files": files}).encode())

        with (
            contextlib.chdir(self.root),
            patch.dict(os.environ, GITHUB_REF_NAME="v" + VERSION),
            patch.object(sys, "argv", ["package_publish.py", "pypi", "verify"]),
            patch.object(pub, "check_tag"),
            patch.object(pub, "urlopen", side_effect=registry),
            patch.object(pub.time, "sleep") as sleep,
        ):
            pub.main()
        self.assertEqual(sleep.call_count, 2)
        self.assertEqual(list(omissions), [])

    def test_pypi_verify_rejects_simple_conflicts_immediately(self):
        entries = self.pypi_release()
        files = [{"filename": e["filename"], "hashes": e["digests"]} for e in entries]
        for change in ({"yanked": True}, {"yanked": "withdrawn"}, {"hashes": {"sha256": "0" * 64}}):
            index = {"files": [files[0] | change, *files[1:]]}
            with (
                self.subTest(change=change),
                patch.object(pub, "remote", side_effect=[{"urls": entries}, index]),
                patch.object(pub.time, "sleep") as sleep,
            ):
                with self.assertRaisesRegex(ValueError, "Simple") as error:
                    pub.verify("pypi", self.dist, VERSION)
                self.assertIn(files[0]["filename"], str(error.exception))
                sleep.assert_not_called()

    def test_pypi_verify_recovers_from_transient_release_and_simple_errors(self):
        entries = self.pypi_release()
        release = json.dumps({"urls": entries}).encode()
        index = {"files": [{"filename": e["filename"], "hashes": e["digests"]} for e in entries]}
        truncated = io.BytesIO()
        responses = [
            URLError("unreachable"),
            ConnectionResetError(),
            io.BytesIO(release), HTTPError("url", 503, "unavailable", {}, None),
            io.BytesIO(release), TimeoutError(),
            io.BytesIO(release), RemoteDisconnected(),
            io.BytesIO(release), truncated,
            io.BytesIO(release), io.BytesIO(json.dumps(index).encode()),
        ]
        with (
            patch.object(truncated, "read", side_effect=IncompleteRead(b'{"files":')),
            patch.object(pub, "urlopen", side_effect=responses) as remote,
            patch.object(pub.time, "sleep") as sleep,
        ):
            pub.verify("pypi", self.dist, VERSION)
        self.assertEqual(remote.call_count, len(responses))
        self.assertEqual(sleep.call_count, 6)

    def test_pypi_verify_bounds_transient_retries_and_fails_fast_on_forbidden(self):
        self.pypi_release()
        for error, attempts in (
            (HTTPError("url", 502, "error", {}, None), 13),
            (HTTPError("url", 403, "error", {}, None), 1),
            (ConnectionResetError(), 13),
            (RemoteDisconnected(), 13),
            (IncompleteRead(b"{"), 13),
        ):
            with (
                self.subTest(error=error),
                patch.object(pub, "urlopen", side_effect=error) as remote,
                patch.object(pub.time, "sleep") as sleep,
            ):
                with self.assertRaises(type(error)) as raised:
                    pub.verify("pypi", self.dist, VERSION)
                self.assertIs(raised.exception, error)
                self.assertEqual(remote.call_count, attempts)
                self.assertEqual(sleep.call_count, attempts - 1)

    def test_pypi_verify_fails_if_simple_keeps_returning_404(self):
        entries = self.pypi_release()
        with (
            patch.object(pub, "remote", side_effect=[{"urls": entries}, None] * 13),
            patch.object(pub.time, "sleep") as sleep,
            self.assertRaisesRegex(ValueError, "missing packages"),
        ):
            pub.verify("pypi", self.dist, VERSION)
        self.assertEqual(sleep.call_count, 12)

    def test_pypi_publish_does_not_retry_or_treat_transient_errors_as_absence(self):
        self.pypi_release()
        for error in (
            HTTPError("url", 503, "unavailable", {}, None),
            URLError("unreachable"),
            TimeoutError(),
            ConnectionResetError(),
            RemoteDisconnected(),
            IncompleteRead(b"{"),
        ):
            with (
                self.subTest(error=error),
                patch.object(pub, "urlopen", side_effect=error) as remote,
                patch.object(pub.time, "sleep") as sleep,
            ):
                with self.assertRaises(type(error)):
                    pub.missing("pypi", self.dist, VERSION)
                remote.assert_called_once()
                sleep.assert_not_called()

    def test_pypi_publish_skips_uploaded_files_without_checking_simple(self):
        entries = self.pypi_release()
        with patch.object(pub, "remote", return_value={"urls": entries}) as remote:
            self.assertEqual(pub.missing("pypi", self.dist, VERSION), [])
        remote.assert_called_once_with(f"https://pypi.org/pypi/sparkles-db/{PYPI_VERSION}/json")

    def npm(self, version=VERSION, *, out=None, js=b"js"):
        for name in pub.NPM:
            pkg = name.split("/")[1]
            directory = "engine/npm/" + pkg[7:] if pkg.startswith("engine-") else pkg
            manifest = (ROOT / "js" / directory / "package.json").read_text()
            data = json.loads(manifest)
            data["version"] = version
            manifest = json.dumps(data).replace("workspace:*", version)
            files = {"package/package.json": manifest.encode()}
            if pkg.startswith("engine-"):
                files["package/" + data["main"]] = b"native"
            else:
                files.update({"package/dist/index.js": js, "package/dist/index.d.ts": b"types"})
            tar((out or self.build) / f"sparkles-db-{pkg}-{version}.tgz", files)

    def test_npm_identical_rerun_contributes_one_checksum(self):
        self.npm()
        retry = self.source / "retry"
        retry.mkdir()
        engine = self.build / f"sparkles-db-engine-{VERSION}.tgz"
        (retry / engine.name).write_bytes(engine.read_bytes())
        self.collect("npm")
        checksums = (self.dist / "SHA256SUMS").read_text().splitlines()
        self.assertEqual(len(checksums), len(pub.NPM))
        self.assertEqual(checksums.count(f"{pub.digest(engine).hexdigest()}  {engine.name}"), 1)

    def test_npm_rejects_conflicting_rerun(self):
        self.npm()
        retry = self.source / "retry"
        retry.mkdir()
        self.npm(out=retry, js=b"changed")
        with self.assertRaisesRegex(ValueError, "duplicate @sparkles-db/"):
            self.collect("npm")
        self.assertFalse(self.dist.exists())

    def test_npm_rejects_another_version_on_rerun(self):
        self.npm()
        self.npm(version="99.0.1")
        with self.assertRaisesRegex(ValueError, "wrong npm package"):
            self.collect("npm")

    def test_npm_missing_target_and_empty_addon(self):
        self.npm()
        path = next(self.build.glob("*win32-arm64*"))
        path.unlink()
        with self.assertRaisesRegex(ValueError, "incomplete"):
            self.collect("npm")
        manifest = ROOT / "js/engine/npm/win32-arm64-msvc/package.json"
        tar(
            path,
            {"package/package.json": manifest.read_bytes(), "package/sparkles.win32-arm64-msvc.node": b""},
        )
        with self.assertRaisesRegex(ValueError, "missing addon"):
            self.collect("npm")

    def test_npm_resume_native_first_and_verify_integrity(self):
        self.npm()
        self.collect("npm")
        with patch.object(pub, "remote", return_value=None):
            pending = pub.missing("npm", self.dist, VERSION)
        self.assertEqual(len(pending), 10)
        self.assertTrue(all("engine-" in p.name for p in pending[:7]))
        self.assertIn("common-", pending[7].name)
        value = "sha512-" + base64.b64encode(pub.digest(pending[0], "sha512").digest()).decode()
        with patch.object(pub, "remote", side_effect=[{"dist": {"integrity": value}}] + [None] * 9):
            self.assertEqual(pub.missing("npm", self.dist, VERSION), pending[1:])
        with patch.object(pub, "remote", return_value={"dist": {"integrity": "wrong"}}):
            with self.assertRaisesRegex(ValueError, "conflict"):
                pub.missing("npm", self.dist, VERSION)

    def maven(self):
        for relative in pub.jvm_paths(VERSION):
            path = self.source / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"artifact")
            if path.name == f"sparkles-jena-{VERSION}.jar":
                native_jar(path, [])
            if path.name in (f"sparkles-jena-natives-{VERSION}.jar", f"sparkles-jena-all-{VERSION}.jar"):
                native_jar(path, pub.JVM)
            for platform in pub.JVM:
                if path.name.endswith(f"-{platform}.jar"):
                    native_jar(path, [platform])

    def test_npm_publish_resolves_relative_dist_tarballs(self):
        self.npm()
        self.collect("npm")
        with (
            contextlib.chdir(self.root),
            patch.object(pub, "remote", return_value=None),
            patch.object(pub.subprocess, "run") as run,
        ):
            pending = pub.missing("npm", Path("dist"), VERSION)
            self.assertEqual(len(pending), len(pub.NPM))
            pub.publish_npm(pending, VERSION)
            for call, path in zip(run.call_args_list, pending, strict=True):
                self.assertEqual(call.args[0][:3], ["npm", "publish", str(path.resolve())])

    def test_npm_backfill_preserves_latest_and_uses_provenance(self):
        for candidate, expected in (("0.1.0", ["latest", "release-0.1.0"]), ("0.1.0-rc.1", ["release-0.1.0-rc.1", "release-0.1.0-rc.1"])):
            with self.subTest(version=candidate):
                for existing in self.build.glob("*.tgz"):
                    existing.unlink()
                self.npm(candidate)
                paths = sorted(self.build.glob("*.tgz"))[:2]
                with patch.object(pub.subprocess, "run") as run:
                    with patch.object(pub, "remote", side_effect=[None, {"version": "bad"}]):
                        with self.assertRaisesRegex(ValueError, "latest"):
                            pub.publish_npm(paths, candidate)
                        run.assert_not_called()
                    with patch.object(pub, "remote", side_effect=[None, {"version": "999.0.0"}]):
                        pub.publish_npm(paths, candidate)
                    for call, tag in zip(run.call_args_list, expected, strict=True):
                        args = call.args[0]
                        self.assertEqual(args[args.index("--tag") + 1], tag)
                        self.assertIn("--provenance", args)
                        self.assertIn("--ignore-scripts", args)

    def test_npm_latest_accepts_prereleases_and_preserves_newer_stable(self):
        for candidate, latest, expected in (
            ("0.1.0", "0.1.0-rc.4", "latest"),
            ("0.1.0", "0.1.0-beta-2.0+build.03", "latest"),
            ("0.1.1", "0.2.0", "release-0.1.1"),
            ("0.1.1", "0.2.0+build.03", "release-0.1.1"),
        ):
            with (
                self.subTest(latest=latest),
                patch.object(pub, "remote", return_value={"version": latest}),
                patch.object(pub.subprocess, "run") as run,
            ):
                self.npm(candidate)
                pub.publish_npm([self.build / f"sparkles-db-common-{candidate}.tgz"], candidate)
                run.assert_called_once()
                args = run.call_args.args[0]
                self.assertEqual(args[args.index("--tag") + 1], expected)

    def test_npm_rejects_malformed_latest_before_publishing(self):
        self.npm("0.1.0")
        paths = sorted(self.build.glob("*.tgz"))[:2]
        for latest in ("bad", "01.0.0", "0.1.0-", "0.1.0-rc.04", "0.1.0-rc..4", "0.1.0+"):
            with (
                self.subTest(latest=latest),
                patch.object(pub, "remote", side_effect=[None, {"version": latest}]),
                patch.object(pub.subprocess, "run") as run,
            ):
                with self.assertRaisesRegex(ValueError, "unexpected npm latest version"):
                    pub.publish_npm(paths, "0.1.0")
                run.assert_not_called()

    def test_maven_checks_each_classifier_against_bundle(self):
        self.maven()
        jar = next(self.source.rglob("*-windows-aarch64.jar"))
        for kwargs, message in [({"checksum": "wrong"}, "checksum"), ({"data": b"other"}, "inconsistent")]:
            native_jar(jar, ["windows-aarch64"], **kwargs)
            with self.assertRaisesRegex(ValueError, message):
                self.collect("maven")
        jar.unlink()
        with self.assertRaises(FileNotFoundError):
            self.collect("maven")

    def test_maven_rejects_duplicate_native_entries_even_when_last_copy_is_valid(self):
        platform = "linux-x86_64"
        name = f"io/github/kclejeune/sparkles/native/{platform}/{pub.JVM[platform]}"
        for duplicate in (name, name + ".sha256"):
            with self.subTest(duplicate=duplicate):
                path = self.build / "duplicate.jar"
                with self.assertWarnsRegex(UserWarning, "Duplicate name"), zipfile.ZipFile(path, "w") as jar:
                    jar.writestr(duplicate, b"bad")
                    jar.writestr(name, b"native")
                    jar.writestr(name + ".sha256", hashlib.sha256(b"native").hexdigest())
                with self.assertRaisesRegex(ValueError, "native"):
                    pub.check_jar(path, [platform])

    def test_maven_rejects_orphan_and_misplaced_native_resources(self):
        root = "io/github/kclejeune/sparkles/native/"
        for artifact, extra in (
            (f"sparkles-jena-natives-{VERSION}-linux-x86_64.jar", root + "linux-x86_64/other.sha256"),
            (f"sparkles-jena-natives-{VERSION}.jar", root + "macos-x86_64/libsparkles_ffi.dylib.sha256"),
            (f"sparkles-jena-all-{VERSION}.jar", "copied/libsparkles_ffi.so"),
            (f"sparkles-jena-all-{VERSION}.jar", "copied/libsparkles_ffi.dylib.sha256"),
            (f"sparkles-jena-{VERSION}.jar", "copied/sparkles_ffi.dll"),
        ):
            with self.subTest(extra=extra):
                self.maven()
                self.dist = self.root / extra.replace("/", "_")
                with zipfile.ZipFile(next(self.source.rglob(artifact)), "a") as jar:
                    jar.writestr(extra, b"extra")
                with self.assertRaisesRegex(ValueError, "native"):
                    self.collect("maven")
                self.assertFalse(self.dist.exists())

    def test_maven_bundle_allows_jna_and_directory_entries(self):
        self.maven()
        with zipfile.ZipFile(next(self.source.rglob(f"sparkles-jena-all-{VERSION}.jar")), "a") as jar:
            jar.writestr("io/github/kclejeune/sparkles/native/linux-x86_64/", b"")
            jar.writestr("com/sun/jna/linux-x86-64/libjnidispatch.so", b"jna")
        self.collect("maven")

    def test_maven_partial_release_blocks_redeployment(self):
        self.maven()
        self.collect("maven")
        hashes = [pub.digest(self.dist / Path(p).name).hexdigest() for p in pub.jvm_paths(VERSION)]
        self.assertEqual(len(hashes), 19)
        with patch.object(pub, "remote", side_effect=hashes):
            self.assertEqual(pub.missing("maven", self.dist, VERSION), [])
        with patch.object(pub, "remote", side_effect=[None, *hashes[1:]]):
            with self.assertRaisesRegex(ValueError, "partial"):
                pub.missing("maven", self.dist, VERSION)
        with patch.object(pub, "remote", return_value="conflict"):
            with self.assertRaisesRegex(ValueError, "conflict"):
                pub.missing("maven", self.dist, VERSION)

    def test_maven_resume_requires_correct_deployment_and_validated_state(self):
        self.maven()
        self.collect("maven")
        deployment = "deadbeef-1234-5678-90ab-123456789abc"
        receipt = self.root / "receipts/central-deployment-1/deployment.txt"
        receipt.parent.mkdir(parents=True)
        receipt.write_text(deployment)
        name = f"sparkles-{VERSION}-{pub.digest(self.dist / 'SHA256SUMS').hexdigest()}"
        state = {"deploymentId": deployment, "deploymentName": name, "deploymentState": "VALIDATED"}
        with (
            contextlib.chdir(self.root),
            patch.dict(os.environ, MAVEN_USERNAME="user", MAVEN_PASSWORD="password", MAVEN_DEPLOYMENT_ID="",
                       GITHUB_REF_NAME="v" + VERSION, GITHUB_RUN_ATTEMPT="1", MAVEN_CONFIRMED_ABSENT=""),
            patch.object(pub.subprocess, "check_output") as portal,
            patch.object(pub, "central_bundle") as bundle,
            contextlib.redirect_stdout(io.StringIO()),
        ):
            for changes in ({}, {"deploymentName": "other"}, {"deploymentState": "FAILED"}):
                portal.return_value = json.dumps(state | changes).encode()
                with self.assertRaises(ValueError) if changes else contextlib.nullcontext():
                    pub.stage_maven(self.dist, VERSION)
                self.assertNotIn("password", str(portal.call_args.args))
                self.assertIn("status?id=", portal.call_args.args[0][-1])
            bundle.assert_not_called()

    def test_uncertain_upload_is_not_automatically_repeated(self):
        self.maven()
        self.collect("maven")
        with (
            contextlib.chdir(self.root),
            patch.dict(os.environ, MAVEN_USERNAME="user", MAVEN_PASSWORD="password", MAVEN_DEPLOYMENT_ID="",
                       GITHUB_REF_NAME="v" + VERSION, GITHUB_RUN_ATTEMPT="1", MAVEN_CONFIRMED_ABSENT=""),
            patch.object(pub.subprocess, "check_output", side_effect=TimeoutError) as portal,
            patch.object(pub, "central_bundle"),
        ):
            with self.assertRaises(TimeoutError):
                pub.stage_maven(self.dist, VERSION)
            receipt = Path("receipts/central-deployment-1")
            receipt.mkdir(parents=True)
            Path("deployment.txt").rename(receipt / "deployment.txt")
            with self.assertRaisesRegex(ValueError, "uncertain"):
                pub.stage_maven(self.dist, VERSION)
            portal.assert_called_once()
            self.assertIn("publishingType=USER_MANAGED", portal.call_args.args[0][-1])

    def test_signing_covers_the_complete_portal_bundle(self):
        self.maven()
        self.collect("maven")

        def sign(cmd, **kwargs):
            if "--output" in cmd:
                Path(cmd[cmd.index("--output") + 1]).write_bytes(b"signature")
                self.assertEqual(kwargs["input"], b"passphrase")
                self.assertNotIn("passphrase", cmd)

        bundle = self.root / "bundle.zip"
        with (
            patch.dict(os.environ, MAVEN_SIGNING_KEY="dummy", MAVEN_SIGNING_PASSWORD="passphrase"),
            patch.object(pub.subprocess, "run", side_effect=sign),
        ):
            plan = pub.central_plan(self.dist, VERSION)
            self.assertEqual(list(plan.values()), [list(pub.jvm_paths(VERSION))])
            files = next(iter(plan.values()))
            pub.central_bundle(self.dist, files, bundle)
            tight = self.root / "tight.zip"
            with patch.object(pub, "CENTRAL_LIMIT", pub.central_size(self.dist, files) + 1):
                self.assertEqual(pub.central_plan(self.dist, VERSION), plan)
                pub.central_bundle(self.dist, files, tight)
        with zipfile.ZipFile(bundle) as archive, zipfile.ZipFile(tight) as stored:
            self.assertLess(bundle.stat().st_size, tight.stat().st_size)
            self.assertEqual(archive.namelist(), stored.namelist())
            for relative in pub.jvm_paths(VERSION):
                data = (self.dist / Path(relative).name).read_bytes()
                self.assertEqual(archive.getinfo(relative).compress_type, zipfile.ZIP_DEFLATED)
                self.assertEqual(stored.getinfo(relative).compress_type, zipfile.ZIP_STORED)
                self.assertEqual(stored.read(relative), data)
                self.assertEqual(archive.read(relative), data)
                self.assertEqual(archive.read(relative + ".asc"), b"signature")
                for algo in ("md5", "sha1", "sha256", "sha512"):
                    self.assertEqual(
                        archive.read(relative + "." + algo).decode(), hashlib.new(algo, data).hexdigest()
                    )

    def test_maven_collect_plans_split_without_credentials_or_uploads(self):
        self.maven()
        with (
            contextlib.chdir(self.root),
            contextlib.redirect_stdout(io.StringIO()) as output,
            patch.dict(os.environ, {}, clear=True),
            patch.object(sys, "argv", ["package_publish.py", "maven", "collect"]),
            patch.object(pub, "CENTRAL_LIMIT", 155_000),
            patch.object(pub.subprocess, "check_output") as portal,
            patch.object(pub.subprocess, "run") as gpg,
        ):
            pub.main()
            portal.assert_not_called()
            gpg.assert_not_called()
        name = f"sparkles-{VERSION}-{pub.digest(self.dist / 'SHA256SUMS').hexdigest()}"
        self.assertIn(name + "-1-of-2 for sparkles-jena, sparkles-jena-natives", output.getvalue())
        self.assertIn(name + "-2-of-2 for sparkles-jena-all", output.getvalue())

    def split_maven(self):
        self.maven()
        self.collect("maven")
        self.enterContext(contextlib.chdir(self.root))
        self.enterContext(contextlib.redirect_stdout(io.StringIO()))
        self.enterContext(patch.dict(
            os.environ, MAVEN_USERNAME="user", MAVEN_PASSWORD="password",
            MAVEN_SIGNING_KEY="dummy", MAVEN_SIGNING_PASSWORD="passphrase",
            MAVEN_DEPLOYMENT_ID="", MAVEN_CONFIRMED_ABSENT="",
            GITHUB_REF_NAME="v" + VERSION, GITHUB_RUN_ID="123", GITHUB_RUN_ATTEMPT="1",
        ))
        self.enterContext(patch.object(pub, "CENTRAL_LIMIT", 155_000))
        names = list(pub.central_plan(self.dist, VERSION))
        self.assertEqual(len(names), 2)
        ids = [f"deadbeef-1234-5678-90ab-123456789ab{i}" for i in range(2)]

        def status(i, state="VALIDATED"):
            return json.dumps({
                "deploymentId": ids[i], "deploymentName": names[i], "deploymentState": state,
            }).encode()

        return names, ids, status

    def test_split_maven_stages_complete_coordinates_and_polls_every_id(self):
        names, ids, status = self.split_maven()
        contents = []

        def sign(cmd, **kwargs):
            if "--output" in cmd:
                Path(cmd[cmd.index("--output") + 1]).write_bytes(b"signature")

        responses = iter([(0, "VALIDATING"), (1, "PENDING"), (0, "VALIDATED"), (1, "VALIDATED")])

        def portal(cmd, **kwargs):
            if "--form" in cmd:
                i = len(contents)
                self.assertEqual(cmd[-1], pub.PORTAL + "upload?publishingType=USER_MANAGED&name=" + names[i])
                bundle = Path(cmd[cmd.index("--form") + 1].removeprefix("bundle=@"))
                self.assertLess(bundle.stat().st_size, pub.CENTRAL_LIMIT)
                with zipfile.ZipFile(bundle) as archive:
                    self.assertIsNone(archive.testzip())
                    contents.append(archive.namelist())
                return ids[i].encode()
            i, state = next(responses)
            self.assertEqual(cmd[-1], pub.PORTAL + "status?id=" + ids[i])
            return status(i, state)

        with (
            patch.object(pub.subprocess, "run", side_effect=sign),
            patch.object(pub.subprocess, "check_output", side_effect=portal),
            patch.object(pub.time, "sleep") as sleep,
            patch.object(pub, "remote", return_value=None),
            patch.object(pub, "check_tag"),
            patch.object(sys, "argv", ["package_publish.py", "maven", "publish"]),
        ):
            pub.main()
        sleep.assert_called_once_with(15)
        self.assertIsNone(next(responses, None))
        self.assertEqual(Path("deployment.txt").read_text().splitlines(), ids)
        summary = self.summary.read_text()
        self.assertIn("| Deployment | Deployment ID | Validation status |", summary)
        for name, deployment in zip(names, ids):
            self.assertIn(f"| `{name}` | `{deployment}` | VALIDATED |", summary)
        self.assertNotIn("VALIDATING", summary)
        self.assertEqual(len(contents), 2)
        self.assertTrue({Path(f).parent for f in contents[0]}.isdisjoint(Path(f).parent for f in contents[1]))
        self.assertCountEqual(contents[0] + contents[1], [
            f + suffix for f in pub.jvm_paths(VERSION)
            for suffix in ("", ".asc", ".md5", ".sha1", ".sha256", ".sha512")
        ])

    def test_split_maven_checks_all_sizes_before_upload(self):
        self.split_maven()
        with patch.object(pub.subprocess, "check_output") as portal:
            jar = self.dist / f"sparkles-jena-all-{VERSION}.jar"
            data = jar.read_bytes()
            jar.write_bytes(b"x" * pub.CENTRAL_LIMIT)
            with self.assertRaisesRegex(ValueError, "sparkles-jena-all/.*limit 155000"):
                pub.stage_maven(self.dist, VERSION)
            jar.write_bytes(data)

            def sign(cmd, **kwargs):
                if "--output" in cmd:
                    signature = Path(cmd[cmd.index("--output") + 1])
                    signature.write_bytes(b"x" * (pub.CENTRAL_LIMIT if "jena-all" in signature.name else 1))

            with patch.object(pub.subprocess, "run", side_effect=sign):
                with self.assertRaisesRegex(ValueError, "central-2.zip exceeds"):
                    pub.stage_maven(self.dist, VERSION)
            portal.assert_not_called()

    def test_split_maven_lost_second_response_preserves_first_id(self):
        names, ids, status = self.split_maven()
        with (
            patch.object(pub, "central_bundle") as bundle,
            patch.object(pub.subprocess, "check_output") as portal,
        ):
            portal.side_effect = [ids[0].encode(), TimeoutError]
            with self.assertRaises(TimeoutError):
                pub.stage_maven(self.dist, VERSION)
            receipt = Path("receipts/central-deployment-1/deployment.txt")
            receipt.parent.mkdir(parents=True)
            Path("deployment.txt").rename(receipt)
            self.assertEqual(receipt.read_text().splitlines(), [ids[0], "unconfirmed"])
            summary = self.summary.read_text()
            self.assertIn(f"| `{names[0]}` | `{ids[0]}` | Unknown |", summary)
            self.assertIn(f"| `{names[1]}` | `unconfirmed` | Unknown |", summary)
            bundle.reset_mock()
            os.environ["GITHUB_RUN_ATTEMPT"] = "2"
            portal.side_effect = [status(0)]
            with self.assertRaisesRegex(ValueError, "uncertain"):
                pub.stage_maven(self.dist, VERSION)
            bundle.assert_not_called()

            with patch.dict(os.environ, MAVEN_DEPLOYMENT_ID=",".join(reversed(ids))):
                portal.side_effect = [status(0, "PUBLISHED"), status(1, "PUBLISHING")]
                pub.stage_maven(self.dist, VERSION)
                bundle.assert_not_called()
                self.assertCountEqual(Path("deployment.txt").read_text().splitlines(), ids)

            os.environ["MAVEN_CONFIRMED_ABSENT"] = "123/2"
            portal.side_effect = [status(0), ids[1].encode(), status(1)]
            pub.stage_maven(self.dist, VERSION)
            bundle.assert_called_once()
            self.assertEqual(bundle.call_args.args[1], pub.central_plan(self.dist, VERSION)[names[1]])
            self.assertEqual(Path("deployment.txt").read_text().splitlines(), ids)

    def test_split_maven_dropped_deployment_requires_confirmed_empty_override(self):
        names, ids, status = self.split_maven()
        dropped = "deadbeef-1234-5678-90ab-123456789abc"
        receipt = Path("receipts/central-deployment-1/deployment.txt")
        receipt.parent.mkdir(parents=True)
        receipt.write_text(f"{dropped}\nunconfirmed\n")
        os.environ["GITHUB_RUN_ATTEMPT"] = "2"
        with (
            patch.object(pub, "central_bundle") as bundle,
            patch.object(pub.subprocess, "check_output") as portal,
        ):
            portal.return_value = status(0, "FAILED").replace(ids[0].encode(), dropped.encode())
            with self.assertRaisesRegex(ValueError, "rejected"):
                pub.stage_maven(self.dist, VERSION)
            self.assertIn("status?id=" + dropped, portal.call_args.args[0][-1])
            self.assertIn(f"| `{names[0]}` | `{dropped}` | FAILED |", self.summary.read_text())

            # After dropping the failed deployment, neither part exists in the Portal.
            portal.reset_mock()
            os.environ["MAVEN_DEPLOYMENT_ID"] = "none"
            for attempt, confirmation in (("3", ""), ("3", "123/2"), ("3", "456/3"), ("1", "")):
                with patch.dict(os.environ, GITHUB_RUN_ATTEMPT=attempt, MAVEN_CONFIRMED_ABSENT=confirmation):
                    with self.assertRaisesRegex(ValueError, "uncertain"):
                        pub.stage_maven(self.dist, VERSION)
            portal.assert_not_called()
            bundle.assert_not_called()

            portal.side_effect = [ids[0].encode(), ids[1].encode(), status(0), status(1)]
            with patch.dict(os.environ, GITHUB_RUN_ATTEMPT="3", MAVEN_CONFIRMED_ABSENT="123/3"):
                pub.stage_maven(self.dist, VERSION)
            self.assertEqual(bundle.call_count, 2)
            self.assertNotIn(dropped, str(portal.call_args_list))
            self.assertEqual(Path("deployment.txt").read_text().splitlines(), ids)

    def test_split_maven_rejects_conflicting_or_failed_deployments(self):
        names, ids, status = self.split_maven()
        os.environ["MAVEN_DEPLOYMENT_ID"] = ",".join(ids)
        with (
            patch.object(pub, "central_bundle") as bundle,
            patch.object(pub.subprocess, "check_output") as portal,
        ):
            for response, error in (
                (status(1).replace(names[1].encode(), names[0].encode()), "ambiguous"),
                (status(0), "different"),
                (status(1, "FAILED"), "rejected"),
            ):
                portal.side_effect = [status(0), response]
                with self.assertRaisesRegex(ValueError, error):
                    pub.stage_maven(self.dist, VERSION)
            bundle.assert_not_called()

    def test_only_definite_absence_allows_upload(self):
        for code in (404, 403, 500):
            with patch.object(pub, "urlopen", side_effect=HTTPError("url", code, "error", {}, None)):
                if code == 404:
                    self.assertIsNone(pub.remote("url"))
                else:
                    with self.assertRaises(HTTPError):
                        pub.remote("url")
        with patch.object(pub, "urlopen", return_value=io.BytesIO(b"null")), self.assertRaises(ValueError):
            pub.remote("url")

    def test_retry_tag_requires_canonical_release_commit(self):
        pub.versions(ROOT, VERSION)
        with (
            patch.object(pub, "release_notes") as notes,
            patch.dict(os.environ, GITHUB_SHA="abc"),
            patch.object(pub.subprocess, "check_output", return_value="abc\n") as git,
        ):
            self.assertEqual(pub.check_tag("maven", "jvm-v" + VERSION), VERSION)
            notes.assert_called_with(ROOT, "v" + VERSION)
            git.return_value = "different"
            with self.assertRaisesRegex(ValueError, "differs"):
                pub.check_tag("maven", "jvm-v" + VERSION)
        for registry, prefix in (("npm", "node-"), ("pypi", "py-")):
            self.assertEqual(pub.check_tag(registry, "v" + VERSION), VERSION)
            with self.assertRaises(ValueError):
                pub.check_tag(registry, prefix + "v" + VERSION)

    def test_binding_retry_and_missing_receipts_require_portal_decision(self):
        self.maven()
        self.collect("maven")
        deployment = "deadbeef-1234-5678-90ab-123456789abc"
        name = f"sparkles-{VERSION}-{pub.digest(self.dist / 'SHA256SUMS').hexdigest()}"
        status = json.dumps({"deploymentId": deployment, "deploymentName": name,
                             "deploymentState": "VALIDATED"}).encode()
        with (
            contextlib.chdir(self.root),
            patch.dict(os.environ, MAVEN_USERNAME="user", MAVEN_PASSWORD="password",
                       MAVEN_DEPLOYMENT_ID="", MAVEN_CONFIRMED_ABSENT="123/1",
                       GITHUB_REF_NAME="jvm-v" + VERSION, GITHUB_RUN_ID="456", GITHUB_RUN_ATTEMPT="1"),
            patch.object(pub.subprocess, "check_output") as portal,
            patch.object(pub, "central_bundle") as bundle,
            contextlib.redirect_stdout(io.StringIO()),
        ):
            with self.assertRaisesRegex(ValueError, "Portal"):
                pub.stage_maven(self.dist, VERSION)
            with patch.dict(os.environ, GITHUB_REF_NAME="v" + VERSION, GITHUB_RUN_ATTEMPT="2"):
                with self.assertRaisesRegex(ValueError, "Portal"):
                    pub.stage_maven(self.dist, VERSION)
            bundle.assert_not_called()
            portal.assert_not_called()
            portal.side_effect = [status, deployment.encode(), status]
            with patch.dict(os.environ, MAVEN_DEPLOYMENT_ID=deployment):
                pub.stage_maven(self.dist, VERSION)
            bundle.assert_not_called()
            self.assertIn("status?id=", portal.call_args.args[0][-1])
            receipt = Path("receipts/central-deployment-1")
            receipt.mkdir(parents=True)
            (receipt / "deployment.txt").write_text("unconfirmed")
            with patch.dict(os.environ, GITHUB_RUN_ATTEMPT="2", MAVEN_CONFIRMED_ABSENT="456/2"):
                pub.stage_maven(self.dist, VERSION)
            bundle.assert_called_once()
            self.assertEqual(Path("deployment.txt").read_text().strip(), deployment)

    def test_ancestry_does_not_follow_a_colliding_tag(self):
        def git(*args):
            return subprocess.check_output(["git", *args], cwd=self.root, text=True).strip()

        git("init", "-q")
        git("commit", "--allow-empty", "-qm", "main")
        git("update-ref", "refs/remotes/origin/main", "HEAD")
        git("commit", "--allow-empty", "-qm", "unreleased")
        git("tag", "origin/main")
        for workflow, publishers in (("release", 3), ("jvm-bindings", 1)):
            text = (ROOT / ".github/workflows" / (workflow + ".yml")).read_text()
            guards = [line.strip().split() for line in text.splitlines()
                      if line.strip().startswith("git merge-base --is-ancestor HEAD refs/")]
            self.assertEqual(len(guards), publishers, workflow)
            for guard in guards:
                result = subprocess.run(guard, cwd=self.root, capture_output=True)
                self.assertEqual(result.returncode, 1, workflow)

    def test_smoke_sources_and_verification_tokens_are_isolated(self):
        smoke = (ROOT / ".github/workflows/package-smoke.yml").read_text()
        install = smoke.split("\n  install:\n")[1]
        self.assertNotIn("GH_TOKEN", install.split("    steps:")[0])
        checks = [step for step in install.split("\n      - ") if "GH_TOKEN" in step]
        self.assertEqual(len(checks), 3)
        for step in checks:
            self.assertIn("bash verify.sh", step)
            for consumer in ("pip install", "npm install", "node ", "gradlew", "docker run"):
                self.assertNotIn(consumer, step)
        self.assertIn("maven-candidates, path: installed/maven", install)
        self.assertIn("inputs.registry != 'staged'", install)
        self.assertIn("test -s SHA256SUMS", install)
        self.assertNotIn("if [[ -f SHA256SUMS", install)
        self.assertIn("github.event_name != 'release'", install)

    def test_staged_smoke_requires_verified_jar_and_pom(self):
        workflow = (ROOT / ".github/workflows/package-smoke.yml").read_text()
        step = next(step for step in workflow.split("\n      - ") if "test -s SHA256SUMS" in step)
        script = textwrap.dedent(step.split("run: |\n", 1)[1])
        self.assertNotIn("curl", script)

        def check():
            return subprocess.run(
                ["bash", "-eo", "pipefail", "-c", script], cwd=self.root, capture_output=True,
                env=dict(os.environ, VERSION=VERSION, RUNNER_OS="Linux"),
            ).returncode

        jar = self.root / f"sparkles-jena-all-{VERSION}.jar"
        pom = jar.with_suffix(".pom")
        jar.write_bytes(b"bundle")
        pom.write_bytes(b"metadata")
        self.assertNotEqual(check(), 0)
        sums = self.root / "SHA256SUMS"
        sums.write_text(f"{pub.digest(jar).hexdigest()}  {jar.name}\n")
        self.assertNotEqual(check(), 0)
        sums.write_text(sums.read_text() + f"{pub.digest(pom).hexdigest()}  {pom.name}\n")
        self.assertEqual(check(), 0)
        jar.write_bytes(b"changed")
        self.assertNotEqual(check(), 0)

    def test_package_smoke_accepts_rc_versions_and_normalizes_pypi_version(self):
        workflow = (ROOT / ".github/workflows/package-smoke.yml").read_text()
        select_job, install_job = workflow.split("\n  install:\n", 1)
        step = next(s for s in select_job.split("\n      - ") if "id: select" in s)
        script = textwrap.dedent(step.split("run: |\n", 1)[1])

        def run_select(version):
            out = self.root / "github-output.txt"
            out.write_text("")
            result = subprocess.run(
                ["bash", "-eo", "pipefail", "-c", script],
                cwd=self.root,
                capture_output=True,
                text=True,
                env=dict(
                    os.environ,
                    GITHUB_OUTPUT=str(out),
                    VERSION=version,
                    TAG="",
                    STAGED="false",
                ),
            )
            outputs = dict(line.split("=", 1) for line in out.read_text().splitlines() if "=" in line)
            return result.returncode, outputs

        for version, expected_pypi in (
            ("0.1.0", "0.1.0"),
            ("0.1.0-rc.1", "0.1.0rc1"),
            ("1.2.3-rc.12", "1.2.3rc12"),
        ):
            with self.subTest(valid=version):
                rc, outputs = run_select(version)
                self.assertEqual(rc, 0)
                self.assertEqual(outputs, {"version": version, "pypi_version": expected_pypi})

        for invalid in ("0.1.0-rc.0", "0.1.0-rc.01", "01.0.0", "0.1.0-alpha.1", "0.1.0rc1"):
            with self.subTest(invalid=invalid):
                rc, _ = run_select(invalid)
                self.assertNotEqual(rc, 0)

        self.assertIn("PYPI_VERSION: ${{ needs.select.outputs.pypi_version }}", install_job)
        self.assertIn('"sparkles-db==$PYPI_VERSION"', install_job)
        self.assertNotIn('"sparkles-db==$VERSION"', install_job)
        self.assertIn('"@sparkles-db/engine@$VERSION"', install_job)
        self.assertIn('sparkles-jena-all-$VERSION.$ext', install_job)
        self.assertIn("bash verify.sh python-wheels ./*.whl", install_job)

    def test_workflow_publication_guards_and_smoke(self):
        workflows = ROOT / ".github/workflows"

        def sections(name):
            # Comments mention tags too, so drop them before reading the triggers.
            text = re.sub(r"(?m)^\s*#.*\n", "", (workflows / f"{name}.yml").read_text())
            return text.split("\non:\n", 1)[1].split("\njobs:\n", 1)

        def tags(triggers):
            return re.findall(r"(?m)^    tags: \[['\"](.*)['\"]\]$", triggers)

        release_triggers, release_jobs = sections("release")
        self.assertEqual(tags(release_triggers), ["v*"])
        for registry, workflow, retry in (
            ("npm", "node-packages", []),
            ("pypi", "python-wheels", []),
            ("maven", "jvm-bindings", ["jvm-v*"]),
        ):
            text = (workflows / f"{workflow}.yml").read_text()
            self.assertNotIn("macos-15-intel", text)
            # A version tag reaches the workflow only through release.yml.
            triggers, _ = sections(workflow)
            self.assertRegex(triggers, r"(?m)^  workflow_call:$")
            self.assertEqual(tags(triggers), retry)
            self.assertRegex(release_jobs, rf"(?m)^    uses: \./\.github/workflows/{workflow}\.yml$")
            publish = re.split(r"(?m)^  [\w-]+:$", release_jobs.split(f"\n  {registry}:\n")[1])[0]
            for required in (
                "windows-11-arm",
                "macos-15",
                "windows-2025",
                "ubuntu-24.04-arm",
                f"package_publish.py {registry} collect",
                "actions/attest@",
            ):
                self.assertIn(required, text)
            for required in (
                "needs.release-ready.result == 'success'",
                f"vars.{registry.upper()}_PUBLISH == 'true'",
                "git merge-base --is-ancestor",
                f"package_publish.py {registry} check",
                "sha256sum --check --strict SHA256SUMS",
                "--source-digest",
                "--source-ref",
                f".github/workflows/{workflow}.yml",
                f"environment: {registry}",
                f"concurrency:\n      group: publish-{registry}\n      cancel-in-progress: false\n      queue: max\n",
                f"package_publish.py {registry} publish",
            ):
                self.assertIn(required, publish)
            if registry != "maven":
                self.assertIn(f"package_publish.py {registry} verify", publish)
                self.assertNotIn("environment:", text)
                self.assertNotRegex(text, r"package_publish\.py \w+ (check|publish|verify)")
                self.assertRegex(release_jobs, rf"package-smoke\.yml\n    with:\n      registry: {registry}\n")
            self.assertNotIn("skip-existing", publish)
        smoke = (workflows / "package-smoke.yml").read_text()
        self.assertNotIn("macos-15-intel", smoke)
        for check in (
            "--only-binary",
            "gh attestation verify",
            "node:24-alpine",
            "python:3.13-alpine",
            "windows-11-arm",
            "macos-15",
            "maven-candidates",
            "repo.maven.apache.org",
            "java-version: '17'",
            "java-version: '21'",
            "types: [published]",
        ):
            self.assertIn(check, smoke)
        self.assertIn("package-smoke.yml", (ROOT / "scripts/gate/select-checks.py").read_text())


if __name__ == "__main__":
    unittest.main()
