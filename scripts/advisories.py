#!/usr/bin/env python3
"""Scan what a release ships for dependency advisories.

`cargo-audit` reads the Cargo lockfiles and the versions of the vendored crates against
the RustSec database. `pnpm audit` asks the npm registry about the production dependencies
of the JavaScript lockfiles and about the packages whose code is in the UI bundle. `grype`
matches the Debian packages of the container images, for which the image stage that every
image starts from is built with Docker or Podman. No project code is compiled. The policy
and the accepted findings are in `.github/advisory-exceptions.toml`.

A run scans the image of the architecture that its host builds. The workflow runs
`--image-only` on a host of each released architecture and gives the results to one full
scan with `--images`, so that both are judged together. Language package publishers use
`--dependencies-only` to omit server images.

The exit status is 0 when nothing needs a decision, 1 for a finding or an exception that
does, and 2 when a scan could not run. The report, the scanners' own output and the age
of the databases go to `.artifacts/advisories`.
"""

import argparse
import datetime
import hashlib
import io
import json
import os
import pathlib
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tomllib
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parent.parent
EXCEPTIONS = ".github/advisory-exceptions.toml"
OUT = ".artifacts/advisories"

# The lockfiles of what a release ships: the server and CLI, the three bindings, and the desktop app.
CARGO = [
    "Cargo.lock",
    "crates/sparkles-ffi/Cargo.lock",
    "crates/sparkles-py/Cargo.lock",
    "crates/sparkles-node/Cargo.lock",
    "desktop/src-tauri/Cargo.lock",
]
# The web UI that the server embeds, the npm packages, and the desktop app.
NPM = ["ui/pnpm-lock.yaml", "js/pnpm-lock.yaml", "desktop/pnpm-lock.yaml"]
# The packages whose code the UI build puts in the bundle, which include development
# dependencies such as Svelte. The build writes the file, and CI compares it with the bundle.
BUNDLED = {"ui/pnpm-lock.yaml": "THIRD_PARTY_LICENSES-UI.md"}
# Patched copies of crates.io releases. They are path dependencies in the lockfiles, which
# cargo-audit does not match, so they are looked up by name and version.
VENDORED = ["vendor/oxrdfxml/Cargo.toml", "vendor/spargebra/Cargo.toml"]
# The container images. A test checks that every image starts from the stage scanned here
# and that no later stage installs Debian packages.
IMAGE = "Dockerfile"
IMAGE_STAGE = "base"
# The architectures of the released images. Debian can build a package later for one of them,
# so each has its own packages and its own fixes. A test compares this with the release.
IMAGE_ARCHITECTURES = ("amd64", "arm64")
SCANNED = [*CARGO, *VENDORED, *NPM, IMAGE]
# Tracked lockfiles that no release ships. A test checks that every tracked lockfile is
# in CARGO, NPM or this list.
UNSHIPPED = {
    "crates/sparkles-backup/fuzz/Cargo.lock": "fuzz targets",
    "crates/sparkles-core/fuzz/Cargo.lock": "fuzz targets",
    "crates/sparkles-ffi/fuzz/Cargo.lock": "fuzz targets",
    "crates/sparkles-io/fuzz/Cargo.lock": "fuzz targets",
    "crates/sparkles-bolt/fuzz/Cargo.lock": "fuzz targets",
    "crates/sparkles-office/fuzz/Cargo.lock": "fuzz targets",
    "crates/sparkles-fmt/fuzz/Cargo.lock": "fuzz targets",
    "website/pnpm-lock.yaml": "tools that build the static website",
    "scripts/bench-bindings/node/package-lock.json": "a benchmark harness",
}

# The scanners are pinned release archives, checked against their digests before they run.
CARGO_AUDIT = "0.23.0"
CARGO_AUDIT_SHA256 = {
    "x86_64-unknown-linux-musl": "4f01c74ed84b2dffd0b1d37012a62cdf2a92c96e25bdf8eec7fcc0d4d3eb7811",
    "aarch64-unknown-linux-gnu": "00eff3158429b9629abe8748e971f29f99ee53d4cff54a25072cbb15167bdda8",
    "x86_64-apple-darwin": "845ec02452dd233c292be887700ac99a38a697299423081ee0d8ea1a0c961464",
    "aarch64-apple-darwin": "84101204e5b8013c9a8d7251766aebdef3e7fa1a3ef040cde44d65b48b8c4056",
}
GRYPE = "0.124.0"
GRYPE_SHA256 = {
    "linux_amd64": "eac3d7bfde660dcf286c32da3e470e1dd957fe5fe31bf4b32967587b35fb28fe",
    "linux_arm64": "aa47fcf12b17facbb55c7d620ce2eb819e2bc4a2fd3f1b5a67c416532cb5f145",
    "darwin_amd64": "99d9e657523dd7299c7ec382ce1ee42749bbd8a1dce9f04dc4fcd4d35b83422e",
    "darwin_arm64": "0b7a3ebc5060c8b5d45c3f888c8d51c7d07b722326618c4bd3b1cfcffc5ed2e8",
}

# Prefixes of the environment variables that configure the scanners. A setting of the host
# such as GRYPE_ONLY_NOTFIXED would hide findings, so no scanner sees one.
SCANNER_SETTINGS = ("GRYPE_", "NPM_CONFIG_", "PNPM_CONFIG_")

CARGO_KINDS = {"vulnerability", "unsound", "unmaintained", "yanked", "notice"}
NPM_SEVERITIES = {"info", "low", "moderate", "high", "critical"}
# How far Debian has fixed a vulnerability, in grype's words.
DEBIAN_STATES = {"fixed", "not-fixed", "wont-fix", "unknown"}
FAIL_KEYS = {"cargo-fail": CARGO_KINDS, "npm-fail": NPM_SEVERITIES, "debian-fail": DEBIAN_STATES}
ADVISORY_ID = re.compile(r"RUSTSEC-\d{4}-\d{4}|GHSA(-[0-9a-z]{4}){3}")
CVE_ID = re.compile(r"CVE-\d{4}-\d{4,}")
FIELDS = {"id", "package", "lockfiles", "owner", "rationale", "added", "expires"}


class ScanError(Exception):
    """A scan that did not run, or whose output cannot be read."""


class PolicyError(Exception):
    """An exception file that does not follow its rules."""


def load_policy(path):
    """The policy and the exceptions of the file at PATH."""
    try:
        doc = tomllib.loads(path.read_text())
    except (OSError, tomllib.TOMLDecodeError) as e:
        raise PolicyError(f"{path.name}: {e}") from e
    policy, exceptions = doc.pop("policy", {}), doc.pop("exception", [])
    if doc:
        raise PolicyError(f"unknown keys: {', '.join(sorted(doc))}")
    if set(policy) != {"owner", "max-exception-days", *FAIL_KEYS}:
        raise PolicyError(f"[policy] needs owner, {', '.join(FAIL_KEYS)} and max-exception-days")
    if not isinstance(policy["owner"], str) or not policy["owner"].strip():
        raise PolicyError("[policy] owner must not be empty")
    for key, known in FAIL_KEYS.items():
        if not policy[key] or not set(policy[key]) <= known:
            raise PolicyError(f"{key} must list some of {', '.join(sorted(known))}")
    seen = set()
    for x in exceptions:
        name = x.get("id", "an exception without an id")
        if set(x) != FIELDS:
            wrong = ", ".join(sorted(set(x) ^ FIELDS))
            raise PolicyError(f"{name}: missing or unknown fields: {wrong}")
        # Debian's advisories are named by CVE, and no other scanner reports one
        if IMAGE in x["lockfiles"]:
            if len(x["lockfiles"]) > 1:
                raise PolicyError(f"{name}: {IMAGE} is scanned separately and needs its own exception")
            if not CVE_ID.fullmatch(x["id"]):
                raise PolicyError(f"{name}: the id for {IMAGE} must be a CVE id")
        elif not ADVISORY_ID.fullmatch(x["id"]):
            raise PolicyError(f"{name}: the id must be a RUSTSEC or GHSA id")
        for key in ("package", "owner", "rationale"):
            if not isinstance(x[key], str) or not x[key].strip():
                raise PolicyError(f"{name}: {key} must not be empty")
        if not x["lockfiles"] or not set(x["lockfiles"]) <= set(SCANNED):
            raise PolicyError(f"{name}: lockfiles must list scanned lockfiles, vendored manifests or {IMAGE}")
        if type(x["added"]) is not datetime.date or type(x["expires"]) is not datetime.date:
            raise PolicyError(f"{name}: added and expires must be dates such as 2026-12-01")
        days = (x["expires"] - x["added"]).days
        if not 0 < days <= policy["max-exception-days"]:
            raise PolicyError(f"{name}: an exception lasts 1 to {policy['max-exception-days']} days, not {days}")
        for lock in x["lockfiles"]:
            key = (x["id"], x["package"], lock)
            if key in seen:
                raise PolicyError(f"{name}: a second exception for {x['package']} in {lock}")
            seen.add(key)
    return policy, exceptions


def in_force(x, today):
    """Whether exception X applies on the UTC date TODAY."""
    return x["added"] <= today <= x["expires"]


def date_problems(exceptions, today):
    """A problem for each exception that is not in force on the UTC date TODAY."""
    problems = []
    for x in exceptions:
        if x["expires"] < today:
            problems.append(f"the exception for {x['id']} expired on {x['expires']}; "
                            f"{x['owner']} must fix the dependency or decide again")
        elif x["added"] > today:
            problems.append(f"the exception for {x['id']} is dated {x['added']}, after today, {today}")
    return problems


def parse_json(text, what):
    try:
        doc = json.loads(text)
    except ValueError as e:
        raise ScanError(f"{what}: the output is not JSON: {text.strip()[:300]!r}") from e
    if not isinstance(doc, dict):
        raise ScanError(f"{what}: the output is not a JSON object")
    return doc


def cargo_findings(doc, lockfile):
    """The findings of one `cargo audit --json` document."""
    try:
        rows = [("vulnerability", v) for v in doc["vulnerabilities"]["list"]]
        rows += [(kind, w) for kind, ws in doc["warnings"].items() for w in ws]
        found = []
        for kind, row in rows:
            advisory, package = row.get("advisory") or {}, row["package"]
            found.append({
                "lockfile": lockfile,
                "class": kind,
                "id": advisory.get("id") or f"{kind}:{package['name']}@{package['version']}",
                "package": package["name"],
                "versions": [package["version"]],
                "title": advisory.get("title") or kind,
                "patched": (row.get("versions") or {}).get("patched") or [],
                "url": advisory.get("url") or "",
            })
        return found
    except (KeyError, TypeError, AttributeError) as e:
        raise ScanError(f"{lockfile}: unexpected cargo-audit output: {e!r}") from e


def npm_findings(doc, lockfile):
    """The findings of one `pnpm audit --json` document."""
    if "error" in doc or not isinstance(doc.get("advisories"), dict):
        raise ScanError(f"{lockfile}: pnpm audit failed: {json.dumps(doc.get('error', doc))[:300]}")
    found = []
    try:
        for a in doc["advisories"].values():
            url = a.get("url") or ""
            ghsa = ADVISORY_ID.search(a.get("github_advisory_id") or url)
            found.append({
                "lockfile": lockfile,
                "class": a["severity"],
                "id": ghsa.group() if ghsa else f"npm:{a['id']}",
                "package": a["module_name"],
                "versions": sorted({f["version"] for f in a.get("findings", [])}),
                "title": a.get("title") or "",
                "patched": [a["patched_versions"]] if a.get("patched_versions") else [],
                "url": url,
            })
    except (KeyError, TypeError, AttributeError) as e:
        raise ScanError(f"{lockfile}: unexpected pnpm output: {e!r}") from e
    return found


def debian_findings(doc, source):
    """The findings of one `grype -o json` document of a Debian image."""
    try:
        if doc["distro"]["name"] != "debian":
            raise ScanError(f"{source}: the image is {doc['distro']['name']}, not debian")
        found = []
        for m in doc["matches"]:
            v, package = m["vulnerability"], m["artifact"]
            if package["type"] != "deb":
                continue
            fix = v["fix"]
            if fix["state"] not in DEBIAN_STATES:
                raise ScanError(f"{source}: unknown fix state {fix['state']!r} of {v['id']}")
            found.append({
                "lockfile": source,
                "class": fix["state"],
                "id": v["id"],
                "package": package["name"],
                "versions": [package["version"]],
                "title": f"{v['severity'].lower()} severity",
                "severity": v["severity"].lower(),
                "patched": fix.get("versions") or [],
                "url": v.get("dataSource") or "",
            })
        return found
    except (KeyError, TypeError, AttributeError) as e:
        raise ScanError(f"{source}: unexpected grype output: {e!r}") from e


def bundled_packages(text, lockfile, source):
    """The names and versions of the npm packages in the table of the UI's license notices,
    each of which must be in the text of the LOCKFILE."""
    packages = set(re.findall(r"^\| ((?:@[^\s/|]+/)?[^\s/|]+) \| (\d[^\s|]*) \|", text, re.M))
    # the framework is in every bundle, so its absence means that the table was not read
    if not {"svelte", "@sveltejs/kit"} <= {name for name, _ in packages}:
        raise ScanError(f"{source}: the package table names no svelte or @sveltejs/kit")
    # an old table would match none of the versions that the audit reports
    locked = set(re.findall(r"^  '?((?:@[^\s/@]+/)?[^\s/@]+)@(\d[^\s:'(]*)'?:", lockfile, re.M))
    if stale := sorted(packages - locked):
        raise ScanError(f"{source}: not in the lockfile: {', '.join('@'.join(p) for p in stale)}; "
                        "run `mise run licenses`")
    return packages


def bundled_findings(production, everything, bundled):
    """PRODUCTION, and the findings of EVERYTHING in the BUNDLED names and versions. A finding
    of both is listed once with the versions of both."""
    merged = {(f["id"], f["package"]): dict(f) for f in production}
    for f in everything:
        versions = {v for v in f["versions"] if (f["package"], v) in bundled}
        if versions:
            kept = merged.setdefault((f["id"], f["package"]), {**f, "versions": []})
            kept["versions"] = sorted({*kept["versions"], *versions})
    return list(merged.values())


def vendored_lockfile(manifest, source):
    """The name of a vendored crate, and a lockfile that names the release it was copied from."""
    try:
        package = tomllib.loads(manifest)["package"]
        name, version = package["name"], package["version"]
    except (tomllib.TOMLDecodeError, KeyError) as e:
        raise ScanError(f"{source}: no package name and version: {e!r}") from e
    return name, (f'version = 4\n\n[[package]]\nname = "{name}"\nversion = "{version}"\n'
                  'source = "registry+https://github.com/rust-lang/crates.io-index"\n')


def fail_key(source):
    if source == IMAGE:
        return "debian-fail"
    return "npm-fail" if source in NPM else "cargo-fail"


def judge(findings, policy, exceptions, today, partial=()):
    """Give each finding a status, and return the problems that need a decision. An exception
    may match nothing in the sources of PARTIAL, which were not scanned completely."""
    problems, used = [], set()
    for f in findings:
        failing = policy[fail_key(f["lockfile"])]
        match = next((i for i, x in enumerate(exceptions)
                      if x["id"] == f["id"] and x["package"] == f["package"]
                      and f["lockfile"] in x["lockfiles"]), None)
        if match is not None:
            used.add((match, f["lockfile"]))
        if f["class"] in failing and (match is None or not in_force(exceptions[match], today)):
            f["status"] = "fail"
            problems.append(f"{f['lockfile']}: {f['id']} ({f['class']}) in {f['package']} "
                            f"{', '.join(f['versions'])}: {f['title']}")
        else:
            f["status"] = "reported" if match is None else "excepted"
    problems += [f"{EXCEPTIONS}: {p}" for p in date_problems(exceptions, today)]
    for i, x in enumerate(exceptions):
        for lock in x["lockfiles"]:
            if (i, lock) not in used and lock not in partial:
                problems.append(f"{EXCEPTIONS}: the exception for {x['id']} matches nothing in {lock}; remove it")
    return problems


def machine():
    """The architecture and system of this host, in the words of cargo-audit's targets."""
    arch = {"x86_64": "x86_64", "amd64": "x86_64", "aarch64": "aarch64", "arm64": "aarch64"}.get(
        platform.machine().lower())
    system = {"Linux": "unknown-linux", "Darwin": "apple-darwin"}.get(platform.system())
    if not arch or not system:
        raise ScanError(f"no pinned scanners for {platform.system()} {platform.machine()}")
    return arch, system


def unpack(archive, digest, dest, name):
    """Write the program NAME of ARCHIVE to DEST after checking the archive's DIGEST."""
    actual = hashlib.sha256(archive).hexdigest()
    if actual != digest:
        raise ScanError(f"{name} archive has digest {actual}, expected {digest}")
    with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as tar:
        member = next((m for m in tar if m.isfile() and pathlib.PurePosixPath(m.name).name == name), None)
        if member is None:
            raise ScanError(f"the {name} archive holds no {name}")
        data = tar.extractfile(member).read()
    dest.parent.mkdir(parents=True, exist_ok=True)
    partial = dest.with_name(f"{dest.name}.{os.getpid()}")
    partial.write_bytes(data)
    partial.chmod(0o755)
    partial.replace(dest)


def tool(out, name, version, digest, url):
    """A pinned scanner, downloaded once."""
    binary = out / "tools" / f"{name}-{version}-{digest[:12]}"
    if not binary.is_file():
        try:
            with urllib.request.urlopen(url, timeout=120) as r:
                archive = r.read()
        except OSError as e:
            raise ScanError(f"cannot download {name}: {e}") from e
        unpack(archive, digest, binary, name)
    return binary


def cargo_audit(out):
    prefix = "-".join(machine())
    target = next(t for t in CARGO_AUDIT_SHA256 if t.startswith(prefix))
    return tool(out, "cargo-audit", CARGO_AUDIT, CARGO_AUDIT_SHA256[target],
                f"https://github.com/rustsec/rustsec/releases/download/cargo-audit%2Fv{CARGO_AUDIT}/"
                f"cargo-audit-{target}-v{CARGO_AUDIT}.tgz")


def grype(out):
    arch, system = machine()
    target = f"{'darwin' if 'darwin' in system else 'linux'}_{'amd64' if arch == 'x86_64' else 'arm64'}"
    return tool(out, "grype", GRYPE, GRYPE_SHA256[target],
                f"https://github.com/anchore/grype/releases/download/v{GRYPE}/grype_{GRYPE}_{target}.tar.gz")


def run(command, cwd, what, statuses=(0, 1), quiet=False, env=None):
    """The standard output of a scanner, which exits 1 when it finds something. A QUIET
    command may print nothing. ENV is added to the environment of this process, without the
    variables that configure a scanner."""
    inherited = {k: v for k, v in os.environ.items() if not k.upper().startswith(SCANNER_SETTINGS)}
    try:
        p = subprocess.run([str(c) for c in command], cwd=cwd, capture_output=True, text=True, timeout=600,
                           env={**inherited, **(env or {})})
    except (OSError, subprocess.TimeoutExpired) as e:
        raise ScanError(f"{what}: {e}") from e
    if p.returncode not in statuses or not (quiet or p.stdout.strip()):
        raise ScanError(f"{what}: exit status {p.returncode}: {(p.stderr or p.stdout).strip()[-600:]}")
    return p.stdout


def raw_name(source):
    return source.replace("/", "-") + ".json"


def scan_cargo(root, out):
    findings, sources = [], {}
    binary = cargo_audit(out)
    # cargo-audit reads the ignored advisories of an audit.toml in Cargo's home and below the
    # working directory, so both are a directory that holds none
    home = out / "cargo-home"
    shutil.rmtree(home, ignore_errors=True)
    home.mkdir(parents=True)

    def audit(source, lockfile):
        # Every scan fetches the database, because cargo-audit names its commit and date
        # only then.
        text = run([binary, "audit", "--json", "--db", out / "advisory-db", "--file", lockfile], home, source,
                   env={"CARGO_HOME": str(home)})
        (out / raw_name(source)).write_text(text)
        doc = parse_json(text, source)
        findings.extend(cargo_findings(doc, source))
        database = doc.get("database") or {}
        if not database.get("last-updated"):
            raise ScanError(f"{source}: cargo-audit names no database date")
        sources[source] = {"scanner": f"cargo-audit {CARGO_AUDIT}", "database": database}

    for lock in CARGO:
        audit(lock, root / lock)
    for manifest in VENDORED:
        name, text = vendored_lockfile((root / manifest).read_text(), manifest)
        lock = out / "vendored" / name / "Cargo.lock"
        lock.parent.mkdir(parents=True, exist_ok=True)
        lock.write_text(text)
        audit(manifest, lock)
    return findings, sources


def scan_npm(root, out):
    findings, sources = [], {}
    # A setting such as `production=true` in the user's .npmrc or in pnpm's global rc file
    # makes the audit skip the development dependencies, so both are looked up in a
    # directory that holds no settings. HOME stays, since a version manager can need it.
    home = out / "pnpm-home"
    shutil.rmtree(home, ignore_errors=True)
    home.mkdir(parents=True)
    (home / "npmrc").touch()
    env = {"NPM_CONFIG_USERCONFIG": str(home / "npmrc"), "XDG_CONFIG_HOME": str(home)}
    for lock in NPM:
        def audit(name, *args):
            # the level is explicit, since an .npmrc can raise it
            text = run(["pnpm", "audit", *args, "--audit-level", "low", "--json"], (root / lock).parent, lock,
                       env=env)
            (out / raw_name(name)).write_text(text)
            return npm_findings(parse_json(text, lock), lock)

        found, scanner = audit(lock, "--prod"), "pnpm audit --prod"
        if notices := BUNDLED.get(lock):
            bundled = bundled_packages((root / notices).read_text(), (root / lock).read_text(), notices)
            found = bundled_findings(found, audit(f"{lock}-all"), bundled)
            scanner += f", and pnpm audit for the packages of {notices}"
        findings += found
        sources[lock] = {"scanner": scanner, "queriedAt": now()}
    return findings, sources


def image_architecture(packages):
    """The one architecture of the PACKAGES of an image, beside those for `all`."""
    # the packages are asked, because an engine can build for another architecture than its host's
    names = {p.split()[-1] for p in packages if p.strip()} - {"all"}
    if len(names) != 1 or not names <= set(IMAGE_ARCHITECTURES):
        raise ScanError(f"{IMAGE}: packages of unexpected architectures: {', '.join(sorted(names)) or 'none'}")
    return names.pop()


def image_inventory(root, out):
    """Build the image stage that every container image starts from, and write its Debian
    packages and their vulnerabilities to a file named by the architecture."""
    engine = next((e for e in ("docker", "podman") if shutil.which(e)), None)
    if engine is None:
        raise ScanError(f"{IMAGE}: building the image stage needs docker or podman")
    binary = grype(out)
    image_id, archive, config = out / "image.id", out / "image.tar", out / "grype.yaml"
    # an empty configuration, so that a file of the user or the checkout cannot ignore findings
    config.write_text("{}\n")
    image_id.unlink(missing_ok=True)
    archive.unlink(missing_ok=True)
    # without the cache, so that the packages are the ones a release would install now
    run([engine, "build", "--pull", "--no-cache", "--target", IMAGE_STAGE, "--iidfile", image_id, root],
        root, IMAGE, (0,), quiet=True)
    image = image_id.read_text().strip()
    try:
        packages = run([engine, "run", "--rm", "--network", "none", "--entrypoint", "dpkg-query", image,
                        "-W", "-f", "${Package} ${Version} ${Architecture}\\n"], root, IMAGE, (0,)).splitlines()
        run([engine, "save", "-o", archive, image], root, IMAGE, (0,), quiet=True)
        text = run([binary, f"docker-archive:{archive}", "-o", "json", "--config", config], root, IMAGE, (0,),
                   env={"GRYPE_DB_CACHE_DIR": str(out / "grype-db"), "GRYPE_CHECK_FOR_APP_UPDATE": "false",
                        # an old database is not a clean result
                        "GRYPE_DB_REQUIRE_UPDATE_CHECK": "true"})
    finally:
        archive.unlink(missing_ok=True)
        image_id.unlink(missing_ok=True)
        subprocess.run([engine, "rmi", image], capture_output=True, check=False)
    path = out / "images" / f"{image_architecture(packages)}.json"
    path.parent.mkdir(exist_ok=True)
    path.write_text(json.dumps({"packages": packages, "grype": parse_json(text, IMAGE)}) + "\n")
    return path


def image_findings(paths):
    """The findings of the inventories at PATHS, one for each architecture. A finding of
    several architectures is listed once, unless Debian has fixed it in only some of them."""
    merged, databases, packages = {}, [], {}
    for path in paths:
        try:
            inventory = parse_json(path.read_text(), path.name)
            doc, packages[path.stem] = inventory["grype"], inventory["packages"]
            status = doc["descriptor"]["db"]["status"]
            architecture = image_architecture(packages[path.stem])
        except (OSError, KeyError, TypeError, AttributeError) as e:
            raise ScanError(f"{IMAGE}: cannot read the inventory {path.name}: {e!r}") from e
        if architecture != path.stem:
            raise ScanError(f"{IMAGE}: the inventory {path.name} holds packages for {architecture}")
        if not status.get("built") or not status.get("valid"):
            raise ScanError(f"{IMAGE}: grype names no valid database")
        databases.append({"last-updated": status["built"], "from": status.get("from")})
        for f in debian_findings(doc, IMAGE):
            kept = merged.setdefault((f["id"], f["package"], f["class"]), {**f, "architectures": []})
            for key, values in (("versions", f["versions"]), ("patched", f["patched"]),
                                ("architectures", [path.stem])):
                kept[key] = sorted({*kept[key], *values})
    findings = list(merged.values())
    for f in findings:
        f["title"] += f" on {' and '.join(f['architectures'])}"
    # the older database, since the report states how old the advisories are
    source = {"scanner": f"grype {GRYPE}", "database": min(databases, key=lambda d: d["last-updated"]),
              "packages": packages}
    return findings, {IMAGE: source}


def scan_image(root, out, images=None):
    """The Debian packages of the images, from the inventories in the directory IMAGES, or
    of the architecture that this host builds."""
    if images is None:
        return image_findings([image_inventory(root, out)])
    paths = sorted(images.glob("*.json"))
    if [p.stem for p in paths] != sorted(IMAGE_ARCHITECTURES):
        raise ScanError(f"{IMAGE}: needs the inventories of {' and '.join(IMAGE_ARCHITECTURES)}, "
                        f"not of {', '.join(p.stem for p in paths) or 'none'}")
    return image_findings(paths)


def scan(root, out, images=None, dependencies_only=False):
    """Every finding of what a release ships, and where the advisories came from."""
    findings, sources = [], {}
    scans = [(scan_cargo, ()), (scan_npm, ())]
    if not dependencies_only:
        scans.append((scan_image, (images,)))
    for part, args in scans:
        found, origin = part(root, out, *args)
        findings += found
        sources.update(origin)
    return findings, sources


def now():
    return datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds")


def markdown(findings, sources, problems):
    lines = ["## Dependency advisories", ""]
    lines += [f"- {p}" for p in problems] or ["No finding needs a decision."]
    lines += ["", "| Scanned | Advisories as of | Failing | Excepted | Reported |", "|---|---|---:|---:|---:|"]
    for lock, s in sources.items():
        count = {k: sum(f["lockfile"] == lock and f["status"] == k for f in findings)
                 for k in ("fail", "excepted", "reported")}
        when = s.get("queriedAt") or s["database"]["last-updated"]
        lines.append(f"| `{lock}` | {when} | {count['fail']} | {count['excepted']} | {count['reported']} |")
    return "\n".join(lines) + "\n"


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--check-policy", action="store_true",
                        help="check the exception file and its dates without a scan or the network")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--dependencies-only", action="store_true",
                      help="scan Cargo and npm dependencies without server images")
    mode.add_argument("--image-only", action="store_true",
                      help="only write the inventory of this host's image to .artifacts/advisories/images")
    mode.add_argument("--images", type=pathlib.Path, metavar="DIR",
                      help="read the image inventories of every released architecture from DIR")
    args = parser.parse_args(argv)
    today = datetime.datetime.now(datetime.timezone.utc).date()
    try:
        policy, exceptions = load_policy(ROOT / EXCEPTIONS)
        if args.check_policy:
            if problems := date_problems(exceptions, today):
                raise PolicyError("; ".join(problems))
            print(f"{EXCEPTIONS}: {len(exceptions)} exceptions")
            return 0
        out = ROOT / OUT
        out.mkdir(parents=True, exist_ok=True)
        # a failed scan must not leave an earlier run's report
        (out / "report.json").unlink(missing_ok=True)
        if args.image_only:
            print(image_inventory(ROOT, out))
            return 0
        findings, sources = scan(ROOT, out, args.images, args.dependencies_only)
    except PolicyError as e:
        print(f"advisories: {EXCEPTIONS}: {e}", file=sys.stderr)
        return 1
    except ScanError as e:
        print(f"advisories: the scan did not run: {e}", file=sys.stderr)
        return 2
    # Only a complete image scan can identify stale image exceptions.
    problems = judge(findings, policy, exceptions, today, () if args.images else (IMAGE,))
    report = {"scannedAt": now(), "owner": policy["owner"], "sources": sources,
              "problems": problems, "findings": findings}
    (out / "report.json").write_text(json.dumps(report, indent=2, default=str) + "\n")
    text = markdown(findings, sources, problems)
    print(text)
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a") as f:
            f.write(text)
    if problems:
        print(f"advisories: {len(problems)} need a decision by {policy['owner']}", file=sys.stderr)
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
