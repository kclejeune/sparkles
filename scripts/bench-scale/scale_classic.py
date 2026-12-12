#!/usr/bin/env python3
"""Parameterized scaling wrapper for WatDiv, BSBM (Explore & BI), and SP2Bench (10M -> 100M -> 1B).

Wraps the repository's existing pinned generators and runners (`scripts/bench-watdiv.sh`,
`scripts/bench-bsbm.sh`, `scripts/bench-sp2b.sh`) so scaling curves across 10M -> 100M -> 1B
can be generated, executed, answer-verified, archived into immutable Record v3 `record.json`
+ `RUNS.json` bundles, and cleaned between scale points to fit storage-constrained hosts.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import re
import shlex
import shutil
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bench_scale_common as common  # noqa: E402

CLASSIC_SUITES = ("watdiv", "sp2b", "bsbm-explore", "bsbm-bi")

# Map unified triple scale labels to each generator's native scale argument
SCALE_MAP: dict[str, dict[str, str]] = {
    "watdiv": {
        "smoke": "10",     # ~1.1M triples (SF 10)
        "1m": "10",        # ~1.1M triples
        "10m": "100",      # ~11.0M triples
        "100m": "1000",    # ~110M triples
        "1b": "9000",      # ~1.0B triples
    },
    "sp2b": {
        "smoke": "50k",    # 50k triples
        "1m": "1m",        # 1M triples
        "10m": "10m",      # 10M triples
        "100m": "100m",    # 100M triples
        "1b": "1000m",     # 1.0B triples
    },
    "bsbm-explore": {
        "smoke": "1m",     # 2,785 products (~1M triples)
        "1m": "1m",
        "10m": "10m",      # 28,480 products (~10M triples)
        "100m": "100m",    # 284,826 products (~100M triples)
        "1b": "1000m",     # 2,848,000 products (~1B triples)
    },
    "bsbm-bi": {
        "smoke": "1m",
        "1m": "1m",
        "10m": "10m",
        "100m": "100m",
        "1b": "1000m",
    },
}

EST_GIB: dict[str, float] = {
    "smoke": 0.5,
    "1m": 0.8,
    "10m": 4.5,
    "100m": 42.0,
    "1b": 220.0,
}


def all_urls() -> list[str]:
    """Read the pinned upstream download URLs from the existing WatDiv, BSBM, and SP2Bench specs."""
    urls: list[str] = []
    for rel in ("scripts/bench-watdiv/watdiv.nix", "scripts/bench-sp2b/sp2b.nix"):
        p = common.ROOT / rel
        if p.exists():
            urls.extend(re.findall(r'url\s*=\s*"(https?://[^"]+)"', p.read_text()))
    pins = common.ROOT / "scripts/bench-bsbm/pins.tsv"
    if pins.exists():
        for line in pins.read_text().splitlines():
            if not line.strip() or line.lstrip().startswith("#"):
                continue
            parts = line.split("\t")
            if len(parts) >= 2 and parts[1].startswith(("http://", "https://")):
                urls.append(parts[1])
    return list(dict.fromkeys(urls))


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="scale_classic.py",
        description="Scaling-curve harness for WatDiv, BSBM (Explore/BI), and SP2Bench (10M -> 100M -> 1B).",
    )
    common.add_common_args(p, suite="scale-classic", default_scale="10m")
    p.add_argument(
        "--suite",
        default="all",
        help="comma-separated classic suites: watdiv, sp2b, bsbm-explore, bsbm-bi, all (default: all)",
    )
    p.add_argument(
        "--scales",
        default="",
        help="comma-separated scaling curve (e.g. 10m,100m,1b); overrides --scale when set",
    )
    p.add_argument(
        "--bsbm-skip-qmph",
        action="store_true",
        help="pass SKIP_QMPH=1 to bench-bsbm.sh (time per-template queries only)",
    )
    return p


def parse_suites(raw: str) -> list[str]:
    out: list[str] = []
    for tok in re.split(r"[,\s]+", raw.strip()):
        if not tok:
            continue
        if tok == "all":
            return list(CLASSIC_SUITES)
        if tok == "bsbm":
            for s in ("bsbm-explore", "bsbm-bi"):
                if s not in out:
                    out.append(s)
        elif tok in CLASSIC_SUITES:
            if tok not in out:
                out.append(tok)
        else:
            common.die(f"unknown classic suite {tok!r} (expected: {', '.join(CLASSIC_SUITES)}, bsbm, all)", 2)
    return out


def parse_scales(scale: str, scales_raw: str) -> list[str]:
    src = scales_raw.strip() if scales_raw.strip() else scale.strip()
    out: list[str] = []
    for tok in re.split(r"[,\s]+", src):
        if not tok:
            continue
        low = tok.lower()
        if low not in EST_GIB:
            common.die(f"unsupported classic scale {tok!r} (expected: smoke, 1m, 10m, 100m, 1b)", 2)
        if low not in out:
            out.append(low)
    return out


UNSAFE_SHELL_RE = re.compile(r"""[;|&$`'"\n\r<>()\\]""")


def _safe_executable_path(raw_path: str, point_dir: Path, label: str, dry_run: bool) -> str:
    """Validate or stage an executable path so classic bash runners never interpret shell metacharacters."""
    if not raw_path:
        return raw_path
    if UNSAFE_SHELL_RE.search(raw_path):
        common.die(f"unsafe shell metacharacters in {label} path: {raw_path!r}", 2)
    if shlex.quote(raw_path) == raw_path:
        return raw_path
    src = Path(raw_path)
    if not dry_run and src.is_file() and shlex.quote(str(point_dir)) == str(point_dir):
        digest = common.sha256_file(src)[:16]
        dest = point_dir / "bin" / digest / "sparkles"
        if not dest.exists():
            dest.parent.mkdir(parents=True, exist_ok=True)
            tmp = dest.with_suffix(".tmp")
            shutil.copy2(src, tmp)
            tmp.replace(dest)
        return str(dest)
    if dry_run:
        return shlex.quote(raw_path)
    common.die(f"{label} path requires shell quoting and could not be safely staged: {raw_path!r}", 2)
    raise AssertionError


def build_runner_command(
    suite: str,
    scale: str,
    point_dir: Path,
    engines_env: str,
    args: argparse.Namespace,
) -> tuple[list[str], dict[str, str]]:
    if UNSAFE_SHELL_RE.search(str(point_dir)):
        common.die(f"unsafe shell metacharacters in workdir path: {str(point_dir)!r}", 2)
    native_scale = SCALE_MAP[suite][scale]
    env = os.environ.copy()
    env["ENGINES"] = engines_env
    env["RUNS"] = str(args.runs)
    env["WARMUP"] = str(args.warmup)
    env["PORT_BASE"] = str(args.port_base)
    env["MAX_TIME"] = str(args.timeout)
    env["SPARKLES"] = _safe_executable_path(args.sparkles, point_dir, "--sparkles", dry_run=args.dry_run)
    if args.server_mem_max:
        env["SERVER_MEM_MAX"] = args.server_mem_max
    if args.client_cpu:
        env["CLIENT_CPU"] = args.client_cpu
    if args.sparkles_args:
        env["SPARKLES_ARGS"] = args.sparkles_args
    if args.queries:
        env["QUERIES"] = args.queries.replace(",", " ")
    if args.answers_only:
        env["ANSWERS_ONLY"] = "1"
    if not args.reload and (point_dir / "sparkles.db").exists():
        env["SKIP_LOAD"] = "1"
    if args.cold:
        env["COLD_RUNS"] = "3"

    if suite == "watdiv":
        cmd = ["bash", str(common.ROOT / "scripts" / "bench-watdiv.sh"), native_scale, str(point_dir)]
    elif suite == "sp2b":
        cmd = ["bash", str(common.ROOT / "scripts" / "bench-sp2b.sh"), native_scale, str(point_dir)]
    elif suite in ("bsbm-explore", "bsbm-bi"):
        env["USECASE"] = "explore" if suite == "bsbm-explore" else "bi"
        if args.bsbm_skip_qmph:
            env["SKIP_QMPH"] = "1"
        cmd = ["bash", str(common.ROOT / "scripts" / "bench-bsbm.sh"), native_scale, str(point_dir)]
    else:
        common.die(f"unhandled suite {suite}")
        raise AssertionError
    return cmd, env


def _rotate_stale_record(results_dir: Path) -> None:
    """Move any pre-existing record.json aside so a stale record cannot masquerade as the new run's archive."""
    rec = results_dir / "record.json"
    if rec.exists() or rec.is_symlink():
        prev = results_dir / "record.prev.json"
        if prev.exists() or prev.is_symlink():
            prev.unlink()
        rec.rename(prev)


def _clear_stale_watdiv_timings(results_dir: Path) -> None:
    """Remove stale per-query WatDiv timing JSONs before a fresh timed run so old timings cannot be wrapped as fresh."""
    if not results_dir.is_dir():
        return
    keep = {"RUNS.json", "load.json", "load-details.json", "answers.json", "record.prev.json"}
    for p in results_dir.glob("*.json"):
        if p.name not in keep and (p.is_file() or p.is_symlink()):
            p.unlink()


def ensure_watdiv_record(point_dir: Path, scale: str, args: argparse.Namespace, *, force_rebuild: bool = True) -> Path:
    """Emit a conforming Record v3 record.json for WatDiv (bench-watdiv.sh writes hyperfine JSONs + summary.md)."""
    res = point_dir / "results"
    record_path = res / "record.json"
    if not force_rebuild and record_path.exists():
        return record_path
    man = res / "manifest.json"
    engines = common.parse_engines(args.engines)
    man_cmd = [
        sys.executable, str(common.ROOT / "scripts" / "bench-record.py"), "manifest",
        "--out", str(man),
        "--suite", "watdiv",
        "--workdir", str(point_dir),
        "--sparkles", args.sparkles,
        "--license-note", "WatDiv v0.6: Aluc et al., ISWC 2014",
    ]
    if (point_dir / "data.nt").exists():
        man_cmd += ["--data", f"watdiv-{scale}={point_dir / 'data.nt'}|WatDiv-v0.6|scale={SCALE_MAP['watdiv'][scale]}"]
    if args.server_mem_max:
        man_cmd += ["--memory-limit", args.server_mem_max]
    if args.client_cpu:
        man_cmd += ["--client-cpu", args.client_cpu]
    hf = shutil.which("hyperfine")
    if hf:
        man_cmd += ["--hyperfine", hf]
    subprocess.run(man_cmd, check=True)
    subprocess.run([sys.executable, str(common.ROOT / "scripts" / "bench-record.py"), "finish", str(man)], check=True)
    subprocess.run(
        [
            sys.executable, str(common.ROOT / "scripts" / "bench-record.py"), "build",
            "--suite", "watdiv",
            "--scale", scale,
            "--results", str(res),
            "--manifest", str(man),
            "--out", str(record_path),
            "--warmup", str(args.warmup),
            "--runs", str(args.runs),
            "--max-time", str(args.timeout),
            "--pool-instances",
        ],
        check=True,
    )
    return record_path


def write_scaling_curve_summary(root_dir: Path, points: list[tuple[str, str, Path]]) -> None:
    rows: list[dict[str, object]] = []
    for suite, scale, point_dir in points:
        rec_path = point_dir / "results" / "record.json"
        if not rec_path.exists():
            continue
        rec = json.loads(rec_path.read_text())
        by_engine: dict[str, list[float]] = {}
        for r in rec.get("results", []):
            if r.get("mode") == "warm" and r.get("status") == "ok" and r.get("median_ms"):
                by_engine.setdefault(r["engine"], []).append(float(r["median_ms"]))
        loads = rec.get("load") or {}
        for eng, vals in sorted(by_engine.items()):
            gm = math.exp(sum(math.log(max(v, 1e-6)) for v in vals) / len(vals))
            ld = loads.get(eng) or {}
            rows.append(
                {
                    "suite": suite,
                    "scale": scale,
                    "engine": eng,
                    "ok_queries": len(vals),
                    "geomean_ms": round(gm, 3),
                    "load_s": ld.get("seconds"),
                    "load_peak_rss_mib": (ld["max_rss_kib"] >> 10) if isinstance(ld.get("max_rss_kib"), int) else None,
                    "index_gib": round(ld["index_bytes"] / (1 << 30), 2) if isinstance(ld.get("index_bytes"), int) else None,
                    "record": str(rec_path),
                }
            )
    if not rows:
        return
    out_dir = root_dir / "results"
    out_dir.mkdir(parents=True, exist_ok=True)
    (out_dir / "scaling-curve.json").write_text(json.dumps(rows, indent=2) + "\n")
    md = [
        "# Classic Suite Scaling Curve (10M -> 100M -> 1B)",
        "",
        "| Suite | Scale | Engine | OK Queries | Geomean (ms) | Load (s) | Load Peak RSS (MiB) | Index (GiB) |",
        "|---|---|---|---:|---:|---:|---:|---:|",
    ]
    for r in rows:
        md.append(
            f"| {r['suite']} | {r['scale']} | {r['engine']} | {r['ok_queries']} | "
            f"{r['geomean_ms']} | {r['load_s'] or ''} | {r['load_peak_rss_mib'] or ''} | {r['index_gib'] or ''} |"
        )
    (out_dir / "scaling-curve.md").write_text("\n".join(md) + "\n")
    common.log(f"wrote scaling curve summary: {out_dir / 'scaling-curve.md'}")


def clean_classic_point(
    point_dir: Path,
    scope: str,
    purge_results: bool,
    dry_run: bool,
    base_workdir: Path | None = None,
) -> None:
    if base_workdir is not None:
        common.assert_no_symlink_components(base_workdir, point_dir)
    common.clean_workdir(point_dir, scope=scope, purge_results=purge_results, dry_run=dry_run)
    extra: list[Path] = []
    if scope in ("data", "all"):
        extra += [point_dir / "data.nt", point_dir / "gen", point_dir / "bsbm", point_dir / "bsbmtools-v0.2.zip"]
    for p in extra:
        if not p.exists() and not p.is_symlink():
            continue
        common.safe_remove_path(point_dir, p, allow_results=purge_results, dry_run=dry_run)


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    suites = parse_suites(args.suite)
    scales = parse_scales(args.scale, args.scales)
    engines = common.parse_engines(args.engines)
    engines_str = " ".join(engines)
    base_workdir = common.resolve_workdir("scale-classic", "_".join(scales), args.workdir)

    if args.dry_run:
        common.log(f"[dry-run] scale-classic suites={','.join(suites)} scales={','.join(scales)} engines={','.join(engines)}")
        common.log(f"[dry-run] base_workdir={base_workdir}")

    points = [(su, sc, base_workdir / su / sc) for su in suites for sc in scales]

    if args.action == "clean":
        for _, _, pdir in points:
            clean_classic_point(pdir, args.clean_scope, args.purge_results, dry_run=args.dry_run, base_workdir=base_workdir)
        return 0

    if args.action == "verify":
        for _, _, pdir in points:
            common.verify_workdir(pdir, dry_run=args.dry_run)
        return 0

    has_non_bsbm = any(not su.startswith("bsbm") for su in suites)
    for su, sc, pdir in points:
        if su.startswith("bsbm") and os.environ.get("SPARKLES_ALLOW_GPL_BENCHMARK") != "1":
            msg = f"{su} requires SPARKLES_ALLOW_GPL_BENCHMARK=1 (BSBM tools v0.2 are GPL-3.0)"
            if args.dry_run:
                common.log(f"[dry-run] note: {msg}")
            elif has_non_bsbm:
                common.log(f"skipping {su}@{sc}: {msg}")
                continue
            else:
                common.die(msg, 2)

        if args.action in ("fetch", "all"):
            cmd, env = build_runner_command(su, sc, pdir, engines_env="", args=args)
            if args.dry_run:
                common.log(
                    f"[dry-run] fetch/generate {su}@{sc} (native={SCALE_MAP[su][sc]}, est≈{EST_GIB[sc]} GiB): "
                    f"ENGINES='' SPARKLES={shlex.quote(env['SPARKLES'])} {shlex.join(cmd)}"
                )
            else:
                pdir.mkdir(parents=True, exist_ok=True)
                subprocess.run(cmd, env=env, check=True)
                data_nt = pdir / ("bsbm/dataset.nt" if su.startswith("bsbm") else "data.nt")
                if data_nt.exists():
                    common.record_checksums(pdir, {str(data_nt.relative_to(pdir)): common.sha256_file(data_nt)})

        if args.action in ("run", "all"):
            cmd, env = build_runner_command(su, sc, pdir, engines_env=engines_str, args=args)
            if args.dry_run:
                common.log(
                    f"[dry-run] run {su}@{sc}: ENGINES={shlex.quote(engines_str)} "
                    f"SPARKLES={shlex.quote(env['SPARKLES'])} {shlex.join(cmd)}"
                )
                common.log(f"[dry-run] immutable record -> {pdir / 'results' / 'record.json'} + RUNS.json")
                if args.clean_after:
                    if args.answers_only:
                        common.log(f"[dry-run] --clean-after skipped on --answers-only run for {su}@{sc}")
                    else:
                        common.log(f"[dry-run] --clean-after: would clean data and indexes in {pdir} before next scale point")
            else:
                pdir.mkdir(parents=True, exist_ok=True)
                _rotate_stale_record(pdir / "results")
                if su == "watdiv" and not args.answers_only:
                    _clear_stale_watdiv_timings(pdir / "results")
                subprocess.run(cmd, env=env, check=True)
                rec = ensure_watdiv_record(pdir, sc, args, force_rebuild=True) if (su == "watdiv" and not args.answers_only) else (pdir / "results" / "record.json")
                fresh_sha: str | None = None
                if not args.answers_only and rec.is_file():
                    fresh_sha = common.sha256_file(rec)
                    common.write_immutable_catalog_entry(pdir / "results", rec)
                def _clean_point() -> None:
                    if args.answers_only:
                        common.log(f"skipping --clean-after for {su}@{sc}: --answers-only run does not archive a timed record")
                        return
                    if fresh_sha is None or not common.has_archived_record(pdir / "results", expected_sha256=fresh_sha):
                        common.die(
                            f"refusing --clean-after for {su}@{sc}: this invocation did not produce and archive a fresh record.json in {pdir / 'results' / 'RUNS.json'}"
                        )
                    clean_classic_point(pdir, scope="all", purge_results=False, dry_run=False, base_workdir=base_workdir)

                common.finalize_workdir(
                    pdir,
                    verify=(args.action == "all"),
                    clean_after=args.clean_after,
                    dry_run=False,
                    clean_fn=_clean_point,
                )

    if not args.dry_run and args.action in ("run", "all"):
        write_scaling_curve_summary(base_workdir, points)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
