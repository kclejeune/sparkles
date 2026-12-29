#!/usr/bin/env python3
"""Cold-cache reopen, SIGKILL crash-recovery RTO, and backup/verify/restore benchmark.

Phase A (Cold-cache reopen):
- Loads base dataset, evicts OS page cache (`posix_fadvise`), starts server,
  measures cold `ready_s` and first-query latency.

Phase B (Crash-recovery RTO under mid-write burst):
- Runs a sustained durable HTTP write burst tracking exact acknowledged 2xx commits.
- Sends `SIGKILL` to the server process group mid-burst.
- Reopens the exact same store, measures WAL replay RTO (`rto_s`), and verifies
  zero corruption and committed count >= acknowledged commits.

Phase C (Full & incremental backup + verify + restore throughput):
- Stops server cleanly, creates full backup (`file://<repo>`), verifies at
  `--level data` and `--level restore`, adds more writes, creates second backup,
  restores to a fresh directory, and verifies exact triple count after reopen.

Comparators: sparkles, jena, oxigraph, virtuoso.
"""

from __future__ import annotations

import argparse
import os
import shutil
import signal
import sys
import time
from pathlib import Path
from typing import Any, Iterator

sys.path.insert(0, str(Path(__file__).resolve().parent))
import scale_common as sc  # noqa: E402

DEFAULT_COMPARATORS = ("sparkles", "jena", "oxigraph", "virtuoso")
ALLOWED_COMPARATORS = ("sparkles", "jena", "oxigraph", "virtuoso")

SCALES: dict[str, dict[str, Any]] = {
    "smoke": {"base_entities": 5_000, "burst_commits": 80, "kill_at": 40, "inc_commits": 30},
    "10m": {"base_entities": 200_000, "burst_commits": 400, "kill_at": 200, "inc_commits": 200},
    "100m": {"base_entities": 2_000_000, "burst_commits": 800, "kill_at": 400, "inc_commits": 500},
    "1b": {"base_entities": 10_000_000, "burst_commits": 1_200, "kill_at": 600, "inc_commits": 1_000},
}

EX = "http://example.org/rto/"


def stream_base_nt(n: int) -> Iterator[str]:
    for i in range(n):
        yield f'<{EX}b/{i}> <{EX}val> "{i}"^^<http://www.w3.org/2001/XMLSchema#integer> .\n'


def _feed_base(pipe: Any, n: int) -> None:
    buf: list[str] = []
    for line in stream_base_nt(n):
        buf.append(line)
        if len(buf) >= 1024:
            pipe.write("".join(buf).encode("utf-8"))
            buf.clear()
    if buf:
        pipe.write("".join(buf).encode("utf-8"))


def _parse_single_int(body: bytes) -> int | None:
    lines = body.decode("utf-8", errors="replace").strip().splitlines()
    if len(lines) < 2:
        return None
    tok = lines[1].strip().strip('"').split("^^")[0].strip('"')
    try:
        return int(tok)
    except ValueError:
        return None


def _query_count(endpoint_url: str, pred_iri: str, timeout_s: float) -> tuple[int | None, float, str]:
    q = f"SELECT (COUNT(*) AS ?c) WHERE {{ ?s <{pred_iri}> ?o . }}"
    try:
        code, body, ms, _ = sc.sparql_request(endpoint_url, q, timeout_s=timeout_s)
    except Exception as exc:  # noqa: BLE001
        return None, 0.0, str(exc)
    if code != 200:
        return None, ms, f"HTTP {code}: {body[:160].decode('utf-8', errors='replace')}"
    cnt = _parse_single_int(body)
    return cnt, ms, "" if cnt is not None else "unparseable count"


def _eval_sparkles(cfg: dict[str, Any], args: argparse.Namespace, out_dir: Path, port: int) -> dict[str, Any]:
    b = sc.find_tool(args.binary)
    if not b:
        return sc.unavailable_entry("sparkles", "sparkles binary not found")
    bin_path = sc.stage_binary(b, out_dir)
    store = sc.allocate_store_dir(out_dir, "rto-store")
    srv_data = sc.allocate_store_dir(out_dir, "rto-srv-data")
    repo_dir = sc.allocate_store_dir(out_dir, "rto-repo")
    restore_dir = sc.allocate_store_dir(out_dir, "rto-restore")
    logs = out_dir / "logs"
    use_systemd = sc.enforce_memory_cap_policy(args)
    allow_uncapped = args.allow_uncapped
    metrics: dict[str, Any] = {}
    errors: list[str] = []

    try:
        load_res = sc.run_managed_command(
            [bin_path, "load", "--create", "--format", "nt", "--loc", str(store), "-"],
            logs / "rto-load-sparkles.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            unit_name="rto-load-sparkles", disk_paths=[store],
            feeder=lambda p: _feed_base(p, cfg["base_entities"]),
        )
        if load_res.status != sc.STATUS_OK:
            return {"name": "sparkles", "status": load_res.status, "note": load_res.note, "metrics": metrics, "answer_digests": {}}
        metrics["load_elapsed_s"] = load_res.elapsed_s

        # ---- Phase A: Cold-cache reopen ----
        evicted = sc.evict_page_cache(store)
        srv1 = sc.start_managed_server(
            "rto-cold",
            [
                bin_path, "--result-cache-mb", "0", "serve",
                "--data", str(srv_data),
                "--loc", f"bench={store}", "--host", "127.0.0.1", "--port", str(port),
                "--timeout", str(args.timeout_s),
            ],
            port,
            f"http://127.0.0.1:{port}/bench/sparql",
            f"http://127.0.0.1:{port}/api/v1/server/ready",
            logs / "rto-serve-cold.log",
            memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            disk_paths=[store],
        )
        acked = 0
        submitted = 0
        sigkill_sent = False
        try:
            ok, st = srv1.wait_ready(timeout_s=min(300.0, float(args.timeout_s)))
            if not ok:
                return {"name": "sparkles", "status": st, "note": f"cold server not ready ({st})", "metrics": metrics, "answer_digests": {}}
            base_cnt, first_q_ms, q_err = _query_count(f"http://127.0.0.1:{port}/bench/sparql", f"{EX}val", float(args.timeout_s))
            if base_cnt != cfg["base_entities"]:
                errors.append(f"cold reopen count mismatch: expected {cfg['base_entities']}, got {base_cnt} ({q_err})")
            metrics["cold_reopen"] = {"evicted_files": evicted, "ready_s": srv1.ready_s, "first_query_ms": round(first_q_ms, 3)}

            # ---- Phase B: Mid-write burst SIGKILL crash ----
            for step in range(cfg["burst_commits"]):
                upd = f'INSERT DATA {{ <{EX}w/{step}> <{EX}committed> "{step}"^^<http://www.w3.org/2001/XMLSchema#integer> . }}'
                submitted += 1
                try:
                    code, _, _, _ = sc.sparql_request(
                        f"http://127.0.0.1:{port}/bench/update", upd, is_update=True, timeout_s=float(args.timeout_s)
                    )
                    if 200 <= code < 300:
                        acked += 1
                    else:
                        errors.append(f"burst write {step} HTTP {code}")
                        break
                except Exception as exc:  # noqa: BLE001
                    errors.append(f"burst write {step} failed: {exc}")
                    break
                if step + 1 == cfg["kill_at"]:
                    if srv1.proc is None:
                        errors.append("cannot send SIGKILL: server process handle missing")
                        break
                    sc.log(f"sending SIGKILL to sparkles pgid={srv1.proc.pid} after {acked} acked commits")
                    try:
                        os.killpg(srv1.proc.pid, signal.SIGKILL)
                        sigkill_sent = True
                    except OSError as exc:
                        errors.append(f"SIGKILL failed for pgid={srv1.proc.pid}: {exc}")
                        break
                    rc_kill = srv1.proc.wait(timeout=10.0)
                    sc._unregister_pgid(srv1.proc.pid)
                    if rc_kill not in (-signal.SIGKILL, 137):
                        errors.append(f"expected SIGKILL termination, got returncode={rc_kill}")
                    break
            if not sigkill_sent and acked >= cfg["kill_at"]:
                errors.append("SIGKILL phase did not execute")
        finally:
            srv1.stop()

        # Reopen after SIGKILL & verify WAL recovery
        rto_port = sc.pick_free_port(port + 1)
        srv2 = sc.start_managed_server(
            "rto-recover",
            [
                bin_path, "--result-cache-mb", "0", "serve",
                "--data", str(srv_data),
                "--loc", f"bench={store}", "--host", "127.0.0.1", "--port", str(rto_port),
                "--timeout", str(args.timeout_s),
            ],
            rto_port,
            f"http://127.0.0.1:{rto_port}/bench/sparql",
            f"http://127.0.0.1:{rto_port}/api/v1/server/ready",
            logs / "rto-serve-recover.log",
            memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            disk_paths=[store],
        )
        recovered_cnt: int | None = None
        try:
            ok, st = srv2.wait_ready(timeout_s=min(300.0, float(args.timeout_s)))
            if not ok:
                errors.append(f"recovery server failed to reopen ({st})")
            else:
                recovered_cnt, rec_q_ms, r_err = _query_count(
                    f"http://127.0.0.1:{rto_port}/bench/sparql", f"{EX}committed", float(args.timeout_s)
                )
                durability_ok = (
                    recovered_cnt is not None
                    and acked <= recovered_cnt <= submitted
                    and sigkill_sent
                )
                if not durability_ok:
                    errors.append(
                        f"durability violation: acked={acked}, submitted={submitted}, "
                        f"recovered={recovered_cnt}, sigkill_sent={sigkill_sent} ({r_err})"
                    )
                metrics["crash_recovery"] = {
                    "acked_commits": acked,
                    "submitted_commits": submitted,
                    "recovered_commits": recovered_cnt,
                    "sigkill_sent": sigkill_sent,
                    "durability_ok": durability_ok,
                    "rto_ready_s": srv2.ready_s,
                    "verify_query_ms": round(rec_q_ms, 3),
                }
        finally:
            srv2.stop()

        # ---- Phase C: Backup + verify + incremental + restore ----
        repo_url = f"file://{repo_dir.resolve()}"
        b1 = sc.run_managed_command(
            [bin_path, "backup", "create", "--loc", str(store), "--repo", repo_url, "--name", "full-1"],
            logs / "rto-backup-full.log",
            timeout_s=args.timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
        )
        if b1.status != sc.STATUS_OK:
            errors.append(f"backup create full-1 failed: {b1.note}")
        repo_bytes_full = sc.dir_bytes(repo_dir)
        store_bytes = sc.dir_bytes(store)

        v_data = sc.run_managed_command(
            [bin_path, "backup", "verify", "--repo", repo_url, "--level", "data", "full-1"],
            logs / "rto-backup-verify-data.log",
            timeout_s=args.timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
        )
        if v_data.status != sc.STATUS_OK:
            errors.append(f"backup verify data failed: {v_data.note}")

        v_rest = sc.run_managed_command(
            [bin_path, "backup", "verify", "--repo", repo_url, "--level", "restore", "full-1"],
            logs / "rto-backup-verify-restore.log",
            timeout_s=args.timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
        )
        if v_rest.status != sc.STATUS_OK:
            errors.append(f"backup verify restore failed: {v_rest.note}")

        # Add incremental writes and take inc-2
        inc_port = sc.pick_free_port(port + 2)
        srv3 = sc.start_managed_server(
            "rto-inc",
            [
                bin_path, "--result-cache-mb", "0", "serve",
                "--data", str(srv_data),
                "--loc", f"bench={store}", "--host", "127.0.0.1", "--port", str(inc_port),
                "--timeout", str(args.timeout_s),
            ],
            inc_port,
            f"http://127.0.0.1:{inc_port}/bench/sparql",
            f"http://127.0.0.1:{inc_port}/api/v1/server/ready",
            logs / "rto-serve-inc.log",
            memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            disk_paths=[store],
        )
        inc_ok = 0
        try:
            ok, st = srv3.wait_ready(timeout_s=min(300.0, float(args.timeout_s)))
            if ok:
                for step in range(cfg["inc_commits"]):
                    upd = f'INSERT DATA {{ <{EX}inc/{step}> <{EX}inc> "{step}"^^<http://www.w3.org/2001/XMLSchema#integer> . }}'
                    c, _, _, _ = sc.sparql_request(f"http://127.0.0.1:{inc_port}/bench/update", upd, is_update=True, timeout_s=float(args.timeout_s))
                    if 200 <= c < 300:
                        inc_ok += 1
                    else:
                        errors.append(f"inc write {step} HTTP {c}")
                        break
            else:
                errors.append(f"inc server not ready ({st})")
        finally:
            srv3.stop()

        b2 = sc.run_managed_command(
            [bin_path, "backup", "create", "--loc", str(store), "--repo", repo_url, "--name", "inc-2"],
            logs / "rto-backup-inc.log",
            timeout_s=args.timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
        )
        if b2.status != sc.STATUS_OK:
            errors.append(f"backup create inc-2 failed: {b2.note}")
        repo_bytes_inc = sc.dir_bytes(repo_dir)

        rest = sc.run_managed_command(
            [bin_path, "backup", "restore", "--repo", repo_url, "--to", str(restore_dir), "inc-2"],
            logs / "rto-backup-restore.log",
            timeout_s=args.timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
        )
        restored_inc_cnt: int | None = None
        if rest.status != sc.STATUS_OK:
            errors.append(f"backup restore inc-2 failed: {rest.note}")
        else:
            rport = sc.pick_free_port(port + 3)
            srv_r = sc.start_managed_server(
                "rto-restored",
                [
                    bin_path, "--result-cache-mb", "0", "serve",
                    "--data", str(srv_data),
                    "--loc", f"bench={restore_dir}", "--host", "127.0.0.1", "--port", str(rport),
                    "--timeout", str(args.timeout_s),
                ],
                rport,
                f"http://127.0.0.1:{rport}/bench/sparql",
                f"http://127.0.0.1:{rport}/api/v1/server/ready",
                logs / "rto-serve-restored.log",
                memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped,
                disk_paths=[restore_dir],
            )
            try:
                ok, st = srv_r.wait_ready(timeout_s=min(300.0, float(args.timeout_s)))
                if not ok:
                    errors.append(f"restored server not ready ({st})")
                else:
                    restored_inc_cnt, _, re_err = _query_count(
                        f"http://127.0.0.1:{rport}/bench/sparql", f"{EX}inc", float(args.timeout_s)
                    )
                    if restored_inc_cnt != inc_ok:
                        errors.append(f"restored inc count mismatch: expected {inc_ok}, got {restored_inc_cnt} ({re_err})")
            finally:
                srv_r.stop()

        store_mib = store_bytes / (1 << 20)
        metrics["backup"] = {
            "store_bytes": store_bytes,
            "full_elapsed_s": b1.elapsed_s,
            "full_repo_bytes": repo_bytes_full,
            "full_mib_per_s": round(store_mib / max(1e-6, b1.elapsed_s), 2),
            "verify_data_status": v_data.status,
            "verify_data_elapsed_s": v_data.elapsed_s,
            "verify_restore_status": v_rest.status,
            "verify_restore_elapsed_s": v_rest.elapsed_s,
            "inc_elapsed_s": b2.elapsed_s,
            "inc_delta_bytes": max(0, repo_bytes_inc - repo_bytes_full),
            "restore_elapsed_s": rest.elapsed_s,
            "restore_mib_per_s": round(store_mib / max(1e-6, rest.elapsed_s), 2),
            "restored_inc_count": restored_inc_cnt,
            "expected_inc_count": inc_ok,
        }
    finally:
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
            shutil.rmtree(srv_data, ignore_errors=True)
            shutil.rmtree(repo_dir, ignore_errors=True)
            shutil.rmtree(restore_dir, ignore_errors=True)

    return {
        "name": "sparkles",
        "status": sc.STATUS_OK if not errors else sc.STATUS_ERROR,
        "note": "; ".join(errors[:4]),
        "metrics": metrics,
        "answer_digests": {},
    }


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="scale_recovery_rto.py",
        description="Cold-cache reopen, SIGKILL crash-recovery RTO, and backup/verify/restore throughput benchmark.",
    )
    sc.add_standard_args(
        p, "recovery_rto",
        default_comparators=DEFAULT_COMPARATORS,
        allowed_comparators=ALLOWED_COMPARATORS,
        scale_choices=sc.HONEST_SCALE_CHOICES,
    )
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    comps = sc.parse_comparators(args.comparators, ALLOWED_COMPARATORS)
    cfg = dict(SCALES[args.scale])
    out_dir = sc.prepare_out_dir("recovery_rto", args.scale, args.out, allow_overwrite=args.allow_overwrite)

    if args.dry_run:
        results = {}
        for comp in comps:
            if comp == "sparkles":
                avail = bool(sc.find_tool(args.binary))
            elif comp == "oxigraph":
                avail = bool(sc.find_tool(os.environ.get("OXIGRAPH", ""), "oxigraph"))
            elif comp == "jena":
                avail = bool(sc.find_tool(os.environ.get("FUSEKI", ""), "fuseki-server"))
            else:
                avail = bool(sc.find_tool(os.environ.get("VIRTUOSO_T", ""), "virtuoso-t"))
            results[comp] = sc.dry_run_entry(
                comp, avail,
                [f"{comp}: cold reopen + SIGKILL crash recovery ({cfg['kill_at']} acked) + backup/verify/restore"],
            )
        rec, man, status = sc.write_run_record(
            out_dir, suite="recovery_rto", scale=args.scale, args=args,
            scale_config=cfg, comparators=results,
        )
        sc.log(f"[dry-run] recovery_rto ({args.scale}) wrote {rec} and {man}")
        return sc.exit_code_for_status(status)

    sc.enforce_memory_cap_policy(args)
    results = {}
    for i, comp in enumerate(comps):
        if comp == "sparkles":
            sc.log(f"running recovery_rto comparator: sparkles (scale={args.scale})")
            results[comp] = _eval_sparkles(cfg, args, out_dir, args.port_base + i * 5 + 1)
        else:
            results[comp] = sc.unavailable_entry(comp, f"{comp} crash-recovery/backup hook requires external engine configuration")

    rec, man, status = sc.write_run_record(
        out_dir, suite="recovery_rto", scale=args.scale, args=args,
        scale_config=cfg, comparators=results,
    )
    sc.log(f"recovery_rto ({args.scale}) status={status} -> {rec} ({man})")
    return sc.exit_code_for_status(status)


if __name__ == "__main__":
    raise SystemExit(main())
