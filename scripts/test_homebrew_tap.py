"""Unit tests for scripts/homebrew_tap.py and release tap workflow contracts."""
from __future__ import annotations

import importlib.util
from pathlib import Path
import shutil
import subprocess
import tempfile
import textwrap
import unittest

ROOT = Path(__file__).resolve().parents[1]


def load_script(name: str, filename: str):
    spec = importlib.util.spec_from_file_location(name, ROOT / "scripts" / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


homebrew_tap = load_script("homebrew_tap", "homebrew_tap.py")
server_artifact = load_script("server_artifact_hb", "server-artifact.py")
server_preflight = load_script("server_preflight_hb", "server_preflight.py")
server_publish = load_script("server_publish_hb", "server_publish.py")


class HomebrewTapTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory(prefix="sparkles-homebrew-tap-")
        self.addCleanup(self.temp.cleanup)
        self.work = Path(self.temp.name)

    def write_server_preflight_manifest(
        self,
        version: str,
        *,
        include_dmg: bool = False,
        omit: tuple[str, ...] = (),
        extra: str = "",
    ) -> tuple[Path, dict[str, str]]:
        """Write a SHA256SUMS matching server_preflight.py collect output."""
        digests: dict[str, str] = {}
        for idx, target in enumerate(sorted(server_artifact.BUILDERS), start=1):
            stem = f"sparkles-{version}-{target}"
            digests[stem + server_artifact.extension(target)] = f"{idx:02x}" * 32
            digests[f"{stem}.debug.tar.gz"] = f"{idx + 16:02x}" * 32
        digests[f"sparkles-{version}.tgz"] = "aa" * 32
        if include_dmg:
            digests[f"Sparkles_{version}_aarch64.dmg"] = "bb" * 32
        for name in omit:
            digests.pop(name, None)
        path = self.work / f"SHA256SUMS-{version}-{'full' if include_dmg else 'server'}"
        lines = [f"{digest}  {name}\n" for name, digest in sorted(digests.items())]
        if extra:
            lines.append(extra)
        path.write_text("".join(lines), encoding="utf-8")
        return path, digests

    def write_dmg_checksum(self, version: str) -> tuple[Path, str]:
        digest = "cc" * 32
        dmg_name = f"Sparkles_{version}_aarch64.dmg"
        path = self.work / f"{dmg_name}.sha256"
        path.write_text(f"{digest}  {dmg_name}\n", encoding="utf-8")
        return path, digest

    def assert_valid_ruby_syntax(self, path: Path) -> None:
        ruby = shutil.which("ruby")
        if ruby is not None:
            result = subprocess.run([ruby, "-c", str(path)], capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr or result.stdout)
        depth = 0
        for lineno, line in enumerate(path.read_text(encoding="utf-8").splitlines(), start=1):
            stripped = line.strip()
            if not stripped or stripped.startswith("#"):
                continue
            if stripped.startswith(("class ", "module ", "def ")) or stripped.endswith(" do"):
                depth += 1
            elif stripped == "end":
                depth -= 1
                self.assertGreaterEqual(depth, 0, f"unexpected end at {path}:{lineno}")
        self.assertEqual(depth, 0, f"unbalanced Ruby blocks in {path}")

    def test_generates_formula_and_cask_for_stable_and_prerelease(self) -> None:
        for version, tag in (("0.1.0", "v0.1.0"), ("0.1.0-rc.1", "v0.1.0-rc.1")):
            with self.subTest(version=version):
                checksums, digests = self.write_server_preflight_manifest(version, include_dmg=True)
                out = self.work / f"tap-{version}"
                formula_path, cask_path = homebrew_tap.generate_tap(
                    version=version,
                    tag=tag,
                    repo="kclejeune/sparkles",
                    checksums_path=checksums,
                    out_dir=out,
                )
                self.assertEqual(formula_path, out / "Formula" / "sparkles.rb")
                self.assertEqual(cask_path, out / "Casks" / "sparkles.rb")

                formula = formula_path.read_text(encoding="utf-8")
                self.assertIn("class Sparkles < Formula", formula)
                self.assertIn(f'version "{version}"', formula)
                self.assertIn('license "Apache-2.0"', formula)
                self.assertIn("on_macos do", formula)
                self.assertIn("on_linux do", formula)
                self.assertIn("on_arm do", formula)
                self.assertIn("on_intel do", formula)
                self.assertIn('bin.install "bin/sparkles"', formula)
                self.assertIn("def post_install", formula)
                self.assertIn('(var/"sparkles").mkpath', formula)
                self.assertIn('(var/"log").mkpath', formula)
                self.assertIn("service do", formula)
                self.assertIn(
                    'run [opt_bin/"sparkles", "serve", "--data-dir", var/"sparkles", "--host", "127.0.0.1", "--port", "3030"]',
                    formula,
                )
                self.assertIn("keep_alive true", formula)
                self.assertIn('working_dir var/"sparkles"', formula)
                self.assertIn('log_path var/"log/sparkles.log"', formula)
                self.assertIn('error_log_path var/"log/sparkles.log"', formula)
                self.assertIn('assert_match version.to_s, shell_output("#{bin}/sparkles tools version")', formula)
                for target in (
                    "aarch64-apple-darwin",
                    "aarch64-unknown-linux-gnu",
                    "x86_64-unknown-linux-gnu",
                ):
                    name = f"sparkles-{version}-{target}.tar.gz"
                    self.assertIn(f'url "https://github.com/kclejeune/sparkles/releases/download/{tag}/{name}"', formula)
                    self.assertIn(f'sha256 "{digests[name]}"', formula)

                cask = cask_path.read_text(encoding="utf-8")
                dmg_name = f"Sparkles_{version}_aarch64.dmg"
                self.assertIn('cask "sparkles" do', cask)
                self.assertNotIn("arch arm:", cask)
                self.assertIn(f'version "{version}"', cask)
                self.assertIn(f'url "https://github.com/kclejeune/sparkles/releases/download/{tag}/{dmg_name}"', cask)
                self.assertIn(f'sha256 "{digests[dmg_name]}"', cask)
                self.assertIn('app "Sparkles.app"', cask)
                self.assertIn("  depends_on macos: :big_sur\n", cask)
                self.assertNotIn(">=", cask)
                self.assertIn(
                    '  app "Sparkles.app"\n'
                    "\n"
                    "  postflight do\n"
                    '    system_command "/usr/bin/xattr",\n'
                    '                   args: ["-dr", "com.apple.quarantine", "#{appdir}/Sparkles.app"]\n'
                    "  end\n"
                    "\n"
                    "  zap trash: [\n",
                    cask,
                )
                self.assertIn("depends_on arch: :arm64", cask)
                self.assertIn("zap trash: [", cask)
                self.assertNotIn("Application Support", cask)
                self.assertIn('"~/Library/Caches/io.github.kclejeune.sparkles"', cask)
                self.assertIn('"~/Library/Preferences/io.github.kclejeune.sparkles.plist"', cask)
                self.assertIn('"~/Library/Saved Application State/io.github.kclejeune.sparkles.savedState"', cask)
                self.assertIn('"~/Library/WebKit/io.github.kclejeune.sparkles"', cask)

                self.assert_valid_ruby_syntax(formula_path)
                self.assert_valid_ruby_syntax(cask_path)

    def test_allow_missing_cask_matches_actual_server_preflight_manifest(self) -> None:
        for version, tag in (("0.1.0", "v0.1.0"), ("0.1.0-rc.1", "v0.1.0-rc.1")):
            with self.subTest(version=version):
                checksums, digests = self.write_server_preflight_manifest(version, include_dmg=False)
                out = self.work / f"server-only-{version}"
                rc = homebrew_tap.main([
                    "--version", version,
                    "--tag", tag,
                    "--repo", "kclejeune/sparkles",
                    "--checksums", str(checksums),
                    "--allow-missing-cask",
                    "--out", str(out),
                ])
                self.assertEqual(rc, 0)
                formula_path = out / "Formula" / "sparkles.rb"
                cask_path = out / "Casks" / "sparkles.rb"
                self.assertTrue(formula_path.is_file())
                self.assertFalse(cask_path.exists())
                formula = formula_path.read_text(encoding="utf-8")
                self.assertIn(f'sha256 "{digests[f"sparkles-{version}-aarch64-apple-darwin.tar.gz"]}"', formula)
                self.assert_valid_ruby_syntax(formula_path)

    def test_cask_only_generates_only_cask_from_dmg_checksum(self) -> None:
        for version, tag in (("0.1.0", "v0.1.0"), ("0.1.0-rc.1", "v0.1.0-rc.1")):
            with self.subTest(version=version):
                checksums, digest = self.write_dmg_checksum(version)
                out = self.work / f"cask-only-{version}"
                rc = homebrew_tap.main([
                    "--version", version,
                    "--tag", tag,
                    "--repo", "kclejeune/sparkles",
                    "--checksums", str(checksums),
                    "--cask-only",
                    "--out", str(out),
                ])
                self.assertEqual(rc, 0)
                formula_path = out / "Formula" / "sparkles.rb"
                cask_path = out / "Casks" / "sparkles.rb"
                self.assertFalse(formula_path.exists())
                self.assertTrue(cask_path.is_file())
                cask = cask_path.read_text(encoding="utf-8")
                self.assertIn(f'sha256 "{digest}"', cask)
                self.assertNotIn("Application Support", cask)
                self.assertNotIn("arch arm:", cask)
                self.assert_valid_ruby_syntax(cask_path)

    def test_refuses_missing_required_assets_without_writing_output(self) -> None:
        version = "0.1.0"
        for missing in (
            f"sparkles-{version}-aarch64-apple-darwin.tar.gz",
            f"sparkles-{version}-aarch64-unknown-linux-gnu.tar.gz",
            f"sparkles-{version}-x86_64-unknown-linux-gnu.tar.gz",
            f"Sparkles_{version}_aarch64.dmg",
        ):
            with self.subTest(missing=missing):
                checksums, _ = self.write_server_preflight_manifest(version, include_dmg=True, omit=(missing,))
                out = self.work / f"missing-{missing}"
                with self.assertRaisesRegex(ValueError, missing.replace(".", r"\.")):
                    homebrew_tap.generate_tap(
                        version=version,
                        tag=f"v{version}",
                        repo="kclejeune/sparkles",
                        checksums_path=checksums,
                        out_dir=out,
                    )
                self.assertFalse(out.exists())

        server_only, _ = self.write_server_preflight_manifest(version, include_dmg=False)
        out = self.work / "cask-only-missing"
        with self.assertRaisesRegex(ValueError, rf"Sparkles_{version}_aarch64\.dmg"):
            homebrew_tap.generate_tap(
                version=version,
                tag=f"v{version}",
                repo="kclejeune/sparkles",
                checksums_path=server_only,
                out_dir=out,
                cask_only=True,
            )
        self.assertFalse(out.exists())

        with self.assertRaisesRegex(ValueError, "cannot be combined"):
            homebrew_tap.generate_tap(
                version=version,
                tag=f"v{version}",
                repo="kclejeune/sparkles",
                checksums_path=server_only,
                out_dir=out,
                allow_missing_cask=True,
                cask_only=True,
            )

    def test_refuses_malformed_or_non_hex_checksums(self) -> None:
        cases = (
            ("short", "abc123  Sparkles_0.1.0_aarch64.dmg\n"),
            ("non_hex", "g" * 64 + "  Sparkles_0.1.0_aarch64.dmg\n"),
            ("uppercase", "A" * 64 + "  Sparkles_0.1.0_aarch64.dmg\n"),
            ("single_space", "a" * 64 + " Sparkles_0.1.0_aarch64.dmg\n"),
            ("duplicate", "a" * 64 + "  Sparkles_0.1.0_aarch64.dmg\n"),
        )
        for label, line in cases:
            with self.subTest(label=label):
                checksums, _ = self.write_server_preflight_manifest("0.1.0", include_dmg=True, extra=line)
                with self.assertRaises(ValueError):
                    homebrew_tap.parse_checksums(checksums)

    def test_cli_returns_nonzero_on_invalid_input(self) -> None:
        checksums, _ = self.write_server_preflight_manifest("0.1.0", include_dmg=False)
        out = self.work / "cli-out"
        rc = homebrew_tap.main([
            "--version", "0.1.0",
            "--tag", "v0.1.0",
            "--repo", "kclejeune/sparkles",
            "--checksums", str(checksums),
            "--out", str(out),
        ])
        self.assertEqual(rc, 1)
        self.assertFalse(out.exists())

    def test_refuses_invalid_version_tag_and_repo(self) -> None:
        checksums, _ = self.write_server_preflight_manifest("0.1.0", include_dmg=True)
        for kwargs in (
            {"version": "v0.1.0", "tag": "v0.1.0", "repo": "kclejeune/sparkles"},
            {"version": "0.1.0", "tag": 'v0.1.0"', "repo": "kclejeune/sparkles"},
            {"version": "0.1.0", "tag": "v0.1.0", "repo": "not-a-repo"},
        ):
            with self.subTest(kwargs=kwargs):
                with self.assertRaises(ValueError):
                    homebrew_tap.generate_tap(
                        **kwargs,
                        checksums_path=checksums,
                        out_dir=self.work / "bad",
                    )

    def test_rc_version_support_in_preflight_and_publish(self) -> None:
        self.assertEqual(server_publish.tags("0.1.0-rc.1", "", ["v0.1.0"]), ["0.1.0-rc.1"])
        self.assertEqual(server_publish.tags("0.1.0-rc.1", "-ocr", []), ["0.1.0-rc.1-ocr"])
        for bad in ("0.1.0-rc.0", "0.1.0-beta.1", "latest"):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                server_publish.tags(bad, "", [])

        rc_root = self.work / "rc-repo"
        for relative in (
            "Cargo.toml",
            "deploy/helm/sparkles/Chart.yaml",
            "jvm/gradle.properties",
            "crates/sparkles-ffi/Cargo.toml",
            "crates/sparkles-py/Cargo.toml",
            "crates/sparkles-node/Cargo.toml",
            "js/engine/package.json",
        ):
            path = rc_root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            content = (ROOT / relative).read_text(encoding="utf-8")
            current = server_preflight.workspace_version(ROOT)
            path.write_text(content.replace(current, "0.1.0-rc.1"), encoding="utf-8")
        (rc_root / "CHANGELOG.md").write_text(
            "## 0.1.0-rc.1\n### Format\nInitial RC.\n### Compatibility\nInitial RC.\n",
            encoding="utf-8",
        )
        notes = server_preflight.release_notes(rc_root, "v0.1.0-rc.1")
        self.assertIn("Initial RC.", notes)

    def test_rc_macos_dmg_naming_and_cask_generation(self) -> None:
        metadata = homebrew_tap.load_tauri_metadata(ROOT / "desktop/src-tauri/tauri.conf.json")
        self.assertEqual(metadata["product_name"], "Sparkles")
        self.assertEqual(
            homebrew_tap.cask_asset_name("0.1.0-rc.1", metadata["product_name"]),
            "Sparkles_0.1.0-rc.1_aarch64.dmg",
        )
        checksums, digest = self.write_dmg_checksum("0.1.0-rc.1")
        out = self.work / "rc-cask-only"
        rc = homebrew_tap.main([
            "--version", "0.1.0-rc.1",
            "--tag", "v0.1.0-rc.1",
            "--repo", "kclejeune/sparkles",
            "--checksums", str(checksums),
            "--cask-only",
            "--out", str(out),
        ])
        self.assertEqual(rc, 0)
        cask_path = out / "Casks" / "sparkles.rb"
        self.assertTrue(cask_path.is_file())
        cask = cask_path.read_text(encoding="utf-8")
        self.assertIn('version "0.1.0-rc.1"', cask)
        self.assertIn(f'sha256 "{digest}"', cask)
        self.assertIn(
            'url "https://github.com/kclejeune/sparkles/releases/download/v0.1.0-rc.1/Sparkles_0.1.0-rc.1_aarch64.dmg"',
            cask,
        )
        self.assert_valid_ruby_syntax(cask_path)

    def test_semver_ordering_and_should_update_protection(self) -> None:
        ordered = [
            "0.1.0-alpha.1",
            "0.1.0-alpha.beta",
            "0.1.0-beta",
            "0.1.0-beta.2",
            "0.1.0-beta.11",
            "0.1.0-rc.1",
            "0.1.0-rc.2",
            "0.1.0-rc.10",
            "0.1.0",
            "0.1.1-rc.1",
            "0.1.1",
            "0.2.0",
            "1.0.0",
        ]
        parsed = [homebrew_tap.parse_semver(v) for v in ordered]
        self.assertEqual(parsed, sorted(parsed))
        for earlier, later in zip(parsed, parsed[1:]):
            self.assertLess(earlier, later)

        for bad in ("v0.1.0", "01.0.0", "0.1.0-", "0.1.0-rc.01", "0.1.0-rc..1", "0.1.0+build"):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                homebrew_tap.parse_semver(bad)

        tap_dir = self.work / "existing-tap"
        formula_path = tap_dir / "Formula" / "sparkles.rb"
        cask_path = tap_dir / "Casks" / "sparkles.rb"

        # Absent tap files always permit initial creation.
        for target_path in (formula_path, cask_path):
            self.assertEqual(
                homebrew_tap.main(["should-update", "--existing", str(target_path), "--version", "0.1.0-rc.1"]),
                0,
            )

        # Upgrade chain: 0.1.0-rc.1 -> 0.1.0-rc.2 -> 0.1.0 -> 0.1.1, plus same-version refresh.
        progression = ("0.1.0-rc.1", "0.1.0-rc.2", "0.1.0", "0.1.1")
        for version in progression:
            checksums, _ = self.write_server_preflight_manifest(version, include_dmg=True)
            for target_path in (formula_path, cask_path):
                with self.subTest(upgrade=version, path=target_path.name):
                    self.assertEqual(
                        homebrew_tap.main(["should-update", "--existing", str(target_path), "--version", version]),
                        0,
                    )
            homebrew_tap.generate_tap(
                version=version,
                tag=f"v{version}",
                repo="kclejeune/sparkles",
                checksums_path=checksums,
                out_dir=tap_dir,
            )
            for target_path in (formula_path, cask_path):
                with self.subTest(refresh=version, path=target_path.name):
                    self.assertEqual(
                        homebrew_tap.main(["should-update", "--existing", str(target_path), "--version", version]),
                        0,
                    )

        # Downgrade refusals: 0.1.1 -> 0.1.0, 0.1.0 -> 0.1.0-rc.1, and RC downgrades.
        downgrades = (
            ("0.1.1", "0.1.0"),
            ("0.1.0", "0.1.0-rc.1"),
            ("0.1.0-rc.2", "0.1.0-rc.1"),
            ("0.1.0-rc.10", "0.1.0-rc.2"),
        )
        for existing_ver, candidate_ver in downgrades:
            checksums, _ = self.write_server_preflight_manifest(existing_ver, include_dmg=True)
            case_dir = self.work / f"downgrade-{existing_ver}-to-{candidate_ver}"
            f_path, c_path = homebrew_tap.generate_tap(
                version=existing_ver,
                tag=f"v{existing_ver}",
                repo="kclejeune/sparkles",
                checksums_path=checksums,
                out_dir=case_dir,
            )
            for target_path in (f_path, c_path):
                with self.subTest(existing=existing_ver, candidate=candidate_ver, path=target_path.name):
                    self.assertEqual(
                        homebrew_tap.main([
                            "should-update",
                            "--existing", str(target_path),
                            "--version", candidate_ver,
                        ]),
                        homebrew_tap.DOWNGRADE_EXIT_CODE,
                    )

        # Malformed existing files or bad version inputs return error exit code 1 (not downgrade exit code 3).
        no_version = self.work / "no-version.rb"
        no_version.write_text('cask "sparkles" do\nend\n', encoding="utf-8")
        self.assertEqual(
            homebrew_tap.main(["should-update", "--existing", str(no_version), "--version", "0.1.0"]),
            1,
        )
        dup_version = self.work / "dup-version.rb"
        dup_version.write_text('cask "sparkles" do\n  version "0.1.0"\n  version "0.2.0"\nend\n', encoding="utf-8")
        self.assertEqual(
            homebrew_tap.main(["should-update", "--existing", str(dup_version), "--version", "0.3.0"]),
            1,
        )
        self.assertEqual(
            homebrew_tap.main(["should-update", "--existing", str(formula_path), "--version", "v0.2.0"]),
            1,
        )

    def test_draft_create_and_retry_set_prerelease_from_tag(self) -> None:
        release = (ROOT / ".github/workflows/release.yml").read_text()
        step = release.split("Leave the verified release for maintainer publication\n        run: |\n")[1]
        script = textwrap.dedent(step.split("\n\n", 1)[0])
        stub = """
            GITHUB_REF_NAME=$1
            VERSION=${1#v}
            existing=$2
            gh() {
              case "$2" in
                view) [[ $existing == true ]] ;;
                edit|create) echo "$@" ;;
                *) exit 1 ;;
              esac
            }
            jq() { [[ "$2" == .isDraft ]]; }
            shopt -s nullglob
        """
        for tag, flag in (("v0.1.0-rc.4", "true"), ("v0.1.0", "false")):
            for existing, command in (("true", "edit"), ("false", "create")):
                with self.subTest(tag=tag, command=command):
                    output = subprocess.check_output(
                        ["bash", "-ec", textwrap.dedent(stub) + script, "draft", tag, existing],
                        cwd=self.temp.name, text=True,
                    ).split()
                    self.assertEqual(output[:3], ["release", command, tag])
                    self.assertIn(f"--prerelease={flag}", output)
                    if command == "create":
                        self.assertIn("--draft", output)

    def test_workflow_gating_and_credential_isolation(self) -> None:
        release = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
        smoke = (ROOT / ".github/workflows/release-smoke.yml").read_text(encoding="utf-8")
        desktop = (ROOT / ".github/workflows/desktop.yml").read_text(encoding="utf-8")

        installed_block = release.split("\n  installed:\n", 1)[1].split("\n  promote:\n", 1)[0]
        promote_block = release.split("\n  promote:\n", 1)[1].split("\n  homebrew-tap:\n", 1)[0]
        tap_block = release.split("\n  homebrew-tap:\n", 1)[1]

        self.assertIn("if: github.event_name == 'release'", installed_block)
        self.assertNotIn("!github.event.release.prerelease", installed_block)
        self.assertIn("(-rc\\.[1-9][0-9]*)?", smoke)

        for job in (promote_block, tap_block):
            self.assertIn("needs: installed\n", job)
            self.assertIn("needs.installed.outputs.version != ''", job)
        self.assertIn("gh attestation verify dist/SHA256SUMS", tap_block)
        self.assertIn("--allow-missing-cask", tap_block)
        self.assertLess(
            tap_block.index("--out tap-staging"),
            tap_block.index("repository: kclejeune/homebrew-tap"),
        )
        self.assertIn("for attempt in 1 2 3; do", tap_block)
        self.assertIn("git fetch --depth=1 origin main", tap_block)
        self.assertIn("git reset --hard FETCH_HEAD", tap_block)
        self.assertIn("homebrew_tap.py should-update --existing Formula/sparkles.rb", tap_block)
        self.assertIn("homebrew_tap.py should-update --existing Casks/sparkles.rb", tap_block)
        self.assertLess(
            tap_block.index("for attempt in 1 2 3; do"),
            tap_block.index("homebrew_tap.py should-update --existing Formula/sparkles.rb"),
        )
        self.assertLess(
            tap_block.index("homebrew_tap.py should-update --existing Formula/sparkles.rb"),
            tap_block.index("cp ../tap-staging/Formula/sparkles.rb Formula/sparkles.rb"),
        )
        self.assertLess(
            tap_block.index("homebrew_tap.py should-update --existing Casks/sparkles.rb"),
            tap_block.index("cp ../tap-staging/Casks/sparkles.rb Casks/sparkles.rb"),
        )

        self.assertIn("release:\n    types: [published]", desktop)
        macos_block = desktop.split("\n  bundle-macos:\n", 1)[1].split("\n  bundle:\n", 1)[0]
        other_bundle_block, upload = desktop.split("\n  bundle:\n", 1)[1].split("\n  publish-macos:\n", 1)
        upload = upload.split("\n  publish-cask:\n", 1)[0]
        cask_block = desktop.split("\n  publish-cask:\n", 1)[1].split("\n  publish-desktop-assets:\n", 1)[0]
        assets_block = desktop.split("\n  publish-desktop-assets:\n", 1)[1]

        self.assertIn("vars.SPARKLES_RUNNER_MACOS || 'macos-15' }}", macos_block)
        self.assertIn('--config "{\\"version\\":\\"$version\\"}"', macos_block)
        self.assertIn("Sparkles_${version}_aarch64.dmg", macos_block)
        self.assertIn("os: [ubuntu-24.04, windows-latest]", other_bundle_block)
        self.assertIn("vars.SPARKLES_RUNNER_LARGE || 'ubuntu-24.04'", other_bundle_block)
        self.assertIn("github.event.pull_request.head.repo.full_name == github.repository", other_bundle_block)
        self.assertIn("!inputs.github-hosted &&", other_bundle_block)
        self.assertIn("scripts/ci-rust-volume.sh desktop", other_bundle_block)
        self.assertIn("rm -rf desktop/src-tauri/target/release/bundle", other_bundle_block)
        self.assertLess(
            other_bundle_block.index("rm -rf desktop/src-tauri/target/release/bundle"),
            other_bundle_block.index("pnpm -C desktop build"),
        )
        self.assertNotIn("macos-latest", other_bundle_block)
        self.assertNotIn("--config", other_bundle_block)

        self.assertIn("runs-on: ubuntu-24.04\n", cask_block)
        self.assertIn("runs-on: ubuntu-24.04\n", assets_block)

        for job in (promote_block, tap_block, cask_block):
            condition = job.split("runs-on:", 1)[0]
            self.assertIn("github.event_name == 'release' &&", condition)
            self.assertIn("!github.event.release.prerelease &&", condition)
            self.assertIn("!contains(github.event.release.tag_name, '-') &&", condition)
            self.assertIn("vars.SERVER_PUBLISH == 'true'", condition)
        self.assertIn("needs: bundle-macos", upload)
        self.assertIn("if: github.event_name == 'release'\n", upload)
        self.assertIn("gh release upload", upload)
        self.assertNotIn("HOMEBREW_TAP_TOKEN", upload)
        self.assertIn("needs: publish-macos", cask_block)
        self.assertIn("needs.publish-macos.outputs.checksum", cask_block)
        self.assertNotIn("needs: bundle\n", cask_block)
        self.assertIn("--cask-only", cask_block)
        self.assertLess(
            cask_block.index("--out tap-staging"),
            cask_block.index("repository: kclejeune/homebrew-tap"),
        )
        self.assertIn("for attempt in 1 2 3; do", cask_block)
        self.assertIn("git fetch --depth=1 origin main", cask_block)
        self.assertIn("git reset --hard FETCH_HEAD", cask_block)
        self.assertIn("homebrew_tap.py should-update --existing Casks/sparkles.rb", cask_block)
        self.assertLess(
            cask_block.index("for attempt in 1 2 3; do"),
            cask_block.index("homebrew_tap.py should-update --existing Casks/sparkles.rb"),
        )
        self.assertLess(
            cask_block.index("homebrew_tap.py should-update --existing Casks/sparkles.rb"),
            cask_block.index("cp ../tap-staging/Casks/sparkles.rb Casks/sparkles.rb"),
        )

        self.assertIn("needs: bundle\n", assets_block)
        self.assertIn("if: github.event_name == 'release'", assets_block)
        self.assertIn("environment: server-release", assets_block)
        self.assertIn("contents: write", assets_block)
        self.assertIn("name: sparkles-desktop-ubuntu-24.04", assets_block)
        self.assertIn("name: sparkles-desktop-windows-latest", assets_block)
        upload_pos = assets_block.index("gh release upload")
        for check in (
            "find desktop-dist/linux -type f -name '*.AppImage'",
            "find desktop-dist/linux -type f -name '*.deb'",
            "find desktop-dist/windows -type f -name '*.msi'",
            "find desktop-dist/windows -type f -name '*.exe'",
            "if (( ${#linux_appimage[@]} == 0 )); then",
            "if (( ${#linux_deb[@]} == 0 )); then",
            "if (( ${#windows_msi[@]} == 0 )); then",
            "if (( ${#windows_exe[@]} == 0 )); then",
        ):
            self.assertIn(check, assets_block)
            self.assertLess(assets_block.index(check), upload_pos)
        self.assertIn("--clobber=false", assets_block)
        self.assertIn("cmp -s", assets_block)
        self.assertNotIn("HOMEBREW_TAP_TOKEN", assets_block)


if __name__ == "__main__":
    unittest.main()
