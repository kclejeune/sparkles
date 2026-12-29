#!/usr/bin/env python3
"""Shared engine, fetch, answer-verification, record, and cleanup library for scripts/bench-scale/.

Matches Sparkles benchmark contracts (docs/BENCHMARKING.md, docs/benchmarks/reference/README.md):
- Resumable atomic downloads with SHA-256 / MD5 verification and checksums.sha256 receipts.
- Isolated single-engine execution (Sparkles, QLever, plus Jena/Fuseki, Oxigraph, Virtuoso hooks)
  with result caches disabled, optional systemd MemoryMax cgroups, and CPU-pinned hyperfine clients.
- Canonical answer fingerprinting via scripts/bench-answers.py and immutable Record v3 generation
  via scripts/bench-record.py (plus content-addressed runs/sha256-<digest>/record.json and RUNS.json).
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import os
import re
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable

ROOT = Path(__file__).resolve().parents[2]
_SCRIPTS_DIR = str(ROOT / "scripts")
if _SCRIPTS_DIR not in sys.path:
    sys.path.insert(0, _SCRIPTS_DIR)

import bench_hyperfine  # noqa: E402

SUPPORTED_ENGINES = ("sparkles", "qlever", "jena", "oxigraph", "virtuoso")
DEFAULT_ENGINES = ("sparkles", "qlever")

ENGINE_DISPLAY = {
    "sparkles": "sparkles",
    "qlever": "qlever",
    "jena": "jena-fuseki",
    "oxigraph": "oxigraph",
    "virtuoso": "virtuoso",
}
ENGINE_LOAD_DISPLAY = {
    "sparkles": "sparkles",
    "qlever": "qlever",
    "jena": "jena-tdb2",
    "oxigraph": "oxigraph",
    "virtuoso": "virtuoso",
}
ENGINE_STORE_DIR = {
    "sparkles": "sparkles.db",
    "qlever": "qlever-index",
    "jena": "jena.db",
    "oxigraph": "oxigraph.db",
    "virtuoso": "virtuoso.db",
}


def log(msg: str) -> None:
    stamp = datetime.datetime.now().strftime("%H:%M:%S")
    print(f"[{stamp}] {msg}", file=sys.stderr, flush=True)


def die(msg: str, code: int = 1) -> None:
    log(f"error: {msg}")
    raise SystemExit(code)


def parse_engines(raw_list: list[str] | None) -> list[str]:
    if not raw_list:
        return list(DEFAULT_ENGINES)
    engines: list[str] = []
    for item in raw_list:
        for tok in re.split(r"[,\s]+", item.strip()):
            if not tok:
                continue
            low = tok.lower()
            if low == "fuseki":
                low = "jena"
            if low not in SUPPORTED_ENGINES:
                die(f"unknown engine {tok!r} (expected one of: {', '.join(SUPPORTED_ENGINES)})", 2)
            if low not in engines:
                engines.append(low)
    return engines


def parse_scale_count(label: str) -> int | None:
    """Parse a human triple count like '10m', '100m', '1b', '500k', or 'full' -> None."""
    low = label.strip().lower()
    if low == "full":
        return None
    m = re.fullmatch(r"(\d+)([kmb]?)", low)
    if not m:
        return None
    n = int(m.group(1))
    mult = {"": 1, "k": 1_000, "m": 1_000_000, "b": 1_000_000_000}[m.group(2)]
    return n * mult


def add_common_args(parser: argparse.ArgumentParser, suite: str, default_scale: str) -> None:
    """Attach the unified CLI flags shared across all 6 massive-scale harnesses."""
    parser.add_argument(
        "action",
        nargs="?",
        default="all",
        choices=("fetch", "run", "verify", "clean", "all"),
        help="lifecycle step to execute (default: all = fetch -> run -> verify)",
    )
    parser.add_argument(
        "--scale",
        default=default_scale,
        help=f"dataset scale or slice label (default: {default_scale})",
    )
    parser.add_argument(
        "--engine",
        "--engines",
        dest="engines",
        action="append",
        help="engines to benchmark (repeatable or comma-separated: sparkles, qlever, jena, oxigraph, virtuoso; default: sparkles,qlever)",
    )
    parser.add_argument(
        "--workdir",
        default=None,
        help=f"working directory (default: .artifacts/bench-scale/{suite}/<scale>)",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="print planned URLs, disk estimates, conversion, load, and query commands without executing",
    )
    clean_group = parser.add_mutually_exclusive_group()
    clean_group.add_argument(
        "--keep-data",
        action="store_true",
        help="keep downloaded archives, prepared data, and engine indexes after run (default)",
    )
    clean_group.add_argument(
        "--clean-after",
        action="store_true",
        help="remove downloads, prepared data, and engine indexes after immutable record.json is verified",
    )
    parser.add_argument(
        "--clean-scope",
        default="all",
        choices=("intermediates", "indexes", "data", "all"),
        help="for `clean`: what to delete while preserving immutable results/ (default: all)",
    )
    parser.add_argument(
        "--purge-results",
        action="store_true",
        help="for `clean`: also remove results/ (disabled by default to protect immutable records)",
    )
    parser.add_argument("--runs", type=int, default=5, help="measured hyperfine runs per query (default: 5)")
    parser.add_argument("--warmup", type=int, default=1, help="hyperfine warm-up runs per query (default: 1)")
    parser.add_argument("--cold", action="store_true", help="also measure cold page-cache queries (evict + restart)")
    parser.add_argument("--timeout", type=int, default=300, help="per-query timeout in seconds (default: 300)")
    parser.add_argument("--load-timeout", type=int, default=0, help="load timeout in seconds (0 = unlimited)")
    parser.add_argument("--query-mem-gb", type=int, default=12, help="engine query memory budget in GiB (default: 12)")
    parser.add_argument(
        "--qlever-index-mem",
        default=os.environ.get("QLEVER_INDEX_MEM", "10G"),
        help="QLever sort memory budget during indexing (default: 10G)",
    )
    parser.add_argument(
        "--jena-heap",
        default=os.environ.get("JENA_HEAP", "8G"),
        help="Fuseki JVM -Xmx heap limit (default: 8G)",
    )
    parser.add_argument(
        "--server-mem-max",
        default=os.environ.get("SERVER_MEM_MAX", ""),
        help="optional systemd-run MemoryMax cap with MemorySwapMax=0 (e.g. 12G)",
    )
    parser.add_argument(
        "--client-cpu",
        default=os.environ.get("CLIENT_CPU", ""),
        help="optional taskset CPU pinning for hyperfine/curl (e.g. 11)",
    )
    parser.add_argument(
        "--port-base",
        type=int,
        default=28500,
        help="base localhost port below the Linux ephemeral port range (default: 28500)",
    )
    parser.add_argument("--queries", default="", help="space/comma-separated subset of query names to run")
    parser.add_argument("--max-queries", type=int, default=0, help="limit number of queries (0 = all)")
    parser.add_argument("--answers-only", action="store_true", help="verify answers only; skip timing")
    parser.add_argument("--reload", action="store_true", help="force rebuilding existing engine indexes")
    parser.add_argument(
        "--sparkles",
        default=os.environ.get("SPARKLES", str(ROOT / "target" / "release" / "sparkles")),
        help="path to sparkles release binary (default: target/release/sparkles)",
    )
    parser.add_argument(
        "--sparkles-args",
        default=os.environ.get("SPARKLES_ARGS", ""),
        help="extra flags forwarded to `sparkles serve`",
    )
    parser.add_argument(
        "--virtuoso-endpoint",
        default=os.environ.get("VIRTUOSO_ENDPOINT", ""),
        help="optional external Virtuoso SPARQL endpoint URL (for --engine virtuoso reference hook)",
    )


def resolve_workdir(suite: str, scale: str, explicit: str | None) -> Path:
    if explicit:
        raw = Path(explicit).expanduser()
        assert_no_symlink_in_path(raw)
        return raw.resolve()
    safe_scale = re.sub(r"[^A-Za-z0-9._-]+", "_", scale)
    raw = ROOT / ".artifacts" / "bench-scale" / suite / safe_scale
    assert_no_symlink_components(ROOT, raw)
    return raw.resolve()


# --------------------------------------------------------------------------- hashing & HTTP


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def md5_file(path: Path) -> str:
    h = hashlib.md5()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def head_check_url(url: str, timeout: int = 15) -> dict[str, Any]:
    """Lightweight HEAD check (with Range fallback) to confirm a URL is reachable."""
    headers = {"User-Agent": "sparkles-bench-scale/1.0"}
    req = urllib.request.Request(url, method="HEAD", headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            cl = resp.headers.get("Content-Length")
            return {
                "url": url,
                "final_url": resp.geturl(),
                "ok": 200 <= resp.status < 400,
                "status": resp.status,
                "content_length": int(cl) if cl and cl.isdigit() else None,
            }
    except urllib.error.HTTPError as exc:
        if exc.code in (403, 405):
            req2 = urllib.request.Request(url, headers={**headers, "Range": "bytes=0-0"})
            try:
                with urllib.request.urlopen(req2, timeout=timeout) as resp:
                    cr = resp.headers.get("Content-Range", "")
                    total = int(cr.split("/")[-1]) if "/" in cr and cr.split("/")[-1].isdigit() else None
                    return {
                        "url": url,
                        "final_url": resp.geturl(),
                        "ok": 200 <= resp.status < 400,
                        "status": resp.status,
                        "content_length": total,
                    }
            except Exception as exc2:  # noqa: BLE001
                return {"url": url, "final_url": url, "ok": False, "status": getattr(exc2, "code", None), "error": str(exc2)}
        return {"url": url, "final_url": url, "ok": False, "status": exc.code, "error": str(exc)}
    except Exception as exc:  # noqa: BLE001
        return {"url": url, "final_url": url, "ok": False, "status": None, "error": str(exc)}


def download_file(
    url: str,
    dest: Path,
    expected_sha256: str | None = None,
    expected_md5: str | None = None,
    dry_run: bool = False,
) -> str:
    """Resumable atomic download via curl into dest. Returns verified SHA-256 hex digest."""
    if dry_run:
        log(f"[dry-run] curl -sSfL --retry 5 -C - -o {dest} {url}")
        return expected_sha256 or "dry-run"
    dest.parent.mkdir(parents=True, exist_ok=True)
    if dest.exists():
        digest = sha256_file(dest)
        if expected_sha256 and digest != expected_sha256:
            log(f"checksum mismatch on cached {dest.name}; re-downloading")
            dest.unlink()
        elif expected_md5 and md5_file(dest) != expected_md5:
            log(f"MD5 mismatch on cached {dest.name}; re-downloading")
            dest.unlink()
        else:
            log(f"reusing verified {dest.name} (sha256={digest[:16]}...)")
            return digest
    part = dest.with_suffix(dest.suffix + ".part")
    log(f"downloading {url} -> {dest.name}")
    subprocess.run(
        ["curl", "-sSfL", "--retry", "5", "--retry-all-errors", "-C", "-", "-o", str(part), url],
        check=True,
    )
    if expected_md5:
        got_md5 = md5_file(part)
        if got_md5 != expected_md5:
            part.unlink(missing_ok=True)
            die(f"MD5 mismatch for {url}: got {got_md5}, expected {expected_md5}")
    digest = sha256_file(part)
    if expected_sha256 and digest != expected_sha256:
        part.unlink(missing_ok=True)
        die(f"SHA-256 mismatch for {url}: got {digest}, expected {expected_sha256}")
    part.replace(dest)
    log(f"verified {dest.name} ({dest.stat().st_size >> 20} MiB, sha256={digest[:16]}...)")
    return digest


def record_checksums(workdir: Path, files: dict[str, str]) -> Path:
    """Write or update workdir/checksums.sha256 (relative path -> sha256)."""
    manifest = workdir / "checksums.sha256"
    existing: dict[str, str] = {}
    if manifest.exists():
        for line in manifest.read_text().splitlines():
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            parts = line.split(None, 1)
            if len(parts) == 2:
                existing[parts[1].lstrip("*")] = parts[0]
    existing.update(files)
    lines = [f"{digest}  {rel}" for rel, digest in sorted(existing.items())]
    manifest.write_text("\n".join(lines) + ("\n" if lines else ""))
    return manifest


def verify_checksums(workdir: Path, allow_missing_cleaned: bool = False) -> tuple[int, list[str]]:
    manifest = workdir / "checksums.sha256"
    if not manifest.exists():
        return 0, [f"missing checksum manifest: {manifest}"]
    checked = 0
    errors: list[str] = []
    for line in manifest.read_text().splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(None, 1)
        if len(parts) != 2:
            continue
        expected, rel = parts[0], parts[1].lstrip("*")
        target = workdir / rel
        if not target.exists():
            if allow_missing_cleaned:
                continue
            errors.append(f"missing file for checksum check: {rel}")
            continue
        got = sha256_file(target)
        if got != expected:
            errors.append(f"SHA-256 mismatch for {rel}: got {got}, expected {expected}")
        checked += 1
    return checked, errors


# --------------------------------------------------------------------------- tool resolution


def nix_binary(package: str, binary: str, workdir: Path, from_flake: bool = False) -> str:
    if not from_flake:
        found = shutil.which(binary)
        if found:
            return found
    installable = f"{ROOT}#{package}" if from_flake else f"nixpkgs#{package}"
    gc_dir = workdir / "gcroots"
    gc_dir.mkdir(parents=True, exist_ok=True)
    res = subprocess.run(
        [
            "nix",
            "build",
            "--no-update-lock-file",
            "--inputs-from",
            str(ROOT),
            installable,
            "--out-link",
            str(gc_dir / package),
            "--print-out-paths",
        ],
        capture_output=True,
        text=True,
        check=True,
    )
    for out_path in res.stdout.splitlines():
        cand = Path(out_path.strip()) / "bin" / binary
        if cand.is_file() and os.access(cand, os.X_OK):
            return str(cand)
    die(f"nix package {package} did not provide bin/{binary}")
    return ""


def stage_sparkles_binary(sparkles_bin: str, workdir: Path) -> str:
    """Copy a binary inside ROOT/target into workdir/bin/<hash>/ so Boxington GC cannot collect it."""
    path = Path(sparkles_bin)
    if not path.is_file():
        return sparkles_bin
    real = path.resolve()
    target = ROOT / "target"
    try:
        in_target = target.exists() and real.is_relative_to(target.resolve())
    except OSError:
        in_target = False
    if not in_target:
        return str(real)
    digest = sha256_file(real)[:16]
    dest = workdir / "bin" / digest / path.name
    if not dest.exists():
        dest.parent.mkdir(parents=True, exist_ok=True)
        tmp = dest.with_suffix(".tmp")
        shutil.copy2(real, tmp)
        tmp.replace(dest)
    return str(dest)


def resolve_gnu_time(workdir: Path) -> str:
    for cand in (shutil.which("gtime"), "/usr/bin/time"):
        if cand and os.path.isfile(cand) and os.access(cand, os.X_OK):
            return cand
    return nix_binary("time", "time", workdir, from_flake=False)


def resolve_engine_tools(engines: list[str], sparkles_bin: str, workdir: Path) -> dict[str, dict[str, str]]:
    tools: dict[str, dict[str, str]] = {}
    if "sparkles" in engines:
        staged = stage_sparkles_binary(sparkles_bin, workdir)
        if not Path(staged).is_file():
            die(f"Sparkles binary not found at {sparkles_bin} (build with `mise run build`)")
        tools["sparkles"] = {"bin": staged}
    if "qlever" in engines:
        qindex = os.environ.get("QINDEX") or nix_binary("qlever", "qlever-index", workdir, from_flake=True)
        qserver = os.environ.get("QSERVER") or nix_binary("qlever", "qlever-server", workdir, from_flake=True)
        tools["qlever"] = {"index": qindex, "server": qserver}
    if "jena" in engines:
        xloader = os.environ.get("XLOADER") or nix_binary("apache-jena", "tdb2.xloader", workdir, from_flake=True)
        tdbloader = os.environ.get("TDBLOADER") or nix_binary("apache-jena", "tdb2.tdbloader", workdir, from_flake=True)
        fuseki = os.environ.get("FUSEKI") or nix_binary("apache-jena-fuseki", "fuseki-server", workdir, from_flake=True)
        tools["jena"] = {"xloader": xloader, "tdbloader": tdbloader, "server": fuseki}
    if "oxigraph" in engines:
        oxi = os.environ.get("OXIGRAPH") or nix_binary("oxigraph", "oxigraph", workdir, from_flake=True)
        tools["oxigraph"] = {"bin": oxi}
    if "virtuoso" in engines:
        vbin = os.environ.get("VIRTUOSO_BIN") or shutil.which("virtuoso-t") or ""
        tools["virtuoso"] = {"bin": vbin}
    return tools


# --------------------------------------------------------------------------- process & server lifecycle


def pick_port(preferred: int) -> int:
    for port in range(preferred, preferred + 200):
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            try:
                sock.bind(("127.0.0.1", port))
                return port
            except OSError:
                continue
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def pid_on_port(port: int) -> int | None:
    try:
        out = subprocess.run(["ss", "-ltnp"], capture_output=True, text=True, timeout=5).stdout
    except (OSError, subprocess.SubprocessError):
        return None
    for line in out.splitlines():
        if f":{port} " in line:
            m = re.search(r"pid=(\d+)", line)
            if m:
                return int(m.group(1))
    return None


def rss_mib_of_pid(pid: int | None) -> int | None:
    if not pid:
        return None
    try:
        for line in Path(f"/proc/{pid}/status").read_text().splitlines():
            if line.startswith("VmRSS:"):
                return int(line.split()[1]) // 1024
    except OSError:
        return None
    return None


def evict_page_cache(path: Path) -> None:
    if not hasattr(os, "posix_fadvise") or not path.exists():
        return
    targets = [path] if path.is_file() else [p for p in path.rglob("*") if p.is_file()]
    for fp in targets:
        try:
            fd = os.open(fp, os.O_RDONLY)
            try:
                os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
            finally:
                os.close(fd)
        except OSError:
            continue


def dir_size_bytes(path: Path) -> tuple[int, int]:
    """Return (allocated_bytes, apparent_bytes) matching scripts/bench-lib.sh record_load."""
    if not path.exists():
        return 0, 0
    alloc = int(subprocess.run(["du", "-s", "--block-size=1", str(path)], capture_output=True, text=True, check=True).stdout.split()[0])
    apparent = int(subprocess.run(["du", "-sb", str(path)], capture_output=True, text=True, check=True).stdout.split()[0])
    return alloc, apparent


def record_load_metrics(results_dir: Path, engine_label: str, seconds: float, time_log: Path, index_path: Path) -> None:
    text = time_log.read_text() if time_log.exists() else ""
    m = re.search(r"Maximum resident set size \(kbytes\): (\d+)", text)
    rss_kib = int(m.group(1)) if m else 0
    alloc, apparent = dir_size_bytes(index_path)

    load_json = results_dir / "load.json"
    j = json.loads(load_json.read_text()) if load_json.exists() else {"results": []}
    j["results"] = [r for r in j["results"] if r.get("command") != engine_label] + [
        {"command": engine_label, "mean": seconds, "stddev": 0.0, "times": [seconds], "exit_codes": [0]}
    ]
    load_json.write_text(json.dumps(j, indent=1))

    details_json = results_dir / "load-details.json"
    d = json.loads(details_json.read_text()) if details_json.exists() else {}
    d[engine_label] = {
        "seconds": round(seconds, 3),
        "max_rss_kib": rss_kib,
        "index_bytes": alloc,
        "index_apparent_bytes": apparent,
    }
    details_json.write_text(json.dumps(d, indent=1))
    log(f"{engine_label}: load {seconds:.1f}s, peak RSS {rss_kib >> 10} MiB, index {alloc / (1 << 30):.2f} GiB")


def _binary_fingerprint(bin_path: str | Path | None) -> dict[str, Any] | None:
    if not bin_path:
        return None
    p = Path(bin_path)
    if not p.is_file():
        resolved = shutil.which(str(bin_path))
        if not resolved:
            return {"path": str(bin_path), "missing": True}
        p = Path(resolved)
    st = p.stat()
    return {
        "path": str(p.resolve()),
        "size": st.st_size,
        "mtime_ns": st.st_mtime_ns,
        "sha256": sha256_file(p),
    }


def compute_index_stamp(
    spec: SuiteRunSpec,
    engine: str,
    *,
    qlever_index_mem: str = "",
    loader_bin: str | Path | None = None,
) -> str:
    """Compute a content-addressed stamp for an engine's index inputs, loader binary, and dataset variant."""
    file_digests = []
    for f in spec.data_files:
        file_digests.append({"path": str(f), "sha256": sha256_file(f) if f.exists() else None})
    payload: dict[str, Any] = {
        "version": 2,
        "engine": engine,
        "suite": spec.suite,
        "scale": spec.scale,
        "dataset_name": spec.dataset_name,
        "data_format": spec.data_format,
        "data_params": spec.data_params,
        "data_files": file_digests,
        "loader_binary": _binary_fingerprint(loader_bin),
    }
    if engine == "sparkles":
        payload["sparkles_geo_index"] = spec.sparkles_geo_index
        payload["sparkles_lenient"] = spec.sparkles_lenient
    elif engine == "qlever":
        payload["qlever_settings"] = spec.qlever_settings
        payload["qlever_index_mem"] = qlever_index_mem
    raw = json.dumps(payload, sort_keys=True, separators=(",", ":")).encode("utf-8")
    return hashlib.sha256(raw).hexdigest()


def _read_loaded_stamp(marker: Path) -> str | None:
    if not marker.exists():
        return None
    try:
        data = json.loads(marker.read_text())
        if isinstance(data, dict) and isinstance(data.get("stamp"), str):
            return data["stamp"]
    except (OSError, json.JSONDecodeError):
        return None
    return None


def run_timed_load(
    workdir: Path,
    results_dir: Path,
    logs_dir: Path,
    engine: str,
    index_path: Path,
    cmd: list[str],
    *,
    cwd: Path | None = None,
    env: dict[str, str] | None = None,
    shell_cmd: str | None = None,
    reload_index: bool = False,
    load_timeout: int = 0,
    expected_stamp: str = "",
    dry_run: bool = False,
) -> None:
    marker = workdir / f"{engine}.loaded"
    if not reload_index and marker.exists() and index_path.exists():
        stored_stamp = _read_loaded_stamp(marker)
        if not expected_stamp or stored_stamp == expected_stamp:
            log(f"{engine}: reusing {index_path} (--reload rebuilds it)")
            return
        log(f"{engine}: index input/variant stamp changed; rebuilding {index_path}")
    display = shell_cmd if shell_cmd else shlex.join(cmd)
    if dry_run:
        log(f"[dry-run] load {engine}: {display}")
        return
    if index_path.exists():
        shutil.rmtree(index_path)
    marker.unlink(missing_ok=True)
    gtime = resolve_gnu_time(workdir)
    time_log = logs_dir / f"load-{engine}.time"
    out_log = logs_dir / f"load-{engine}.log"
    full_cmd = [gtime, "-v", "-o", str(time_log)]
    if load_timeout > 0:
        full_cmd += ["timeout", "--kill-after=60", str(load_timeout)]
    if shell_cmd is not None:
        full_cmd += ["bash", "-euo", "pipefail", "-c", shell_cmd]
    else:
        full_cmd += cmd
    log(f"{engine}: loading (log: {out_log})")
    t0 = time.monotonic()
    with out_log.open("w") as lf:
        proc = subprocess.run(full_cmd, cwd=str(cwd) if cwd else None, env=env, stdout=lf, stderr=subprocess.STDOUT)
    elapsed = time.monotonic() - t0
    if proc.returncode == 124:
        die(f"{engine}: load timed out after {load_timeout}s (see {out_log})")
    if proc.returncode != 0:
        die(f"{engine}: load failed with exit {proc.returncode} (see {out_log})")
    record_load_metrics(results_dir, ENGINE_LOAD_DISPLAY[engine], elapsed, time_log, index_path)
    marker.write_text(
        json.dumps(
            {
                "stamp": expected_stamp,
                "loaded_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
            },
            indent=2,
        )
        + "\n"
    )


@dataclass
class EngineServer:
    engine: str
    port: int
    endpoint_url: str
    ready_url: str
    proc: subprocess.Popen[Any] | None = None
    external: bool = False

    def is_alive(self) -> bool:
        if self.external:
            return True
        return self.proc is not None and self.proc.poll() is None

    def is_ready(self, timeout_s: float = 5.0) -> bool:
        if self.external:
            return True
        if not self.is_alive():
            return False
        if self.ready_url:
            try:
                with urllib.request.urlopen(self.ready_url, timeout=timeout_s) as resp:
                    if not (200 <= resp.status < 300):
                        return False
            except Exception:  # noqa: BLE001
                return False
        if self.endpoint_url:
            try:
                probe_body = urllib.parse.urlencode({"query": "ASK {}"}).encode("utf-8")
                req = urllib.request.Request(
                    self.endpoint_url,
                    data=probe_body,
                    headers={
                        "Accept": "application/sparql-results+json",
                        "Content-Type": "application/x-www-form-urlencoded",
                    },
                )
                with urllib.request.urlopen(req, timeout=timeout_s) as resp:
                    if not (200 <= resp.status < 300):
                        return False
            except Exception:  # noqa: BLE001
                return False
        return bool(self.ready_url or self.endpoint_url)

    def rss_mib(self) -> int | None:
        if self.external or self.proc is None or self.proc.poll() is not None:
            return None
        pid = pid_on_port(self.port) if self.port else None
        if pid is not None:
            try:
                if os.getpgid(pid) == self.proc.pid:
                    return rss_mib_of_pid(pid)
            except OSError:
                pass
        return rss_mib_of_pid(self.proc.pid)

    def stop(self, timeout_s: float = 30.0) -> None:
        if self.external or self.proc is None:
            return
        pgid = self.proc.pid

        def _pg_alive() -> bool:
            try:
                os.killpg(pgid, 0)
                return True
            except ProcessLookupError:
                return False
            except PermissionError:
                return True

        # Always signal the whole owned process group even if the leader already exited.
        try:
            os.killpg(pgid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        except OSError:
            try:
                self.proc.terminate()
            except OSError:
                pass

        deadline = time.monotonic() + timeout_s
        while time.monotonic() < deadline:
            if self.proc.poll() is not None and not _pg_alive():
                return
            time.sleep(0.05)

        if self.proc.poll() is None or _pg_alive():
            try:
                os.killpg(pgid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            except OSError:
                try:
                    self.proc.kill()
                except OSError:
                    pass

        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            pass
        kill_deadline = time.monotonic() + 5.0
        while time.monotonic() < kill_deadline and _pg_alive():
            time.sleep(0.05)


def cap_prefix(server_mem_max: str) -> list[str]:
    if not server_mem_max:
        return []
    if not shutil.which("systemd-run"):
        die("--server-mem-max requires systemd-run")
    return [
        "systemd-run",
        "--user",
        "--scope",
        "--quiet",
        "-p",
        f"MemoryMax={server_mem_max}",
        "-p",
        "MemorySwapMax=0",
        "--",
    ]


def client_prefix(client_cpu: str) -> list[str]:
    if not client_cpu or client_cpu == "none":
        return []
    if not shutil.which("taskset"):
        die("--client-cpu requires taskset")
    return ["taskset", "-c", client_cpu]


def ensure_engine_server_alive(
    srv: EngineServer,
    *,
    check_ready: bool = False,
    restart_fn: Callable[[], EngineServer],
) -> EngineServer:
    """Restart a crashed or unresponsive server cleanly between queries."""
    if srv.external:
        return srv
    alive = srv.is_ready() if check_ready else srv.is_alive()
    if alive:
        return srv
    rc = srv.proc.poll() if srv.proc is not None else None
    log(f"{srv.engine}: server crashed or became unresponsive (exit={rc}); stopping and restarting before next query")
    srv.stop()
    return restart_fn()


def _merge_sparkles_args(suite_args: list[str], user_args: str) -> str:
    merged = list(shlex.split(user_args)) if user_args else []
    for flag in suite_args:
        if flag not in merged:
            merged.append(flag)
    return shlex.join(merged)


def start_engine_server(
    engine: str,
    dataset_name: str,
    workdir: Path,
    logs_dir: Path,
    tools: dict[str, dict[str, str]],
    *,
    port: int,
    timeout_s: int,
    query_mem_gb: int,
    jena_heap: str,
    server_mem_max: str,
    sparkles_args: str,
    virtuoso_endpoint: str = "",
    append_log: bool = False,
) -> EngineServer:
    if engine == "virtuoso":
        if not virtuoso_endpoint:
            die("virtuoso engine requires --virtuoso-endpoint or VIRTUOSO_ENDPOINT")
        return EngineServer(engine="virtuoso", port=0, endpoint_url=virtuoso_endpoint, ready_url=virtuoso_endpoint, external=True)

    cap = cap_prefix(server_mem_max)
    server_timeout = timeout_s + 15
    log_path = logs_dir / f"server-{engine}.log"
    env = os.environ.copy()
    cwd: Path | None = None

    if engine == "sparkles":
        db_dir = workdir / ENGINE_STORE_DIR["sparkles"]
        srv_data = workdir / "sparkles-server"
        srv_data.mkdir(parents=True, exist_ok=True)
        cmd = [
            *cap,
            tools["sparkles"]["bin"],
            "--result-cache-mb",
            "0",
            "serve",
            "--data",
            str(srv_data),
            "--loc",
            f"{dataset_name}={db_dir}",
            "--port",
            str(port),
            "--timeout",
            str(server_timeout),
            "--query-memory-mb",
            str(query_mem_gb * 1024),
            "--no-access-log",
            *shlex.split(sparkles_args),
        ]
        endpoint = f"http://127.0.0.1:{port}/{dataset_name}/sparql"
        ready = f"http://127.0.0.1:{port}/api/v1/server/ready"
    elif engine == "qlever":
        idx_dir = workdir / ENGINE_STORE_DIR["qlever"]
        cwd = idx_dir
        cmd = [
            *cap,
            tools["qlever"]["server"],
            "-i",
            dataset_name,
            "-p",
            str(port),
            "-m",
            f"{query_mem_gb}G",
            "-c",
            "2G",
            "-e",
            "0B",
            "-s",
            f"{server_timeout}s",
            "-a",
            "bench",
            "-j",
            "16",
        ]
        endpoint = f"http://127.0.0.1:{port}/"
        ready = f"http://127.0.0.1:{port}/?cmd=stats"
    elif engine == "jena":
        db_dir = workdir / ENGINE_STORE_DIR["jena"]
        env.pop("JAVA_HOME", None)
        env["JVM_ARGS"] = f"-Xmx{jena_heap}"
        cmd = [
            *cap,
            tools["jena"]["server"],
            "--port",
            str(port),
            "--timeout",
            str(server_timeout * 1000),
            "--loc",
            str(db_dir),
            f"/{dataset_name}",
        ]
        endpoint = f"http://127.0.0.1:{port}/{dataset_name}/sparql"
        ready = f"http://127.0.0.1:{port}/$/ping"
    elif engine == "oxigraph":
        db_dir = workdir / ENGINE_STORE_DIR["oxigraph"]
        cmd = [
            *cap,
            tools["oxigraph"]["bin"],
            "serve-read-only",
            "--location",
            str(db_dir),
            "--bind",
            f"127.0.0.1:{port}",
            "--timeout-s",
            str(server_timeout),
        ]
        endpoint = f"http://127.0.0.1:{port}/query"
        ready = f"http://127.0.0.1:{port}/query?query=ASK%7B%7D"
    else:
        die(f"unsupported engine {engine}")
        raise AssertionError

    log_mode = "a" if append_log else "w"
    with log_path.open(log_mode) as lf:
        if append_log:
            lf.write(f"\n--- {engine} server restart ({datetime.datetime.now(datetime.timezone.utc).isoformat()}) ---\n")
            lf.flush()
        proc = subprocess.Popen(
            cmd,
            cwd=str(cwd) if cwd else None,
            env=env,
            stdout=lf,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
    srv = EngineServer(engine=engine, port=port, endpoint_url=endpoint, ready_url=ready, proc=proc)
    deadline = time.monotonic() + 300
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            die(f"{engine}: server exited early (code {proc.returncode}), see {log_path}")
        if srv.is_ready(timeout_s=5.0):
            return srv
        time.sleep(0.25)
    srv.stop()
    die(f"{engine}: server failed to become ready on {ready} within 300s (see {log_path})")
    return srv


# --------------------------------------------------------------------------- query execution, records & cleanup


@dataclass
class SuiteRunSpec:
    suite: str
    scale: str
    dataset_name: str
    data_files: list[Path]
    data_format: str  # "nt" or "nq" or "ttl"
    data_license: str
    data_params: str
    queries: list[tuple[str, Path]]
    count_only: set[str] = field(default_factory=set)
    no_check: set[str] = field(default_factory=set)
    sparkles_geo_index: bool = False
    sparkles_lenient: bool = True
    sparkles_serve_args: list[str] = field(default_factory=list)
    qlever_settings: dict[str, Any] = field(default_factory=lambda: {"num-triples-per-batch": 5_000_000})
    license_notes: list[str] = field(default_factory=list)


def query_accept_header(query_file: Path) -> str:
    text = re.sub(r"#[^\n]*", "", query_file.read_text())
    text = re.sub(r"<[^<>\\s]*>", "", text)
    m = re.search(r"\b(select|construct|describe|ask)\b", text, re.I)
    form = m.group(1).lower() if m else "select"
    if form == "ask":
        return "application/sparql-results+json"
    if form in ("construct", "describe"):
        return "application/n-triples"
    return "text/tab-separated-values"


def load_engines(
    spec: SuiteRunSpec,
    engines: list[str],
    tools: dict[str, dict[str, str]],
    workdir: Path,
    results_dir: Path,
    logs_dir: Path,
    *,
    qlever_index_mem: str,
    reload_index: bool,
    load_timeout: int,
    dry_run: bool,
) -> None:
    files_q = " ".join(shlex.quote(str(f)) for f in spec.data_files)
    zstd_bin = shutil.which("zstd") or "zstd"
    cat_stream = f"{shlex.quote(zstd_bin)} -dc {files_q}" if all(str(f).endswith(".zst") for f in spec.data_files) else f"cat {files_q}"

    for engine in engines:
        idx_path = workdir / ENGINE_STORE_DIR[engine]
        loader_bin: str | None = None
        if not dry_run:
            if engine == "sparkles":
                loader_bin = tools["sparkles"]["bin"]
            elif engine == "qlever":
                loader_bin = tools["qlever"]["index"]
            elif engine == "jena":
                loader_bin = (
                    tools["jena"]["xloader"]
                    if all(str(f).endswith(".zst") for f in spec.data_files)
                    else tools["jena"]["tdbloader"]
                )
            elif engine == "oxigraph":
                loader_bin = tools["oxigraph"]["bin"]
        stamp = (
            ""
            if dry_run
            else compute_index_stamp(spec, engine, qlever_index_mem=qlever_index_mem, loader_bin=loader_bin)
        )
        if engine == "sparkles":
            sp_bin = tools["sparkles"]["bin"] if not dry_run else "target/release/sparkles"
            lenient = ["--lenient"] if spec.sparkles_lenient else []
            if spec.sparkles_geo_index:
                shell_cmd = (
                    f"{shlex.quote(sp_bin)} load --create {' '.join(lenient)} --loc {shlex.quote(str(idx_path))} {files_q} && "
                    f"{shlex.quote(sp_bin)} index geo build --loc {shlex.quote(str(idx_path))}"
                )
                run_timed_load(
                    workdir, results_dir, logs_dir, engine, idx_path, [],
                    shell_cmd=shell_cmd, reload_index=reload_index, load_timeout=load_timeout,
                    expected_stamp=stamp, dry_run=dry_run,
                )
            else:
                cmd = [sp_bin, "load", "--create", *lenient, "--loc", str(idx_path), *[str(f) for f in spec.data_files]]
                run_timed_load(
                    workdir, results_dir, logs_dir, engine, idx_path, cmd,
                    reload_index=reload_index, load_timeout=load_timeout,
                    expected_stamp=stamp, dry_run=dry_run,
                )
        elif engine == "qlever":
            qindex = tools["qlever"]["index"] if not dry_run else "qlever-index"
            settings_json = json.dumps(spec.qlever_settings)
            fmt = spec.data_format if spec.data_format in ("nt", "nq", "ttl") else "nt"
            shell_cmd = (
                f"mkdir -p {shlex.quote(str(idx_path))} && cd {shlex.quote(str(idx_path))} && "
                f"printf '%s\\n' {shlex.quote(settings_json)} > settings.json && "
                f"{cat_stream} | {shlex.quote(qindex)} -i {shlex.quote(spec.dataset_name)} "
                f"-f - -F {fmt} -p true -s settings.json -m {shlex.quote(qlever_index_mem)}"
            )
            run_timed_load(
                workdir, results_dir, logs_dir, engine, idx_path, [],
                shell_cmd=shell_cmd, reload_index=reload_index, load_timeout=load_timeout,
                expected_stamp=stamp, dry_run=dry_run,
            )
        elif engine == "jena":
            xloader = tools["jena"]["xloader"] if not dry_run else "tdb2.xloader"
            tdbloader = tools["jena"]["tdbloader"] if not dry_run else "tdb2.tdbloader"
            env = os.environ.copy()
            env.pop("JAVA_HOME", None)
            if all(str(f).endswith(".zst") for f in spec.data_files):
                tmp_dir = workdir / "jena-tmp"
                gz_dir = workdir / "jena-input"
                shell_cmd = (
                    f"mkdir -p {shlex.quote(str(tmp_dir))} {shlex.quote(str(gz_dir))} && "
                    f"{cat_stream} | gzip -1 > {shlex.quote(str(gz_dir / f'{spec.dataset_name}.{spec.data_format}.gz'))} && "
                    f"{shlex.quote(xloader)} --loc {shlex.quote(str(idx_path))} --tmpdir {shlex.quote(str(tmp_dir))} "
                    f"{shlex.quote(str(gz_dir / f'{spec.dataset_name}.{spec.data_format}.gz'))}"
                )
                run_timed_load(
                    workdir, results_dir, logs_dir, engine, idx_path, [],
                    env=env, shell_cmd=shell_cmd, reload_index=reload_index, load_timeout=load_timeout,
                    expected_stamp=stamp, dry_run=dry_run,
                )
            else:
                cmd = [tdbloader, "--loc", str(idx_path), *[str(f) for f in spec.data_files]]
                run_timed_load(
                    workdir, results_dir, logs_dir, engine, idx_path, cmd,
                    env=env, reload_index=reload_index, load_timeout=load_timeout,
                    expected_stamp=stamp, dry_run=dry_run,
                )
        elif engine == "oxigraph":
            oxi = tools["oxigraph"]["bin"] if not dry_run else "oxigraph"
            fmt = spec.data_format if spec.data_format in ("nt", "nq", "ttl") else "nt"
            shell_cmd = (
                f"{cat_stream} | {shlex.quote(oxi)} load --lenient --location {shlex.quote(str(idx_path))} --format {fmt} && "
                f"{shlex.quote(oxi)} optimize --location {shlex.quote(str(idx_path))}"
            )
            run_timed_load(
                workdir, results_dir, logs_dir, engine, idx_path, [],
                shell_cmd=shell_cmd, reload_index=reload_index, load_timeout=load_timeout,
                expected_stamp=stamp, dry_run=dry_run,
            )
        elif engine == "virtuoso":
            log("virtuoso: external endpoint hook (load managed out-of-band via isql ld_dir/rdf_loader_run)")


def _curl_query_cmd(endpoint: str, qpath: Path, timeout_s: int, accept: str) -> str:
    return (
        f"curl -sf --max-time {timeout_s} -o /dev/null "
        f"-H {shlex.quote('Accept: ' + accept)} "
        f"--data-urlencode {shlex.quote('query@' + str(qpath))} "
        f"{shlex.quote(endpoint)}"
    )


def hyperfine_json_has_failures(hf_json: Path) -> bool:
    """Return True if a hyperfine export JSON is unreadable, empty, or contains any non-zero exit code."""
    try:
        data = bench_hyperfine.load(hf_json)
    except Exception:  # noqa: BLE001
        return True
    results = data.get("results") if isinstance(data, dict) else None
    if not isinstance(results, list) or not results:
        return True
    for entry in results:
        if not isinstance(entry, dict):
            return True
        exit_codes = entry.get("exit_codes")
        if not isinstance(exit_codes, list) or not exit_codes:
            return True
        if any(code != 0 for code in exit_codes):
            return True
    return False


def _record_failed_hyperfine(dest: Path, engine_label: str, elapsed_s: float, exit_code: int, timed: bool = False) -> None:
    d = json.loads(dest.read_text()) if dest.exists() else {"results": []}
    d["results"] = [r for r in d["results"] if r.get("command") != engine_label]
    d["results"].append(
        {
            "command": engine_label,
            "mean": elapsed_s,
            "stddev": None,
            "median": elapsed_s,
            "user": 0.0,
            "system": 0.0,
            "min": elapsed_s,
            "max": elapsed_s,
            "times": [elapsed_s],
            "exit_codes": [exit_code],
            "first_request_failed": not timed,
            "timed_run_failed": timed,
        }
    )
    dest.write_text(json.dumps(d, indent=1))


def _record_cold(results_dir: Path, engine_label: str, qname: str, val: float | str) -> None:
    cold_f = results_dir / "cold.json"
    d = json.loads(cold_f.read_text()) if cold_f.exists() else {}
    d.setdefault(engine_label, {})[qname] = val
    cold_f.write_text(json.dumps(d, indent=1))


def write_immutable_catalog_entry(results_dir: Path, record_path: Path) -> Path:
    """Copy record.json to runs/sha256-<digest>/record.json and update results/RUNS.json (catalog_version 1)."""
    raw = record_path.read_bytes()
    digest = hashlib.sha256(raw).hexdigest()
    run_id = f"sha256-{digest}"
    run_dir = results_dir / "runs" / run_id
    run_dir.mkdir(parents=True, exist_ok=True)
    archived = run_dir / "record.json"
    if not archived.exists():
        archived.write_bytes(raw)

    record = json.loads(raw)
    manifest = record.get("manifest")
    if isinstance(manifest, dict):
        manifest = {k: v for k, v in manifest.items() if not k.startswith("raw_")}
    results = record.get("results", [])
    context = {
        "suite": record.get("suite"),
        "scale": record.get("scale"),
        "manifest": manifest,
        "settings": record.get("settings"),
        "durability_classes": sorted(
            {row["durability"] for row in results if isinstance(row, dict) and row.get("durability")}
        ),
    }
    entry = {
        "run_id": run_id,
        "path": f"runs/{run_id}/record.json",
        "sha256": digest,
        "format": f"bench-record-{record['record']}",
        "context": context,
    }
    catalog_path = results_dir / "RUNS.json"
    catalog = json.loads(catalog_path.read_text()) if catalog_path.exists() else {"catalog_version": 1, "sources": []}
    if not any(s.get("run_id") == run_id for s in catalog["sources"]):
        catalog["sources"].append(entry)
    catalog_path.write_text(json.dumps(catalog, indent=2) + "\n")
    return archived


def _prepare_run_stage(results_dir: Path, engines: list[str], *, workdir: Path | None = None) -> Path:
    """Create a fresh, unique per-invocation staging directory and copy only selected engines' load metrics."""
    stage_root = results_dir / ".stages"
    assert_no_symlink_components(workdir if workdir is not None else results_dir.parent, stage_root)
    stage_root.mkdir(parents=True, exist_ok=True)
    stage_dir = Path(tempfile.mkdtemp(prefix="run-", dir=str(stage_root)))

    selected_load = {ENGINE_LOAD_DISPLAY[e] for e in engines if e in ENGINE_LOAD_DISPLAY}
    load_json = results_dir / "load.json"
    if load_json.exists():
        j = json.loads(load_json.read_text())
        filtered = [r for r in j.get("results", []) if r.get("command") in selected_load]
        if filtered:
            (stage_dir / "load.json").write_text(json.dumps({"results": filtered}, indent=1))
    details_json = results_dir / "load-details.json"
    if details_json.exists():
        d = json.loads(details_json.read_text())
        filtered_d = {k: v for k, v in d.items() if k in selected_load}
        if filtered_d:
            (stage_dir / "load-details.json").write_text(json.dumps(filtered_d, indent=1))
    return stage_dir


def run_benchmark_suite(spec: SuiteRunSpec, args: argparse.Namespace, workdir: Path) -> Path | None:
    engines = parse_engines(args.engines)
    results_dir = workdir / "results"
    logs_dir = workdir / "logs"

    selected_filter = {tok for tok in re.split(r"[,\s]+", args.queries.strip()) if tok} if args.queries else None
    queries = [(n, p) for n, p in spec.queries if not selected_filter or n in selected_filter]
    if args.max_queries and args.max_queries > 0:
        queries = queries[: args.max_queries]

    if args.dry_run:
        log(f"[dry-run] suite={spec.suite} scale={spec.scale} engines={','.join(engines)}")
        log(f"[dry-run] workdir={workdir}")
        log(f"[dry-run] data_files ({len(spec.data_files)}): {[str(p) for p in spec.data_files[:4]]}")
        log(f"[dry-run] queries ({len(queries)}): {[n for n, _ in queries[:10]]}{' ...' if len(queries) > 10 else ''}")
        load_engines(
            spec, engines, {}, workdir, results_dir, logs_dir,
            qlever_index_mem=args.qlever_index_mem, reload_index=args.reload,
            load_timeout=args.load_timeout, dry_run=True,
        )
        log(f"[dry-run] answer verification: scripts/bench-answers.py -> {results_dir / 'answers.json'}")
        log(f"[dry-run] timing: hyperfine --shell=sh --warmup {args.warmup} --runs {args.runs} (cold={args.cold})")
        log(f"[dry-run] immutable record: {results_dir / 'record.json'} + {results_dir / 'RUNS.json'}")
        if args.clean_after:
            log("[dry-run] --clean-after active: downloads, data, and indexes would be removed after record validation")
        return None

    if not queries:
        die("no queries selected to run")
    results_dir.mkdir(parents=True, exist_ok=True)
    logs_dir.mkdir(parents=True, exist_ok=True)

    hyperfine = shutil.which("hyperfine")
    if not args.answers_only and not hyperfine:
        die("hyperfine is not on PATH (run `mise install` or pass --answers-only)")

    tools = resolve_engine_tools(engines, args.sparkles, workdir)

    # 1. Load each engine (updates per-engine load cache in results_dir)
    load_engines(
        spec, engines, tools, workdir, results_dir, logs_dir,
        qlever_index_mem=args.qlever_index_mem, reload_index=args.reload,
        load_timeout=args.load_timeout, dry_run=False,
    )

    # 2. Isolate per-run answers, timings, rss, and cold outputs in a fresh unique staging directory
    run_stage = _prepare_run_stage(results_dir, engines, workdir=workdir)
    try:
        return _execute_staged_benchmark(spec, args, workdir, results_dir, logs_dir, engines, queries, tools, hyperfine, run_stage)
    finally:
        if run_stage.exists():
            safe_remove_path(results_dir, run_stage, allow_results=True, dry_run=False)


def _execute_staged_benchmark(
    spec: SuiteRunSpec,
    args: argparse.Namespace,
    workdir: Path,
    results_dir: Path,
    logs_dir: Path,
    engines: list[str],
    queries: list[tuple[str, Path]],
    tools: dict[str, dict[str, str]],
    hyperfine: str | None,
    run_stage: Path,
) -> Path:
    manifest_path = run_stage / "manifest.json"
    man_cmd = [
        sys.executable,
        str(ROOT / "scripts" / "bench-record.py"),
        "manifest",
        "--out",
        str(manifest_path),
        "--suite",
        spec.suite,
        "--workdir",
        str(workdir),
        "--sparkles",
        tools["sparkles"]["bin"] if "sparkles" in tools else args.sparkles,
    ]
    if args.server_mem_max:
        man_cmd += ["--memory-limit", args.server_mem_max]
    if args.client_cpu:
        man_cmd += ["--client-cpu", args.client_cpu]
    if hyperfine:
        man_cmd += ["--hyperfine", hyperfine]
    for e in engines:
        if e == "sparkles":
            continue
        b = tools.get(e, {}).get("server") or tools.get(e, {}).get("bin") or ""
        man_cmd += ["--engine", f"{e}={b}"]
    for df in spec.data_files:
        if df.exists():
            man_cmd += ["--data-path", f"{df}|{spec.data_license}|{spec.data_params}"]
    for note in spec.license_notes:
        man_cmd += ["--license-note", note]
    subprocess.run(man_cmd, check=True)

    # 3. Execute per engine, isolated one at a time
    answers_path = run_stage / "answers.json"
    rss_path = run_stage / "rss.json"
    c_prefix = client_prefix(args.client_cpu)
    env_ans = os.environ.copy()
    env_ans["MAX_TIME"] = str(args.timeout)

    merged_sparkles_args = _merge_sparkles_args(spec.sparkles_serve_args, args.sparkles_args)

    for idx, engine in enumerate(engines):
        label = ENGINE_DISPLAY[engine]
        port = pick_port(args.port_base + idx * 10)

        def _start_srv(srv_port: int, *, append_log: bool = False) -> EngineServer:
            return start_engine_server(
                engine, spec.dataset_name, workdir, logs_dir, tools,
                port=srv_port, timeout_s=args.timeout, query_mem_gb=args.query_mem_gb,
                jena_heap=args.jena_heap, server_mem_max=args.server_mem_max,
                sparkles_args=merged_sparkles_args, virtuoso_endpoint=args.virtuoso_endpoint,
                append_log=append_log,
            )

        # Optional cold run (evict + restart per query)
        if args.cold and not args.answers_only and engine != "virtuoso":
            store_dir = workdir / ENGINE_STORE_DIR[engine]
            for qname, qpath in queries:
                evict_page_cache(store_dir)
                srv = _start_srv(port)
                try:
                    accept = query_accept_header(qpath)
                    proc = subprocess.run(
                        [
                            *c_prefix, "curl", "-sf", "--max-time", str(args.timeout),
                            "-o", "/dev/null", "-w", "%{time_total}",
                            "-H", f"Accept: {accept}",
                            "--data-urlencode", f"query@{qpath}",
                            srv.endpoint_url,
                        ],
                        capture_output=True, text=True,
                    )
                    val: float | str = float(proc.stdout.strip()) if proc.returncode == 0 else "error"
                    log(f"cold {engine} {qname}: {val}")
                    _record_cold(run_stage, label, qname, val)
                finally:
                    srv.stop()

        # Answer check (isolated single server)
        srv = _start_srv(port)
        try:
            last_failed = False
            for qname, qpath in queries:
                srv = ensure_engine_server_alive(
                    srv,
                    check_ready=last_failed,
                    restart_fn=lambda: _start_srv(pick_port(port), append_log=True),
                )
                ans_cmd = [
                    *c_prefix, sys.executable, str(ROOT / "scripts" / "bench-answers.py"),
                    srv.endpoint_url, str(qpath), str(answers_path), qname, label,
                ]
                if qname in spec.count_only:
                    ans_cmd.append("--count-only")
                if qname in spec.no_check:
                    ans_cmd.append("--no-check")
                res = subprocess.run(ans_cmd, capture_output=True, text=True, env=env_ans)
                out_line = res.stdout.strip() or "error"
                log(f"answer {engine} {qname}: {out_line}")
                last_failed = res.returncode != 0 or out_line.startswith("error")

            if not args.answers_only:
                for qname, qpath in queries:
                    srv = ensure_engine_server_alive(
                        srv,
                        check_ready=last_failed,
                        restart_fn=lambda: _start_srv(pick_port(port), append_log=True),
                    )
                    prepare_cmd = (
                        f"curl -sf --max-time 30 -o /dev/null {shlex.quote(srv.endpoint_url + '?cmd=clear-cache&access-token=bench')}"
                        if engine == "qlever"
                        else "true"
                    )
                    accept = query_accept_header(qpath)
                    qcmd = _curl_query_cmd(srv.endpoint_url, qpath, args.timeout, accept)
                    t0 = time.monotonic()
                    probe = subprocess.run([*c_prefix, "sh", "-c", qcmd])
                    elapsed = time.monotonic() - t0
                    new_json = run_stage / f"{qname}.new.json"
                    if probe.returncode != 0:
                        log(f"{engine}: {qname} failed probe (exit {probe.returncode}); recording without timing")
                        _record_failed_hyperfine(new_json, label, elapsed, probe.returncode)
                        last_failed = True
                    else:
                        hf_json = run_stage / f"{qname}.{engine}.hf.json"
                        hf_cmd = [
                            *c_prefix, hyperfine, "--shell=sh",
                            "--warmup", str(args.warmup),
                            "--runs", str(args.runs),
                            "--style", "basic",
                            "--ignore-failure",
                            "--prepare", prepare_cmd,
                            "--command-name", label,
                            qcmd,
                            "--export-json", str(hf_json),
                        ]
                        rc = subprocess.run(hf_cmd).returncode
                        if rc == 0 and hf_json.exists():
                            last_failed = hyperfine_json_has_failures(hf_json)
                            subprocess.run(
                                [sys.executable, str(ROOT / "scripts" / "bench_hyperfine.py"), "merge", str(hf_json), str(new_json)],
                                check=True,
                            )
                            hf_json.unlink(missing_ok=True)
                        else:
                            _record_failed_hyperfine(new_json, label, 0.0, rc or 1, timed=True)
                            last_failed = True
                    subprocess.run(
                        [sys.executable, str(ROOT / "scripts" / "bench_hyperfine.py"), "merge", str(new_json), str(run_stage / f"{qname}.json")],
                        check=True,
                    )
                    new_json.unlink(missing_ok=True)

                time.sleep(2)
                rss_mib = srv.rss_mib()
                rss_d = json.loads(rss_path.read_text()) if rss_path.exists() else {}
                rss_d[label] = rss_mib if rss_mib is not None else "?"
                rss_path.write_text(json.dumps(rss_d, indent=1))
        finally:
            srv.stop()

    # 4. Finish manifest, build Record v3 from isolated stage, validate, and archive immutable copy
    subprocess.run([sys.executable, str(ROOT / "scripts" / "bench-record.py"), "finish", str(manifest_path)], check=True)
    staged_record_path = run_stage / "record.json"
    record_path = results_dir / "record.json"
    qnames = [n for n, _ in queries]
    subprocess.run(
        [
            sys.executable, str(ROOT / "scripts" / "bench-record.py"), "build",
            "--suite", spec.suite,
            "--scale", spec.scale,
            "--results", str(run_stage),
            "--manifest", str(manifest_path),
            "--out", str(staged_record_path),
            "--warmup", str(args.warmup),
            "--runs", str(args.runs),
            "--max-time", str(args.timeout),
            "--queries", *qnames,
        ],
        check=True,
    )
    subprocess.run([sys.executable, str(ROOT / "scripts" / "bench-record.py"), "validate", str(staged_record_path)], check=True)
    archived = write_immutable_catalog_entry(results_dir, staged_record_path)
    tmp_record = results_dir / f".record.{os.getpid()}.{time.time_ns()}.tmp"
    shutil.copy2(staged_record_path, tmp_record)
    os.replace(tmp_record, record_path)
    subprocess.run([sys.executable, str(ROOT / "scripts" / "bench-summary.py"), str(run_stage), *qnames], check=False)
    for name in ("manifest.json", "answers.json", "rss.json", "cold.json", "summary.md"):
        src = run_stage / name
        dst = results_dir / name
        if src.exists():
            shutil.copy2(src, dst)
        elif dst.exists():
            dst.unlink()
    log(f"immutable record verified: {archived}")
    return record_path


def has_archived_record(results_dir: Path, *, expected_sha256: str | None = None) -> bool:
    """Return True iff results_dir/RUNS.json references a valid archived record.json (matching expected_sha256 if given)."""
    runs_path = results_dir / "RUNS.json"
    if not runs_path.exists():
        return False
    try:
        cat = json.loads(runs_path.read_text())
    except (OSError, json.JSONDecodeError):
        return False
    sources = cat.get("sources")
    if not isinstance(sources, list) or not sources:
        return False
    for entry in sources:
        if not isinstance(entry, dict) or not entry.get("path") or not entry.get("sha256"):
            continue
        if expected_sha256 is not None and entry["sha256"] != expected_sha256:
            continue
        archived = results_dir / entry["path"]
        if archived.is_file():
            got = sha256_file(archived)
            if got == entry["sha256"] and entry.get("run_id") == f"sha256-{got}":
                return True
    return False


def _check_record_answer_agreement(rec: dict[str, Any]) -> list[str]:
    """Check record.json rows for answer disagreements, including 2-engine mismatches where agrees is null."""
    errors: list[str] = []
    by_query: dict[tuple[str, str], dict[str, dict[str, Any]]] = {}
    for r in rec.get("results", []):
        if not isinstance(r, dict):
            continue
        q = str(r.get("query", ""))
        mode = str(r.get("mode", ""))
        eng = str(r.get("engine", ""))
        status = r.get("status")
        ans = r.get("answer")
        if status in ("answer-disagreement", "wrong-answer"):
            errors.append(f"answer {status} on query {q} ({eng})")
        if isinstance(ans, dict):
            if ans.get("agrees") is False:
                errors.append(f"answer agrees=false on query {q} ({eng})")
            by_query.setdefault((q, mode), {})[eng] = ans

    for (q, mode), eng_map in sorted(by_query.items()):
        if len(eng_map) < 2:
            continue
        hashes = {a.get("hash") for a in eng_map.values() if a.get("hash") is not None}
        rows = {a.get("rows") for a in eng_map.values() if a.get("rows") is not None}
        if len(hashes) > 1 or len(rows) > 1:
            detail = ", ".join(
                f"{e}:rows={a.get('rows')}/hash={str(a.get('hash'))[:12]}" for e, a in sorted(eng_map.items())
            )
            errors.append(f"answer fingerprint mismatch on query {q} ({mode}): {detail}")
    return errors


def verify_workdir(workdir: Path, dry_run: bool = False) -> None:
    if dry_run:
        log(f"[dry-run] verify checksums.sha256, results/record.json (bench-record.py validate), and results/RUNS.json in {workdir}")
        return
    errors: list[str] = []
    if (workdir / "checksums.sha256").exists():
        n, errs = verify_checksums(workdir, allow_missing_cleaned=True)
        log(f"checksums verified: {n} present file(s)")
        errors.extend(errs)
    record_path = workdir / "results" / "record.json"
    if not record_path.exists():
        errors.append(f"missing {record_path}")
    else:
        proc = subprocess.run(
            [sys.executable, str(ROOT / "scripts" / "bench-record.py"), "validate", str(record_path)],
            capture_output=True, text=True,
        )
        if proc.returncode != 0:
            errors.append(f"record validation failed: {proc.stderr.strip() or proc.stdout.strip()}")
        else:
            rec = json.loads(record_path.read_text())
            total = len(rec.get("results", []))
            ok = sum(1 for r in rec.get("results", []) if r.get("status") == "ok")
            ans_errs = _check_record_answer_agreement(rec)
            errors.extend(ans_errs)
            log(f"record.json valid (Record v{rec.get('record')}): {ok}/{total} ok, {len(ans_errs)} answer error(s)")

    runs_path = workdir / "results" / "RUNS.json"
    if not runs_path.exists():
        errors.append(f"missing {runs_path}")
    else:
        cat = json.loads(runs_path.read_text())
        sources = cat.get("sources", [])
        if not sources:
            errors.append(f"RUNS.json has no archived runs: {runs_path}")
        for entry in sources:
            archived = workdir / "results" / entry["path"]
            if not archived.exists():
                errors.append(f"RUNS.json references missing {entry['path']}")
            else:
                got = sha256_file(archived)
                if got != entry["sha256"] or entry["run_id"] != f"sha256-{got}":
                    errors.append(f"RUNS.json hash mismatch on {entry['path']}")
        log(f"RUNS.json valid ({len(sources)} archived run(s))")

    if errors:
        for e in errors:
            log(f"FAIL: {e}")
        raise SystemExit(1)
    log("verify: PASS")


def finalize_workdir(
    workdir: Path,
    *,
    verify: bool,
    clean_after: bool,
    dry_run: bool = False,
    clean_fn: Callable[[], None] | None = None,
) -> None:
    """Run verify_workdir (when requested) and ensure --clean-after cleanup runs even on verify failure."""
    try:
        if verify:
            verify_workdir(workdir, dry_run=dry_run)
    finally:
        if clean_after:
            if clean_fn is not None:
                clean_fn()
            else:
                clean_workdir(workdir, scope="all", purge_results=False, dry_run=dry_run)


def assert_no_symlink_in_path(path: Path) -> None:
    """Refuse if path or any ancestor component is a symlink (checked before resolve())."""
    expanded = path.expanduser()
    cur = Path(expanded.anchor) if expanded.is_absolute() else Path.cwd()
    parts = expanded.parts[1:] if expanded.is_absolute() else expanded.parts
    if cur.is_symlink():
        die(f"refusing symlinked staging path component: {cur}")
    for part in parts:
        if part in ("", "."):
            continue
        if part == "..":
            cur = cur.parent
            continue
        cur = cur / part
        if cur.is_symlink():
            die(f"refusing symlinked staging path component: {cur}")


def assert_no_symlink_components(base_dir: Path, target: Path) -> None:
    """Refuse if base_dir or any component from base_dir to target is a symlink or escapes base_dir."""
    assert_no_symlink_in_path(base_dir)
    try:
        rel = target.relative_to(base_dir)
    except ValueError:
        die(f"refusing to delete path outside staging directory {base_dir}: {target}")
        raise AssertionError
    if not rel.parts or ".." in rel.parts:
        die(f"refusing to delete staging root or parent traversal: {target}")
    cur = base_dir
    for part in rel.parts:
        cur = cur / part
        if cur.is_symlink():
            die(f"refusing to delete or traverse symlink during cleanup: {cur}")
    base_real = base_dir.resolve(strict=False)
    resolved = target.resolve(strict=False)
    if resolved == base_real or not resolved.is_relative_to(base_real):
        die(f"refusing to delete path escaping staging directory {base_real}: {target} -> {resolved}")


def safe_remove_path(base_dir: Path, target: Path, *, allow_results: bool = False, dry_run: bool = False) -> int:
    """Safely remove target strictly inside base_dir, rejecting symlinks and protecting results/."""
    assert_no_symlink_components(base_dir, target)
    base_real = base_dir.resolve(strict=False)
    resolved = target.resolve(strict=False)
    results_real = (base_real / "results").resolve(strict=False)
    if not allow_results and (resolved == results_real or resolved.is_relative_to(results_real)):
        die(f"refusing to delete protected results path: {target}")
    if not target.exists():
        return 0
    if dry_run:
        log(f"[dry-run] would remove {target}")
        return 0
    if target.is_dir():
        reclaimed = dir_size_bytes(target)[0]
        shutil.rmtree(target)
    else:
        reclaimed = target.stat().st_size
        target.unlink()
    log(f"removed {target}")
    return reclaimed


def clean_workdir(workdir: Path, scope: str = "all", purge_results: bool = False, dry_run: bool = False) -> None:
    assert_no_symlink_in_path(workdir)
    targets: list[Path] = []
    if scope in ("intermediates", "all"):
        targets += [workdir / "tmp", workdir / "jena-tmp", workdir / "jena-input", workdir / "sparkles-server"]
    if scope in ("indexes", "all"):
        for d in ENGINE_STORE_DIR.values():
            targets.append(workdir / d)
        for e in SUPPORTED_ENGINES:
            targets.append(workdir / f"{e}.loaded")
    if scope in ("data", "all"):
        targets += [workdir / "download", workdir / "data", workdir / "raw"]
    if purge_results:
        targets.append(workdir / "results")

    reclaimed = 0
    for target in targets:
        if not target.exists() and not target.is_symlink():
            continue
        reclaimed += safe_remove_path(workdir, target, allow_results=purge_results, dry_run=dry_run)
    if not dry_run:
        log(f"clean ({scope}): reclaimed {reclaimed / (1 << 20):.1f} MiB (immutable results/ preserved={not purge_results})")
