#!/usr/bin/env python3
"""Generate Homebrew formula and cask files for a Sparkles release."""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_REPO = "kclejeune/sparkles"
DEFAULT_TAURI_CONFIG = ROOT / "desktop/src-tauri/tauri.conf.json"

SEMVER_RE = re.compile(
    r"(?P<major>0|[1-9]\d*)\.(?P<minor>0|[1-9]\d*)\.(?P<patch>0|[1-9]\d*)"
    r"(?:-(?P<pre>(?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*)"
    r"(?:\.(?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*))*))?"
)
VERSION_RE = SEMVER_RE
TAG_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._+-]*")
REPO_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]*/[A-Za-z0-9][A-Za-z0-9._-]*")
CHECKSUM_LINE_RE = re.compile(r"([a-f0-9]{64})  ([A-Za-z0-9][A-Za-z0-9._-]*)")
BUNDLE_ID_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]*")
PRODUCT_NAME_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._ -]*")
HOMEPAGE_RE = re.compile(r"https://[^\s\"\\]+")
RUBY_VERSION_LINE_RE = re.compile(r'^\s+version\s+(?:"([^"]+)"|\'([^\']+)\')\s*$')

DOWNGRADE_EXIT_CODE = 3

FORMULA_DESC = "Fuseki-compatible RDF store, SPARQL engine, and offline CLI tools"
FORMULA_LICENSE = "Apache-2.0"


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ValueError(message)


def parse_semver(version: str) -> tuple[int, int, int, int, tuple[tuple[int, int | str], ...]]:
    """Parse a SemVer version into a tuple ordered by SemVer 2.0.0 precedence."""
    match = SEMVER_RE.fullmatch(version)
    require(match is not None, f"invalid version: {version!r}")
    major = int(match.group("major"))
    minor = int(match.group("minor"))
    patch = int(match.group("patch"))
    pre = match.group("pre")
    if pre is None:
        return (major, minor, patch, 1, ())
    identifiers: list[tuple[int, int | str]] = []
    for ident in pre.split("."):
        if ident.isascii() and ident.isdigit():
            identifiers.append((0, int(ident)))
        else:
            identifiers.append((1, ident))
    return (major, minor, patch, 0, tuple(identifiers))


def parse_existing_version(path: Path) -> str | None:
    """Read the declared version from an existing Formula or Cask file, or None if absent."""
    if not path.exists() and not path.is_symlink():
        return None
    require(not path.is_symlink() and path.is_file(), f"invalid existing tap file: {path}")
    matches: list[str] = []
    for line in path.read_text(encoding="utf-8").splitlines():
        match = RUBY_VERSION_LINE_RE.match(line)
        if match is not None:
            matches.append(match.group(1) if match.group(1) is not None else match.group(2))
    require(
        len(matches) == 1,
        f"expected exactly one version declaration in {path}, found {len(matches)}",
    )
    parse_semver(matches[0])
    return matches[0]


def should_update(existing_path: Path, version: str) -> tuple[bool, str | None]:
    """Return whether version may replace existing_path without downgrading SemVer."""
    target = parse_semver(version)
    existing_version = parse_existing_version(existing_path)
    if existing_version is None:
        return True, None
    return target >= parse_semver(existing_version), existing_version


def ruby_string(value: str) -> str:
    """Return a safely escaped double-quoted Ruby string literal."""
    require("\n" not in value and "\r" not in value, "multiline Ruby string is not allowed")
    escaped = value.replace("\\", "\\\\").replace('"', '\\"').replace("#{", "\\#{")
    return f'"{escaped}"'


def parse_checksums(path: Path) -> dict[str, str]:
    """Parse a SHA256SUMS file strictly as '<64 lowercase hex>  <filename>' lines."""
    text = path.read_text(encoding="utf-8")
    entries: dict[str, str] = {}
    for lineno, line in enumerate(text.splitlines(), start=1):
        match = CHECKSUM_LINE_RE.fullmatch(line)
        require(match is not None, f"malformed checksum line {lineno} in {path}: {line!r}")
        digest, name = match.groups()
        require(name not in entries, f"duplicate checksum entry for {name} in {path}")
        entries[name] = digest
    require(bool(entries), f"empty checksums file: {path}")
    return entries


def load_tauri_metadata(path: Path) -> dict[str, str]:
    """Read desktop bundle identity and descriptions from tauri.conf.json."""
    config = json.loads(path.read_text(encoding="utf-8"))
    require(isinstance(config, dict), f"invalid JSON object in {path}")
    product_name = config.get("productName")
    identifier = config.get("identifier")
    bundle = config.get("bundle")
    require(isinstance(product_name, str) and PRODUCT_NAME_RE.fullmatch(product_name) is not None,
            f"invalid productName in {path}")
    require(isinstance(identifier, str) and BUNDLE_ID_RE.fullmatch(identifier) is not None,
            f"invalid identifier in {path}")
    require(isinstance(bundle, dict), f"missing bundle object in {path}")
    homepage = bundle.get("homepage")
    require(isinstance(homepage, str) and HOMEPAGE_RE.fullmatch(homepage) is not None,
            f"invalid bundle.homepage in {path}")
    desc = bundle.get("longDescription", f"{product_name} desktop workbench")
    require(isinstance(desc, str) and bool(desc.strip()), f"invalid bundle.longDescription in {path}")
    return {
        "product_name": product_name,
        "identifier": identifier,
        "homepage": homepage,
        "desc": desc.strip().rstrip("."),
    }


def formula_asset_names(version: str) -> dict[str, str]:
    """Return the server release archive names consumed by the formula."""
    return {
        "macos_arm64": f"sparkles-{version}-aarch64-apple-darwin.tar.gz",
        "linux_arm64": f"sparkles-{version}-aarch64-unknown-linux-gnu.tar.gz",
        "linux_x86_64": f"sparkles-{version}-x86_64-unknown-linux-gnu.tar.gz",
    }


def cask_asset_name(version: str, product_name: str) -> str:
    """Return the macOS desktop DMG asset name consumed by the cask."""
    return f"{product_name}_{version}_aarch64.dmg"


def asset_names(version: str, product_name: str) -> dict[str, str]:
    """Return the exact release asset names consumed by the tap."""
    return {
        **formula_asset_names(version),
        "macos_dmg": cask_asset_name(version, product_name),
    }


def resolve_checksums(checksums: dict[str, str], assets: dict[str, str]) -> dict[str, str]:
    missing = [name for name in assets.values() if name not in checksums]
    require(not missing, "missing required release checksums: " + ", ".join(missing))
    return {key: checksums[name] for key, name in assets.items()}


def render_formula(
    *,
    version: str,
    tag: str,
    repo: str,
    homepage: str,
    assets: dict[str, str],
    digests: dict[str, str],
) -> str:
    base_url = f"https://github.com/{repo}/releases/download/{tag}"
    macos_url = f"{base_url}/{assets['macos_arm64']}"
    linux_arm_url = f"{base_url}/{assets['linux_arm64']}"
    linux_x86_url = f"{base_url}/{assets['linux_x86_64']}"
    return "\n".join([
        "class Sparkles < Formula",
        f"  desc {ruby_string(FORMULA_DESC)}",
        f"  homepage {ruby_string(homepage)}",
        f"  version {ruby_string(version)}",
        f"  license {ruby_string(FORMULA_LICENSE)}",
        "",
        "  on_macos do",
        "    on_arm do",
        f"      url {ruby_string(macos_url)}",
        f"      sha256 {ruby_string(digests['macos_arm64'])}",
        "    end",
        "  end",
        "",
        "  on_linux do",
        "    on_arm do",
        f"      url {ruby_string(linux_arm_url)}",
        f"      sha256 {ruby_string(digests['linux_arm64'])}",
        "    end",
        "",
        "    on_intel do",
        f"      url {ruby_string(linux_x86_url)}",
        f"      sha256 {ruby_string(digests['linux_x86_64'])}",
        "    end",
        "  end",
        "",
        "  def install",
        '    bin.install "bin/sparkles"',
        '    man1.install Dir["share/man/man1/*.1"] if Dir.exist?("share/man/man1")',
        '    bash_completion.install "share/bash-completion/completions/sparkles" => "sparkles" if File.exist?("share/bash-completion/completions/sparkles")',
        '    zsh_completion.install "share/zsh/site-functions/_sparkles" => "_sparkles" if File.exist?("share/zsh/site-functions/_sparkles")',
        '    fish_completion.install "share/fish/vendor_completions.d/sparkles.fish" if File.exist?("share/fish/vendor_completions.d/sparkles.fish")',
        '    doc.install Dir["share/doc/sparkles/*"] if Dir.exist?("share/doc/sparkles")',
        "  end",
        "",
        "  def post_install",
        '    (var/"sparkles").mkpath',
        '    (var/"log").mkpath',
        "  end",
        "",
        "  service do",
        '    run [opt_bin/"sparkles", "serve", "--data-dir", var/"sparkles", "--host", "127.0.0.1", "--port", "3030"]',
        "    keep_alive true",
        '    working_dir var/"sparkles"',
        '    log_path var/"log/sparkles.log"',
        '    error_log_path var/"log/sparkles.log"',
        "  end",
        "",
        "  test do",
        '    assert_match version.to_s, shell_output("#{bin}/sparkles tools version")',
        "  end",
        "end",
        "",
    ])


def render_cask(
    *,
    version: str,
    tag: str,
    repo: str,
    metadata: dict[str, str],
    dmg_name: str,
    dmg_sha256: str,
) -> str:
    url = f"https://github.com/{repo}/releases/download/{tag}/{dmg_name}"
    bundle_id = metadata["identifier"]
    app_bundle = f"{metadata['product_name']}.app"
    # Keep ~/Library/Application Support/<bundle_id> out of zap because
    # desktop/src-tauri/src/main.rs stores the user's persistent workspace RDF
    # database and recent-workspace history there.
    zap_paths = [
        f"~/Library/Caches/{bundle_id}",
        f"~/Library/Preferences/{bundle_id}.plist",
        f"~/Library/Saved Application State/{bundle_id}.savedState",
        f"~/Library/WebKit/{bundle_id}",
    ]
    zap_lines = [f"    {ruby_string(path)}," for path in zap_paths]
    return "\n".join([
        'cask "sparkles" do',
        f"  version {ruby_string(version)}",
        f"  sha256 {ruby_string(dmg_sha256)}",
        "",
        f"  url {ruby_string(url)}",
        f"  name {ruby_string(metadata['product_name'])}",
        f"  desc {ruby_string(metadata['desc'])}",
        f"  homepage {ruby_string(metadata['homepage'])}",
        "",
        # A bare release is a minimum. Homebrew deprecates the comparison string.
        "  depends_on macos: :big_sur",
        "  depends_on arch: :arm64",
        "",
        f"  app {ruby_string(app_bundle)}",
        "",
        # Gatekeeper refuses the quarantined bundle, which is not notarized.
        "  postflight do",
        '    system_command "/usr/bin/xattr",',
        f'                   args: ["-dr", "com.apple.quarantine", "#{{appdir}}/{app_bundle}"]',
        "  end",
        "",
        "  zap trash: [",
        *zap_lines,
        "  ]",
        "end",
        "",
    ])


def generate_tap(
    *,
    version: str,
    tag: str,
    repo: str,
    checksums_path: Path,
    out_dir: Path,
    tauri_config: Path = DEFAULT_TAURI_CONFIG,
    allow_missing_cask: bool = False,
    cask_only: bool = False,
) -> tuple[Path | None, Path | None]:
    require(VERSION_RE.fullmatch(version) is not None, f"invalid version: {version!r}")
    require(TAG_RE.fullmatch(tag) is not None, f"invalid tag: {tag!r}")
    require(REPO_RE.fullmatch(repo) is not None, f"invalid repository: {repo!r}")
    require(not (allow_missing_cask and cask_only), "allow_missing_cask and cask_only cannot be combined")

    metadata = load_tauri_metadata(tauri_config)
    checksums = parse_checksums(checksums_path)
    dmg_name = cask_asset_name(version, metadata["product_name"])

    formula: str | None = None
    cask: str | None = None

    if cask_only:
        digests = resolve_checksums(checksums, {"macos_dmg": dmg_name})
        cask = render_cask(
            version=version,
            tag=tag,
            repo=repo,
            metadata=metadata,
            dmg_name=dmg_name,
            dmg_sha256=digests["macos_dmg"],
        )
    else:
        formula_assets = formula_asset_names(version)
        if allow_missing_cask:
            digests = resolve_checksums(checksums, formula_assets)
            dmg_sha256 = checksums.get(dmg_name)
        else:
            all_assets = {**formula_assets, "macos_dmg": dmg_name}
            digests = resolve_checksums(checksums, all_assets)
            dmg_sha256 = digests["macos_dmg"]

        formula = render_formula(
            version=version,
            tag=tag,
            repo=repo,
            homepage=metadata["homepage"],
            assets=formula_assets,
            digests=digests,
        )
        if dmg_sha256 is not None:
            cask = render_cask(
                version=version,
                tag=tag,
                repo=repo,
                metadata=metadata,
                dmg_name=dmg_name,
                dmg_sha256=dmg_sha256,
            )

    formula_path: Path | None = None
    cask_path: Path | None = None
    if formula is not None:
        formula_path = out_dir / "Formula" / "sparkles.rb"
        formula_path.parent.mkdir(parents=True, exist_ok=True)
        formula_path.write_text(formula, encoding="utf-8")
    if cask is not None:
        cask_path = out_dir / "Casks" / "sparkles.rb"
        cask_path.parent.mkdir(parents=True, exist_ok=True)
        cask_path.write_text(cask, encoding="utf-8")
    return formula_path, cask_path


def _main_should_update(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        prog="homebrew_tap.py should-update",
        description="Check whether a target version may update an existing Homebrew formula or cask.",
    )
    parser.add_argument(
        "--existing",
        type=Path,
        required=True,
        help="Path to an existing Formula/sparkles.rb or Casks/sparkles.rb file",
    )
    parser.add_argument(
        "--version",
        required=True,
        help="Candidate release version without leading v (for example 0.1.0 or 0.1.0-rc.1)",
    )
    args = parser.parse_args(argv)
    try:
        allowed, existing_version = should_update(args.existing, args.version)
    except (OSError, ValueError) as error:
        print(f"homebrew-tap: {error}", file=sys.stderr)
        return 1
    if not allowed:
        print(
            f"homebrew-tap: refusing downgrade of {args.existing} "
            f"from {existing_version} to {args.version}",
            file=sys.stderr,
        )
        return DOWNGRADE_EXIT_CODE
    return 0


def main(argv: list[str] | None = None) -> int:
    raw_argv = list(sys.argv[1:] if argv is None else argv)
    if raw_argv and raw_argv[0] == "should-update":
        return _main_should_update(raw_argv[1:])

    parser = argparse.ArgumentParser(
        description=__doc__,
        epilog="Subcommands: use 'should-update --existing <file> --version <ver>' to guard against downgrades.",
    )
    parser.add_argument("--version", required=True, help="Release version without leading v (for example 0.1.0)")
    parser.add_argument("--tag", required=True, help="Release tag (for example v0.1.0 or v0.1.0-rc.1)")
    parser.add_argument("--repo", default=DEFAULT_REPO, help="GitHub owner/repository")
    parser.add_argument("--checksums", type=Path, required=True, help="Path to SHA256SUMS")
    parser.add_argument("--out", type=Path, required=True, help="Output Homebrew tap directory")
    parser.add_argument(
        "--tauri-config",
        type=Path,
        default=DEFAULT_TAURI_CONFIG,
        help="Path to desktop/src-tauri/tauri.conf.json",
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--allow-missing-cask",
        action="store_true",
        help="Generate Formula/sparkles.rb even when the macOS desktop .dmg checksum is absent",
    )
    mode.add_argument(
        "--cask-only",
        action="store_true",
        help="Generate only Casks/sparkles.rb from a checksums file containing the macOS desktop .dmg",
    )
    args = parser.parse_args(raw_argv)
    try:
        generate_tap(
            version=args.version,
            tag=args.tag,
            repo=args.repo,
            checksums_path=args.checksums,
            out_dir=args.out,
            tauri_config=args.tauri_config,
            allow_missing_cask=args.allow_missing_cask,
            cask_only=args.cask_only,
        )
    except (OSError, ValueError, json.JSONDecodeError) as error:
        print(f"homebrew-tap: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
