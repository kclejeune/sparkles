#!/usr/bin/env python3
"""Content-addressed oracle store for OWL fixture corpora (`dl603`, `el587`, `dl712`).

Each corpus keeps its case inputs (`NAME.ofn`) at the corpus root and stores each distinct
`NAME.hermit.ofn` / `NAME.konclude.ofn` byte string once under `oracles/<sha256>.ofn`,
indexed by a versioned `oracles.sha256` manifest:

  # sparkles-oracle-store v1
  <sha256>  <filename>

Rows are LF-delimited, sorted by filename, and written as UTF-8 bytes with explicit `\n`.
Missing case/engine outputs have no manifest entry, preserving the exact absence
distinction of the unexpanded layout. Partial repacks acquire an exclusive per-corpus
directory lock from initial manifest read through cleanup and verification, merge loose
files into the existing validated manifest, validate the candidate manifest in memory,
and publish atomically before deleting loose files or pruning unreferenced blobs.

Usage:
  oracles.py pack [--remove NAME]... CORPUS_DIR...
  oracles.py expand CORPUS_DIR DEST_DIR
  oracles.py verify CORPUS_DIR...
"""

from contextlib import contextmanager
import hashlib
import os
import sys
import tempfile
import unicodedata
from pathlib import Path

try:
    import fcntl
except ImportError:  # pragma: no cover - non-POSIX platforms
    fcntl = None  # type: ignore[assignment]

try:
    import msvcrt
except ImportError:  # pragma: no cover - POSIX platforms
    msvcrt = None  # type: ignore[assignment]

ORACLE_SUFFIXES = (".hermit.ofn", ".konclude.ofn")
MANIFEST_NAME = "oracles.sha256"
MANIFEST_HEADER = "# sparkles-oracle-store v1"
BLOBS_DIR = "oracles"

FORBIDDEN_LINE_BREAKS = frozenset("\r\n\v\f\x85\u2028\u2029")


def validate_oracle_name(name: str) -> str | None:
    if not name:
        return "empty oracle filename"
    if "/" in name or "\\" in name or "\0" in name or ":" in name:
        return f"invalid path characters in oracle filename {name!r}"
    for ch in name:
        if ch in FORBIDDEN_LINE_BREAKS or ord(ch) < 0x20 or ord(ch) == 0x7F:
            return f"control or line-break character {ch!r} in oracle filename {name!r}"
        if unicodedata.category(ch) in ("Cc", "Zl", "Zp"):
            return f"disallowed Unicode control/separator {ch!r} in oracle filename {name!r}"
    if name in (".", ".."):
        return f"invalid oracle filename {name!r}"
    matched_suffix = next((s for s in ORACLE_SUFFIXES if name.endswith(s)), None)
    if matched_suffix is None:
        return f"unexpected oracle suffix in {name!r}"
    stem = name[: -len(matched_suffix)]
    if not stem or stem in (".", ".."):
        return f"invalid case stem in oracle filename {name!r}"
    return None


def has_oracle_suffix(name: str) -> bool:
    return name.endswith(ORACLE_SUFFIXES)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def parse_manifest_bytes(raw_bytes: bytes, label: str | Path) -> list[tuple[str, str]]:
    if b"\r" in raw_bytes:
        raise ValueError(f"{label}:1: CR byte found; manifest must use LF line endings")
    try:
        text = raw_bytes.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise ValueError(f"{label}: invalid UTF-8: {exc}") from exc

    if not text:
        raise ValueError(f"{label}:1: empty manifest; missing version header `{MANIFEST_HEADER}`")
    if not text.endswith("\n"):
        raise ValueError(f"{label}: manifest must end with a single LF newline")

    # Split strictly on LF (never `.splitlines()`, which splits on U+2028, U+2029, U+0085, \v, \f).
    lines = text[:-1].split("\n")
    if lines[0] != MANIFEST_HEADER:
        raise ValueError(
            f"{label}:1: unsupported or missing oracle manifest version header "
            f"{lines[0]!r} (expected {MANIFEST_HEADER!r})"
        )

    entries: list[tuple[str, str]] = []
    seen: set[str] = set()
    prev_name: str | None = None
    for lineno, raw in enumerate(lines[1:], start=2):
        if "  " not in raw:
            raise ValueError(f"{label}:{lineno}: expected '<sha256>  <filename>'")
        digest, name = raw.split("  ", 1)
        if len(digest) != 64 or any(c not in "0123456789abcdef" for c in digest):
            raise ValueError(f"{label}:{lineno}: invalid sha256 digest {digest!r}")
        name_err = validate_oracle_name(name)
        if name_err is not None:
            raise ValueError(f"{label}:{lineno}: {name_err}")
        if name in seen:
            raise ValueError(f"{label}:{lineno}: duplicate entry {name!r}")
        if prev_name is not None and name < prev_name:
            raise ValueError(f"{label}:{lineno}: unsorted entry {name!r} after {prev_name!r}")
        seen.add(name)
        prev_name = name
        entries.append((digest, name))
    return entries


def parse_manifest(manifest_path: Path) -> list[tuple[str, str]]:
    return parse_manifest_bytes(manifest_path.read_bytes(), manifest_path)


def format_manifest(mapping: dict[str, str]) -> bytes:
    lines = [MANIFEST_HEADER]
    for name in sorted(mapping):
        lines.append(f"{mapping[name]}  {name}")
    return ("\n".join(lines) + "\n").encode("utf-8")


def write_bytes_atomic(dest: Path, data: bytes) -> None:
    fd, tmp_name = tempfile.mkstemp(dir=dest.parent, prefix=f".{dest.name}.tmp-")
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
        os.replace(tmp_path, dest)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise


@contextmanager
def lock_corpus(corpus_dir: Path):
    """Acquire an exclusive advisory lock for `corpus_dir`.

    On POSIX, locks the corpus directory descriptor directly with `fcntl.flock` so no
    lockfile is created inside the tracked tree. On Windows, locks a persistent temp-dir
    lockfile keyed by the canonical corpus path with `msvcrt.locking`. Refuses to run
    unlocked if neither locking primitive is available.
    """
    if fcntl is not None:
        flags = os.O_RDONLY | getattr(os, "O_DIRECTORY", 0)
        dir_fd = os.open(corpus_dir, flags)
        try:
            fcntl.flock(dir_fd, fcntl.LOCK_EX)
            try:
                yield
            finally:
                fcntl.flock(dir_fd, fcntl.LOCK_UN)
        finally:
            os.close(dir_fd)
        return

    if msvcrt is not None:
        key = sha256_bytes(os.path.realpath(corpus_dir).encode("utf-8"))
        lock_path = Path(tempfile.gettempdir()) / f"sparkles-owl-oracles-{key}.lock"
        fd = os.open(lock_path, os.O_CREAT | os.O_RDWR, 0o600)
        try:
            if os.fstat(fd).st_size == 0:
                os.write(fd, b"\0")
            os.lseek(fd, 0, os.SEEK_SET)
            msvcrt.locking(fd, msvcrt.LK_LOCK, 1)
            try:
                yield
            finally:
                os.lseek(fd, 0, os.SEEK_SET)
                msvcrt.locking(fd, msvcrt.LK_UNLCK, 1)
        finally:
            os.close(fd)
        return

    raise RuntimeError("corpus packing requires fcntl or msvcrt file locking")


def pack_corpus(corpus_dir: Path, remove_names: list[str] | None = None) -> None:
    remove_set: set[str] = set()
    for name in remove_names or []:
        name_err = validate_oracle_name(name)
        if name_err is not None:
            raise ValueError(f"--remove {name!r}: {name_err}")
        remove_set.add(name)

    with lock_corpus(corpus_dir):
        manifest_path = corpus_dir / MANIFEST_NAME
        blobs_dir = corpus_dir / BLOBS_DIR

        mapping: dict[str, str] = {}
        if manifest_path.exists():
            for digest, name in parse_manifest(manifest_path):
                mapping[name] = digest
            # Verify untouched referenced blobs before mutating anything.
            for name, digest in mapping.items():
                if name in remove_set:
                    continue
                blob_path = blobs_dir / f"{digest}.ofn"
                if not blob_path.is_file():
                    raise RuntimeError(
                        f"{corpus_dir}: existing manifest references missing blob {digest}.ofn for {name}"
                    )
                if sha256_bytes(blob_path.read_bytes()) != digest:
                    raise RuntimeError(
                        f"{corpus_dir}: existing blob {digest}.ofn for {name} failed digest check"
                    )

        unknown_removes = sorted(remove_set - set(mapping))
        if unknown_removes:
            raise RuntimeError(
                f"{corpus_dir}: --remove entry not in existing manifest: {unknown_removes[0]}"
            )

        loose_names = sorted(
            e.name for e in corpus_dir.iterdir() if e.is_file() and has_oracle_suffix(e.name)
        )
        # Validate every loose oracle filename before any staging or manifest mutation.
        for name in loose_names:
            name_err = validate_oracle_name(name)
            if name_err is not None:
                raise ValueError(f"{corpus_dir}: {name_err}")

        if not loose_names and not remove_set:
            raise RuntimeError(
                f"{corpus_dir}: no loose oracle files to pack (pass --remove NAME to drop an entry)"
            )

        overlap = sorted(remove_set & set(loose_names))
        if overlap:
            raise RuntimeError(
                f"{corpus_dir}: {overlap[0]} is both present as a loose file and passed to --remove"
            )

        blobs_dir.mkdir(exist_ok=True)

        # Stream-read, hash, and stage loose files one at a time under the lock without
        # holding all payloads in memory at once. Clean up newly created blobs on failure.
        candidate_mapping = dict(mapping)
        existing_blobs = {f"{digest}.ofn" for digest in mapping.values()}
        newly_staged: list[Path] = []
        try:
            for name in loose_names:
                data = (corpus_dir / name).read_bytes()
                digest = sha256_bytes(data)
                blob_name = f"{digest}.ofn"
                blob_path = blobs_dir / blob_name
                if blob_path.exists():
                    if blob_path.read_bytes() != data:
                        raise RuntimeError(f"{blob_path}: hash collision or corrupted blob")
                else:
                    write_bytes_atomic(blob_path, data)
                    if blob_name not in existing_blobs:
                        newly_staged.append(blob_path)
                candidate_mapping[name] = digest

            for name in remove_set:
                del candidate_mapping[name]

            manifest_bytes = format_manifest(candidate_mapping)
            parse_manifest_bytes(manifest_bytes, f"{manifest_path} (candidate)")

            # Publish the replacement manifest atomically before deleting loose files or old blobs.
            write_bytes_atomic(manifest_path, manifest_bytes)
        except BaseException:
            for path in newly_staged:
                path.unlink(missing_ok=True)
            raise

        for name in loose_names:
            (corpus_dir / name).unlink()

        used_blobs = {f"{digest}.ofn" for digest in candidate_mapping.values()}
        for existing in list(blobs_dir.iterdir()):
            if existing.is_file() and existing.name not in used_blobs:
                existing.unlink()

        verify_corpus(corpus_dir)
        manifest_digest = sha256_bytes(manifest_bytes)
        print(
            f"packed {corpus_dir}: {len(candidate_mapping)} records -> {len(used_blobs)} unique blobs "
            f"(updated {len(loose_names)}, removed {len(remove_set)}, manifest sha256={manifest_digest})"
        )


def expand_corpus(corpus_dir: Path, dest_dir: Path) -> None:
    manifest_path = corpus_dir / MANIFEST_NAME
    blobs_dir = corpus_dir / BLOBS_DIR
    entries = parse_manifest(manifest_path)

    # Verify all blobs exist and match digests before writing to dest_dir.
    payloads: list[tuple[str, bytes]] = []
    for digest, name in entries:
        blob_path = blobs_dir / f"{digest}.ofn"
        if not blob_path.is_file():
            raise RuntimeError(f"{corpus_dir}: missing blob {digest}.ofn for {name}")
        data = blob_path.read_bytes()
        if sha256_bytes(data) != digest:
            raise RuntimeError(f"{corpus_dir}: blob {digest}.ofn digest mismatch for {name}")
        payloads.append((name, data))

    dest_dir.mkdir(parents=True, exist_ok=True)
    for name, data in payloads:
        (dest_dir / name).write_bytes(data)
    print(f"expanded {len(entries)} oracle files from {corpus_dir} into {dest_dir}")


def verify_corpus(corpus_dir: Path) -> None:
    manifest_path = corpus_dir / MANIFEST_NAME
    blobs_dir = corpus_dir / BLOBS_DIR
    entries = parse_manifest(manifest_path)

    loose = [e.name for e in corpus_dir.iterdir() if e.is_file() and has_oracle_suffix(e.name)]
    if loose:
        raise RuntimeError(
            f"{corpus_dir}: found {len(loose)} unpacked oracle files (e.g. {loose[0]})"
        )

    referenced_blobs: set[str] = set()
    for digest, name in entries:
        blob_name = f"{digest}.ofn"
        blob_path = blobs_dir / blob_name
        if not blob_path.is_file():
            raise RuntimeError(f"{corpus_dir}: missing blob {blob_name} for {name}")
        data = blob_path.read_bytes()
        if sha256_bytes(data) != digest:
            raise RuntimeError(f"{corpus_dir}: corrupted blob {blob_name} for {name}")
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
        remove_names: list[str] = []
        corpora: list[str] = []
        i = 2
        while i < len(argv):
            if argv[i] == "--remove":
                if i + 1 >= len(argv):
                    print("Usage: oracles.py pack [--remove NAME]... CORPUS_DIR...", file=sys.stderr)
                    return 2
                remove_names.append(argv[i + 1])
                i += 2
            else:
                corpora.append(argv[i])
                i += 1
        if not corpora:
            print("Usage: oracles.py pack [--remove NAME]... CORPUS_DIR...", file=sys.stderr)
            return 2
        for raw in corpora:
            pack_corpus(Path(raw), remove_names=remove_names)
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
