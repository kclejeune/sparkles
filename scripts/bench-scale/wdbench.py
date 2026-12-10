#!/usr/bin/env python3
"""Refetchable Wikidata Truthy + WDBench massive-scale benchmark harness (Sparkles vs QLever).

Supports streaming slices (`--slice smoke|10m|100m|1b|full`) of Wikimedia's official
`latest-truthy.nt.bz2` dump (or the official WDBench Figshare snapshot) and the official
WDBench query sets (`single_bgps`, `multiple_bgps`, `opts`, `paths`, `c2rpqs`, and
`navigational` = `paths` + `c2rpqs`) from MillenniumDB/WDBench.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shlex
import shutil
import signal
import subprocess
import sys
import zlib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import common  # noqa: E402

WIKIDATA_TRUTHY_URL = "https://dumps.wikimedia.org/wikidatawiki/entities/latest-truthy.nt.bz2"
WDBENCH_FIGSHARE_URL = "https://figshare.com/s/50b7544ad6b1f51de060"
WDBENCH_RAW_BASE = "https://raw.githubusercontent.com/MillenniumDB/WDBench/master/Queries"

QUERY_SET_FILES = {
    "single_bgps": f"{WDBENCH_RAW_BASE}/single_bgps.txt",
    "multiple_bgps": f"{WDBENCH_RAW_BASE}/multiple_bgps.txt",
    "opts": f"{WDBENCH_RAW_BASE}/opts.txt",
    "paths": f"{WDBENCH_RAW_BASE}/paths.txt",
    "c2rpqs": f"{WDBENCH_RAW_BASE}/c2rpqs.txt",
}
QUERY_SET_COUNTS = {
    "single_bgps": 280,
    "multiple_bgps": 681,
    "opts": 498,
    "paths": 660,
    "c2rpqs": 539,
}
SLICE_TRIPLES = {
    "smoke": 1_000_000,
    "10m": 10_000_000,
    "100m": 100_000_000,
    "1b": 1_000_000_000,
    "full": None,
}
SLICE_EST_GIB = {
    "smoke": 0.4,
    "10m": 3.5,
    "100m": 26.0,
    "1b": 165.0,
    "full": 340.0,
}


def all_urls() -> list[str]:
    return [WIKIDATA_TRUTHY_URL, WDBENCH_FIGSHARE_URL, *QUERY_SET_FILES.values()]


def expand_query_sets(raw: str) -> list[str]:
    out: list[str] = []
    for tok in re.split(r"[,\s]+", raw.strip()):
        if not tok:
            continue
        if tok == "navigational":
            for sub in ("paths", "c2rpqs"):
                if sub not in out:
                    out.append(sub)
        elif tok == "all":
            for sub in QUERY_SET_FILES:
                if sub not in out:
                    out.append(sub)
        elif tok in QUERY_SET_FILES:
            if tok not in out:
                out.append(tok)
        else:
            common.die(f"unknown WDBench query set {tok!r} (expected: single_bgps, multiple_bgps, opts, paths, c2rpqs, navigational, all)", 2)
    return out


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="wdbench.py",
        description="Wikidata Truthy + WDBench benchmark harness (Sparkles vs QLever + reference hooks).",
    )
    common.add_common_args(p, suite="wdbench", default_scale="100m")
    p.add_argument(
        "--slice",
        dest="slice_alias",
        default=None,
        choices=("smoke", "10m", "100m", "1b", "full"),
        help="alias for --scale (smoke=1M, 10m, 100m, 1b, full)",
    )
    p.add_argument(
        "--source",
        default="wikidata",
        choices=("wikidata", "figshare"),
        help="truthy dump source: wikidata (latest-truthy.nt.bz2, default) or figshare (WDBench snapshot)",
    )
    p.add_argument(
        "--query-sets",
        default="all",
        help="comma-separated WDBench query sets: single_bgps,multiple_bgps,opts,paths,c2rpqs,navigational,all (default: all)",
    )
    p.add_argument(
        "--max-per-set",
        type=int,
        default=50,
        help="maximum queries materialized per WDBench query set (0 = all 2,658; default: 50)",
    )
    p.add_argument(
        "--limit",
        type=int,
        default=100_000,
        help="LIMIT appended to WDBench queries per the WDBench protocol (0 = no LIMIT; default: 100000)",
    )
    p.add_argument(
        "--stream-slice",
        action=argparse.BooleanOptionalAction,
        default=True,
        help="stream HTTP curl -> bzip2 -> slice -> zstd without saving the 43.8 GB .bz2 locally (default: true for non-full slices)",
    )
    p.add_argument(
        "--sample-mode",
        default="prefix",
        choices=("prefix", "subject-hash"),
        help="prefix (fast streaming stop at N triples) or subject-hash (CRC-32 subject sampling over full dump)",
    )
    return p


def materialize_queries(workdir: Path, sets: list[str], max_per_set: int, limit: int, dry_run: bool) -> list[tuple[str, Path]]:
    qraw_dir = workdir / "download" / "queries"
    qout_dir = workdir / "queries"
    selected: list[tuple[str, Path]] = []
    checksums: dict[str, str] = {}

    for qset in sets:
        url = QUERY_SET_FILES[qset]
        raw_file = qraw_dir / f"{qset}.txt"
        if dry_run:
            count = QUERY_SET_COUNTS[qset]
            n = count if max_per_set <= 0 else min(count, max_per_set)
            common.log(f"[dry-run] fetch {url} -> {raw_file} ({count} raw queries; using {n})")
            for i in range(1, n + 1):
                selected.append((f"{qset}-{i}", qout_dir / f"{qset}-{i}.rq"))
            continue

        digest = common.download_file(url, raw_file, dry_run=False)
        checksums[str(raw_file.relative_to(workdir))] = digest
        qout_dir.mkdir(parents=True, exist_ok=True)
        emitted = 0
        for line in raw_file.read_text(errors="replace").splitlines():
            line = line.strip()
            if not line or "," not in line:
                continue
            qid, body = line.split(",", 1)
            qid = qid.strip()
            body = body.strip()
            if not qid or not body:
                continue
            # Ensure trailing period for single triple/path patterns when needed
            if not body.endswith((".", "}")):
                body = body + " ."
            lim_clause = f"\nLIMIT {limit}" if limit > 0 else ""
            rq_text = f"SELECT * WHERE {{\n  {body}\n}}{lim_clause}\n"
            qname = f"{qset}-{qid}"
            qpath = qout_dir / f"{qname}.rq"
            qpath.write_text(rq_text)
            selected.append((qname, qpath))
            emitted += 1
            if max_per_set > 0 and emitted >= max_per_set:
                break
        common.log(f"materialized {emitted} WDBench queries for {qset}")

    if not dry_run and checksums:
        common.record_checksums(workdir, checksums)
    return selected


def _upstream_exit_ok(rc: int, allow_early_stop: bool) -> bool:
    if rc == 0:
        return True
    if not allow_early_stop:
        return False
    # Allow SIGPIPE / SIGTERM (or curl exit 23 CURLE_WRITE_ERROR) only after reaching requested prefix count.
    return rc in (-signal.SIGPIPE, -signal.SIGTERM, 128 + signal.SIGPIPE, 128 + signal.SIGTERM, 23)


def _slice_meta_path(dest_zst: Path) -> Path:
    return dest_zst.with_suffix(".meta.json")


def _validate_cached_slice(dest_zst: Path, target_triples: int | None, sample_mode: str) -> tuple[bool, str]:
    meta_path = _slice_meta_path(dest_zst)
    if not meta_path.is_file():
        return False, "missing slice metadata"
    try:
        meta = json.loads(meta_path.read_text())
    except (OSError, json.JSONDecodeError) as exc:
        return False, f"unreadable slice metadata ({exc})"
    if not isinstance(meta, dict):
        return False, "invalid slice metadata format"
    if meta.get("sample_mode") != sample_mode:
        return False, f"sample_mode mismatch ({meta.get('sample_mode')!r} != {sample_mode!r})"
    if meta.get("target_triples") != target_triples:
        return False, f"target_triples mismatch ({meta.get('target_triples')!r} != {target_triples!r})"
    triples = meta.get("triples")
    if not isinstance(triples, int) or triples <= 0:
        return False, f"invalid cached triple count ({triples!r})"
    if sample_mode == "prefix" and target_triples is not None and triples < target_triples:
        return False, f"cached prefix slice has {triples:,} triples < target {target_triples:,}"
    expected_sha = meta.get("sha256")
    if not isinstance(expected_sha, str) or common.sha256_file(dest_zst) != expected_sha:
        return False, "cached slice sha256 mismatch"
    return True, "ok"


def stream_wikidata_slice(
    url: str,
    dest_zst: Path,
    target_triples: int | None,
    sample_mode: str,
    workdir: Path,
    stream_http: bool,
    dry_run: bool,
) -> Path:
    if dest_zst.exists() and not dry_run:
        ok, reason = _validate_cached_slice(dest_zst, target_triples, sample_mode)
        if ok:
            common.log(f"reusing validated slice {dest_zst}")
            return dest_zst
        common.log(f"cached slice {dest_zst.name} failed validation ({reason}); regenerating")
        dest_zst.unlink(missing_ok=True)
        _slice_meta_path(dest_zst).unlink(missing_ok=True)

    bzip = shutil.which("lbzip2") or shutil.which("pbzip2") or shutil.which("bzip2") or "bzip2"
    zstd = shutil.which("zstd") or "zstd"
    bzip_cmd = [bzip, "-dc"]

    curl_proc: subprocess.Popen[bytes] | None = None
    if target_triples is None or not stream_http:
        raw_bz2 = workdir / "download" / "latest-truthy.nt.bz2"
        if dry_run:
            common.log(f"[dry-run] download {url} -> {raw_bz2} (~43.8 GB)")
            common.log(f"[dry-run] decompress & slice ({sample_mode}, target={target_triples or 'full'}) -> {dest_zst}")
            return dest_zst
        digest = common.download_file(url, raw_bz2, dry_run=False)
        common.record_checksums(workdir, {str(raw_bz2.relative_to(workdir)): digest})
        src_proc = subprocess.Popen([*bzip_cmd, str(raw_bz2)], stdout=subprocess.PIPE)
    else:
        if dry_run:
            common.log(
                f"[dry-run] streaming HTTP slice: curl -sSfL {url} | {bzip} -dc | "
                f"filter(mode={sample_mode}, target={target_triples}) | {zstd} -T0 -o {dest_zst}"
            )
            return dest_zst
        dest_zst.parent.mkdir(parents=True, exist_ok=True)
        curl_proc = subprocess.Popen(
            ["curl", "-sSfL", "--retry", "5", url],
            stdout=subprocess.PIPE,
        )
        src_proc = subprocess.Popen([*bzip_cmd], stdin=curl_proc.stdout, stdout=subprocess.PIPE)
        assert curl_proc.stdout is not None
        curl_proc.stdout.close()

    dest_zst.parent.mkdir(parents=True, exist_ok=True)
    part = dest_zst.with_suffix(".zst.part")
    zstd_proc = subprocess.Popen([zstd, "-q", "-T0", "-f", "-o", str(part)], stdin=subprocess.PIPE)
    assert src_proc.stdout is not None and zstd_proc.stdin is not None

    # Approximate total Wikidata truthy triples (~7.5B) for subject-hash fraction
    threshold = int((target_triples / 7_500_000_000.0) * (1 << 32)) if (target_triples and sample_mode == "subject-hash") else (1 << 32)
    kept = 0
    reached_prefix_target = False
    crc = zlib.crc32
    try:
        for line in src_proc.stdout:
            if not line or line.startswith(b"#"):
                continue
            if sample_mode == "subject-hash" and target_triples is not None:
                end = line.find(b" ")
                if end <= 0 or crc(line[:end]) >= threshold:
                    continue
            zstd_proc.stdin.write(line)
            kept += 1
            if sample_mode == "prefix" and target_triples is not None and kept >= target_triples:
                reached_prefix_target = True
                break
    finally:
        zstd_proc.stdin.close()
        src_proc.stdout.close()
        if reached_prefix_target:
            src_proc.terminate()
            if curl_proc is not None and curl_proc.poll() is None:
                curl_proc.terminate()
        src_rc = src_proc.wait(timeout=30)
        curl_rc = curl_proc.wait(timeout=30) if curl_proc is not None else 0
        zstd_rc = zstd_proc.wait()

    if zstd_rc != 0:
        part.unlink(missing_ok=True)
        common.die(f"zstd failed while writing {dest_zst} (exit {zstd_rc})")
    if not _upstream_exit_ok(src_rc, allow_early_stop=reached_prefix_target):
        part.unlink(missing_ok=True)
        common.die(f"decompressor failed while streaming {dest_zst} (exit {src_rc}, kept={kept:,})")
    if curl_proc is not None and not _upstream_exit_ok(curl_rc, allow_early_stop=reached_prefix_target):
        part.unlink(missing_ok=True)
        common.die(f"curl failed while streaming {url} (exit {curl_rc}, kept={kept:,})")
    if sample_mode == "prefix" and target_triples is not None and kept < target_triples:
        part.unlink(missing_ok=True)
        common.die(f"truncated Wikidata prefix slice: got {kept:,} triples, expected {target_triples:,}")
    if kept == 0:
        part.unlink(missing_ok=True)
        common.die(f"Wikidata slice produced 0 triples for {dest_zst.name}")

    part.replace(dest_zst)
    digest = common.sha256_file(dest_zst)
    meta_path = _slice_meta_path(dest_zst)
    meta_tmp = meta_path.with_suffix(".json.tmp")
    meta_tmp.write_text(
        json.dumps(
            {
                "sample_mode": sample_mode,
                "target_triples": target_triples,
                "triples": kept,
                "sha256": digest,
            },
            indent=2,
        )
        + "\n"
    )
    meta_tmp.replace(meta_path)
    common.record_checksums(workdir, {str(dest_zst.relative_to(workdir)): digest})
    common.log(f"wrote {dest_zst.name}: {kept:,} triples, sha256={digest[:16]}...")
    return dest_zst


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    scale = args.slice_alias or args.scale
    if scale not in SLICE_TRIPLES and common.parse_scale_count(scale) is None:
        common.die(f"unsupported wdbench slice/scale {scale!r} (expected: smoke, 10m, 100m, 1b, full, or <N>m)", 2)
    target_triples = SLICE_TRIPLES.get(scale, common.parse_scale_count(scale))
    workdir = common.resolve_workdir("wdbench", scale, args.workdir)
    sets = expand_query_sets(args.query_sets)
    data_url = WIKIDATA_TRUTHY_URL if args.source == "wikidata" else WDBENCH_FIGSHARE_URL
    slice_path = workdir / "data" / f"wikidata-truthy-{scale}-{args.sample_mode}.nt.zst"

    if args.dry_run:
        est = SLICE_EST_GIB.get(scale, 30.0)
        common.log(f"[dry-run] WDBench scale={scale} (target_triples={target_triples or 'full'}, est_peak_disk≈{est} GiB)")
        common.log(f"[dry-run] source={args.source} url={data_url}")
        common.log(f"[dry-run] query_sets={','.join(sets)} max_per_set={args.max_per_set} limit={args.limit}")

    if args.action == "clean":
        common.clean_workdir(workdir, scope=args.clean_scope, purge_results=args.purge_results, dry_run=args.dry_run)
        return 0
    if args.action == "verify":
        common.verify_workdir(workdir, dry_run=args.dry_run)
        return 0

    if args.source == "figshare":
        common.die(
            f"--source figshare is not supported for automated fetching or running ({WDBENCH_FIGSHARE_URL} "
            "requires resolving its Figshare file download URL); use --source wikidata",
            2,
        )

    queries: list[tuple[str, Path]] = []
    if args.action in ("fetch", "all"):
        queries = materialize_queries(workdir, sets, args.max_per_set, args.limit, dry_run=args.dry_run)
        stream_wikidata_slice(
            data_url,
            slice_path,
            target_triples,
            args.sample_mode,
            workdir,
            stream_http=args.stream_slice and target_triples is not None,
            dry_run=args.dry_run,
        )

    if args.action in ("run", "all"):
        if args.action == "run" and not args.dry_run:
            if not slice_path.is_file():
                common.die(f"cached slice missing: {slice_path} (run fetch first)", 2)
            valid, reason = _validate_cached_slice(slice_path, target_triples, args.sample_mode)
            if not valid:
                common.die(f"cached slice {slice_path} is invalid ({reason}); re-run fetch", 2)
        if not queries:
            queries = materialize_queries(workdir, sets, args.max_per_set, args.limit, dry_run=args.dry_run)
        count_only = {n for n, _ in queries} if args.limit > 0 else set()
        spec = common.SuiteRunSpec(
            suite="wdbench",
            scale=scale,
            dataset_name="wikidata",
            data_files=[slice_path],
            data_format="nt",
            data_license="CC0-1.0 (Wikidata) / MIT (WDBench queries)",
            data_params=f"source={args.source} slice={scale} sample={args.sample_mode} sets={','.join(sets)} limit={args.limit}",
            queries=queries,
            count_only=count_only,
            qlever_settings={"num-triples-per-batch": 10_000_000, "ascii-prefixes-only": False},
            license_notes=["Wikidata Truthy dump: CC0-1.0; WDBench queries (MillenniumDB/WDBench): MIT"],
        )
        common.run_benchmark_suite(spec, args, workdir)
        if args.action == "all":
            common.verify_workdir(workdir, dry_run=args.dry_run)
        if args.clean_after:
            common.clean_workdir(workdir, scope="all", purge_results=False, dry_run=args.dry_run)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
