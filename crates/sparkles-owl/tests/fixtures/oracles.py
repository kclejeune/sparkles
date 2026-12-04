#!/usr/bin/env python3
"""Content-addressed oracle store for OWL fixture corpora (`dl603`, `el587`, `dl712`).

Each corpus keeps its case inputs (`NAME.ofn`) at the corpus root and stores each distinct
`NAME.hermit.ofn` / `NAME.konclude.ofn` byte string once under `oracles/<sha256>.ofn`,
indexed by a deterministic `oracles.sha256` manifest (`<sha256>  <filename>`) sorted by
filename. Missing case/engine outputs have no manifest entry, preserving the exact absence
distinction of the unexpanded layout.

Usage:
  oracles.py pack CORPUS_DIR...
  oracles.py expand CORPUS_DIR DEST_DIR
  oracles.py verify CORPUS_DIR...
"""

import hashlib
import os
import sys
from pathlib import Path

ORACLE_SUFFIXES = (".hermit.ofn", ".konclude.ofn")
MANIFEST_NAME = "oracles.sha256"
BLOBS_DIR = "oracles"


def is_oracle_file(name: str) -> bool:
    return name.endswith(ORACLE_SUFFIXES)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def parse_manifest(manifest_path: Path) -> list[tuple[str, str]]:
    entries: list[tuple[str, str]] = []
    seen: set[str] = set()
    prev_name: str | None = None
    text = manifest_path.read_text(encoding="utf-8")
    for lineno, raw in enumerate(text.splitlines(), start=1):
        if "  " not in raw:
            raise ValueError(f"{manifest_path}:{lineno}: expected '<sha256>  <filename>'")
        digest, name = raw.split("  ", 1)
        if len(digest) != 64 or any(c not in "0123456789abcdef" for c in digest):
            raise ValueError(f"{manifest_path}:{lineno}: invalid sha256 digest {digest!r}")
        if not is_oracle_file(name) or "/" in name or "\\" in name:
            raise ValueError(f"{manifest_path}:{lineno}: invalid oracle filename {name!r}")
        if name in seen:
            raise ValueError(f"{manifest_path}:{lineno}: duplicate entry {name!r}")
        if prev_name is not None and name < prev_name:
            raise ValueError(f"{manifest_path}:{lineno}: unsorted entry {name!r} after {prev_name!r}")
        seen.add(name)
        prev_name = name
        entries.append((digest, name))
    return entries


def pack_corpus(corpus_dir: Path) -> None:
    oracle_names = sorted(
        e.name for e in corpus_dir.iterdir() if e.is_file() and is_oracle_file(e.name)
    )
    if not oracle_names:
        raise RuntimeError(f"{corpus_dir}: no loose oracle files to pack")

    blobs_dir = corpus_dir / BLOBS_DIR
    blobs_dir.mkdir(exist_ok=True)

    manifest_lines: list[str] = []
    used_blobs: set[str] = set()
    for name in oracle_names:
        src = corpus_dir / name
        data = src.read_bytes()
        digest = sha256_bytes(data)
        blob_name = f"{digest}.ofn"
        blob_path = blobs_dir / blob_name
        if blob_path.exists():
            if blob_path.read_bytes() != data:
                raise RuntimeError(f"{blob_path}: hash collision or corrupted blob")
        else:
            blob_path.write_bytes(data)
        used_blobs.add(blob_name)
        manifest_lines.append(f"{digest}  {name}\n")

    for existing in list(blobs_dir.iterdir()):
        if existing.name not in used_blobs:
            existing.unlink()

    manifest_path = corpus_dir / MANIFEST_NAME
    manifest_path.write_text("".join(manifest_lines), encoding="utf-8")

    for name in oracle_names:
        (corpus_dir / name).unlink()

    verify_corpus(corpus_dir)
    manifest_digest = sha256_bytes(manifest_path.read_bytes())
    print(
        f"packed {corpus_dir}: {len(oracle_names)} records -> {len(used_blobs)} unique blobs "
        f"(manifest sha256={manifest_digest})"
    )


def expand_corpus(corpus_dir: Path, dest_dir: Path) -> None:
    manifest_path = corpus_dir / MANIFEST_NAME
    blobs_dir = corpus_dir / BLOBS_DIR
    entries = parse_manifest(manifest_path)
    dest_dir.mkdir(parents=True, exist_ok=True)
    for digest, name in entries:
        data = (blobs_dir / f"{digest}.ofn").read_bytes()
        if sha256_bytes(data) != digest:
            raise RuntimeError(f"{corpus_dir}: blob {digest}.ofn digest mismatch")
        (dest_dir / name).write_bytes(data)
    print(f"expanded {len(entries)} oracle files from {corpus_dir} into {dest_dir}")


def verify_corpus(corpus_dir: Path) -> None:
    manifest_path = corpus_dir / MANIFEST_NAME
    blobs_dir = corpus_dir / BLOBS_DIR
    entries = parse_manifest(manifest_path)

    loose = [e.name for e in corpus_dir.iterdir() if e.is_file() and is_oracle_file(e.name)]
    if loose:
        raise RuntimeError(f"{corpus_dir}: found {len(loose)} unpacked oracle files (e.g. {loose[0]})")

    referenced_blobs: set[str] = set()
    for digest, name in entries:
        blob_name = f"{digest}.ofn"
        blob_path = blobs_dir / blob_name
        if not blob_path.is_file():
            raise RuntimeError(f"{corpus_dir}: missing blob {blob_name} for {name}")
        data = blob_path.read_bytes()
        if sha256_bytes(data) != digest:
            raise RuntimeError(f"{corpus_dir}: corrupted blob {blob_name}")
        referenced_blobs.add(blob_name)

    actual_blobs = {e.name for e in blobs_dir.iterdir() if e.is_file()}
    orphans = sorted(actual_blobs - referenced_blobs)
    if orphans:
        raise RuntimeError(f"{corpus_dir}: {len(orphans)} unreferenced blobs (e.g. {orphans[0]})")


def main(argv: list[str]) -> int:
    if len(argv) < 3:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    cmd = argv[1]
    if cmd == "pack":
        for raw in argv[2:]:
            pack_corpus(Path(raw))
    elif cmd == "expand":
        if len(argv) != 4:
            print("Usage: oracles.py expand CORPUS_DIR DEST_DIR", file=sys.stderr)
            return 2
        expand_corpus(Path(argv[2]), Path(argv[3]))
    elif cmd == "verify":
        for raw in argv[2:]:
            verify_corpus(Path(raw))
            print(f"verified {raw}")
    else:
        print(f"unknown command: {cmd}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
