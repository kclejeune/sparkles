#!/usr/bin/env python3
"""Check the builder, release inputs and complete server artifact set before publication."""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import tarfile
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("server_artifact", ROOT / "scripts/server-artifact.py")
artifact = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(artifact)
require = artifact.require


def capacity():
    gib = 1024 ** 3
    memory = {}
    for line in Path('/proc/meminfo').read_text().splitlines():
        fields = line.split()
        if fields and fields[0] in ('MemTotal:', 'MemAvailable:'):
            memory[fields[0][:-1]] = int(fields[1]) * 1024
    tools = ('bash', 'git', 'curl', 'cc', 'c++', 'cmake', 'perl', 'readelf', 'objcopy')
    capacity = {
        'system': platform.system(),
        'machine': platform.machine(),
        'os_release': Path('/etc/os-release').read_text(),
        'cpu_count': os.cpu_count() or 0,
        'host_memory_total_bytes': memory.get('MemTotal', 0),
        'host_memory_available_bytes': memory.get('MemAvailable', 0),
        'workspace_free_bytes': shutil.disk_usage('.').free,
        'missing_tools': [tool for tool in tools if shutil.which(tool) is None],
    }
    failures = []
    if capacity['system'] != 'Linux' or capacity['machine'] != 'x86_64':
        failures.append('requires Linux x86_64')
    if capacity['cpu_count'] < 4:
        failures.append('requires at least 4 host CPUs')
    if capacity['host_memory_total_bytes'] < 15 * gib:
        failures.append('requires at least 15 GiB physical host memory')
    if capacity['host_memory_available_bytes'] < 14 * gib:
        failures.append('requires at least 14 GiB available host memory')
    if capacity['workspace_free_bytes'] < 24 * gib:
        failures.append('requires at least 24 GiB free workspace storage')
    if capacity['missing_tools']:
        failures.append('missing native build tools')
    print(json.dumps({'capacity': capacity, 'failures': failures}, sort_keys=True))
    if failures:
        raise SystemExit('server artifact preflight refused: ' + '; '.join(failures))


def workspace_version(root=ROOT):
    return tomllib.loads((root / "Cargo.toml").read_text())["workspace"]["package"]["version"]


def versions(root, version):
    """Refuse mixed server, chart and binding versions before a tag can publish."""
    require(re.fullmatch(r"(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)(?:-rc\.[1-9]\d*)?", version),
            "expected a X.Y.Z or X.Y.Z-rc.N version")
    require(workspace_version(root) == version, "tag differs from workspace version")
    chart = (root / "deploy/helm/sparkles/Chart.yaml").read_text()
    for key in ("version", "appVersion"):
        require(re.search(rf'^{key}: "?{re.escape(version)}"?$', chart, re.M), f"wrong chart {key}")
    for crate in ("py", "ffi", "node"):
        manifest = root / f"crates/sparkles-{crate}/Cargo.toml"
        require(tomllib.loads(manifest.read_text())["package"]["version"] == version,
                f"wrong version in {manifest}")
    require(f"version={version}" in (root / "jvm/gradle.properties").read_text().splitlines(),
            "wrong Gradle version")
    for manifest in [*(root / "js").glob("*/package.json"), *(root / "js/engine/npm").glob("*/package.json")]:
        require(json.loads(manifest.read_text())["version"] == version, f"wrong version in {manifest}")


MAX_RELEASE_NOTES_CHARS = 100_000
CHANGELOG_REPO = "kclejeune/sparkles"


def _truncate_section(text, budget, note):
    """Trim a Markdown section body to fit within budget characters."""
    if len(text) <= budget:
        return text
    if budget <= 0:
        return ""
    suffix = f"\n\n{note}"
    if budget <= len(suffix):
        return note[:budget]
    limit = budget - len(suffix)
    cut = text[:limit]
    newline = cut.rfind("\n")
    if newline > 0:
        cut = cut[:newline]
    return cut.rstrip() + suffix


def bound_release_notes(heading, notes, tag, max_chars=MAX_RELEASE_NOTES_CHARS):
    """Bound extracted release notes under GitHub's 125,000-character release body limit."""
    if len(notes) <= max_chars:
        return notes

    changelog_url = f"https://github.com/{CHANGELOG_REPO}/blob/{tag}/CHANGELOG.md"
    notice = (
        "The complete release entry exceeds GitHub's release notes size limit. "
        f"The full changelog is in [CHANGELOG.md]({changelog_url})."
    )
    trunc_note = f"This section is truncated for GitHub release notes size limits. See [CHANGELOG.md]({changelog_url}) for the complete text."

    parts = re.split(r"(?m)^(?=### )", notes)
    overview = parts[0].strip()
    format_bodies = []
    compat_bodies = []
    for part in parts[1:]:
        header, _, body = part.partition("\n")
        title = header.strip()
        body = body.strip()
        if title == "### Format" and body:
            format_bodies.append(body)
        elif title == "### Compatibility" and body:
            compat_bodies.append(body)

    format_body = "\n\n".join(format_bodies)
    compat_body = "\n\n".join(compat_bodies)
    header_block = f"## {heading}\n\n{notice}"

    def render(ov, fmt, cmp):
        blocks = [header_block]
        if ov:
            blocks.append(ov)
        blocks.append(f"### Format\n\n{fmt}" if fmt else "### Format")
        blocks.append(f"### Compatibility\n\n{cmp}" if cmp else "### Compatibility")
        return "\n\n".join(blocks)

    summary = render(overview, format_body, compat_body)
    if len(summary) <= max_chars:
        return summary

    # Even the summary exceeds max_chars; budget the opening overview and required subsections.
    structural_overhead = len(render("", "", ""))
    if overview:
        structural_overhead += 2  # "\n\n" separator for overview
    if format_body:
        structural_overhead += 2  # "\n\n" between "### Format" and body
    if compat_body:
        structural_overhead += 2  # "\n\n" between "### Compatibility" and body

    available = max(0, max_chars - structural_overhead)
    if overview:
        overview_budget = min(len(overview), available // 5)
        overview = _truncate_section(overview, overview_budget, trunc_note)
        available = max(0, available - len(overview))

    if len(format_body) + len(compat_body) > available:
        half = available // 2
        if len(format_body) <= half:
            format_budget = len(format_body)
            compat_budget = available - format_budget
        elif len(compat_body) <= half:
            compat_budget = len(compat_body)
            format_budget = available - compat_budget
        else:
            format_budget = half
            compat_budget = available - half
        format_body = _truncate_section(format_body, format_budget, trunc_note)
        compat_body = _truncate_section(compat_body, compat_budget, trunc_note)

    summary = render(overview, format_body, compat_body)
    if len(summary) > max_chars:
        summary = summary[:max_chars]
    return summary


def release_notes(root, tag, max_chars=MAX_RELEASE_NOTES_CHARS):
    version = tag.removeprefix("v")
    require(tag == f"v{version}", "expected a vX.Y.Z or vX.Y.Z-rc.N tag")
    versions(root, version)
    sections = re.split(r"^## ", (root / "CHANGELOG.md").read_text(), flags=re.M)
    matches = [s for s in sections[1:] if re.fullmatch(
        rf"\[?{re.escape(version)}\]?(?: - \d{{4}}-\d{{2}}-\d{{2}})?", s.splitlines()[0])]
    require(len(matches) == 1, "missing or duplicate changelog entry")
    heading, _, notes = matches[0].partition("\n")
    for section in ("Format", "Compatibility"):
        require(f"### {section}" in notes.splitlines(), f"missing changelog {section}")
    return bound_release_notes(heading, notes, tag, max_chars=max_chars)


def verify_candidate(directory, target, version, commit, lock_digest, destination):
    """Check an unsigned candidate against this checkout, before signing or executing it."""
    require(target in artifact.BUILDERS, "unexpected platform")
    stem = f"sparkles-{version}-{target}"
    archive = directory / (stem + artifact.extension(target))
    debug = directory / (stem + ".debug.tar.gz")
    sums = directory / "SHA256SUMS"
    entries = artifact.checksum_entries(sums)
    expected = {archive.name, debug.name, "candidate.json"}
    if "linux" in target:
        expected.add("elf-audit.json")
    require(set(entries) == expected and {p.name for p in directory.iterdir()} == expected | {"SHA256SUMS"},
            f"wrong artifact set for {target}")
    for name, digest in entries.items():
        path = directory / name
        require(not path.is_symlink() and path.is_file() and path.stat().st_size and
                artifact.sha256(path) == digest, f"invalid artifact {name}")
    root, record = artifact.verify(archive, sums, destination, version, target)
    require(record == json.loads((directory / "candidate.json").read_text()), "build record differs")
    require(record.get("commit") == commit and record.get("cargo_lock_sha256") == lock_digest
            and record.get("builder") == artifact.BUILDERS[target]
            and record.get("default_features_requested") is True
            and record.get("profile_requested") == "release", "candidate provenance mismatch")
    actual, _ = artifact.audit_binary(root / artifact.executable(target), target)
    require(record.get("elf") == actual, "binary audit differs from build record")
    if actual:
        report = json.loads((directory / "elf-audit.json").read_text())
        arch, *_, kind = target.split("-")
        require(artifact.parse_elf(**report, arch=arch, kind=kind) == actual, "ELF audit mismatch")
    symbol = ("sparkles.pdb" if target == artifact.WINDOWS else
              "sparkles.dSYM/Contents/Resources/DWARF/sparkles" if target.endswith("darwin")
              else "sparkles.debug")
    with tarfile.open(debug, "r:gz") as bundle:
        member = bundle.getmember(f"{stem}.debug/{symbol}")
        require(member.isfile() and member.size > 0 and
                hashlib.file_digest(bundle.extractfile(member), "sha256").hexdigest()
                == record.get("debug_sha256"), "debug symbol mismatch")
    return archive, debug


def collect(source, out, commit):
    version = workspace_version()
    lock_digest = artifact.sha256(ROOT / "Cargo.lock")
    require({p.name for p in source.iterdir()} ==
            {f"server-candidate-{t}" for t in artifact.BUILDERS}, "incomplete platform matrix")
    out.mkdir(parents=True)
    for target in artifact.BUILDERS:
        with tempfile.TemporaryDirectory() as work:
            files = verify_candidate(source / f"server-candidate-{target}", target, version, commit,
                                     lock_digest, Path(work) / "installed")
            for path in files:
                shutil.copyfile(path, out / path.name)
    subprocess.run(["helm", "lint", "deploy/helm/sparkles", "--set", "server.allowOpenNetwork=true"], check=True)
    subprocess.run(["helm", "package", "deploy/helm/sparkles", "--destination", out], check=True)
    require((out / f"sparkles-{version}.tgz").is_file(), "chart version mismatch")
    (out / "SHA256SUMS").write_text("".join(f"{artifact.sha256(p)}  {p.name}\n" for p in sorted(out.iterdir())))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("capacity")
    checking = commands.add_parser("release")
    checking.add_argument("tag")
    collecting = commands.add_parser("collect")
    collecting.add_argument("source", type=Path)
    collecting.add_argument("output", type=Path)
    args = parser.parse_args()
    if args.command == "capacity":
        capacity()
    elif args.command == "release":
        print(release_notes(ROOT, args.tag))
    else:
        collect(args.source, args.output, artifact.run(["git", "rev-parse", "HEAD"], text=True).strip())


if __name__ == "__main__":
    main()
