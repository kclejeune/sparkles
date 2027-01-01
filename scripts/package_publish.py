#!/usr/bin/env python3
"""Collect tested binding archives and reconcile immutable registry versions."""

import argparse
import base64
from email.parser import BytesParser
import hashlib
from http.client import IncompleteRead
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import time
from urllib.error import HTTPError, URLError
from urllib.parse import quote
from urllib.request import Request, urlopen
import zipfile

from server_preflight import ROOT, release_notes, versions, workspace_version
from server_publish import tags as release_tags

PLATFORMS = (
    "linux-x64-gnu",
    "linux-arm64-gnu",
    "linux-x64-musl",
    "linux-arm64-musl",
    "darwin-arm64",
    "win32-x64-msvc",
    "win32-arm64-msvc",
)
NPM = [f"@sparkles-db/engine-{platform}" for platform in PLATFORMS] + [
    "@sparkles-db/common",
    "@sparkles-db/engine",
    "@sparkles-db/client",
]
JVM = {
    "linux-x86_64": "libsparkles_ffi.so",
    "linux-aarch64": "libsparkles_ffi.so",
    "macos-aarch64": "libsparkles_ffi.dylib",
    "windows-x86_64": "sparkles_ffi.dll",
    "windows-aarch64": "sparkles_ffi.dll",
}
WHEEL_PLATFORMS = {
    "win_amd64",
    "win_arm64",
    "macosx_11_0_arm64",
    "manylinux_2_28_x86_64",
    "manylinux_2_28_aarch64",
    "musllinux_1_2_x86_64",
    "musllinux_1_2_aarch64",
}
ARTIFACTS = ("sparkles-jena", "sparkles-jena-natives", "sparkles-jena-all")
GROUP = "io/github/kclejeune"
CENTRAL = "https://repo.maven.apache.org/maven2/"
PORTAL = "https://central.sonatype.com/api/v1/publisher/"
CENTRAL_LIMIT = 900_000_000
DEPLOYMENT_ID = re.compile(r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}")
SEMVER_NUMBER = r"(?:0|[1-9][0-9]*)"
SEMVER_PRERELEASE_ID = rf"(?:{SEMVER_NUMBER}|[0-9]*[A-Za-z-][0-9A-Za-z-]*)"
NPM_VERSION = re.compile(
    rf"{SEMVER_NUMBER}\.{SEMVER_NUMBER}\.{SEMVER_NUMBER}"
    rf"(?:-{SEMVER_PRERELEASE_ID}(?:\.{SEMVER_PRERELEASE_ID})*)?"
    r"(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?"
)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def digest(path, algorithm="sha256"):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, algorithm)


def check_tag(registry, tag, root=ROOT):
    # PyPI and npm trust only release.yml, which no retry tag starts.
    canonical = tag.removeprefix("jvm-") if registry == "maven" else tag
    release_notes(root, canonical)
    if tag != canonical:
        # A Maven-only retry must use the original release tree.
        commit = subprocess.check_output(["git", "rev-parse", f"refs/tags/{canonical}^{{commit}}"], text=True)
        require(commit.strip() == os.environ["GITHUB_SHA"], "retry differs from release commit")
    return canonical[1:]


def pypi_version(version):
    """Map SemVer X.Y.Z-rc.N to PEP 440 X.Y.ZrcN as emitted by maturin."""
    return re.sub(r"-rc\.([1-9]\d*)$", r"rc\1", version)


def python_metadata(data, version):
    py_version = pypi_version(version)
    metadata = BytesParser().parsebytes(data)
    require(
        metadata["Name"] == "sparkles-db" and metadata["Version"] == py_version,
        "Python distribution metadata mismatch",
    )


def check_sdist(path, version):
    py_version = pypi_version(version)
    root = f"sparkles_db-{py_version}/"
    with tarfile.open(path, "r:gz") as archive:
        python_metadata(archive.extractfile(root + "PKG-INFO").read(), py_version)
        for member in (
            "sparkles-py/Cargo.toml",
            "sparkles-py/Cargo.lock",
            "python/sparkles/aio.pyi",
            "vendor/spargebra/Cargo.toml",
            "vendor/oxrdfxml/Cargo.toml",
        ):
            entry = archive.getmember(root + member)
            require(entry.isfile() and entry.size, f"missing source file {member}")


def wheel_platform(path, version):
    py_version = pypi_version(version)
    prefix = f"sparkles_db-{py_version}-cp310-abi3-"
    require(path.name.startswith(prefix) and path.suffix == ".whl", f"invalid wheel {path}")
    tags = path.name[len(prefix) : -4].split(".")
    require(len(tags) == 1 and tags[0] in WHEEL_PLATFORMS, f"unexpected wheel platform {tags}")
    with zipfile.ZipFile(path) as wheel:
        python_metadata(wheel.read(f"sparkles_db-{py_version}.dist-info/METADATA"), py_version)
        for name in ("py.typed", "aio.pyi", "_sparkles.pyi"):
            wheel.getinfo("sparkles/" + name)
        extension = ".pyd" if tags[0].startswith("win_") else ".so"
        native = [
            member
            for member in wheel.infolist()
            if member.filename.startswith("sparkles/_sparkles.") and member.filename.endswith(extension)
        ]
        require(len(native) == 1 and native[0].file_size, f"missing native extension in {path}")
    return tags[0]


def npm_name(path, version):
    with tarfile.open(path, "r:gz") as archive:
        pkg = json.load(archive.extractfile("package/package.json"))
        name = pkg["name"]
        require(
            name in NPM
            and pkg["version"] == version
            and path.name == f"{name[1:].replace('/', '-')}-{version}.tgz",
            f"wrong npm package {path}",
        )
        if name.startswith("@sparkles-db/engine-"):
            target = name.removeprefix("@sparkles-db/engine-")
            system, cpu, *_ = target.split("-")
            require(
                pkg["os"] == [system] and pkg["cpu"] == [cpu] and pkg["main"] == f"sparkles.{target}.node",
                f"wrong platform metadata {name}",
            )
            if system == "linux":
                require(pkg["libc"] == ["glibc" if target.endswith("-gnu") else "musl"], "wrong libc")
            member = archive.getmember("package/" + pkg["main"])
            require(member.isfile() and member.size, f"missing addon {name}")
        else:
            for entry in ("index.js", "index.d.ts"):
                require(archive.getmember("package/dist/" + entry).size, f"missing {entry}")
            if name == "@sparkles-db/engine":
                require(
                    pkg["optionalDependencies"] == {key: version for key in NPM[:-3]},
                    "incomplete engine dependencies",
                )
            if name != "@sparkles-db/common":
                require(pkg["dependencies"]["@sparkles-db/common"] == version, "wrong common dependency")
    return name


def jvm_paths(version):
    for artifact in ARTIFACTS:
        suffixes = [".pom", ".jar", "-sources.jar", "-javadoc.jar"]
        if artifact != "sparkles-jena-all":
            suffixes.append(".module")
        if artifact == "sparkles-jena-natives":
            suffixes.extend(f"-{platform}.jar" for platform in JVM)
        for suffix in suffixes:
            yield f"{GROUP}/{artifact}/{version}/{artifact}-{version}{suffix}"


def check_jar(path, platforms):
    root = "io/github/kclejeune/sparkles/native/"
    libraries = {platform: f"{root}{platform}/{JVM[platform]}" for platform in platforms}
    remaining = {entry for name in libraries.values() for entry in (name, name + ".sha256")}
    checksums = {}
    with zipfile.ZipFile(path) as jar:
        # Name lookups hide duplicate ZIP entries. Check each resource once before
        # reading it, leaving unrelated libraries such as JNA's dispatchers alone.
        for entry in jar.infolist():
            if entry.is_dir():
                continue
            name = entry.filename
            basename = name.rsplit("/", 1)[-1].removesuffix(".sha256")
            if name.startswith(root) or basename in JVM.values():
                require(name in remaining, f"unexpected or duplicate native resource {name} in {path}")
                remaining.remove(name)
        require(not remaining, f"missing native resources {sorted(remaining)} in {path}")
        for platform, name in libraries.items():
            with jar.open(name) as library:
                actual = hashlib.file_digest(library, "sha256").hexdigest()
            checksums[platform] = actual
            require(
                jar.getinfo(name).file_size and jar.read(name + ".sha256").decode().strip() == actual,
                f"wrong native checksum for {platform}",
            )
    return checksums


def collect(registry, source, out, version):
    """Require a complete matrix, allowing only byte-identical npm retries."""
    files = {}
    if registry == "maven":
        for relative in jvm_paths(version):
            path = source / relative
            files[path.name] = path
        check_jar(files[f"sparkles-jena-{version}.jar"], [])
        expected = check_jar(files[f"sparkles-jena-natives-{version}.jar"], JVM)
        require(check_jar(files[f"sparkles-jena-all-{version}.jar"], JVM) == expected, "inconsistent bundle")
        for platform in JVM:
            jar = files[f"sparkles-jena-natives-{version}-{platform}.jar"]
            require(check_jar(jar, [platform])[platform] == expected[platform], f"inconsistent {platform}")
    else:
        for path in sorted(source.glob("*/*")):
            if registry == "pypi":
                if path.name == f"sparkles_db-{pypi_version(version)}.tar.gz":
                    key = "sdist"
                    check_sdist(path, version)
                else:
                    key = wheel_platform(path, version)
                require(key not in files, f"duplicate {key}")
            else:
                require(not path.is_symlink() and path.is_file(), f"invalid {path}")
                key = npm_name(path, version)
                if key in files:
                    require(
                        digest(path).digest() == digest(files[key]).digest(),
                        f"duplicate {key} differs between {files[key]} and {path}",
                    )
                    continue
            files[key] = path
        if registry == "pypi":
            require(files.keys() == WHEEL_PLATFORMS | {"sdist"}, "incomplete Python matrix")
        else:
            require(files.keys() == set(NPM), "incomplete npm matrix")
    out.mkdir()
    for path in files.values():
        require(not path.is_symlink() and path.is_file() and path.stat().st_size, f"invalid {path}")
        shutil.copyfile(path, out / path.name)
    (out / "SHA256SUMS").write_text(
        "".join(f"{digest(p).hexdigest()}  {p.name}\n" for p in sorted(out.iterdir()))
    )


def remote(url, *, binary=False):
    """Only a definite 404 means a file can still be published."""
    try:
        with urlopen(url, timeout=90) as stream:
            if binary:
                return hashlib.file_digest(stream, "sha256").hexdigest()
            data = json.load(stream)
            require(isinstance(data, dict), "invalid registry response")
            return data
    except HTTPError as error:
        error.close()
        if error.code != 404:
            raise
        return None


def missing(registry, dist, version):
    files = {p.name: p for p in dist.iterdir() if p.name != "SHA256SUMS"}
    if registry == "pypi":
        record = remote(f"https://pypi.org/pypi/sparkles-db/{pypi_version(version)}/json")
        for entry in record["urls"] if record is not None else []:
            name = entry["filename"]
            require(
                not entry["yanked"]
                and name in files
                and entry["digests"]["sha256"] == digest(files.pop(name)).hexdigest(),
                f"PyPI conflict for {name}",
            )
        return list(files.values())
    if registry == "npm":
        pending = []
        for name in NPM:
            path = files[f"{name[1:].replace('/', '-')}-{version}.tgz"]
            data = remote(f"https://registry.npmjs.org/{quote(name, safe='@')}/{version}")
            if data is None:
                pending.append(path)
            else:
                integrity = "sha512-" + base64.b64encode(digest(path, "sha512").digest()).decode()
                require(data["dist"]["integrity"] == integrity, f"npm conflict for {name}")
        return pending
    paths = list(jvm_paths(version))
    pending = []
    for relative in paths:
        path = files[Path(relative).name]
        checksum = remote(CENTRAL + relative, binary=True)
        if checksum is None:
            pending.append(path)
        else:
            require(checksum == digest(path).hexdigest(), f"Maven conflict for {relative}")
    require(not pending or len(pending) == len(paths), "partial Central release, reconcile before retry")
    return pending


def missing_from_simple(dist):
    # pip's Simple index can lag the release API even after every upload succeeded.
    request = Request(
        "https://pypi.org/simple/sparkles-db/",
        headers={"Accept": "application/vnd.pypi.simple.v1+json"},
    )
    index = remote(request)
    files = {p.name: p for p in dist.iterdir() if p.name != "SHA256SUMS"}
    listed = set()
    for entry in index["files"] if index is not None else []:
        name = entry["filename"]
        if name not in files:
            continue
        require(not entry.get("yanked"), f"PyPI Simple file is yanked: {name}")
        hashes = entry.get("hashes", {})
        require(
            isinstance(hashes, dict)
            and ("sha256" not in hashes or hashes["sha256"] == digest(files[name]).hexdigest()),
            f"PyPI Simple checksum conflict for {name}",
        )
        listed.add(name)
    return [path for name, path in files.items() if name not in listed]


def verify(registry, dist, version):
    attempts = 13
    for attempt in range(attempts):
        if attempt:
            time.sleep(10)
        try:
            pending = missing(registry, dist, version)
            if registry == "pypi" and not pending:
                pending = missing_from_simple(dist)
        except (URLError, TimeoutError, ConnectionError, IncompleteRead) as error:
            if isinstance(error, HTTPError) and not 500 <= error.code < 600:
                raise
            if attempt == attempts - 1:
                raise
            continue
        if not pending:
            return
    raise ValueError(f"missing packages {pending}")


def publish_npm(pending, version):
    # Resolve every dist-tag before writing. Retrying an older patch must not
    # move latest away from a newer release, even on a partial publication.
    plan = []
    for path in pending:
        name = npm_name(path, version)
        latest = remote(f"https://registry.npmjs.org/{quote(name, safe='@')}/latest")
        published = []
        if latest is not None:
            current = latest.get("version")
            require(isinstance(current, str) and NPM_VERSION.fullmatch(current), "unexpected npm latest version")
            # Build metadata has no precedence and release_tags compares plain stable tags.
            published.append("v" + current.partition("+")[0])
        tag = "latest" if "latest" in release_tags(version, "", published) else f"release-{version}"
        # npm can interpret dist/name.tgz as a GitHub owner/repository.
        plan.append((str(path.resolve()), tag))
    for path, tag in plan:
        subprocess.run(
            ["npm", "publish", path, "--tag", tag, "--ignore-scripts", "--access", "public", "--provenance"],
            check=True,
        )


def central_size(dist, files):
    # Reserve 8 KiB per artifact for its signature, checksums and ZIP headers
    # so the plan is independent of the signing key and timestamp.
    return sum((dist / Path(f).name).stat().st_size + 8192 for f in files)


def central_plan(dist, version):
    """Keep each Maven coordinate intact and make the split reproducible on retry."""
    coordinates = {}
    for relative in jvm_paths(version):
        coordinates.setdefault(Path(relative).parent, []).append(relative)

    # Plan against the stored size and check the finished ZIPs as well.
    parts = []
    used = 0
    for coordinate, files in coordinates.items():
        size = central_size(dist, files)
        require(
            size < CENTRAL_LIMIT,
            f"{coordinate} needs {size} bytes including reserve, limit {CENTRAL_LIMIT}",
        )
        if not parts or used + size >= CENTRAL_LIMIT:
            parts.append([])
            used = 0
        parts[-1].extend(files)
        used += size

    name = f"sparkles-{version}-{digest(dist / 'SHA256SUMS').hexdigest()}"
    if len(parts) == 1:
        return {name: parts[0]}
    return {f"{name}-{i}-of-{len(parts)}": files for i, files in enumerate(parts, 1)}


def central_bundle(dist, files, bundle):
    """Sign the exact artifacts used by the staged smoke, without rebuilding them."""
    # Each classifier, the natives JAR and the standalone Fuseki JAR must carry
    # their own libraries. Compress only the transport ZIP. Keep the original
    # stored layout near the limit, where DEFLATE can expand incompressible data.
    size = central_size(dist, files)
    compression = zipfile.ZIP_DEFLATED if size + size // 100 < CENTRAL_LIMIT else zipfile.ZIP_STORED
    with tempfile.TemporaryDirectory() as home, zipfile.ZipFile(bundle, "x") as archive:
        gpg = ["gpg", "--homedir", home, "--batch"]
        subprocess.run([*gpg, "--import"], input=os.environ["MAVEN_SIGNING_KEY"].encode(), check=True)
        for relative in files:
            path = dist / Path(relative).name
            signature = Path(home) / (path.name + ".asc")
            subprocess.run(
                [
                    *gpg,
                    "--pinentry-mode",
                    "loopback",
                    "--passphrase-fd",
                    "0",
                    "--armor",
                    "--detach-sign",
                    "--output",
                    signature,
                    path,
                ],
                input=os.environ["MAVEN_SIGNING_PASSWORD"].encode(),
                check=True,
            )
            subprocess.run([*gpg, "--verify", signature, path], check=True)
            archive.write(path, relative, compress_type=compression)
            archive.write(signature, relative + ".asc")
            for algorithm in ("md5", "sha1", "sha256", "sha512"):
                archive.writestr(relative + "." + algorithm, digest(path, algorithm).hexdigest())
    size = bundle.stat().st_size
    require(size < CENTRAL_LIMIT, f"{bundle} exceeds Central bundle budget ({size} bytes, limit {CENTRAL_LIMIT})")


def central_receipts():
    """Each run attempt saves one ID per line, including any earlier uploads."""
    override = os.getenv("MAVEN_DEPLOYMENT_ID")
    if override == "none":
        # Ignore dropped IDs, but require confirmation even on a first attempt.
        return set(), True
    if override:
        return {value.strip() for value in override.split(",")}, False
    receipts = set()
    for path in Path("receipts").glob("*/deployment.txt"):
        lines = path.read_text().splitlines()
        require(lines, "empty Central receipt")
        receipts.update(lines)
    return receipts - {"unconfirmed"}, "unconfirmed" in receipts


def stage_maven(dist, version):
    """Stage independent user-managed deployments and wait for all to validate."""
    plan = central_plan(dist, version)
    deployments = {}
    states = {}
    try:
        _stage_maven(dist, plan, deployments, states)
    finally:
        if summary := os.getenv("GITHUB_STEP_SUMMARY"):
            with open(summary, "a") as output:
                print("## Maven Central deployments\n", file=output)
                print("| Deployment | Deployment ID | Validation status |", file=output)
                print("| --- | --- | --- |", file=output)
                for name in plan:
                    deployment = deployments.get(name, "unconfirmed")
                    state = states.get(name, "Unknown")
                    print(f"| `{name}` | `{deployment}` | {state} |", file=output)


def _stage_maven(dist, plan, deployments, states):
    token = base64.b64encode(
        f"{os.environ['MAVEN_USERNAME']}:{os.environ['MAVEN_PASSWORD']}".encode()
    ).decode()

    def portal(endpoint, *args):
        # Keep the token out of command lines, logs and redirected requests.
        return subprocess.check_output(
            [
                "curl",
                "--silent",
                "--show-error",
                "--fail",
                "--max-time",
                "600",
                "--header",
                "@-",
                *args,
                PORTAL + endpoint,
            ],
            input=f"Authorization: Bearer {token}\n".encode(),
        )

    pending = set()

    def check_status(deployment, expected=None):
        status = json.loads(portal("status?id=" + deployment, "--request", "POST"))
        name = status["deploymentName"]
        require(
            status["deploymentId"] == deployment and name in plan and (expected is None or name == expected),
            "different staged deployment",
        )
        if expected is None:
            require(name not in deployments, f"ambiguous Central deployments for {name}")
            deployments[name] = deployment
        state = status["deploymentState"]
        print(f"Central deployment {deployment} ({name}): {state}", flush=True)
        if state in ("PENDING", "VALIDATING"):
            pending.add(name)
        elif state in ("VALIDATED", "PUBLISHING", "PUBLISHED"):
            pending.discard(name)
        else:
            states[name] = "FAILED" if state == "FAILED" else "Unknown"
            raise ValueError(f"Central rejected deployment {deployment}")
        states[name] = state

    def save_receipt(uncertain=False):
        lines = list(deployments.values())
        if uncertain:
            lines.append("unconfirmed")
        Path("deployment.txt").write_text("".join(line + "\n" for line in lines))

    # Reconcile all known IDs before signing or uploading any missing part.
    ids, uncertain = central_receipts()
    for deployment in sorted(ids):
        require(DEPLOYMENT_ID.fullmatch(deployment), "invalid deployment ID")
        check_status(deployment)

    missing = [name for name in plan if name not in deployments]
    attempt = os.getenv("GITHUB_RUN_ATTEMPT", "1")
    retry = os.getenv("GITHUB_REF_NAME", "").startswith("jvm-v") or attempt != "1"
    if missing and (ids or uncertain or retry):
        # A cancelled runner can lose the response before saving its receipt.
        run = os.getenv("GITHUB_RUN_ID")
        require(
            run and os.getenv("MAVEN_CONFIRMED_ABSENT") == f"{run}/{attempt}",
            f"check the Portal for uncertain uploads {missing} before retrying. "
            "Set MAVEN_DEPLOYMENT_ID or confirm absence for this run and attempt.",
        )

    with tempfile.TemporaryDirectory() as directory:
        # Finish every archive and check its size before the first upload.
        bundles = {}
        for i, name in enumerate(missing, 1):
            bundle = Path(directory) / f"central-{i}.zip"
            central_bundle(dist, plan[name], bundle)
            bundles[name] = bundle
        for name, bundle in bundles.items():
            save_receipt(uncertain=True)
            deployment = portal(
                f"upload?publishingType=USER_MANAGED&name={name}", "--form", f"bundle=@{bundle}"
            ).decode().strip()
            require(DEPLOYMENT_ID.fullmatch(deployment), "invalid deployment ID")
            require(deployment not in deployments.values(), "duplicate Central deployment ID")
            print(f"Central deployment {deployment} ({name})", flush=True)
            deployments[name] = deployment
            save_receipt()
            pending.add(name)

    if not missing:
        save_receipt()
    for attempt in range(41):
        for name in sorted(pending):
            check_status(deployments[name], name)
        if not pending:
            return
        if attempt < 40:
            time.sleep(15)
    raise TimeoutError(f"Central validation still pending for {sorted(pending)}. Resume with the recorded IDs.")


def check_manifest(dist):
    expected = "".join(
        f"{digest(p).hexdigest()}  {p.name}\n" for p in sorted(dist.iterdir()) if p.name != "SHA256SUMS"
    )
    require(expected and (dist / "SHA256SUMS").read_text() == expected, "candidate manifest mismatch")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("registry", choices=["pypi", "npm", "maven"])
    parser.add_argument("action", choices=["check", "collect", "publish", "verify"])
    parser.add_argument("--source", type=Path, default=Path("candidates"))
    args = parser.parse_args()
    version = workspace_version()
    dist = Path("dist")
    if args.action == "collect":
        versions(ROOT, version)
        collect(args.registry, args.source, dist, version)
        if args.registry == "maven":
            for name, files in central_plan(dist, version).items():
                artifacts = sorted({Path(f).parent.parent.name for f in files})
                print(f"Planned Central deployment {name} for {', '.join(artifacts)}")
        return
    check_tag(args.registry, os.environ["GITHUB_REF_NAME"])
    if args.action == "check":
        print(f"version={version}")
        return
    check_manifest(dist)
    if args.action == "verify":
        verify(args.registry, dist, version)
        return
    pending = missing(args.registry, dist, version)
    if args.registry == "pypi":
        Path("upload").mkdir()
        for path in pending:
            shutil.copyfile(path, Path("upload") / path.name)
        with open(os.environ["GITHUB_OUTPUT"], "a") as output:
            print(f"pending={len(pending)}", file=output)
    elif args.registry == "npm":
        publish_npm(pending, version)
    elif pending:
        stage_maven(dist, version)


if __name__ == "__main__":
    main()
