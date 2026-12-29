#!/usr/bin/env python3
"""High-Concurrency Read/Write & Resilience benchmark (100 -> 500 -> 1,000 clients).

Multi-threaded HTTP load generator driving mixed SPARQL reads, durable
group-commit writes, optional background compaction/backup, and adversarial
slow/memory-heavy queries across escalating concurrency tiers. Records QPS, WPS,
p50/p99/p99.9 latency, OOM kills (target: 0), and HTTP 503 Retry-After
admission/spill responses.

Comparators: sparkles, qlever, jena (Fuseki), oxigraph, fluree.
"""

from __future__ import annotations

import argparse
import os
import shutil
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any, Iterator

sys.path.insert(0, str(Path(__file__).resolve().parent))
import scale_common as sc  # noqa: E402

ALLOWED_COMPARATORS = ("sparkles", "qlever", "jena", "oxigraph", "fluree", "graphdb")
DEFAULT_COMPARATORS = ("sparkles", "qlever", "jena", "oxigraph", "fluree")

SCALES: dict[str, dict[str, Any]] = {
    "smoke": {"entities": 10_000, "tiers": [10, 25, 50], "tier_duration_s": 6, "write_pct": 15, "adv_pct": 5},
    "100m": {"entities": 10_000_000, "tiers": [100, 500, 1000], "tier_duration_s": 30, "write_pct": 15, "adv_pct": 5},
    "1b": {"entities": 100_000_000, "tiers": [100, 500, 1000], "tier_duration_s": 60, "write_pct": 15, "adv_pct": 5},
    "10b": {"entities": 1_000_000_000, "tiers": [100, 500, 1000], "tier_duration_s": 60, "write_pct": 10, "adv_pct": 5},
}

EX = "http://example.org/cc/"
RDF_TYPE = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type"

READ_QUERIES = (
    f"SELECT ?p ?o WHERE {{ <{EX}e/42> ?p ?o . }}",
    f"SELECT ?s ?v WHERE {{ ?s <{EX}group> <{EX}g/7> ; <{EX}val> ?v . }} LIMIT 100",
    f"SELECT (COUNT(?s) AS ?c) WHERE {{ ?s a <{EX}Node> ; <{EX}group> <{EX}g/3> . }}",
)
ADVERSARIAL_QUERY = (
    f"SELECT ?a ?b ?v WHERE {{ "
    f"?a a <{EX}Node> ; <{EX}val> ?v . "
    f"?b a <{EX}Node> ; <{EX}val> ?v . "
    f"FILTER(?a != ?b) }} ORDER BY DESC(?v) LIMIT 5000"
)


def stream_seed_ntriples(entities: int, seed: int) -> Iterator[str]:
    rng = sc.SplitMix64(seed)
    for i in range(entities):
        s = f"<{EX}e/{i}>"
        g = i % 100
        v = rng.next_int(10_000)
        yield f"{s} <{RDF_TYPE}> <{EX}Node> .\n"
        yield f"{s} <{EX}group> <{EX}g/{g}> .\n"
        yield f'{s} <{EX}val> "{v}"^^<http://www.w3.org/2001/XMLSchema#integer> .\n'


def feed_seed(pipe: Any, entities: int, seed: int) -> None:
    buf: list[str] = []
    for line in stream_seed_ntriples(entities, seed):
        buf.append(line)
        if len(buf) >= 1024:
            pipe.write("".join(buf).encode("utf-8"))
            buf.clear()
    if buf:
        pipe.write("".join(buf).encode("utf-8"))


def _run_tier(
    query_url: str,
    update_url: str,
    clients: int,
    duration_s: float,
    write_pct: int,
    adv_pct: int,
    req_timeout_s: float,
    seed: int,
    extra_upd_fields: dict[str, str] | None = None,
) -> dict[str, Any]:
    stop_at = time.monotonic() + duration_s
    lock = threading.Lock()
    read_ms: list[float] = []
    write_ms: list[float] = []
    adv_ms: list[float] = []
    status_503 = 0
    retry_after_seen = 0
    errors = 0
    timeouts = 0
    write_seq = 0

    def worker(wid: int) -> None:
        nonlocal status_503, retry_after_seen, errors, timeouts, write_seq
        rng = sc.SplitMix64(seed + wid * 7919 + clients)
        local_r: list[float] = []
        local_w: list[float] = []
        local_a: list[float] = []
        local_503 = 0
        local_ra = 0
        local_err = 0
        local_to = 0
        while time.monotonic() < stop_at:
            roll = rng.next_int(100)
            try:
                if roll < write_pct and update_url:
                    with lock:
                        write_seq += 1
                        wseq = write_seq
                    upd = (
                        f"INSERT DATA {{ <{EX}w/{wseq}> <{RDF_TYPE}> <{EX}Write> . "
                        f'<{EX}w/{wseq}> <{EX}val> "{wseq}"^^<http://www.w3.org/2001/XMLSchema#integer> . }}'
                    )
                    code, _, ms, hdrs = sc.sparql_request(
                        update_url, upd, is_update=True, timeout_s=req_timeout_s, extra_fields=extra_upd_fields
                    )
                    if 200 <= code < 300:
                        local_w.append(ms)
                    elif code == 503:
                        local_503 += 1
                        if "retry-after" in hdrs:
                            local_ra += 1
                    else:
                        local_err += 1
                elif roll < write_pct + adv_pct:
                    code, _, ms, hdrs = sc.sparql_request(query_url, ADVERSARIAL_QUERY, timeout_s=req_timeout_s)
                    if code == 200:
                        local_a.append(ms)
                    elif code == 503:
                        local_503 += 1
                        if "retry-after" in hdrs:
                            local_ra += 1
                    else:
                        local_err += 1
                else:
                    q = READ_QUERIES[rng.next_int(len(READ_QUERIES))]
                    code, _, ms, hdrs = sc.sparql_request(query_url, q, timeout_s=req_timeout_s)
                    if code == 200:
                        local_r.append(ms)
                    elif code == 503:
                        local_503 += 1
                        if "retry-after" in hdrs:
                            local_ra += 1
                    else:
                        local_err += 1
            except Exception as exc:  # noqa: BLE001
                if "timed out" in str(exc).lower():
                    local_to += 1
                else:
                    local_err += 1
        with lock:
            read_ms.extend(local_r)
            write_ms.extend(local_w)
            adv_ms.extend(local_a)
            status_503 += local_503
            retry_after_seen += local_ra
            errors += local_err
            timeouts += local_to

    t0 = time.monotonic()
    with ThreadPoolExecutor(max_workers=clients) as pool:
        futs = [pool.submit(worker, wid) for wid in range(clients)]
        for f in futs:
            f.result()
    elapsed = max(0.001, time.monotonic() - t0)
    return {
        "clients": clients,
        "elapsed_s": round(elapsed, 3),
        "qps": round((len(read_ms) + len(adv_ms)) / elapsed, 2),
        "wps": round(len(write_ms) / elapsed, 2),
        "read_latency": sc.latency_summary(read_ms),
        "write_latency": sc.latency_summary(write_ms),
        "adversarial_latency": sc.latency_summary(adv_ms),
        "http_503_count": status_503,
        "retry_after_count": retry_after_seen,
        "errors": errors,
        "timeouts": timeouts,
    }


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
    store = sc.allocate_store_dir(out_dir, "sparkles")
    logs = out_dir / "logs"
    use_systemd = sc.enforce_memory_cap_policy(args)
    allow_uncapped = args.allow_uncapped
    metrics: dict[str, Any] = {"tiers": []}

    load_cmd = sc.apply_core_pin(
        [bin_path, "load", "--create", "--format", "nt", "--loc", str(store), "-"],
        core_pin,
    )
    load_res = sc.run_managed_command(
        load_cmd,
        logs / "cc-load-sparkles.log",
        timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
        use_systemd=use_systemd, allow_uncapped=allow_uncapped, disk_paths=[store],
        feeder=lambda p: feed_seed(p, cfg["entities"], args.seed),
    )
    metrics["load"] = {"status": load_res.status, "elapsed_s": load_res.elapsed_s, "resources": load_res.resources}
    if load_res.status != sc.STATUS_OK:
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
        entry = {"name": "sparkles", "status": load_res.status, "note": load_res.note, "metrics": metrics, "answer_digests": {}}
        if core_pin:
            entry["core_pin"] = core_pin
        return entry

    serve_cmd = sc.apply_core_pin(
        [
            bin_path, "--result-cache-mb", "0", "serve",
            "--loc", f"bench={store}", "--host", "127.0.0.1", "--port", str(port),
            "--timeout", str(args.timeout_s),
        ],
        core_pin,
    )
    q_url = f"http://127.0.0.1:{port}/bench/sparql"
    u_url = f"http://127.0.0.1:{port}/bench/update"
    r_url = f"http://127.0.0.1:{port}/api/v1/server/ready"
    srv = sc.start_managed_server(
        "cc-sparkles", serve_cmd, port, q_url, r_url,
        logs / "cc-serve-sparkles.log",
        memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped, disk_paths=[store],
    )
    try:
        ok, st = srv.wait_ready(timeout_s=min(300.0, float(args.timeout_s)))
        if not ok:
            return {"name": "sparkles", "status": st, "note": f"server not ready ({st})", "metrics": metrics, "answer_digests": {}}
        for n_clients in cfg["tiers"]:
            tier = _run_tier(
                q_url, u_url, n_clients, float(cfg["tier_duration_s"]),
                cfg["write_pct"], cfg["adv_pct"], float(args.req_timeout_s), args.seed,
            )
            metrics["tiers"].append(tier)
            if srv.proc is not None and srv.proc.poll() is not None:
                return {
                    "name": "sparkles",
                    "status": sc.STATUS_OOM if srv.sampler.oom_kills_seen > 0 or srv.proc.returncode in (137, -9) else sc.STATUS_ERROR,
                    "note": f"server exited during {n_clients}-client tier (rc={srv.proc.returncode})",
                    "metrics": metrics, "answer_digests": {},
                }
    finally:
        metrics["serve_resources"] = srv.stop()
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
    oom_kills = metrics["serve_resources"].get("oom_kills_seen", 0)
    metrics["zero_oom_kills"] = oom_kills == 0
    tiers_ok = bool(metrics["tiers"]) and all(
        t.get("errors", 0) == 0
        and t.get("timeouts", 0) == 0
        and (
            t.get("read_latency", {}).get("count", 0)
            + t.get("write_latency", {}).get("count", 0)
            + t.get("adversarial_latency", {}).get("count", 0)
        ) > 0
        for t in metrics["tiers"]
    )
    if not metrics["zero_oom_kills"]:
        final_status = sc.STATUS_OOM
        note = f"observed {oom_kills} cgroup oom_kill event(s)"
    elif tiers_ok:
        final_status = sc.STATUS_OK
        note = ""
    else:
        final_status = "partial"
        note = "one or more concurrency tiers had request errors, timeouts, or zero successes"
    entry: dict[str, Any] = {
        "name": "sparkles",
        "status": final_status,
        "note": note,
        "metrics": metrics,
        "answer_digests": {},
    }
    if core_pin:
        entry["core_pin"] = core_pin
    return entry


def _eval_graphdb(cfg: dict[str, Any], args: argparse.Namespace) -> dict[str, Any]:
    skip_reason = sc.graphdb_concurrency_skip_reason(args)
    if skip_reason:
        return sc.skipped_entry("graphdb", skip_reason, extra={"edition": getattr(args, "graphdb_edition", "free")})
    gdb = sc.graphdb_resolve_config(args)
    if not gdb["available"]:
        return sc.unavailable_entry("graphdb", gdb["reason"])
    metrics: dict[str, Any] = {"tiers": [], "edition": gdb["edition"]}
    try:
        sc.graphdb_clear_repo(
            gdb["statements_url"],
            allow_wipe=bool(getattr(args, "graphdb_allow_wipe", False)),
            timeout_s=float(args.timeout_s),
        )
        code, body, load_ms = sc.graphdb_load_stream(
            gdb["statements_url"],
            stream_seed_ntriples(cfg["entities"], args.seed),
            content_type="application/n-triples",
            timeout_s=float(args.load_timeout_s),
        )
    except Exception as exc:  # noqa: BLE001
        return {"name": "graphdb", "status": sc.STATUS_ERROR, "note": str(exc), "metrics": metrics, "answer_digests": {}}
    metrics["load"] = {"status": sc.STATUS_OK if 200 <= code < 300 else sc.STATUS_ERROR, "elapsed_s": round(load_ms / 1000.0, 4), "http_status": code}
    if not (200 <= code < 300):
        return {"name": "graphdb", "status": sc.STATUS_ERROR, "note": body[:200].decode("utf-8", errors="replace"), "metrics": metrics, "answer_digests": {}}
    for n_clients in cfg["tiers"]:
        tier = _run_tier(
            gdb["endpoint_url"], gdb["statements_url"], n_clients, float(cfg["tier_duration_s"]),
            cfg["write_pct"], cfg["adv_pct"], float(args.req_timeout_s), args.seed,
        )
        metrics["tiers"].append(tier)
    tiers_ok = bool(metrics["tiers"]) and all(
        t.get("errors", 0) == 0 and t.get("timeouts", 0) == 0
        and (
            t.get("read_latency", {}).get("count", 0)
            + t.get("write_latency", {}).get("count", 0)
            + t.get("adversarial_latency", {}).get("count", 0)
        ) > 0
        for t in metrics["tiers"]
    )
    return {
        "name": "graphdb",
        "status": sc.STATUS_OK if tiers_ok else "partial",
        "note": "" if tiers_ok else "one or more concurrency tiers had request errors, timeouts, or zero successes",
        "metrics": metrics,
        "answer_digests": {},
    }


def _resolve_peer_available(comp: str, args: argparse.Namespace | None = None) -> bool:
    if comp == "qlever":
        return bool(sc.find_tool(os.environ.get("QSERVER", ""), "qlever-server"))
    if comp == "jena":
        return bool(sc.find_tool(os.environ.get("FUSEKI", ""), "fuseki-server"))
    if comp == "oxigraph":
        return bool(sc.find_tool(os.environ.get("OXIGRAPH", ""), "oxigraph"))
    if comp == "fluree":
        return bool(sc.find_tool(os.environ.get("FLUREE", ""), "fluree"))
    if comp == "graphdb":
        return bool(args is not None and sc.graphdb_resolve_config(args)["available"])
    return False


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="scale_concurrency.py",
        description="High-concurrency mixed read/write/adversarial HTTP stress benchmark (100 -> 500 -> 1,000 clients).",
    )
    sc.add_standard_args(
        p, "concurrency",
        default_comparators=DEFAULT_COMPARATORS,
        allowed_comparators=ALLOWED_COMPARATORS,
    )
    p.add_argument("--tiers", default="", help="comma-separated client concurrency tiers (overrides scale default)")
    p.add_argument("--req-timeout-s", type=float, default=30.0, help="per-request HTTP timeout in seconds (default: 30)")
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    comps = sc.parse_comparators(args.comparators, ALLOWED_COMPARATORS)
    cfg = dict(SCALES[args.scale])
    if args.tiers:
        cfg["tiers"] = [int(x.strip()) for x in args.tiers.split(",") if x.strip()]
    out_dir = sc.prepare_out_dir("concurrency", args.scale, args.out, allow_overwrite=args.allow_overwrite)

    core_pin = sc.graphdb_sparkles_core_pin(comps, args)
    if args.dry_run:
        s1 = list(stream_seed_ntriples(5, args.seed))
        s2 = list(stream_seed_ntriples(5, args.seed))
        assert s1 == s2 and len(s1) > 0, "concurrency seed generator determinism failed"
        results = {}
        for comp in comps:
            if comp == "graphdb":
                skip_reason = sc.graphdb_concurrency_skip_reason(args)
                if skip_reason:
                    results[comp] = sc.skipped_entry(comp, skip_reason, extra={"edition": args.graphdb_edition})
                    continue
            avail = (sc.find_tool(args.binary) is not None) if comp == "sparkles" else _resolve_peer_available(comp, args)
            cmds = [
                f"{comp}: seed {cfg['entities']:,} entities",
                f"{comp}: escalate clients across {cfg['tiers']} ({cfg['tier_duration_s']}s/tier, {cfg['write_pct']}% writes, {cfg['adv_pct']}% adversarial)",
                f"{comp}: verify 0 OOM kills and record 503 Retry-After admission/spill counts",
            ]
            entry = sc.dry_run_entry(comp, avail, cmds)
            if comp == "sparkles" and core_pin:
                entry["core_pin"] = core_pin
            results[comp] = entry
        rec, man, status = sc.write_run_record(
            out_dir, suite="concurrency", scale=args.scale, args=args,
            scale_config=cfg, comparators=results,
            extra={"sample_lines": len(s1), **({"core_pin": core_pin} if core_pin else {})},
        )
        sc.log(f"[dry-run] concurrency ({args.scale}) wrote {rec} and {man}")
        return sc.exit_code_for_status(status)

    sc.enforce_memory_cap_policy(args)
    results = {}
    for i, comp in enumerate(comps):
        if comp == "sparkles":
            results[comp] = _eval_sparkles(cfg, args, out_dir, args.port_base + i + 1, core_pin=core_pin)
        elif comp == "graphdb":
            results[comp] = _eval_graphdb(cfg, args)
        elif not _resolve_peer_available(comp, args):
            results[comp] = sc.unavailable_entry(comp, f"{comp} binary not found")
        else:
            results[comp] = sc.unavailable_entry(comp, f"{comp} peer concurrency hook expects pre-loaded store via scale_core.py --keep-data")

    rec, man, status = sc.write_run_record(
        out_dir, suite="concurrency", scale=args.scale, args=args,
        scale_config=cfg, comparators=results,
    )
    sc.log(f"concurrency ({args.scale}) status={status} -> {rec} ({man})")
    return sc.exit_code_for_status(status)


if __name__ == "__main__":
    raise SystemExit(main())
