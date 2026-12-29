"""Unit tests for scripts/homebrew_tap.py."""
from __future__ import annotations

import importlib.util
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("homebrew_tap", ROOT / "scripts/homebrew_tap.py")
homebrew_tap = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(homebrew_tap)


class HomebrewTapTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory(prefix="sparkles-homebrew-tap-")
        self.addCleanup(self.temp.cleanup)
        self.work = Path(self.temp.name)

    def write_checksums(self, version: str, *, omit: tuple[str, ...] = (), extra: str = "") -> tuple[Path, dict[str, str]]:
        digests = {
            f"sparkles-{version}-aarch64-apple-darwin.tar.gz": "1" * 64,
            f"sparkles-{version}-aarch64-unknown-linux-gnu.tar.gz": "2" * 64,
            f"sparkles-{version}-x86_64-unknown-linux-gnu.tar.gz": "3" * 64,
            f"Sparkles_{version}_aarch64.dmg": "4" * 64,
        }
        for name in omit:
            digests.pop(name, None)
        path = self.work / f"SHA256SUMS-{version}"
        lines = [f"{digest}  {name}\n" for name, digest in sorted(digests.items())]
        if extra:
            lines.append(extra)
        path.write_text("".join(lines), encoding="utf-8")
        return path, digests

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
                checksums, digests = self.write_checksums(version)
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
                self.assertIn('arch arm: "aarch64"', cask)
                self.assertIn(f'version "{version}"', cask)
                self.assertIn(f'url "https://github.com/kclejeune/sparkles/releases/download/{tag}/{dmg_name}"', cask)
                self.assertIn(f'sha256 "{digests[dmg_name]}"', cask)
                self.assertIn('app "Sparkles.app"', cask)
                self.assertIn('depends_on macos: ">= :big_sur"', cask)
                self.assertIn("depends_on arch: :arm64", cask)
                self.assertIn("zap trash: [", cask)
                self.assertIn('"~/Library/Application Support/io.github.kclejeune.sparkles"', cask)
                self.assertIn('"~/Library/Preferences/io.github.kclejeune.sparkles.plist"', cask)
                self.assertIn('"~/Library/WebKit/io.github.kclejeune.sparkles"', cask)

                self.assert_valid_ruby_syntax(formula_path)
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
                checksums, _ = self.write_checksums(version, omit=(missing,))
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
                checksums, _ = self.write_checksums("0.1.0", extra=line)
                with self.assertRaises(ValueError):
                    homebrew_tap.parse_checksums(checksums)

    def test_cli_returns_nonzero_on_invalid_input(self) -> None:
        checksums, _ = self.write_checksums("0.1.0", omit=("Sparkles_0.1.0_aarch64.dmg",))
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
        checksums, _ = self.write_checksums("0.1.0")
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


if __name__ == "__main__":
    unittest.main()
