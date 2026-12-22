#!/usr/bin/env python3
"""Shared utilities for the 1B-10B+ scale stress-test benchmark harnesses.

Pure Python 3.10+ standard library. Provides:
- Host, CPU, RAM, and filesystem (NVMe) probing.
- systemd-run --user --scope MemoryMax= cap wrapping with cgroup v2 oom_kill checking.
- Background /proc/<pid>/status (VmHWM / VmRSS) and directory disk-usage sampler.
- Deterministic streaming RNG helpers (SplitMix64 + seeded random.Random).
- Managed process-group lifecycle with OOM / timeout / error classification.
- Streaming HTTP/1.1 SPARQL client (keep-alive, TSV/JSON, retry/503 accounting).
- Immutable run directory writer: manifest.txt, record.json, and raw logs/.
- Canonical answer-digest computation and cross-comparator verification.
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import http.client
import json
import math
import os
import platform
import random
import re
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import urllib.request
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any, Callable, Iterable, Iterator, Sequence

SCHEMA_VERSION = "sparkles-bench-scale-v1"
REPO_ROOT = Path(__file__).resolve().parents[2]
SCALE_CHOICES = ("smoke", "100m", "1b", "10b")
HONEST_SCALE_CHOICES = ("smoke", "10m", "100m", "1b")
GRAPHDB_EDITIONS = ("free", "standard", "enterprise")
GRAPHDB_FREE_SKIP_REASON = "free_edition_2_query_cap"
STATUS_OK = "ok"
STATUS_OOM = "oom"
STATUS_TIMEOUT = "timeout"
STATUS_UNAVAILABLE = "unavailable"
STATUS_ERROR = "error"
STATUS_SKIPPED = "skipped"
STATUS_DRY_RUN = "dry_run"

DEFAULT_MEMORY_CAP_GB = 28
DEFAULT_PORT_BASE = 29100


# --------------------------------------------------------------------------- logging


def log(msg: str) -> None:
    stamp = datetime.datetime.now(datetime.timezone.utc).strftime("%H:%M:%S")
    print(f"[{stamp}] {msg}", file=sys.stderr, flush=True)


def utc_now_iso() -> str:
    return datetime.datetime.now(datetime.timezone.utc).isoformat()


# --------------------------------------------------------------------------- deterministic RNG


class SplitMix64:
    """Fast deterministic 64-bit PRNG for streaming synthetic datasets."""

    __slots__ = ("_state",)

    _MASK = (1 << 64) - 1

    def __init__(self, seed: int) -> None:
        self._state = seed & self._MASK

    def next_u64(self) -> int:
        z = (self._state + 0x9E3779B97F4A7C15) & self._MASK
        self._state = z
        z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & self._MASK
        z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & self._MASK
        return (z ^ (z >> 31)) & self._MASK

    def next_int(self, bound: int) -> int:
        if bound <= 1:
            return 0
        return self.next_u64() % bound

    def next_float(self) -> float:
        return (self.next_u64() >> 11) * (1.0 / (1 << 53))

    def next_gaussian(self) -> float:
        u1 = max(self.next_float(), 1e-12)
        u2 = self.next_float()
        return math.sqrt(-2.0 * math.log(u1)) * math.cos(2.0 * math.pi * u2)


def make_rng(seed: int, stream_tag: str = "") -> random.Random:
    if not stream_tag:
        return random.Random(seed)
    h = hashlib.sha256(f"{seed}:{stream_tag}".encode("utf-8")).digest()
    return random.Random(int.from_bytes(h[:8], "big"))


# --------------------------------------------------------------------------- host / hardware probe


def _read_first_line(path: Path) -> str:
    try:
        return path.read_text(encoding="utf-8", errors="replace").splitlines()[0].strip()
    except (OSError, IndexError):
        return ""


def _parse_meminfo() -> dict[str, int]:
    info: dict[str, int] = {}
    p = Path("/proc/meminfo")
    if not p.is_file():
        return info
    try:
        for line in p.read_text(encoding="utf-8", errors="replace").splitlines():
            parts = line.split()
            if len(parts) >= 2 and parts[1].isdigit():
                info[parts[0].rstrip(":")] = int(parts[1]) * 1024
    except OSError:
        pass
    return info


def _cpu_model() -> str:
    p = Path("/proc/cpuinfo")
    if p.is_file():
        try:
            for line in p.read_text(encoding="utf-8", errors="replace").splitlines():
                if line.startswith("model name"):
                    return line.split(":", 1)[1].strip()
        except OSError:
            pass
    return platform.processor() or platform.machine() or "unknown"


def _disk_probe(path: Path) -> dict[str, Any]:
    target = path
    while not target.exists() and target != target.parent:
        target = target.parent
    result: dict[str, Any] = {"path": str(target)}
    try:
        st = os.statvfs(target)
        result["total_bytes"] = st.f_blocks * st.f_frsize
        result["free_bytes"] = st.f_bavail * st.f_frsize
        result["total_gib"] = round(result["total_bytes"] / (1 << 30), 2)
        result["free_gib"] = round(result["free_bytes"] / (1 << 30), 2)
    except OSError as exc:
        result["error"] = str(exc)

    # Best-effort device/NVMe identification via /proc/mounts and /sys/block
    try:
        best_mount = ""
        best_dev = ""
        best_fstype = ""
        resolved = str(target.resolve())
        for line in Path("/proc/mounts").read_text(encoding="utf-8", errors="replace").splitlines():
            parts = line.split()
            if len(parts) < 3:
                continue
            dev, mnt, fstype = parts[0], parts[1], parts[2]
            if resolved.startswith(mnt) and len(mnt) >= len(best_mount):
                best_mount = mnt
                best_dev = dev
                best_fstype = fstype
        if best_dev:
            result["device"] = best_dev
            result["mount"] = best_mount
            result["fstype"] = best_fstype
            base = Path(best_dev).name
            m = re.match(r"(nvme\d+n\d+|[a-z]+)", base)
            if m:
                blk = Path("/sys/block") / m.group(1)
                if blk.exists():
                    rot = _read_first_line(blk / "queue" / "rotational")
                    model = _read_first_line(blk / "device" / "model")
                    result["rotational"] = rot == "1" if rot in ("0", "1") else None
                    result["is_nvme"] = m.group(1).startswith("nvme")
                    if model:
                        result["device_model"] = model
    except OSError:
        pass
    return result


def git_commit_sha(repo_root: Path = REPO_ROOT) -> str:
    try:
        out = subprocess.run(
            ["git", "-C", str(repo_root), "rev-parse", "HEAD"],
            capture_output=True,
            text=True,
            timeout=5,
        )
        if out.returncode == 0:
            return out.stdout.strip()
    except (OSError, subprocess.SubprocessError):
        pass
    return "unknown"


def git_is_dirty(repo_root: Path = REPO_ROOT) -> bool | None:
    try:
        out = subprocess.run(
            ["git", "-C", str(repo_root), "status", "--porcelain"],
            capture_output=True,
            text=True,
            timeout=5,
        )
        if out.returncode == 0:
            return bool(out.stdout.strip())
    except (OSError, subprocess.SubprocessError):
        pass
    return None


def probe_host(target_dir: Path | None = None) -> dict[str, Any]:
    mem = _parse_meminfo()
    disk_path = target_dir if target_dir is not None else Path.cwd()
    return {
        "hostname": socket.gethostname(),
        "os": platform.system(),
        "kernel": platform.release(),
        "arch": platform.machine(),
        "python": platform.python_version(),
        "cpu_model": _cpu_model(),
        "cpu_logical": os.cpu_count() or 0,
        "ram_total_bytes": mem.get("MemTotal"),
        "ram_available_bytes": mem.get("MemAvailable"),
        "ram_total_gib": round(mem["MemTotal"] / (1 << 30), 2) if "MemTotal" in mem else None,
        "swap_total_bytes": mem.get("SwapTotal"),
        "disk": _disk_probe(disk_path),
        "systemd_run": shutil.which("systemd-run") is not None,
    }


# --------------------------------------------------------------------------- file hashing & binary staging


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def binary_info(path_str: str | None) -> dict[str, Any]:
    if not path_str:
        return {"path": None, "exists": False, "sha256": None}
    p = Path(path_str)
    if not p.is_file():
        resolved = shutil.which(path_str)
        if not resolved:
            return {"path": path_str, "exists": False, "sha256": None}
        p = Path(resolved)
    st = p.stat()
    return {
        "path": str(p.resolve()),
        "exists": True,
        "size_bytes": st.st_size,
        "sha256": sha256_file(p),
    }


def stage_binary(binary_path: str, out_dir: Path) -> str:
    """Copy a binary located under REPO_ROOT/target so Boxington GC cannot delete it mid-run."""
    p = Path(binary_path)
    if not p.is_file():
        return binary_path
    real = p.resolve()
    target = REPO_ROOT / "target"
    try:
        in_target = target.exists() and real.is_relative_to(target.resolve())
    except OSError:
        in_target = False
    if not in_target:
        return str(real)
    digest = sha256_file(real)[:16]
    dest = out_dir / ".staged-bin" / digest / p.name
    if not dest.exists():
        dest.parent.mkdir(parents=True, exist_ok=True)
        tmp = dest.with_suffix(".tmp")
        shutil.copy2(real, tmp)
        tmp.replace(dest)
    return str(dest)


def dir_bytes(path: Path) -> int:
    if not path.exists():
        return 0
    if path.is_file():
        try:
            return path.stat().st_size
        except OSError:
            return 0
    total = 0
    stack = [path]
    while stack:
        cur = stack.pop()
        try:
            with os.scandir(cur) as it:
                for entry in it:
                    try:
                        if entry.is_symlink():
                            continue
                        if entry.is_file(follow_symlinks=False):
                            total += entry.stat(follow_symlinks=False).st_size
                        elif entry.is_dir(follow_symlinks=False):
                            stack.append(Path(entry.path))
                    except OSError:
                        continue
        except OSError:
            continue
    return total


# --------------------------------------------------------------------------- process-group registry & signals

_ACTIVE_PGIDS_LOCK = threading.Lock()
_ACTIVE_PGIDS: set[int] = set()
_SIGNAL_HANDLERS_INSTALLED = False


def _register_pgid(pgid: int) -> None:
    with _ACTIVE_PGIDS_LOCK:
        _ACTIVE_PGIDS.add(pgid)


def _unregister_pgid(pgid: int) -> None:
    with _ACTIVE_PGIDS_LOCK:
        _ACTIVE_PGIDS.discard(pgid)


def cleanup_all_process_groups(timeout_s: float = 10.0) -> None:
    with _ACTIVE_PGIDS_LOCK:
        pgids = list(_ACTIVE_PGIDS)
    for pgid in pgids:
        try:
            os.killpg(pgid, signal.SIGTERM)
        except OSError:
            _unregister_pgid(pgid)
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        alive = []
        for pgid in pgids:
            try:
                os.killpg(pgid, 0)
                alive.append(pgid)
            except ProcessLookupError:
                _unregister_pgid(pgid)
            except PermissionError:
                alive.append(pgid)
        if not alive:
            return
        pgids = alive
        time.sleep(0.1)
    for pgid in pgids:
        try:
            os.killpg(pgid, signal.SIGKILL)
        except OSError:
            pass
        _unregister_pgid(pgid)


def install_signal_handlers() -> None:
    global _SIGNAL_HANDLERS_INSTALLED
    if _SIGNAL_HANDLERS_INSTALLED or threading.current_thread() is not threading.main_thread():
        return

    def _handle(signum: int, _frame: Any) -> None:
        log(f"received signal {signum}; terminating owned process groups")
        cleanup_all_process_groups(timeout_s=8.0)
        raise SystemExit(128 + signum)

    signal.signal(signal.SIGINT, _handle)
    signal.signal(signal.SIGTERM, _handle)
    _SIGNAL_HANDLERS_INSTALLED = True


# --------------------------------------------------------------------------- systemd-run memory cap


def check_systemd_scope_available() -> bool:
    if shutil.which("systemd-run") is None:
        return False
    try:
        res = subprocess.run(
            ["systemd-run", "--user", "--scope", "--quiet", "--", "true"],
            capture_output=True,
            text=True,
            timeout=5,
        )
        return res.returncode == 0
    except (OSError, subprocess.SubprocessError):
        return False


def enforce_memory_cap_policy(args: argparse.Namespace) -> bool:
    """Validate memory cap requirements before launching workloads.

    Returns True if systemd-run cgroup enforcement should be used, False if
    explicitly disabled via --no-systemd or permitted via --allow-uncapped.
    Exits with code 2 when a positive cap is requested without systemd-run.
    """
    if getattr(args, "no_systemd", False) or getattr(args, "memory_cap_gb", 0) <= 0:
        return False
    if check_systemd_scope_available():
        return True
    if getattr(args, "allow_uncapped", False):
        log(
            f"warning: systemd-run user scope unavailable; continuing uncapped due to --allow-uncapped "
            f"(requested {args.memory_cap_gb} GiB cap is NOT enforced)"
        )
        return False
    raise SystemExit(
        f"error: --memory-cap-gb {args.memory_cap_gb} requires a working systemd-run --user --scope; "
        "fix systemd user access or pass --allow-uncapped (or --no-systemd) explicitly"
    )


def wrap_memory_cap(
    cmd: Sequence[str],
    memory_cap_gb: int,
    *,
    unit_name: str | None = None,
    use_systemd: bool = True,
    allow_uncapped: bool = False,
) -> tuple[list[str], bool]:
    """Wrap command in a transient systemd user scope with MemoryMax and MemorySwapMax=0."""
    if not use_systemd or memory_cap_gb <= 0:
        return list(cmd), False
    if not check_systemd_scope_available():
        if allow_uncapped:
            return list(cmd), False
        raise RuntimeError(
            f"systemd-run --user --scope unavailable for requested MemoryMax={memory_cap_gb}G "
            "(pass --allow-uncapped to run without cgroup memory enforcement)"
        )
    cap_cmd = [
        "systemd-run",
        "--user",
        "--scope",
        "--quiet",
    ]
    if unit_name:
        safe = re.sub(r"[^A-Za-z0-9._-]+", "-", unit_name)[:64]
        cap_cmd += [f"--unit={safe}"]
    cap_cmd += [
        "-p",
        f"MemoryMax={memory_cap_gb}G",
        "-p",
        "MemorySwapMax=0",
        "--",
    ]
    cap_cmd.extend(cmd)
    return cap_cmd, True


# --------------------------------------------------------------------------- /proc sampler


def read_proc_rss_kib(pid: int) -> tuple[int, int]:
    """Return (VmRSS KiB, VmHWM KiB) for pid, or (0, 0) if unavailable."""
    rss = 0
    hwm = 0
    try:
        for line in Path(f"/proc/{pid}/status").read_text(encoding="utf-8", errors="replace").splitlines():
            if line.startswith("VmRSS:"):
                parts = line.split()
                if len(parts) >= 2 and parts[1].isdigit():
                    rss = int(parts[1])
            elif line.startswith("VmHWM:"):
                parts = line.split()
                if len(parts) >= 2 and parts[1].isdigit():
                    hwm = int(parts[1])
    except OSError:
        pass
    return rss, hwm


def _child_pids(root_pid: int) -> list[int]:
    pids = [root_pid]
    seen = {root_pid}
    queue = [root_pid]
    while queue:
        cur = queue.pop()
        children_file = Path(f"/proc/{cur}/task/{cur}/children")
        try:
            text = children_file.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        for tok in text.split():
            if tok.isdigit():
                cpid = int(tok)
                if cpid not in seen:
                    seen.add(cpid)
                    pids.append(cpid)
                    queue.append(cpid)
    return pids


def read_cgroup_oom_kills(pid: int) -> int | None:
    try:
        cg_line = ""
        for line in Path(f"/proc/{pid}/cgroup").read_text(encoding="utf-8", errors="replace").splitlines():
            if line.startswith("0::"):
                cg_line = line[3:].strip()
                break
        if not cg_line:
            return None
        ev_file = Path("/sys/fs/cgroup") / cg_line.lstrip("/") / "memory.events"
        if not ev_file.is_file():
            return None
        for line in ev_file.read_text(encoding="utf-8", errors="replace").splitlines():
            parts = line.split()
            if len(parts) == 2 and parts[0] == "oom_kill" and parts[1].isdigit():
                return int(parts[1])
    except OSError:
        return None
    return None


@dataclass
class ResourceSample:
    elapsed_s: float
    rss_bytes: int
    hwm_bytes: int
    disk_bytes: int


class ResourceSampler:
    """Background daemon thread sampling RSS/VmHWM across a process tree and directory size."""

    def __init__(
        self,
        pid: int | None = None,
        disk_paths: Sequence[Path] = (),
        interval_s: float = 0.5,
        disk_every_n: int = 10,
    ) -> None:
        self._pid = pid
        self._disk_paths = list(disk_paths)
        self._interval_s = max(0.05, interval_s)
        self._disk_every_n = max(1, disk_every_n)
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self._t0 = 0.0
        self.peak_rss_bytes = 0
        self.peak_hwm_bytes = 0
        self.last_rss_bytes = 0
        self.peak_disk_bytes = 0
        self.last_disk_bytes = 0
        self.oom_kills_seen = 0
        self.initial_oom_kills: int | None = None
        self.samples: list[ResourceSample] = []

    def set_pid(self, pid: int) -> None:
        self._pid = pid
        self.initial_oom_kills = read_cgroup_oom_kills(pid)

    def start(self) -> "ResourceSampler":
        self._t0 = time.monotonic()
        if self._pid is not None:
            self.initial_oom_kills = read_cgroup_oom_kills(self._pid)
        self._thread = threading.Thread(target=self._run, name="scale-sampler", daemon=True)
        self._thread.start()
        return self

    def stop(self) -> None:
        self._stop.set()
        if self._thread is not None:
            self._thread.join(timeout=5.0)
        self._take_sample(include_disk=True)

    def _take_sample(self, include_disk: bool) -> None:
        rss_total = 0
        hwm_total = 0
        if self._pid is not None:
            for p in _child_pids(self._pid):
                r, h = read_proc_rss_kib(p)
                rss_total += r * 1024
                hwm_total += h * 1024
            ok = read_cgroup_oom_kills(self._pid)
            if ok is not None:
                base = self.initial_oom_kills if self.initial_oom_kills is not None else 0
                if ok - base > self.oom_kills_seen:
                    self.oom_kills_seen = ok - base
        if rss_total > 0:
            self.last_rss_bytes = rss_total
        if rss_total > self.peak_rss_bytes:
            self.peak_rss_bytes = rss_total
        if hwm_total > self.peak_hwm_bytes:
            self.peak_hwm_bytes = hwm_total
        if include_disk and self._disk_paths:
            d = sum(dir_bytes(p) for p in self._disk_paths)
            self.last_disk_bytes = d
            if d > self.peak_disk_bytes:
                self.peak_disk_bytes = d
        self.samples.append(
            ResourceSample(
                elapsed_s=round(time.monotonic() - self._t0, 3),
                rss_bytes=rss_total,
                hwm_bytes=hwm_total,
                disk_bytes=self.last_disk_bytes,
            )
        )

    def _run(self) -> None:
        tick = 0
        while not self._stop.is_set():
            self._take_sample(include_disk=(tick % self._disk_every_n == 0))
            tick += 1
            self._stop.wait(self._interval_s)

    def summary(self) -> dict[str, Any]:
        peak_mib = round(max(self.peak_rss_bytes, self.peak_hwm_bytes) / (1 << 20), 2)
        return {
            "peak_rss_bytes": max(self.peak_rss_bytes, self.peak_hwm_bytes),
            "peak_rss_mib": peak_mib,
            "peak_vmhwm_bytes": self.peak_hwm_bytes,
            "last_rss_bytes": self.last_rss_bytes,
            "peak_disk_bytes": self.peak_disk_bytes,
            "last_disk_bytes": self.last_disk_bytes,
            "peak_disk_mib": round(self.peak_disk_bytes / (1 << 20), 2),
            "oom_kills_seen": self.oom_kills_seen,
            "sample_count": len(self.samples),
        }


# --------------------------------------------------------------------------- managed command runner


@dataclass
class CommandResult:
    status: str
    exit_code: int | None
    elapsed_s: float
    resources: dict[str, Any]
    log_path: str
    systemd_enforced: bool
    note: str = ""


def classify_exit(returncode: int | None, log_tail: str, oom_kills_seen: int, timed_out: bool) -> str:
    if timed_out:
        return STATUS_TIMEOUT
    if oom_kills_seen > 0:
        return STATUS_OOM
    if returncode == 0:
        return STATUS_OK
    if returncode in (137, -signal.SIGKILL, 128 + signal.SIGKILL):
        return STATUS_OOM
    low = log_tail.lower()
    if any(
        needle in low
        for needle in (
            "out of memory",
            "oom-kill",
            "oom_kill",
            "memorymax",
            "cannot allocate memory",
            "std::bad_alloc",
            "outofmemoryerror",
            "memory allocation of",
        )
    ):
        return STATUS_OOM
    if returncode in (124,):
        return STATUS_TIMEOUT
    return STATUS_ERROR


def _tail_text(path: Path, max_bytes: int = 8192) -> str:
    try:
        size = path.stat().st_size
        with path.open("rb") as fh:
            if size > max_bytes:
                fh.seek(size - max_bytes)
            return fh.read().decode("utf-8", errors="replace")
    except OSError:
        return ""


def stop_process_group(proc: subprocess.Popen[Any] | None, timeout_s: float = 15.0) -> None:
    if proc is None:
        return
    pgid = proc.pid

    def _pg_alive() -> bool:
        try:
            os.killpg(pgid, 0)
            return True
        except ProcessLookupError:
            return False
        except PermissionError:
            return True

    try:
        os.killpg(pgid, signal.SIGTERM)
    except OSError:
        pass
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        proc.poll()
        if not _pg_alive():
            break
        time.sleep(0.1)
    if _pg_alive():
        try:
            os.killpg(pgid, signal.SIGKILL)
        except OSError:
            pass
        kill_deadline = time.monotonic() + 5.0
        while time.monotonic() < kill_deadline and _pg_alive():
            proc.poll()
            time.sleep(0.05)
    try:
        proc.wait(timeout=5.0)
    except subprocess.TimeoutExpired:
        pass
    _unregister_pgid(pgid)


def run_managed_command(
    cmd: Sequence[str],
    log_path: Path,
    *,
    timeout_s: float = 3600.0,
    memory_cap_gb: int = DEFAULT_MEMORY_CAP_GB,
    use_systemd: bool = True,
    allow_uncapped: bool = False,
    unit_name: str | None = None,
    cwd: Path | None = None,
    env: dict[str, str] | None = None,
    disk_paths: Sequence[Path] = (),
    feeder: Callable[[Any], None] | None = None,
) -> CommandResult:
    """Execute cmd in its own process group with RSS/disk sampling, memory cap, and OOM/timeout classification."""
    log_path.parent.mkdir(parents=True, exist_ok=True)
    wrapped, enforced = wrap_memory_cap(
        cmd,
        memory_cap_gb,
        unit_name=unit_name,
        use_systemd=use_systemd,
        allow_uncapped=allow_uncapped,
    )
    t0 = time.monotonic()
    timed_out = False
    feeder_err: list[str] = []
    with log_path.open("w", encoding="utf-8") as lf:
        stdin_arg = subprocess.PIPE if feeder is not None else subprocess.DEVNULL
        proc = subprocess.Popen(
            wrapped,
            stdin=stdin_arg,
            stdout=lf,
            stderr=subprocess.STDOUT,
            cwd=str(cwd) if cwd else None,
            env=env,
            start_new_session=True,
        )
        _register_pgid(proc.pid)
        sampler = ResourceSampler(pid=proc.pid, disk_paths=disk_paths).start()
        feeder_thread: threading.Thread | None = None
        if feeder is not None and proc.stdin is not None:
            def _feed() -> None:
                try:
                    assert proc.stdin is not None
                    feeder(proc.stdin)
                except BrokenPipeError:
                    pass
                except Exception as exc:  # noqa: BLE001
                    feeder_err.append(str(exc))
                finally:
                    try:
                        if proc.stdin is not None:
                            proc.stdin.close()
                    except OSError:
                        pass

            feeder_thread = threading.Thread(target=_feed, name="scale-feeder", daemon=True)
            feeder_thread.start()
        try:
            proc.wait(timeout=timeout_s if timeout_s > 0 else None)
        except subprocess.TimeoutExpired:
            timed_out = True
            stop_process_group(proc, timeout_s=10.0)
        except BaseException:
            stop_process_group(proc, timeout_s=10.0)
            raise
        finally:
            if feeder_thread is not None:
                feeder_thread.join(timeout=5.0)
            sampler.stop()
            _unregister_pgid(proc.pid)
    elapsed = time.monotonic() - t0
    tail = _tail_text(log_path)
    status = classify_exit(proc.returncode, tail, sampler.oom_kills_seen, timed_out)
    note = ""
    if feeder_err:
        note = f"feeder error: {'; '.join(feeder_err)}"
        if status == STATUS_OK:
            status = STATUS_ERROR
    elif status == STATUS_OOM:
        note = f"terminated due to memory exhaustion (exit={proc.returncode}, oom_kills={sampler.oom_kills_seen})"
    elif status == STATUS_TIMEOUT:
        note = f"exceeded timeout of {timeout_s}s"
    elif status == STATUS_ERROR:
        first_err = next((ln.strip() for ln in reversed(tail.splitlines()) if ln.strip()), "")
        note = first_err[:240]
    return CommandResult(
        status=status,
        exit_code=proc.returncode,
        elapsed_s=round(elapsed, 4),
        resources=sampler.summary(),
        log_path=str(log_path),
        systemd_enforced=enforced,
        note=note,
    )


def evict_page_cache(path: Path) -> int:
    """Advise OS kernel to drop cached pages for path. Returns number of files evicted."""
    if not hasattr(os, "posix_fadvise") or not path.exists():
        return 0
    targets = [path] if path.is_file() else [p for p in path.rglob("*") if p.is_file()]
    count = 0
    for fp in targets:
        try:
            fd = os.open(fp, os.O_RDONLY)
            try:
                os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
                count += 1
            finally:
                os.close(fd)
        except OSError:
            continue
    return count


# --------------------------------------------------------------------------- managed HTTP server


def pick_free_port(preferred: int = DEFAULT_PORT_BASE) -> int:
    for port in range(preferred, preferred + 400):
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


@dataclass
class ManagedServer:
    name: str
    port: int
    endpoint_url: str
    ready_url: str
    proc: subprocess.Popen[Any] | None
    log_path: Path
    sampler: ResourceSampler
    systemd_enforced: bool
    update_url: str = ""
    stats_url: str = ""
    ready_s: float = 0.0

    def wait_ready(self, timeout_s: float = 120.0) -> tuple[bool, str]:
        t0 = time.monotonic()
        deadline = t0 + timeout_s
        while time.monotonic() < deadline:
            if self.proc is not None and self.proc.poll() is not None:
                tail = _tail_text(self.log_path)
                st = classify_exit(self.proc.returncode, tail, self.sampler.oom_kills_seen, False)
                return False, st
            try:
                with urllib.request.urlopen(self.ready_url, timeout=3.0) as resp:
                    if 200 <= resp.status < 300:
                        self.ready_s = round(time.monotonic() - t0, 4)
                        return True, STATUS_OK
            except Exception:  # noqa: BLE001
                pass
            time.sleep(0.15)
        return False, STATUS_TIMEOUT

    def stop(self) -> dict[str, Any]:
        self.sampler.stop()
        stop_process_group(self.proc, timeout_s=20.0)
        return self.sampler.summary()


def start_managed_server(
    name: str,
    cmd: Sequence[str],
    port: int,
    endpoint_url: str,
    ready_url: str,
    log_path: Path,
    *,
    memory_cap_gb: int = DEFAULT_MEMORY_CAP_GB,
    use_systemd: bool = True,
    allow_uncapped: bool = False,
    cwd: Path | None = None,
    env: dict[str, str] | None = None,
    disk_paths: Sequence[Path] = (),
    update_url: str = "",
    stats_url: str = "",
) -> ManagedServer:
    log_path.parent.mkdir(parents=True, exist_ok=True)
    wrapped, enforced = wrap_memory_cap(
        cmd,
        memory_cap_gb,
        unit_name=f"sparkles-scale-{name}-{port}",
        use_systemd=use_systemd,
        allow_uncapped=allow_uncapped,
    )
    lf = log_path.open("w", encoding="utf-8")
    try:
        proc = subprocess.Popen(
            wrapped,
            stdin=subprocess.DEVNULL,
            stdout=lf,
            stderr=subprocess.STDOUT,
            cwd=str(cwd) if cwd else None,
            env=env,
            start_new_session=True,
        )
    finally:
        lf.close()
    _register_pgid(proc.pid)
    sampler = ResourceSampler(pid=proc.pid, disk_paths=disk_paths).start()
    return ManagedServer(
        name=name,
        port=port,
        endpoint_url=endpoint_url,
        ready_url=ready_url,
        proc=proc,
        log_path=log_path,
        sampler=sampler,
        systemd_enforced=enforced,
        update_url=update_url,
        stats_url=stats_url,
    )


# --------------------------------------------------------------------------- HTTP SPARQL helpers


def sparql_request(
    endpoint_url: str,
    query: str,
    *,
    accept: str = "text/tab-separated-values",
    timeout_s: float = 120.0,
    is_update: bool = False,
    extra_fields: dict[str, str] | None = None,
) -> tuple[int, bytes, float, dict[str, str]]:
    parsed = urllib.parse.urlparse(endpoint_url)
    host = parsed.hostname or "127.0.0.1"
    port = parsed.port or (443 if parsed.scheme == "https" else 80)
    path = parsed.path or "/"
    if parsed.query:
        path = f"{path}?{parsed.query}"
    cls = http.client.HTTPSConnection if parsed.scheme == "https" else http.client.HTTPConnection
    conn = cls(host, port, timeout=timeout_s)
    t0 = time.perf_counter()
    try:
        if extra_fields:
            field_name = "update" if is_update else "query"
            body = urllib.parse.urlencode({field_name: query, **extra_fields}).encode("utf-8")
            ctype = "application/x-www-form-urlencoded"
        elif is_update:
            body = query.encode("utf-8")
            ctype = "application/sparql-update"
        else:
            body = query.encode("utf-8")
            ctype = "application/sparql-query"
        headers = {"Content-Type": ctype}
        if not is_update:
            headers["Accept"] = accept
        conn.request("POST", path, body=body, headers=headers)
        resp = conn.getresponse()
        data = resp.read()
        elapsed_ms = (time.perf_counter() - t0) * 1000.0
        hdrs = {k.lower(): v for k, v in resp.getheaders()}
        return resp.status, data, elapsed_ms, hdrs
    finally:
        conn.close()


def digest_tsv_answer(body: bytes) -> dict[str, Any]:
    """Order-insensitive multiset SHA-256 digest and row count for SPARQL TSV responses."""
    lines = body.decode("utf-8", errors="replace").splitlines()
    if not lines:
        return {"rows": 0, "sha256": hashlib.sha256(b"").hexdigest()}
    header = lines[0]
    rows = sorted(lines[1:])
    h = hashlib.sha256()
    h.update(header.encode("utf-8"))
    h.update(b"\n")
    for row in rows:
        h.update(row.encode("utf-8"))
        h.update(b"\n")
    return {"rows": len(rows), "sha256": h.hexdigest()}


def percentile(values: Sequence[float], q: float) -> float:
    if not values:
        return 0.0
    s = sorted(values)
    idx = min(len(s) - 1, max(0, int(math.ceil((q / 100.0) * len(s))) - 1))
    return round(s[idx], 3)


def latency_summary(samples_ms: Sequence[float]) -> dict[str, float]:
    if not samples_ms:
        return {"count": 0, "mean_ms": 0.0, "p50_ms": 0.0, "p95_ms": 0.0, "p99_ms": 0.0, "p999_ms": 0.0, "max_ms": 0.0}
    return {
        "count": len(samples_ms),
        "mean_ms": round(sum(samples_ms) / len(samples_ms), 3),
        "p50_ms": percentile(samples_ms, 50),
        "p95_ms": percentile(samples_ms, 95),
        "p99_ms": percentile(samples_ms, 99),
        "p999_ms": percentile(samples_ms, 99.9),
        "max_ms": round(max(samples_ms), 3),
    }


def verify_answer_digests(
    results_by_comparator: dict[str, dict[str, Any]],
    *,
    reference: str = "sparkles",
) -> dict[str, Any]:
    """Compare query answer digests across comparators that succeeded."""
    ref_entry = results_by_comparator.get(reference) or {}
    ref_digests: dict[str, Any] = ref_entry.get("answer_digests", {})
    mismatches: list[dict[str, Any]] = []
    checked = 0
    for comp, entry in results_by_comparator.items():
        if comp == reference or entry.get("status") != STATUS_OK:
            continue
        other_digests = entry.get("answer_digests", {})
        for qname, ref_info in ref_digests.items():
            if qname not in other_digests:
                continue
            checked += 1
            got = other_digests[qname]
            if ref_info.get("sha256") != got.get("sha256"):
                mismatches.append(
                    {
                        "query": qname,
                        "reference": reference,
                        "comparator": comp,
                        "ref_rows": ref_info.get("rows"),
                        "got_rows": got.get("rows"),
                        "ref_sha256": ref_info.get("sha256"),
                        "got_sha256": got.get("sha256"),
                    }
                )
    return {"checked": checked, "mismatches": mismatches, "ok": len(mismatches) == 0}


# --------------------------------------------------------------------------- CLI & output contract


def parse_comparators(raw: str, allowed: Sequence[str]) -> list[str]:
    out: list[str] = []
    for tok in re.split(r"[,\s]+", raw.strip()):
        if not tok:
            continue
        low = tok.lower()
        if low == "fuseki":
            low = "jena"
        if low == "all":
            return [c for c in allowed if c != "graphdb"]
        if low not in allowed:
            raise SystemExit(
                f"error: unknown comparator {tok!r} (allowed: {', '.join(allowed)})"
            )
        if low not in out:
            out.append(low)
    return out


def find_tool(*candidates: str) -> str | None:
    for c in candidates:
        if not c:
            continue
        if os.path.sep in c:
            p = Path(c)
            if p.is_file() and os.access(p, os.X_OK):
                return str(p.resolve())
        else:
            found = shutil.which(c)
            if found:
                return found
    return None


def add_standard_args(
    parser: argparse.ArgumentParser,
    suite_name: str,
    *,
    default_comparators: Sequence[str],
    allowed_comparators: Sequence[str],
    scale_choices: Sequence[str] = SCALE_CHOICES,
) -> None:
    parser.add_argument(
        "--scale",
        choices=tuple(scale_choices),
        default="smoke",
        help=f"dataset scale preset: {', '.join(scale_choices)} (default: smoke)",
    )
    parser.add_argument(
        "--memory-cap-gb",
        type=int,
        default=DEFAULT_MEMORY_CAP_GB,
        help=f"memory cap in GiB enforced via systemd-run --user --scope -p MemoryMax=<N>G (default: {DEFAULT_MEMORY_CAP_GB})",
    )
    parser.add_argument(
        "--no-systemd",
        action="store_true",
        help="explicitly disable systemd-run MemoryMax wrapping (still recorded in record.json)",
    )
    parser.add_argument(
        "--allow-uncapped",
        action="store_true",
        help="allow running without cgroup memory enforcement when systemd-run user scope is unavailable",
    )
    parser.add_argument(
        "--out",
        default=None,
        help=f"immutable output directory (default: .artifacts/bench-scale-10b/{suite_name}-<scale>-<utc>)",
    )
    parser.add_argument(
        "--binary",
        default=os.environ.get("SPARKLES", str(REPO_ROOT / "target" / "release" / "sparkles")),
        help="path to sparkles binary (default: target/release/sparkles)",
    )
    parser.add_argument(
        "--comparators",
        default=",".join(default_comparators),
        help=f"comma-separated comparators (allowed: {', '.join(allowed_comparators)}; unavailable tools are skipped cleanly)",
    )
    parser.add_argument(
        "--seed",
        type=int,
        default=42,
        help="deterministic generator seed (default: 42)",
    )
    parser.add_argument(
        "--timeout-s",
        type=int,
        default=600,
        help="per-query / per-operation timeout in seconds (default: 600)",
    )
    parser.add_argument(
        "--load-timeout-s",
        type=int,
        default=14400,
        help="bulk load / index build timeout in seconds (default: 14400)",
    )
    parser.add_argument(
        "--port-base",
        type=int,
        default=DEFAULT_PORT_BASE,
        help=f"base localhost port for servers (default: {DEFAULT_PORT_BASE})",
    )
    parser.add_argument(
        "--keep-data",
        action="store_true",
        help="keep generated data/stores inside --out after completion",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="validate arguments, run bounded generator sanity sample, and emit dry-run manifest/record without launching engines",
    )
    parser.add_argument(
        "--allow-overwrite",
        action="store_true",
        help="allow reusing an existing output directory containing record.json",
    )
    add_graphdb_args(parser)


# --------------------------------------------------------------------------- opt-in GraphDB comparator


def add_graphdb_args(parser: argparse.ArgumentParser) -> None:
    """Add opt-in GraphDB comparator flags (never enabled unless 'graphdb' is in --comparators)."""
    grp = parser.add_argument_group(
        "opt-in GraphDB comparator (private local evaluation only; never enabled by default)"
    )
    grp.add_argument(
        "--graphdb-edition",
        choices=GRAPHDB_EDITIONS,
        default=os.environ.get("GRAPHDB_EDITION", "free"),
        help="GraphDB edition: free (pins paired Sparkles to 1 core and skips high-concurrency), standard, or enterprise (default: free)",
    )
    grp.add_argument(
        "--graphdb-url",
        default=os.environ.get("GRAPHDB_URL", ""),
        help="base URL of a running GraphDB instance, e.g. http://127.0.0.1:7200",
    )
    grp.add_argument(
        "--graphdb-repo",
        default=os.environ.get("GRAPHDB_REPO", ""),
        help="GraphDB repository id to benchmark against",
    )
    grp.add_argument(
        "--graphdb-license",
        default=os.environ.get("GRAPHDB_LICENSE_FILE", ""),
        help="optional path to GraphDB license file (defaults to GRAPHDB_LICENSE_FILE env var)",
    )
    grp.add_argument(
        "--graphdb-allow-wipe",
        action="store_true",
        help="explicitly authorize deleting all statements from the target --graphdb-repo before loading",
    )


def graphdb_enabled(comparators: Sequence[str]) -> bool:
    return "graphdb" in comparators


def graphdb_sparkles_core_pin(comparators: Sequence[str], args: argparse.Namespace) -> str | None:
    """Return CPU core pin string for Sparkles when paired with GraphDB Free edition."""
    if not graphdb_enabled(comparators):
        return None
    edition = getattr(args, "graphdb_edition", "free")
    if edition == "free":
        return "0"
    return None


def graphdb_concurrency_skip_reason(args: argparse.Namespace) -> str | None:
    """Return skip reason when GraphDB cannot run high-concurrency tests, else None."""
    if getattr(args, "graphdb_edition", "free") == "free":
        return GRAPHDB_FREE_SKIP_REASON
    return None


def apply_core_pin(cmd: Sequence[str], core_pin: str | None) -> list[str]:
    """Prefix cmd with `taskset -c <core_pin>` when core_pin is requested."""
    if not core_pin:
        return list(cmd)
    taskset = shutil.which("taskset")
    if not taskset:
        raise RuntimeError(
            f"taskset is required to enforce core_pin={core_pin!r} for fair GraphDB Free comparison"
        )
    return [taskset, "-c", core_pin, *cmd]


def graphdb_resolve_config(args: argparse.Namespace) -> dict[str, Any]:
    """Resolve opt-in GraphDB connection settings and availability."""
    edition = getattr(args, "graphdb_edition", "free")
    url = (getattr(args, "graphdb_url", "") or "").rstrip("/")
    repo = getattr(args, "graphdb_repo", "") or ""
    lic = getattr(args, "graphdb_license", "") or ""
    if not url or not repo:
        return {
            "edition": edition,
            "url": url,
            "repo": repo,
            "license_configured": bool(lic),
            "available": False,
            "reason": "graphdb is opt-in and requires --graphdb-url and --graphdb-repo",
            "endpoint_url": "",
            "statements_url": "",
        }
    if edition in ("standard", "enterprise") and lic and not Path(lic).is_file():
        return {
            "edition": edition,
            "url": url,
            "repo": repo,
            "license_configured": False,
            "available": False,
            "reason": f"graphdb license file not found: {lic}",
            "endpoint_url": "",
            "statements_url": "",
        }
    enc_repo = urllib.parse.quote(repo, safe="")
    return {
        "edition": edition,
        "url": url,
        "repo": repo,
        "license_configured": bool(lic),
        "available": True,
        "reason": "",
        "endpoint_url": f"{url}/repositories/{enc_repo}",
        "statements_url": f"{url}/repositories/{enc_repo}/statements",
        "ready_url": f"{url}/rest/repositories/{enc_repo}",
    }


def graphdb_load_bytes(
    statements_url: str,
    payload: bytes,
    *,
    content_type: str = "application/n-triples",
    context: str | None = None,
    timeout_s: float = 600.0,
) -> tuple[int, bytes, float]:
    """Upload RDF bytes to a GraphDB repository /statements endpoint."""
    url = statements_url
    if context:
        url = f"{url}?context={urllib.parse.quote(f'<{context}>', safe='')}"
    parsed = urllib.parse.urlparse(url)
    host = parsed.hostname or "127.0.0.1"
    port = parsed.port or (443 if parsed.scheme == "https" else 80)
    path = parsed.path or "/"
    if parsed.query:
        path = f"{path}?{parsed.query}"
    cls = http.client.HTTPSConnection if parsed.scheme == "https" else http.client.HTTPConnection
    conn = cls(host, port, timeout=timeout_s)
    t0 = time.perf_counter()
    try:
        conn.request("POST", path, body=payload, headers={"Content-Type": content_type})
        resp = conn.getresponse()
        body = resp.read()
        elapsed_ms = (time.perf_counter() - t0) * 1000.0
        return resp.status, body, elapsed_ms
    finally:
        conn.close()


def graphdb_clear_repo(
    statements_url: str,
    *,
    allow_wipe: bool = False,
    timeout_s: float = 120.0,
) -> int:
    """Clear all statements in a GraphDB repository via DELETE /statements.

    Refuses unless allow_wipe=True so a user-supplied repository is never wiped silently.
    Raises RuntimeError on non-2xx HTTP responses.
    """
    if not allow_wipe:
        raise RuntimeError(
            "refusing to wipe target GraphDB repository without explicit --graphdb-allow-wipe"
        )
    parsed = urllib.parse.urlparse(statements_url)
    host = parsed.hostname or "127.0.0.1"
    port = parsed.port or (443 if parsed.scheme == "https" else 80)
    path = parsed.path or "/"
    cls = http.client.HTTPSConnection if parsed.scheme == "https" else http.client.HTTPConnection
    conn = cls(host, port, timeout=timeout_s)
    try:
        conn.request("DELETE", path)
        resp = conn.getresponse()
        body = resp.read()
        if not (200 <= resp.status < 300):
            snippet = body[:200].decode("utf-8", errors="replace")
            raise RuntimeError(f"GraphDB DELETE /statements failed with HTTP {resp.status}: {snippet}")
        return resp.status
    finally:
        conn.close()


def graphdb_load_stream(
    statements_url: str,
    chunks_iter: Iterable[str],
    *,
    content_type: str = "application/n-triples",
    header: str = "",
    batch_items: int = 10_000,
    timeout_s: float = 600.0,
) -> tuple[int, bytes, float]:
    """Stream RDF chunks to GraphDB /statements in bounded POST batches."""
    t0 = time.perf_counter()
    batch: list[str] = []
    last_code = 204
    batch_n = max(1, batch_items)

    def _flush() -> tuple[int, bytes]:
        if not batch:
            return 204, b""
        payload = (header + "".join(batch)).encode("utf-8")
        batch.clear()
        code, body, _ = graphdb_load_bytes(
            statements_url, payload, content_type=content_type, timeout_s=timeout_s
        )
        return code, body

    for item in chunks_iter:
        batch.append(item)
        if len(batch) >= batch_n:
            last_code, body = _flush()
            if not (200 <= last_code < 300):
                return last_code, body, (time.perf_counter() - t0) * 1000.0
    if batch:
        last_code, body = _flush()
        if not (200 <= last_code < 300):
            return last_code, body, (time.perf_counter() - t0) * 1000.0
    return last_code, b"", (time.perf_counter() - t0) * 1000.0


def skipped_entry(name: str, reason: str, *, extra: dict[str, Any] | None = None) -> dict[str, Any]:
    entry: dict[str, Any] = {
        "name": name,
        "status": STATUS_SKIPPED,
        "note": reason,
        "metrics": {},
        "answer_digests": {},
    }
    if extra:
        entry.update(extra)
    return entry


def prepare_out_dir(suite_name: str, scale: str, explicit: str | None, allow_overwrite: bool = False) -> Path:
    install_signal_handlers()
    if explicit:
        out_dir = Path(explicit).expanduser().resolve()
    else:
        stamp = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
        out_dir = (REPO_ROOT / ".artifacts" / "bench-scale-10b" / f"{suite_name}-{scale}-{stamp}").resolve()
    rec = out_dir / "record.json"
    if rec.exists() and not allow_overwrite:
        raise SystemExit(
            f"error: refusing to overwrite existing immutable run record {rec}; choose a fresh --out directory"
        )
    (out_dir / "logs").mkdir(parents=True, exist_ok=True)
    return out_dir


def allocate_store_dir(out_dir: Path, name: str) -> Path:
    """Create a fresh, exclusively owned store directory safe for cleanup on failure."""
    stores_root = out_dir / "stores"
    stores_root.mkdir(parents=True, exist_ok=True)
    safe = re.sub(r"[^A-Za-z0-9._-]+", "-", name)
    return Path(tempfile.mkdtemp(prefix=f"{safe}-", dir=str(stores_root)))


def exit_code_for_status(status: str) -> int:
    return 0 if status in (STATUS_OK, STATUS_DRY_RUN) else 1


def write_run_record(
    out_dir: Path,
    *,
    suite: str,
    scale: str,
    args: argparse.Namespace,
    scale_config: dict[str, Any],
    comparators: dict[str, dict[str, Any]],
    verification: dict[str, Any] | None = None,
    extra: dict[str, Any] | None = None,
    overall_status: str | None = None,
) -> tuple[Path, Path, str]:
    """Write immutable record.json and human-readable manifest.txt into out_dir.

    Returns (record_path, manifest_path, overall_status).
    """
    out_dir.mkdir(parents=True, exist_ok=True)
    bin_meta = binary_info(getattr(args, "binary", None))
    host = probe_host(out_dir)
    commit = git_commit_sha()
    dirty = git_is_dirty()
    systemd_ok = (not getattr(args, "no_systemd", False)) and check_systemd_scope_available()
    ver = verification or {"checked": 0, "mismatches": [], "ok": True}
    statuses = [v.get("status", STATUS_ERROR) for v in comparators.values()]
    if overall_status is None:
        if getattr(args, "dry_run", False):
            overall_status = STATUS_DRY_RUN
        elif not ver.get("ok", True):
            overall_status = "verification_failed"
        elif any(s in (STATUS_OOM, STATUS_TIMEOUT, STATUS_ERROR, "partial") for s in statuses):
            overall_status = "partial" if STATUS_OK in statuses else STATUS_ERROR
        elif STATUS_OK in statuses and all(s in (STATUS_OK, STATUS_UNAVAILABLE, STATUS_SKIPPED) for s in statuses):
            overall_status = STATUS_OK
        else:
            overall_status = STATUS_UNAVAILABLE

    answer_checksums: dict[str, dict[str, Any]] = {}
    for cname, centry in comparators.items():
        if centry.get("answer_digests"):
            answer_checksums[cname] = centry["answer_digests"]

    record: dict[str, Any] = {
        "schema": SCHEMA_VERSION,
        "suite": suite,
        "scale": scale,
        "created_at": utc_now_iso(),
        "status": overall_status,
        "git": {"commit": commit, "dirty": dirty},
        "binary": bin_meta,
        "durability_mode": "engine-default-durable-wal",
        "memory_cap": {
            "requested_gb": getattr(args, "memory_cap_gb", DEFAULT_MEMORY_CAP_GB),
            "systemd_enabled": not getattr(args, "no_systemd", False),
            "systemd_available": systemd_ok,
            "allow_uncapped": bool(getattr(args, "allow_uncapped", False)),
        },
        "seed": getattr(args, "seed", 42),
        "timeout_s": getattr(args, "timeout_s", 600),
        "load_timeout_s": getattr(args, "load_timeout_s", 14400),
        "host": host,
        "scale_config": scale_config,
        "comparators": comparators,
        "answer_checksums": answer_checksums,
        "verification": ver,
    }
    if extra:
        record["extra"] = extra
    if graphdb_enabled(list(comparators.keys())):
        gdb = graphdb_resolve_config(args)
        record["graphdb"] = {
            "edition": gdb["edition"],
            "license_configured": gdb["license_configured"],
            "private_local_eval_only": True,
        }
        sp_entry = comparators.get("sparkles")
        if isinstance(sp_entry, dict) and sp_entry.get("core_pin"):
            record["core_pin"] = sp_entry["core_pin"]

    rec_path = out_dir / "record.json"
    rec_bytes = (json.dumps(record, indent=2, sort_keys=True) + "\n").encode("utf-8")
    rec_path.write_bytes(rec_bytes)
    rec_sha = hashlib.sha256(rec_bytes).hexdigest()

    manifest_lines = [
        f"schema: {SCHEMA_VERSION}",
        f"suite: {suite}",
        f"scale: {scale}",
        f"status: {overall_status}",
        f"created_at: {record['created_at']}",
        f"host: {host['hostname']} ({host['cpu_model']}, {host['cpu_logical']} logical CPUs, {host['ram_total_gib']} GiB RAM)",
        f"disk: {host['disk'].get('device', 'unknown')} fstype={host['disk'].get('fstype', 'unknown')} nvme={host['disk'].get('is_nvme', 'unknown')} free_gib={host['disk'].get('free_gib', 'unknown')}",
        f"git_commit: {commit} (dirty={dirty})",
        f"binary: {bin_meta.get('path')} sha256={bin_meta.get('sha256')}",
        f"durability_mode: {record['durability_mode']}",
        f"memory_cap_gb: {record['memory_cap']['requested_gb']} (systemd_available={systemd_ok}, allow_uncapped={record['memory_cap']['allow_uncapped']})",
        f"verification_ok: {ver.get('ok', True)} (checked={ver.get('checked', 0)}, mismatches={len(ver.get('mismatches', []))})",
        f"record_json_sha256: {rec_sha}",
        "comparators:",
    ]
    for cname, centry in sorted(comparators.items()):
        manifest_lines.append(
            f"  - {cname}: status={centry.get('status')} note={centry.get('note', '')}"
        )
    logs_dir = out_dir / "logs"
    if logs_dir.is_dir():
        log_files = sorted(p for p in logs_dir.iterdir() if p.is_file())
        if log_files:
            manifest_lines.append("logs:")
            for lf in log_files:
                manifest_lines.append(f"  - logs/{lf.name} sha256={sha256_file(lf)}")

    man_path = out_dir / "manifest.txt"
    man_path.write_text("\n".join(manifest_lines) + "\n", encoding="utf-8")
    return rec_path, man_path, overall_status


def unavailable_entry(name: str, reason: str) -> dict[str, Any]:
    return {
        "name": name,
        "status": STATUS_UNAVAILABLE,
        "note": reason,
        "metrics": {},
        "answer_digests": {},
    }


def dry_run_entry(name: str, available: bool, commands: list[str], note: str = "") -> dict[str, Any]:
    return {
        "name": name,
        "status": STATUS_DRY_RUN,
        "available": available,
        "planned_commands": commands,
        "note": note or ("binary/tool found" if available else "binary/tool not found; would skip at runtime"),
        "metrics": {},
        "answer_digests": {},
    }
