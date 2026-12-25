#!/usr/bin/env python3
"""Scan the shipped lockfiles for dependency advisories.

`cargo-audit` reads the Cargo lockfiles against the RustSec database, and
`pnpm audit --prod` asks the npm registry about the production dependencies of the
JavaScript lockfiles. Neither compiles or installs anything. The policy and the accepted
findings are in `.github/advisory-exceptions.toml`.

The exit status is 0 when nothing needs a decision, 1 for a finding or an exception that
does, and 2 when a scan could not run. The report, the scanners' own output and the age
of the RustSec database go to `.artifacts/advisories`.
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
import subprocess
import sys
import tarfile
import tomllib
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parent.parent
EXCEPTIONS = ".github/advisory-exceptions.toml"
OUT = ".artifacts/advisories"

# The lockfiles of what a release ships: the server and CLI, and the three bindings.
CARGO = [
    "Cargo.lock",
    "crates/sparkles-ffi/Cargo.lock",
    "crates/sparkles-py/Cargo.lock",
    "crates/sparkles-node/Cargo.lock",
]
# The web UI that the server embeds, and the npm packages.
NPM = ["ui/pnpm-lock.yaml", "js/pnpm-lock.yaml"]
# Tracked lockfiles that no release ships. A test checks that every tracked lockfile is
# in one of the three lists.
UNSHIPPED = {
    "crates/sparkles-office/fuzz/Cargo.lock": "fuzz targets",
    "crates/sparkles-fmt/fuzz/Cargo.lock": "fuzz targets",
    "website/pnpm-lock.yaml": "tools that build the static website",
    "scripts/bench-bindings/node/package-lock.json": "a benchmark harness",
}

# The scanner is a pinned release archive, checked against its digest before it runs.
CARGO_AUDIT = "0.23.0"
CARGO_AUDIT_SHA256 = {
    "x86_64-unknown-linux-musl": "4f01c74ed84b2dffd0b1d37012a62cdf2a92c96e25bdf8eec7fcc0d4d3eb7811",
    "aarch64-unknown-linux-gnu": "00eff3158429b9629abe8748e971f29f99ee53d4cff54a25072cbb15167bdda8",
    "x86_64-apple-darwin": "845ec02452dd233c292be887700ac99a38a697299423081ee0d8ea1a0c961464",
    "aarch64-apple-darwin": "84101204e5b8013c9a8d7251766aebdef3e7fa1a3ef040cde44d65b48b8c4056",
}

CARGO_KINDS = {"vulnerability", "unsound", "unmaintained", "yanked", "notice"}
NPM_SEVERITIES = {"info", "low", "moderate", "high", "critical"}
ADVISORY_ID = re.compile(r"RUSTSEC-\d{4}-\d{4}|GHSA(-[0-9a-z]{4}){3}")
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
    if set(policy) != {"owner", "cargo-fail", "npm-fail", "max-exception-days"}:
        raise PolicyError("[policy] needs owner, cargo-fail, npm-fail and max-exception-days")
    if not isinstance(policy["owner"], str) or not policy["owner"].strip():
        raise PolicyError("[policy] owner must not be empty")
    for key, known in (("cargo-fail", CARGO_KINDS), ("npm-fail", NPM_SEVERITIES)):
        if not policy[key] or not set(policy[key]) <= known:
            raise PolicyError(f"{key} must list some of {', '.join(sorted(known))}")
    seen = set()
    for x in exceptions:
        name = x.get("id", "an exception without an id")
        if set(x) != FIELDS:
            wrong = ", ".join(sorted(set(x) ^ FIELDS))
            raise PolicyError(f"{name}: missing or unknown fields: {wrong}")
        if not ADVISORY_ID.fullmatch(x["id"]):
            raise PolicyError(f"{name}: the id must be a RUSTSEC or GHSA id")
        for key in ("package", "owner", "rationale"):
            if not isinstance(x[key], str) or not x[key].strip():
                raise PolicyError(f"{name}: {key} must not be empty")
        if not x["lockfiles"] or not set(x["lockfiles"]) <= {*CARGO, *NPM}:
            raise PolicyError(f"{name}: lockfiles must list scanned lockfiles")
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


def judge(findings, policy, exceptions, today):
    """Give each finding a status, and return the problems that need a decision."""
    problems, used = [], set()
    for f in findings:
        failing = policy["cargo-fail"] if f["lockfile"] in CARGO else policy["npm-fail"]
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
            if (i, lock) not in used:
                problems.append(f"{EXCEPTIONS}: the exception for {x['id']} matches nothing in {lock}; remove it")
    return problems


def cargo_audit_target():
    arch = {"x86_64": "x86_64", "amd64": "x86_64", "aarch64": "aarch64", "arm64": "aarch64"}.get(
        platform.machine().lower())
    system = {"Linux": "unknown-linux", "Darwin": "apple-darwin"}.get(platform.system())
    for target in CARGO_AUDIT_SHA256:
        if arch and system and target.startswith(f"{arch}-{system}"):
            return target
    raise ScanError(f"no pinned cargo-audit for {platform.system()} {platform.machine()}")


def unpack(archive, digest, dest):
    """Write the `cargo-audit` of ARCHIVE to DEST after checking its DIGEST."""
    actual = hashlib.sha256(archive).hexdigest()
    if actual != digest:
        raise ScanError(f"cargo-audit archive has digest {actual}, expected {digest}")
    with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as tar:
        member = next((m for m in tar if m.isfile() and pathlib.PurePosixPath(m.name).name == "cargo-audit"), None)
        if member is None:
            raise ScanError("the cargo-audit archive holds no cargo-audit")
        data = tar.extractfile(member).read()
    dest.parent.mkdir(parents=True, exist_ok=True)
    partial = dest.with_name(f"{dest.name}.{os.getpid()}")
    partial.write_bytes(data)
    partial.chmod(0o755)
    partial.replace(dest)


def cargo_audit(out):
    """The pinned scanner, downloaded once."""
    target = cargo_audit_target()
    digest = CARGO_AUDIT_SHA256[target]
    binary = out / "tools" / f"cargo-audit-{CARGO_AUDIT}-{digest[:12]}"
    if not binary.is_file():
        url = (f"https://github.com/rustsec/rustsec/releases/download/cargo-audit%2Fv{CARGO_AUDIT}/"
               f"cargo-audit-{target}-v{CARGO_AUDIT}.tgz")
        try:
            with urllib.request.urlopen(url, timeout=120) as r:
                archive = r.read()
        except OSError as e:
            raise ScanError(f"cannot download cargo-audit: {e}") from e
        unpack(archive, digest, binary)
    return binary


def run(command, cwd, what):
    """The standard output of a scanner, which exits 1 when it finds something."""
    try:
        p = subprocess.run([str(c) for c in command], cwd=cwd, capture_output=True, text=True, timeout=600)
    except (OSError, subprocess.TimeoutExpired) as e:
        raise ScanError(f"{what}: {e}") from e
    if p.returncode not in (0, 1) or not p.stdout.strip():
        raise ScanError(f"{what}: exit status {p.returncode}: {(p.stderr or p.stdout).strip()[-600:]}")
    return p.stdout


def scan(root, out):
    """Every finding of the shipped lockfiles, and where the advisories came from."""
    findings, sources = [], {}
    binary = cargo_audit(out)
    for i, lock in enumerate(CARGO):
        # the first scan fetches the database, and the others read the same commit of it
        fetch = ["--no-fetch"] if i else []
        text = run([binary, "audit", "--json", "--db", out / "advisory-db", *fetch, "--file", root / lock], root, lock)
        (out / (lock.replace("/", "-") + ".json")).write_text(text)
        doc = parse_json(text, lock)
        findings += cargo_findings(doc, lock)
        database = doc.get("database") or {}
        if not database.get("last-updated"):
            raise ScanError(f"{lock}: cargo-audit names no database date")
        sources[lock] = {"scanner": f"cargo-audit {CARGO_AUDIT}", "database": database}
    for lock in NPM:
        text = run(["pnpm", "audit", "--prod", "--json"], (root / lock).parent, lock)
        (out / (lock.replace("/", "-") + ".json")).write_text(text)
        findings += npm_findings(parse_json(text, lock), lock)
        sources[lock] = {"scanner": "pnpm audit --prod", "queriedAt": now()}
    return findings, sources


def now():
    return datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds")


def markdown(findings, sources, problems):
    lines = ["## Dependency advisories", ""]
    lines += [f"- {p}" for p in problems] or ["No finding needs a decision."]
    lines += ["", "| Lockfile | Advisories as of | Failing | Excepted | Reported |", "|---|---|---:|---:|---:|"]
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
        findings, sources = scan(ROOT, out)
    except PolicyError as e:
        print(f"advisories: {EXCEPTIONS}: {e}", file=sys.stderr)
        return 1
    except ScanError as e:
        print(f"advisories: the scan did not run: {e}", file=sys.stderr)
        return 2
    problems = judge(findings, policy, exceptions, today)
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
