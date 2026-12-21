"""Registry reconciliation and release matrix tests without credentials or a build."""

import git_isolation  # noqa: F401, before importing any release scripts
import base64
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch
from urllib.error import HTTPError
import zipfile

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import package_publish as pub

sys.path.pop(0)

VERSION = pub.workspace_version()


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
        self.source = self.root / "candidates"
        self.build = self.source / "build"
        self.build.mkdir(parents=True)
        self.dist = self.root / "dist"

    def collect(self, registry):
        pub.collect(registry, self.source, self.dist, VERSION)
        pub.check_manifest(self.dist)

    def python(self):
        for os_tag in (
            "win_arm64",
            "win_amd64",
            "macosx_11_0_arm64",
            "macosx_11_0_x86_64",
            "manylinux_2_28_x86_64",
            "manylinux_2_28_aarch64",
            "musllinux_1_2_x86_64",
            "musllinux_1_2_aarch64",
        ):
            wheel = self.build / f"sparkles_rdf-{VERSION}-cp310-abi3-{os_tag}.whl"
            with zipfile.ZipFile(wheel, "w") as z:
                z.writestr(
                    f"sparkles_rdf-{VERSION}.dist-info/METADATA", f"Name: sparkles-rdf\nVersion: {VERSION}\n"
                )
                for entry in ("py.typed", "_sparkles.pyi", "aio.pyi"):
                    z.writestr("sparkles/" + entry, b"stub")
                ext = ".pyd" if os_tag.startswith("win_") else ".abi3.so"
                z.writestr("sparkles/_sparkles" + ext, b"native")
        tar(
            self.build / f"sparkles_rdf-{VERSION}.tar.gz",
            {
                f"sparkles_rdf-{VERSION}/" + path: b"source"
                for path in (
                    "sparkles-py/Cargo.toml",
                    "sparkles-py/Cargo.lock",
                    "python/sparkles/aio.pyi",
                    "vendor/spargebra/Cargo.toml",
                    "vendor/oxrdfxml/Cargo.toml",
                )
            }
            | {f"sparkles_rdf-{VERSION}/PKG-INFO": f"Name: sparkles-rdf\nVersion: {VERSION}\n".encode()},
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

    def test_source_metadata_rejects_a_relabelled_version(self):
        path = self.build / f"sparkles_rdf-{VERSION}.tar.gz"
        tar(path, {f"sparkles_rdf-{VERSION}/PKG-INFO": b"Name: sparkles-rdf\nVersion: 99.0.1\n"})
        with self.assertRaisesRegex(ValueError, "metadata"):
            self.collect("pypi")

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
            self.assertEqual(len(pending), 8)
            self.assertNotIn(wheel, pending)
            for change in (
                {"yanked": True},
                {"yanked": False, "digests": {"sha256": "wrong"}},
                {"filename": "unknown"},
            ):
                entry.update(change)
                with self.assertRaisesRegex(ValueError, "conflict"):
                    pub.missing("pypi", self.dist, VERSION)

    def npm(self):
        for name in pub.NPM:
            pkg = name.split("/")[1]
            directory = "engine/npm/" + pkg[7:] if pkg.startswith("engine-") else pkg
            manifest = (ROOT / "js" / directory / "package.json").read_text().replace("workspace:*", VERSION)
            files = {"package/package.json": manifest.encode()}
            if pkg.startswith("engine-"):
                files["package/" + json.loads(manifest)["main"]] = b"native"
            else:
                files.update({"package/dist/index.js": b"js", "package/dist/index.d.ts": b"types"})
            tar(self.build / f"sparkles-rdf-{pkg}-{VERSION}.tgz", files)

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
        self.assertEqual(len(pending), 11)
        self.assertTrue(all("engine-" in p.name for p in pending[:8]))
        self.assertIn("common-", pending[8].name)
        value = "sha512-" + base64.b64encode(pub.digest(pending[0], "sha512").digest()).decode()
        with patch.object(pub, "remote", side_effect=[{"dist": {"integrity": value}}] + [None] * 10):
            self.assertEqual(pub.missing("npm", self.dist, VERSION), pending[1:])
        with patch.object(pub, "remote", return_value={"dist": {"integrity": "wrong"}}):
            with self.assertRaisesRegex(ValueError, "conflict"):
                pub.missing("npm", self.dist, VERSION)

    def maven(self):
        for relative in pub.jvm_paths(VERSION):
            path = self.source / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"artifact")
            if path.name in (f"sparkles-jena-natives-{VERSION}.jar", f"sparkles-jena-all-{VERSION}.jar"):
                native_jar(path, pub.JVM)
            for platform in pub.JVM:
                if path.name.endswith(f"-{platform}.jar"):
                    native_jar(path, [platform])

    def test_npm_backfill_preserves_latest_and_uses_provenance(self):
        self.npm()
        paths = sorted(self.build.glob("*.tgz"))[:2]
        with patch.object(pub.subprocess, "run") as run:
            with patch.object(pub, "remote", side_effect=[None, {"version": "bad"}]):
                with self.assertRaisesRegex(ValueError, "latest"):
                    pub.publish_npm(paths, VERSION)
                run.assert_not_called()
            with patch.object(pub, "remote", side_effect=[None, {"version": "999.0.0"}]):
                pub.publish_npm(paths, VERSION)
            for call, tag in zip(run.call_args_list, ["latest", "release-" + VERSION], strict=True):
                args = call.args[0]
                self.assertEqual(args[args.index("--tag") + 1], tag)
                self.assertIn("--provenance", args)
                self.assertIn("--ignore-scripts", args)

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

    def test_maven_partial_release_blocks_redeployment(self):
        self.maven()
        self.collect("maven")
        hashes = [pub.digest(self.dist / Path(p).name).hexdigest() for p in pub.jvm_paths(VERSION)]
        self.assertEqual(len(hashes), 20)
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
            patch.dict(os.environ, MAVEN_USERNAME="user", MAVEN_PASSWORD="password", MAVEN_DEPLOYMENT_ID=""),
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
            patch.dict(os.environ, MAVEN_USERNAME="user", MAVEN_PASSWORD="password", MAVEN_DEPLOYMENT_ID=""),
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
            pub.central_bundle(self.dist, VERSION, bundle)
        with zipfile.ZipFile(bundle) as archive:
            for relative in pub.jvm_paths(VERSION):
                data = (self.dist / Path(relative).name).read_bytes()
                self.assertEqual(archive.read(relative), data)
                self.assertEqual(archive.read(relative + ".asc"), b"signature")
                for algo in ("md5", "sha1", "sha256", "sha512"):
                    self.assertEqual(
                        archive.read(relative + "." + algo).decode(), hashlib.new(algo, data).hexdigest()
                    )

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
            for registry, prefix in (("npm", "node-"), ("pypi", "py-"), ("maven", "jvm-")):
                self.assertEqual(pub.check_tag(registry, prefix + "v" + VERSION), VERSION)
                notes.assert_called_with(ROOT, "v" + VERSION)
            git.return_value = "different"
            with self.assertRaisesRegex(ValueError, "differs"):
                pub.check_tag("npm", "node-v" + VERSION)

    def test_workflow_publication_guards_and_smoke(self):
        workflows = ROOT / ".github/workflows"
        for registry, workflow in (
            ("npm", "node-packages"),
            ("pypi", "python-wheels"),
            ("maven", "jvm-bindings"),
        ):
            text = (workflows / f"{workflow}.yml").read_text()
            publish = text.split("\n  publish:\n")[1]
            for required in (
                "'v*'",
                "windows-11-arm",
                "macos-15-intel",
                "windows-2025",
                "ubuntu-24.04-arm",
                "package-smoke.yml",
                f"package_publish.py {registry} collect",
            ):
                self.assertIn(required, text)
            for required in (
                "github.event_name == 'push' && github.ref_type == 'tag'",
                f"vars.{registry.upper()}_PUBLISH",
                "git merge-base --is-ancestor",
                "actions/attest@",
                "--source-digest",
                "--signer-workflow",
                f"environment: {registry}",
                "id-token: write",
                f"package_publish.py {registry} publish",
            ):
                self.assertIn(required, publish)
            self.assertNotIn("skip-existing", publish)
        smoke = (workflows / "package-smoke.yml").read_text()
        for check in (
            "--only-binary",
            "gh attestation verify",
            "node:24-alpine",
            "python:3.13-alpine",
            "windows-11-arm",
            "macos-15-intel",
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
