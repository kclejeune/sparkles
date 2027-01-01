#!/usr/bin/env python3
"""Check or update the Sparkles release set without resolving dependencies (Python 3.11+)."""
import argparse
from datetime import date
import json
from pathlib import Path
import re
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[1]
VERSION = r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}(?:-rc\.[1-9][0-9]*)?"
BINDINGS = ("sparkles-ffi", "sparkles-node", "sparkles-py")
NPM_PLATFORMS = (
    "linux-x64-gnu", "linux-arm64-gnu", "linux-x64-musl", "linux-arm64-musl",
    "darwin-arm64", "win32-x64-msvc", "win32-arm64-msvc",
)
DESKTOP = "desktop/src-tauri"
STATUS = (
    "README.md", "docs/README.md", "docs/CAPABILITIES.md", "docs/DEVELOPMENT.md",
    "docs/FEATURES.md", "docs/USAGE.md", "docs/get-started/README.md",
    "docs/get-started/install.md", "docs/get-started/why-sparkles.md",
    "docs/deploy/monitoring-and-upgrades.md", "website/src/content/partials/status.mdx",
)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def replace(text, pattern, old, new, count=1):
    """Replace only the captured field. Refuse missing, duplicate or stale values."""
    def edit(match):
        require(match[1] == old, f"expected {old}, found {match[1]}")
        return text[match.start():match.start(1)] + new + text[match.end(1):match.end()]

    result, found = re.subn(pattern, edit, text, flags=re.M)
    require(found == count, f"expected {count} occurrence(s) of {pattern}, found {found}")
    return result


def lockfile(text, old, new, required):
    # Match Cargo's package tables, never registry or git packages with the same version.
    parts = re.split(r"^\[\[package\]\]$", text, flags=re.M)
    packages = tomllib.loads(text)["package"]
    require(len(parts) == len(packages) + 1, "unexpected Cargo package table layout")
    seen = set()
    for i, package in enumerate(packages, 1):
        name = package["name"]
        if "source" in package or not re.fullmatch(r"sparkles(?:-.*)?", name):
            continue
        if name == "sparkles-ffi-bindgen":  # Private build tool with its own version.
            continue
        require(name not in seen, f"duplicate local package {name}")
        seen.add(name)
        before, after = old, new
        if name == "sparkles-desktop":
            before, after = old.split("-")[0], new.split("-")[0]
        require(package["version"] == before, f"{name} expected {before}, found {package['version']}")
        parts[i] = replace(parts[i], r'^version = "([^"]+)"$', before, after)
    require(required <= seen, f"missing local packages {sorted(required - seen)}")
    return "[[package]]".join(parts)


def changelog(text, old, new, ready, unreleased_anchor):
    def heading(version):
        v = re.escape(version)
        return rf"^## (?:\[{v}\]|{v})(?: - \d{{4}}-\d{{2}}-\d{{2}})?$"

    matches = list(re.finditer(heading(old), text, re.M))
    require(len(matches) == 1, f"expected one release entry for {old}")
    prefix = text[:matches[0].start()]
    require(re.findall("^## (.*)$", prefix, re.M) == ["Unreleased"],
            f"expected {old} immediately after Unreleased")
    intro, notes = re.split("^## Unreleased$", prefix, flags=re.M)
    if unreleased_anchor:
        require(len(re.findall("^## Unreleased$", text, re.M)) == 1
                and len(re.findall("^### Compatibility$", notes, re.M)) == 1,
                "expected one Unreleased Compatibility heading")
    body = re.split("^## ", text[matches[0].end():], maxsplit=1, flags=re.M)[0]
    for section in ("Format", "Compatibility"):
        chunks = re.split(rf"^### {section}$", body, flags=re.M)
        require(len(chunks) == 2, f"expected one {section} heading for {old}")
        if ready:
            require(re.split("^### ", chunks[1], maxsplit=1, flags=re.M)[0].strip(),
                    f"empty {section} notes for {old}")
    if old == new:
        return text
    require(not re.search(heading(new), text, re.M), f"entry for {new} already exists")
    history = text[matches[0].start():]
    notes = notes.strip()
    for section in ("Format", "Compatibility"):
        count = len(re.findall(rf"^### {section}$", notes, re.M))
        require(count <= 1, f"duplicate Unreleased {section} heading")
        if not count:
            notes += f"\n\n### {section}"
    return f"{intro}## Unreleased\n\n## [{new}] - {date.today()}\n\n{notes.strip()}\n\n{history}"


def plan(root, version=None, tag=None):
    old = tomllib.loads((root / "Cargo.toml").read_text())["workspace"]["package"]["version"]
    new = old if version is None else version
    for value in (old, new):
        require(re.fullmatch(VERSION, value), f"expected X.Y.Z or X.Y.Z-rc.N, got {value!r}")
    if tag is not None:
        require(tag == f"v{old}", f"tag {tag!r} differs from workspace v{old}")
    # Windows MSI requires a numeric version even for release candidates.
    numeric = old.split("-")[0], new.split("-")[0]
    changes = {}

    def update(path, transform):
        try:
            before = changes[path] if path in changes else (root / path).read_text()
            changes[path] = transform(before)
        except (KeyError, ValueError, TypeError) as error:
            raise ValueError(f"{path}: {error}") from error

    def field(path, pattern, count=1):
        update(path, lambda text: replace(text, pattern, old, new, count))

    def manifest(text, versions):
        require(tomllib.loads(text)["package"]["version"] == versions[0], "wrong package version")
        return replace(text, r'^version = "([^"]+)"$', *versions)

    field("Cargo.toml", r'^version = "([^"]+)"$')
    members = set()
    for path in (root / "crates").glob("*/Cargo.toml"):
        if path.parent.name not in BINDINGS:
            package = tomllib.loads(path.read_text())["package"]
            require(package["version"] == {"workspace": True}, f"{path} must inherit the workspace version")
            members.add(package["name"])
    update("Cargo.lock", lambda text: lockfile(text, old, new, members | {"sparkles"}))
    for name in BINDINGS:
        update(f"crates/{name}/Cargo.toml", lambda text: manifest(text, (old, new)))
        update(f"crates/{name}/Cargo.lock", lambda text: lockfile(text, old, new, {name, "sparkles"}))
    python = "crates/sparkles-py/pyproject.toml"
    project = tomllib.loads((root / python).read_text())["project"]
    require("version" in project["dynamic"] and "version" not in project,
            f"{python} must take its version from Cargo")
    update(f"{DESKTOP}/Cargo.toml", lambda text: manifest(text, numeric))
    update(f"{DESKTOP}/Cargo.lock", lambda text: lockfile(text, old, new, {"sparkles-desktop", "sparkles"}))

    def json_version(text, versions, path=None):
        data = json.loads(text)
        require(data["version"] == versions[0], f"expected version {versions[0]}")
        # pnpm pack resolves workspace:* to the exact version required by package_publish.py.
        if path in ("js/client/package.json", "js/engine/package.json"):
            deps = data.get("dependencies")
            require(isinstance(deps, dict) and deps.get("@sparkles-db/common") == "workspace:*",
                    "expected @sparkles-db/common at workspace:*")
        if path == "js/engine/package.json":
            optional = {f"@sparkles-db/engine-{platform}": "workspace:*" for platform in NPM_PLATFORMS}
            require(data.get("optionalDependencies") == optional,
                    "expected all platform optionalDependencies at workspace:*")
        return replace(text, r'^  "version": "([^"]+)"', *versions)

    for path in ("desktop/package.json", f"{DESKTOP}/tauri.conf.json"):
        update(path, lambda text: json_version(text, numeric))
    packages = {"js/client/package.json", "js/common/package.json", "js/engine/package.json"}
    packages.update(f"js/engine/npm/{platform}/package.json" for platform in NPM_PLATFORMS)
    for pattern in ("*/package.json", "engine/npm/*/package.json"):
        packages.update(str(p.relative_to(root)) for p in (root / "js").glob(pattern))
    for path in sorted(packages):
        update(path, lambda text: json_version(text, (old, new), path))
    field("jvm/gradle.properties", r"^version=(.*)$")

    chart = "deploy/helm/sparkles/Chart.yaml"
    field(chart, r"^version: (.*)$")
    field(chart, r'^appVersion: "(.*)"$')
    for name, count in (("serviceaccount", 1), ("service", 2), ("configmap", 1), ("statefulset", 2)):
        path = f"deploy/kustomize/base/{name}.yaml"
        field(path, r"^ +helm\.sh/chart: sparkles-(.*)$", count)
        field(path, r'^ +app\.kubernetes\.io/version: "(.*)"$', count)
    field("deploy/kustomize/base/statefulset.yaml", r"^ +image: ghcr\.io/kclejeune/sparkles:(.*)$", 2)

    for path in STATUS:
        field(path, r"Sparkles ([0-9]\S*) (?:ships|uses|is) ")
    field("website/src/pages/index.astro", r"\bv(\S+) · Apache-2\.0")
    field("docs/get-started/install.md", r"To pin Sparkles to version `([^`]+)`")
    field("docs/get-started/install.md", r"^mise use github:kclejeune/sparkles@(\S+)$")
    field("deploy/helm/sparkles/README.md", r"--set image\.tag=(\S+)")
    for path in ("docs/USAGE.md", "docs/reference/libraries/jvm.md"):
        field(path, r"/libs/sparkles-jena-(\S+)\.jar")
    field("docs/USAGE.md", rf"sparkles:({VERSION})(?:-ocr)?(?= |$)", 7)
    field("docs/USAGE.md", r'^  tag: "(.*)"$')
    field("docs/DEVELOPMENT.md", r"sparkles-(\S+)-x86_64-unknown-linux-gnu\.tar\.gz", 2)
    field("docs/DEVELOPMENT.md", r"SHA256SUMS (\S+) rocky8")
    field("docs/DEVELOPMENT.md", r"oci://ghcr\.io/kclejeune/sparkles:(\S+)")
    api = "docs/api-breaks.toml"
    breaks = tomllib.loads((root / api).read_text())
    entries = breaks.get("entry", [])
    require(type(breaks.get("schema_version")) is int and breaks["schema_version"] == 1
            and set(breaks) <= {"schema_version", "entry"} and isinstance(entries, list),
            f"{api} has an unsupported schema")
    baseline = tomllib.loads((root / "docs/api-compatibility.toml").read_text())["baseline"]["id"]
    anchors = {f"{old}-compatibility": 0, "unreleased-compatibility": 0}
    for entry in entries:
        require(isinstance(entry, dict) and entry.get("baseline") == baseline
                and entry.get("target") == old and entry.get("changelog") in anchors,
                f"{api} expected baseline {baseline}, target {old} and a current or Unreleased anchor")
        anchors[entry["changelog"]] += 1
    update("CHANGELOG.md", lambda text: changelog(text, old, new, tag is not None,
                                                  anchors["unreleased-compatibility"]))
    field(api, r'^target = "(.*)"$', len(entries))
    for anchor, count in anchors.items():
        target = anchor if old == new else f"{new}-compatibility"
        update(api, lambda text: replace(text, rf'^changelog = "({re.escape(anchor)})"$', anchor, target, count))
    return old, changes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--check", action="store_true", help="validate the current release set")
    mode.add_argument("version", nargs="?", help="X.Y.Z or X.Y.Z-rc.N")
    parser.add_argument("--dry-run", action="store_true", help="list changes without writing")
    parser.add_argument("--tag", help="also require this exact v-prefixed tag and completed release notes")
    args = parser.parse_args()
    if args.tag is not None and not args.check:
        parser.error("--tag requires --check")
    try:
        old, changes = plan(ROOT, args.version, args.tag)
        if args.check:
            print(f"Release metadata agrees with {old}")
            return
        for path, text in changes.items():
            file = ROOT / path
            if file.read_text() != text:
                print(path)
                if not args.dry_run:
                    file.write_text(text)
        if old != args.version:
            print(f"{old} -> {args.version}. Review Format and Compatibility in CHANGELOG.md.")
    except (ValueError, KeyError, TypeError, OSError) as error:
        sys.exit(f"release metadata: {error}")


if __name__ == "__main__":
    main()
