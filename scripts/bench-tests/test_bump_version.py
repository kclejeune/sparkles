"""Exercise real release metadata in a disposable tree without running package managers."""
import git_isolation  # noqa: F401
import json
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import package_publish
sys.path.pop(0)

SCRIPT = Path("scripts/bump-version.py")
PLAN = runpy.run_path(str(ROOT / SCRIPT))["plan"]


class BumpVersion(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.old, files = PLAN(ROOT)
        cls.files = {Path(p) for p in files} | {SCRIPT, Path("crates/sparkles-py/pyproject.toml")}
        cls.files.add(Path("docs/api-compatibility.toml"))
        cls.files.update(p.relative_to(ROOT) for p in ROOT.glob("crates/*/Cargo.toml"))

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        for path in self.files:
            (self.root / path).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / path, self.root / path)
        self.log = self.root / "CHANGELOG.md"
        self.history = (f"## [{self.old}] - 2026-01-01\n\n### Format\n\nUnchanged.\n\n"
                        "### Compatibility\n\nCompatible.\n")
        self.write_changelog()
        self.api = self.root / "docs/api-breaks.toml"
        baseline = tomllib.loads((self.root / "docs/api-compatibility.toml").read_text())["baseline"]["id"]
        self.api.write_text(f'schema_version = 1\n\n[[entry]]\nbaseline = "{baseline}"\n'
                            f'target = "{self.old}"\nchangelog = "{self.old}-compatibility"\n')

    def write_changelog(self, notes=""):
        self.log.write_text(f"# Changelog\n\n## Unreleased\n\n{notes}{self.history}")

    def command(self, *args, ok=True):
        result = subprocess.run([sys.executable, SCRIPT, *args], cwd=self.root, text=True, capture_output=True)
        self.assertEqual(result.returncode == 0, ok, result.stderr or result.stdout)
        self.assertNotIn("Traceback", result.stderr)
        return result.stdout if ok else result.stderr

    def snapshot(self):
        return {p: (self.root / p).read_bytes() for p in self.files}

    def assert_refused(self, path):
        before = self.snapshot()
        self.assertIn(str(path.relative_to(self.root)), self.command("--check", ok=False))
        self.command("91.2.3", ok=False)
        self.assertEqual(before, self.snapshot())

    def test_check_tag_dry_run_and_idempotent_bump(self):
        before = self.snapshot()
        self.command("--check")
        self.command("--check", "--tag", "v" + self.old)
        self.command("--check", "--tag", "v91.2.3", ok=False)
        preview = self.command("--dry-run", "91.2.3")
        self.assertEqual(before, self.snapshot())
        self.assertEqual(preview, self.command("91.2.3"))
        after = self.snapshot()
        changed = {str(p) for p in before if after[p] != before[p]}
        self.assertGreaterEqual(len(changed), 28)
        self.assertEqual(set(preview.splitlines()[:-1]), changed)
        self.command("--check")
        self.assertIn("### Format\n\n### Compatibility\n\n" + self.history, self.log.read_text())
        self.assertIn("empty Format", self.command("--check", "--tag", "v91.2.3", ok=False))
        self.assertEqual(self.command("91.2.3"), "")
        self.assertEqual(after, self.snapshot())

    def test_release_candidate_then_stable(self):
        for version in ("91.2.3-rc.1", "91.2.3-rc.2", "91.2.3"):
            notes = f"Notes for {version}\n\n### Format\n\nUnchanged.\n\n### Compatibility\n\nCompatible."
            self.write_changelog(notes + "\n\n")
            self.command(version)
            self.command("--check", "--tag", "v" + version)
            log = self.log.read_text()
            self.assertIn(f"## Unreleased\n\n## [{version}] - ", log)
            self.assertTrue(log.endswith(f"\n\n{notes}\n\n{self.history}"))
            self.history = log.split("## Unreleased\n\n", 1)[1]
            for path in ("desktop/package.json", "desktop/src-tauri/tauri.conf.json"):
                self.assertEqual(json.loads((self.root / path).read_text())["version"], "91.2.3")
            for path in ("js/client/package.json", "js/engine/npm/darwin-arm64/package.json"):
                self.assertEqual(json.loads((self.root / path).read_text())["version"], version)
            for path in ("website/src/pages/index.astro", "docs/get-started/install.md",
                         "deploy/kustomize/base/statefulset.yaml", "jvm/gradle.properties"):
                self.assertIn(version, (self.root / path).read_text())
            for entry in tomllib.loads((self.root / "docs/api-breaks.toml").read_text()).get("entry", []):
                self.assertEqual(entry["target"], version)
                self.assertEqual(entry["changelog"], version + "-compatibility")
        self.command("91.2.3-rc.2", ok=False)

    def test_unreleased_compatibility_requires_heading_and_moves_with_notes(self):
        original = self.api.read_text()
        entry = original[original.index("[[entry]]"):]
        self.api.write_text(original + entry.replace(f"{self.old}-compatibility", "unreleased-compatibility"))
        self.assert_refused(self.log)
        self.write_changelog("### Compatibility\n\nNew API notes.\n\n")
        before = self.snapshot()
        self.command("--check")
        self.assertEqual(self.command(self.old), "")
        self.command("--dry-run", "91.2.3")
        self.assertEqual(before, self.snapshot())
        self.command("91.2.3")
        self.command("--check")
        entries = tomllib.loads(self.api.read_text())["entry"]
        self.assertEqual([e["target"] for e in entries], ["91.2.3"] * 2)
        self.assertEqual([e["changelog"] for e in entries], ["91.2.3-compatibility"] * 2)
        self.assertIn("### Compatibility\n\nNew API notes.\n\n### Format", self.log.read_text())

    def test_npm_platforms_match_publisher_after_bump(self):
        self.command("91.2.3-rc.1")
        engine = json.loads((self.root / "js/engine/package.json").read_text())
        self.assertEqual(engine["optionalDependencies"],
                         {f"@sparkles-db/engine-{p}": "workspace:*" for p in package_publish.PLATFORMS})

    def test_npm_workspace_dependencies_required_before_any_write(self):
        for package, section, name in (
            ("client", "dependencies", "@sparkles-db/common"),
            ("engine", "dependencies", "@sparkles-db/common"),
            ("engine", "optionalDependencies", "@sparkles-db/engine-linux-x64-gnu"),
        ):
            path = self.root / f"js/{package}/package.json"
            original = path.read_text()
            for specifier in (None, "7.7.7", "workspace:^"):
                with self.subTest(package=package, name=name, specifier=specifier):
                    manifest = json.loads(original)
                    if specifier is None:
                        del manifest[section][name]
                    else:
                        manifest[section][name] = specifier
                    path.write_text(json.dumps(manifest, indent=2))
                    self.assert_refused(path)
                    path.write_text(original)
            manifest = json.loads(original)
            manifest[section] = None
            path.write_text(json.dumps(manifest, indent=2))
            self.assert_refused(path)
            path.write_text(original)

    def test_lock_updates_only_local_release_packages(self):
        locks = [p for p in self.files if p.name == "Cargo.lock"]
        self.assertEqual(len(locks), 5)
        self.command("91.2.3-rc.1")
        for path in locks:
            before = tomllib.loads((ROOT / path).read_text())["package"]
            after = tomllib.loads((self.root / path).read_text())["package"]
            for package in before:
                if "source" not in package and package["name"].startswith("sparkles"):
                    if package["name"] == "sparkles-desktop":
                        package["version"] = "91.2.3"
                    elif package["name"] != "sparkles-ffi-bindgen":
                        package["version"] = "91.2.3-rc.1"
            self.assertEqual(before, after, path)
        self.assertIn("The Sparkles 0.1.0\n[format cutoff policy]", (self.root / "docs/USAGE.md").read_text())
        self.assertEqual((ROOT / "docs/api-compatibility.toml").read_bytes(),
                         (self.root / "docs/api-compatibility.toml").read_bytes())

    def test_drift_and_missing_fields_refused_before_any_write(self):
        for path, needle in (
            ("crates/sparkles-py/Cargo.toml", f'version = "{self.old}"'),
            ("crates/sparkles-ffi/Cargo.lock", f'name = "sparkles"\nversion = "{self.old}"'),
            ("crates/sparkles-py/pyproject.toml", 'dynamic = ["version"]'),
            ("js/engine/npm/linux-arm64-musl/package.json", self.old),
            ("jvm/gradle.properties", self.old),
            ("desktop/src-tauri/tauri.conf.json", self.old.split("-")[0]),
            ("deploy/helm/sparkles/Chart.yaml", f'appVersion: "{self.old}"'),
            ("deploy/kustomize/base/statefulset.yaml", f"sparkles:{self.old}"),
            ("docs/get-started/install.md", "sparkles@" + self.old),
            ("website/src/pages/index.astro", "v" + self.old),
            ("CHANGELOG.md", "### Format"),
            ("docs/api-breaks.toml", f'changelog = "{self.old}-compatibility"'),
            ("docs/api-breaks.toml", f'target = "{self.old}"'),
        ):
            with self.subTest(path=path, needle=needle):
                file = self.root / path
                text = file.read_text()
                self.assertIn(needle, text)
                file.write_text(text.replace(needle, needle.replace(self.old, "7.7.7")
                                             if self.old in needle else "missing", 1))
                before = self.snapshot()
                self.command("--check", ok=False)
                self.command("91.2.3", ok=False)
                self.assertEqual(before, self.snapshot())
                file.write_text(text)

    def test_status_prose_names_no_version(self):
        pages = [ROOT / "README.md", ROOT / "website/src/content/partials/status.mdx"]
        for pattern in ("*.md", "get-started/*.md", "deploy/*.md"):
            pages.extend((ROOT / "docs").glob(pattern))
        for page in pages:
            with self.subTest(page=page.relative_to(ROOT)):
                self.assertNotRegex(page.read_text(), r"Sparkles [0-9]\S* (?:ships|uses|is) ")

    def test_changelog_requires_one_current_entry_before_history(self):
        log = self.root / "CHANGELOG.md"
        original = log.read_text()
        for version in (self.old, "91.2.3"):
            log.write_text(original.replace("## Unreleased", f"## Unreleased\n\n## [{version}]", 1))
            self.assertIn("CHANGELOG.md", self.command("--check", ok=False))

    def test_rejects_unsupported_versions(self):
        for value in ("v1.0.0", "01.2.3", "1.0.0-rc.0", "1.0.0-rc.01", "1.0.0-beta.1", "1.2.3+meta"):
            with self.subTest(version=value):
                self.command(value, ok=False)
