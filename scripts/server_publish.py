#!/usr/bin/env python3
"""Push the two tested native manifests by digest and assemble their OCI index."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess


def run(*args):
    return subprocess.check_output(args, text=True).strip()


def tags(version, suffix, git_tags):
    """Keep rolling tags on their newest release when shipping an older patch."""
    if re.fullmatch(r"sha-[0-9a-f]{12}", version):
        return [version + suffix]
    if re.fullmatch(r"(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)-rc\.[1-9]\d*", version):
        return [version + suffix]
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        raise ValueError("invalid release version")
    current = tuple(map(int, version.split(".")))
    stable = [tuple(map(int, tag[1:].split("."))) for tag in git_tags
              if re.fullmatch(r"v\d+\.\d+\.\d+", tag)]
    result = [version + suffix]
    if not any(v[:2] == current[:2] and v > current for v in stable):
        result.append(version.rsplit(".", 1)[0] + suffix)
    if not any(v > current for v in stable):
        result.append("latest" + suffix)
    return result


def index_digest(raw, digests):
    manifests = json.loads(raw).get("manifests", [])
    if len(manifests) != 2 or any(m["platform"]["os"] != "linux" for m in manifests) or {
            m["platform"]["architecture"]: m["digest"] for m in manifests} != digests:
        raise ValueError("published index differs from the tested manifests")
    return "sha256:" + hashlib.sha256(raw).hexdigest()


def publish(repo, version, suffix, directory):
    """Publish only the immutable tag, or reuse the exact tested pair after interruption."""
    reference = f"{repo}:{tags(version, suffix, [])[0]}"
    sources = {arch: f"oci-archive:{directory}/image-{arch}{suffix}.tar" for arch in ("amd64", "arm64")}
    digests = {}
    for arch, source in sources.items():
        info = json.loads(run("skopeo", "inspect", source))
        if info["Os"] != "linux" or info["Architecture"] != arch:
            raise ValueError("image platform mismatch")
        digest = info["Digest"]
        if not re.fullmatch(r"sha256:[a-f0-9]{64}", digest):
            raise ValueError("invalid image digest")
        digests[arch] = digest
    inspect = ["skopeo", "inspect", "--raw", "docker://" + reference]
    existing = subprocess.run(inspect, capture_output=True)
    if existing.returncode == 0:
        return index_digest(existing.stdout, digests)
    message = existing.stderr.decode(errors="replace")
    if not re.search("manifest unknown|name unknown", message, re.I):
        raise RuntimeError(message)
    for arch, source in sources.items():
        subprocess.run(["skopeo", "copy", "--preserve-digests", source,
                        f"docker://{repo}@{digests[arch]}"], check=True)
    subprocess.run(["docker", "buildx", "imagetools", "create", "-t", reference,
                    *(f"{repo}@{digest}" for digest in digests.values())], check=True)
    return index_digest(subprocess.check_output(inspect), digests)


def promote(repo, version, suffix, tested):
    """Promote exactly the index verified and run by both native smoke jobs."""
    published = run("gh", "api", "--paginate", "repos/{owner}/{repo}/releases", "--jq",
                    ".[] | select(.draft == false and .prerelease == false) | .tag_name").splitlines()
    if f"v{version}" not in published:
        raise ValueError("release is not public")
    immutable, *rolling = tags(version, suffix, published)
    reference = f"{repo}:{immutable}"
    matches = [line.split() for line in tested.read_text().splitlines() if line.startswith(reference + " ")]
    if len(matches) != 1 or len(matches[0]) != 2 or not re.fullmatch(r"sha256:[a-f0-9]{64}", matches[0][1]):
        raise ValueError("expected one tested index digest")
    digest = matches[0][1]
    raw = subprocess.check_output(["skopeo", "inspect", "--raw", "docker://" + reference])
    if "sha256:" + hashlib.sha256(raw).hexdigest() != digest:
        raise ValueError("version tag changed after verification")
    for name in rolling:
        subprocess.run(["docker", "buildx", "imagetools", "create", "-t", f"{repo}:{name}",
                        f"{repo}@{digest}"], check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repo")
    parser.add_argument("version")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--publish", type=Path, metavar="IMAGE_DIR")
    mode.add_argument("--promote", type=Path, metavar="TESTED_INDEXES")
    parser.add_argument("--ocr", action="store_true")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    suffix = "-ocr" if args.ocr else ""
    if args.promote:
        promote(args.repo, args.version, suffix, args.promote)
    else:
        if not args.output:
            parser.error("--publish requires --output")
        digest = publish(args.repo, args.version, suffix, args.publish)
        with args.output.open("a") as stream:
            print(f"digest={digest}", file=stream)
