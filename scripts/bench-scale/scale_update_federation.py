#!/usr/bin/env python3
"""Bulk single-transaction SPARQL UPDATE and federated SERVICE join benchmark.

Phase A (Bulk DELETE/INSERT WHERE under memory cap):
- Preloads N items (smoke: 1,000; 10m: 100,000; 100m: 1,000,000; 1b: 10,000,000)
  with `ex:status "pending"`.
- Executes one single-transaction `DELETE { ?s ex:status "pending" }
  INSERT { ?s ex:status "processed" ; ex:batch 1 } WHERE { ... }`.
- Verifies exact post-update counts (0 pending, N processed).

Phase B (Federated SERVICE joins over loopback):
- Starts a secondary Sparkles endpoint holding enrichment facts (`ex:region`, `ex:tier`).
- Starts primary Sparkles with `--outbound-allow-private`.
- Benchmarks basic `SERVICE`, `VALUES` pushdown `SERVICE`, `SERVICE SILENT`
  against an unreachable loopback port (must return 200 preserving primary
  bindings), and non-silent `SERVICE` against unreachable port (must fail cleanly).

Comparators: sparkles, jena, oxigraph, virtuoso, and opt-in graphdb
(private local evaluation only; never enabled by default).
"""

from __future__ import annotations

import argparse
import os
import shutil
import sys
import time
from pathlib import Path
from typing import Any, Iterator

sys.path.insert(0, str(Path(__file__).resolve().parent))
import scale_common as sc  # noqa: E402

DEFAULT_COMPARATORS = ("sparkles", "jena", "oxigraph", "virtuoso")
ALLOWED_COMPARATORS = (*DEFAULT_COMPARATORS, "graphdb")

SCALES: dict[str, dict[str, Any]] = {
    "smoke": {"items": 1_000, "fed_items": 200, "warm_runs": 3},
    "10m": {"items": 100_000, "fed_items": 5_000, "warm_runs": 5},
    "100m": {"items": 1_000_000, "fed_items": 20_000, "warm_runs": 5},
    "1b": {"items": 10_000_000, "fed_items": 50_000, "warm_runs": 3},
}

EX = "http://example.org/uf/"
RDF_TYPE = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type"
REGIONS = ("us-east", "us-west", "eu-central", "ap-south")


def stream_primary_nt(n_items: int) -> Iterator[str]:
    for i in range(n_items):
        s = f"<{EX}item/{i}>"
        yield f"{s} <{RDF_TYPE}> <{EX}Item> .\n"
        yield f'{s} <{EX}status> "pending" .\n'


def stream_secondary_nt(n_fed: int) -> Iterator[str]:
    for i in range(n_fed):
        s = f"<{EX}item/{i}>"
        yield f'{s} <{EX}region> "{REGIONS[i % len(REGIONS)]}" .\n'
        yield f'{s} <{EX}tier> "{1 + (i % 3)}"^^<http://www.w3.org/2001/XMLSchema#integer> .\n'


def _feed(pipe: Any, it: Iterator[str]) -> None:
    buf: list[str] = []
    for line in it:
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


def _count_tsv_rows(body: bytes) -> int:
    lines = body.decode("utf-8", errors="replace").splitlines()
    return max(0, len(lines) - 1)


def _eval_sparkles(
    cfg: dict[str, Any],
    args: argparse.Namespace,
    out_dir: Path,
    port: int,
    *,
    core_pin: str | None = None,
) -> dict[str, Any]:
    b = sc.find_tool(args.binary)
    if not b:
        return sc.unavailable_entry("sparkles", "sparkles binary not found")
    bin_path = sc.stage_binary(b, out_dir)
    pri_store = sc.allocate_store_dir(out_dir, "uf-primary")
    pri_data = sc.allocate_store_dir(out_dir, "uf-primary-data")
    sec_store = sc.allocate_store_dir(out_dir, "uf-secondary")
    sec_data = sc.allocate_store_dir(out_dir, "uf-secondary-data")
    logs = out_dir / "logs"
    use_systemd = sc.enforce_memory_cap_policy(args)
    allow_uncapped = args.allow_uncapped
    errors: list[str] = []
    metrics: dict[str, Any] = {}

    try:
        r_pri = sc.run_managed_command(
            sc.apply_core_pin([bin_path, "load", "--create", "--format", "nt", "--loc", str(pri_store), "-"], core_pin),
            logs / "uf-load-primary.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            unit_name="uf-load-primary", disk_paths=[pri_store],
            feeder=lambda p: _feed(p, stream_primary_nt(cfg["items"])),
        )
        r_sec = sc.run_managed_command(
            sc.apply_core_pin([bin_path, "load", "--create", "--format", "nt", "--loc", str(sec_store), "-"], core_pin),
            logs / "uf-load-secondary.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            unit_name="uf-load-secondary", disk_paths=[sec_store],
            feeder=lambda p: _feed(p, stream_secondary_nt(cfg["fed_items"])),
        )
        if r_pri.status != sc.STATUS_OK or r_sec.status != sc.STATUS_OK:
            return {"name": "sparkles", "status": sc.STATUS_ERROR, "note": f"load failed pri={r_pri.status} sec={r_sec.status}", "metrics": metrics, "answer_digests": {}}

        sec_port = sc.pick_free_port(port + 1)
        dead_port = sc.pick_free_port(sec_port + 2)
        sec_srv: sc.ManagedServer | None = None
        pri_srv: sc.ManagedServer | None = None
        try:
            sec_srv = sc.start_managed_server(
                "uf-secondary",
                sc.apply_core_pin(
                    [
                        bin_path, "--result-cache-mb", "0", "serve",
                        "--data", str(sec_data),
                        "--loc", f"ext={sec_store}", "--host", "127.0.0.1", "--port", str(sec_port),
                        "--timeout", str(args.timeout_s),
                    ],
                    core_pin,
                ),
                sec_port,
                f"http://127.0.0.1:{sec_port}/ext/sparql",
                f"http://127.0.0.1:{sec_port}/api/v1/server/ready",
                logs / "uf-serve-secondary.log",
                memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped,
                disk_paths=[sec_store],
            )
            pri_srv = sc.start_managed_server(
                "uf-primary",
                sc.apply_core_pin(
                    [
                        bin_path, "--result-cache-mb", "0", "serve",
                        "--data", str(pri_data),
                        "--outbound-allow-private",
                        "--loc", f"main={pri_store}", "--host", "127.0.0.1", "--port", str(port),
                        "--timeout", str(args.timeout_s),
                    ],
                    core_pin,
                ),
                port,
                f"http://127.0.0.1:{port}/main/sparql",
                f"http://127.0.0.1:{port}/api/v1/server/ready",
                logs / "uf-serve-primary.log",
                memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped,
                disk_paths=[pri_store],
            )
            ok1, st1 = sec_srv.wait_ready(timeout_s=min(300.0, float(args.timeout_s)))
            ok2, st2 = pri_srv.wait_ready(timeout_s=min(300.0, float(args.timeout_s)))
            if not (ok1 and ok2):
                return {"name": "sparkles", "status": sc.STATUS_ERROR, "note": f"servers not ready sec={st1} pri={st2}", "metrics": metrics, "answer_digests": {}}

            # ---- Phase A: Bulk single-transaction DELETE/INSERT WHERE ----
            bulk_upd = (
                f'DELETE {{ ?s <{EX}status> "pending" . }} '
                f'INSERT {{ ?s <{EX}status> "processed" ; <{EX}batch> "1"^^<http://www.w3.org/2001/XMLSchema#integer> . }} '
                f'WHERE {{ ?s a <{EX}Item> ; <{EX}status> "pending" . }}'
            )
            t0 = time.perf_counter()
            uc, ub, _, _ = sc.sparql_request(f"http://127.0.0.1:{port}/main/update", bulk_upd, is_update=True, timeout_s=float(args.load_timeout_s))
            upd_s = time.perf_counter() - t0
            if not (200 <= uc < 300):
                errors.append(f"bulk update HTTP {uc}: {ub[:160].decode('utf-8', errors='replace')}")

            _, pb, _, _ = sc.sparql_request(
                f"http://127.0.0.1:{port}/main/sparql",
                f'SELECT (COUNT(*) AS ?c) WHERE {{ ?s <{EX}status> "pending" . }}',
                timeout_s=float(args.timeout_s),
            )
            _, qb, _, _ = sc.sparql_request(
                f"http://127.0.0.1:{port}/main/sparql",
                f'SELECT (COUNT(*) AS ?c) WHERE {{ ?s <{EX}status> "processed" . }}',
                timeout_s=float(args.timeout_s),
            )
            n_pending = _parse_single_int(pb)
            n_proc = _parse_single_int(qb)
            if n_pending != 0 or n_proc != cfg["items"]:
                errors.append(f"bulk update count mismatch: pending={n_pending}, processed={n_proc}, expected={cfg['items']}")
            metrics["bulk_update"] = {
                "http_status": uc,
                "elapsed_s": round(upd_s, 4),
                "triples_mutated": cfg["items"] * 3,
                "triples_per_sec": round((cfg["items"] * 3) / max(1e-6, upd_s), 1),
                "pending_after": n_pending,
                "processed_after": n_proc,
            }

            # ---- Phase B: Federated SERVICE joins ----
            sec_url = f"http://127.0.0.1:{sec_port}/ext/sparql"
            dead_url = f"http://127.0.0.1:{dead_port}/nope/sparql"
            q_basic = (
                f"SELECT ?s ?region ?tier WHERE {{ "
                f"?s <{EX}status> \"processed\" . "
                f"SERVICE <{sec_url}> {{ ?s <{EX}region> ?region ; <{EX}tier> ?tier . }} "
                f"}}"
            )
            q_values = (
                "SELECT ?s ?region WHERE { "
                "VALUES ?s { " + " ".join(f"<{EX}item/{k}>" for k in range(25)) + " } "
                f"?s <{EX}status> \"processed\" . "
                f"SERVICE <{sec_url}> {{ ?s <{EX}region> ?region . }} "
                "}"
            )
            q_silent = (
                "SELECT ?s ?region WHERE { "
                "VALUES ?s { " + " ".join(f"<{EX}item/{k}>" for k in range(10)) + " } "
                f"?s <{EX}status> \"processed\" . "
                f"SERVICE SILENT <{dead_url}> {{ ?s <{EX}region> ?region . }} "
                "}"
            )
            q_fail = (
                "SELECT ?s ?region WHERE { "
                f"VALUES ?s {{ <{EX}item/0> }} "
                f"?s <{EX}status> \"processed\" . "
                f"SERVICE <{dead_url}> {{ ?s <{EX}region> ?region . }} "
                "}"
            )

            fed_metrics: dict[str, Any] = {}
            for name, q, exp_rows in (
                ("service_basic", q_basic, cfg["fed_items"]),
                ("service_values_pushdown", q_values, 25),
                ("service_silent_unreachable", q_silent, 10),
            ):
                samples = []
                got_rows = None
                for _ in range(cfg["warm_runs"]):
                    qc, qbody, qms, _ = sc.sparql_request(f"http://127.0.0.1:{port}/main/sparql", q, timeout_s=float(args.timeout_s))
                    if qc == 200:
                        samples.append(qms)
                        got_rows = _count_tsv_rows(qbody)
                    else:
                        errors.append(f"{name} HTTP {qc}: {qbody[:120].decode('utf-8', errors='replace')}")
                        break
                if got_rows != exp_rows:
                    errors.append(f"{name} row mismatch: expected {exp_rows}, got {got_rows}")
                fed_metrics[name] = {"expected_rows": exp_rows, "observed_rows": got_rows, "latency": sc.latency_summary(samples)}

            # Non-silent unreachable SERVICE must return non-200 error
            fc, _, fms, _ = sc.sparql_request(f"http://127.0.0.1:{port}/main/sparql", q_fail, timeout_s=float(args.timeout_s))
            if fc == 200:
                errors.append("non-silent unreachable SERVICE unexpectedly returned HTTP 200")
            fed_metrics["service_unreachable_nonsilent"] = {"http_status": fc, "failed_as_expected": fc != 200, "elapsed_ms": round(fms, 3)}
            metrics["federation"] = fed_metrics
        finally:
            if pri_srv is not None:
                metrics["primary_resources"] = pri_srv.stop()
            if sec_srv is not None:
                metrics["secondary_resources"] = sec_srv.stop()
    finally:
        if not args.keep_data:
            shutil.rmtree(pri_store, ignore_errors=True)
            shutil.rmtree(pri_data, ignore_errors=True)
            shutil.rmtree(sec_store, ignore_errors=True)
            shutil.rmtree(sec_data, ignore_errors=True)

    entry: dict[str, Any] = {
        "name": "sparkles",
        "status": sc.STATUS_OK if not errors else sc.STATUS_ERROR,
        "note": "; ".join(errors[:4]),
        "metrics": metrics,
        "answer_digests": {},
    }
    if core_pin:
        entry["core_pin"] = core_pin
    return entry


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="scale_update_federation.py",
        description="Bulk single-transaction SPARQL UPDATE and federated SERVICE join benchmark.",
    )
    sc.add_standard_args(
        p, "update_federation",
        default_comparators=DEFAULT_COMPARATORS,
        allowed_comparators=ALLOWED_COMPARATORS,
        scale_choices=sc.HONEST_SCALE_CHOICES,
    )
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    comps = sc.parse_comparators(args.comparators, ALLOWED_COMPARATORS)
    cfg = dict(SCALES[args.scale])
    out_dir = sc.prepare_out_dir("update_federation", args.scale, args.out, allow_overwrite=args.allow_overwrite)
    core_pin = sc.graphdb_sparkles_core_pin(comps, args)

    if args.dry_run:
        results = {}
        for comp in comps:
            avail = bool(sc.find_tool(args.binary)) if comp == "sparkles" else (
                bool(sc.graphdb_resolve_config(args)["available"]) if comp == "graphdb" else False
            )
            entry = sc.dry_run_entry(
                comp, avail,
                [f"{comp}: bulk DELETE/INSERT WHERE ({cfg['items']:,} items) + loopback SERVICE joins + SILENT"],
            )
            if comp == "sparkles" and core_pin:
                entry["core_pin"] = core_pin
            results[comp] = entry
        rec, man, status = sc.write_run_record(
            out_dir, suite="update_federation", scale=args.scale, args=args,
            scale_config=cfg, comparators=results,
        )
        sc.log(f"[dry-run] update_federation ({args.scale}) wrote {rec} and {man}")
        return sc.exit_code_for_status(status)

    sc.enforce_memory_cap_policy(args)
    results = {}
    for i, comp in enumerate(comps):
        if comp == "sparkles":
            sc.log(f"running update_federation comparator: sparkles (scale={args.scale})")
            results[comp] = _eval_sparkles(cfg, args, out_dir, args.port_base + i * 6 + 1, core_pin=core_pin)
        elif comp == "graphdb":
            gdb = sc.graphdb_resolve_config(args)
            results[comp] = sc.unavailable_entry(comp, gdb["reason"] or "graphdb federation benchmark requires loopback secondary repository")
        else:
            results[comp] = sc.unavailable_entry(comp, f"{comp} update/federation hook requires external server setup")

    rec, man, status = sc.write_run_record(
        out_dir, suite="update_federation", scale=args.scale, args=args,
        scale_config=cfg, comparators=results,
    )
    sc.log(f"update_federation ({args.scale}) status={status} -> {rec} ({man})")
    return sc.exit_code_for_status(status)


if __name__ == "__main__":
    raise SystemExit(main())
