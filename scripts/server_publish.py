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


def publish(repo, version, suffix, directory):
    names = tags(version, suffix, run("git", "tag", "--list", "v*").splitlines())
    reference = f"{repo}:{names[0]}"
    existing = subprocess.run(["skopeo", "inspect", "--raw", "docker://" + reference],
                              stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    if existing.returncode == 0:
        raise ValueError(f"refusing to replace {reference}")
    if not re.search("manifest unknown|name unknown", existing.stderr, re.I):
        raise RuntimeError(existing.stderr)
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
    for arch, source in sources.items():
        subprocess.run(["skopeo", "copy", "--preserve-digests", source,
                        f"docker://{repo}@{digests[arch]}"], check=True)
    subprocess.run(["docker", "buildx", "imagetools", "create", "-t", reference,
                    *(f"{repo}@{digest}" for digest in digests.values())], check=True)
    raw = subprocess.check_output(["skopeo", "inspect", "--raw", "docker://" + reference])
    manifests = json.loads(raw)["manifests"]
    if len(manifests) != 2 or any(m["platform"]["os"] != "linux" for m in manifests) or {
            m["platform"]["architecture"]: m["digest"] for m in manifests} != digests:
        raise ValueError("published index differs from the tested manifests")
    digest = "sha256:" + hashlib.sha256(raw).hexdigest()
    for name in names[1:]:
        subprocess.run(["docker", "buildx", "imagetools", "create", "-t", f"{repo}:{name}",
                        f"{repo}@{digest}"], check=True)
    return digest


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repo")
    parser.add_argument("version")
    parser.add_argument("directory", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--ocr", action="store_true")
    args = parser.parse_args()
    digest = publish(args.repo, args.version, "-ocr" if args.ocr else "", args.directory)
    with args.output.open("a") as stream:
        print(f"digest={digest}", file=stream)
