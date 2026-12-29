#!/usr/bin/env python3
"""Incremental Computation scale benchmark (100M-1B+ base + 100 active views + SHACL/ShEx guards).

Seeds a deterministic base store, registers 100 diverse incremental views
(20 BGP, 20 correlated EXISTS, 20 GROUP BY, 20 OPTIONAL, 20 entailed RDFS/RL),
enables SHACL/ShEx write guards, and drives sustained 1K-10K triples/s write
bursts while measuring commit-to-view p50/p95/p99 latency, view RAM, and guard
latency vs full recompute.

Comparators: sparkles, feldera, oxigraph, jena (Fuseki).
"""

from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import shutil
import sys
import time
import urllib.request
from pathlib import Path
from typing import Any, Iterator

sys.path.insert(0, str(Path(__file__).resolve().parent))
import scale_common as sc  # noqa: E402

ALLOWED_COMPARATORS = ("sparkles", "feldera", "oxigraph", "jena")
DEFAULT_COMPARATORS = ("sparkles", "feldera", "oxigraph", "jena")

SCALES: dict[str, dict[str, Any]] = {
    "smoke": {"base_entities": 5_000, "views": 100, "write_tps": 1_000, "burst_s": 5, "batch_triples": 100},
    "100m": {"base_entities": 10_000_000, "views": 100, "write_tps": 2_000, "burst_s": 60, "batch_triples": 100},
    "1b": {"base_entities": 100_000_000, "views": 100, "write_tps": 5_000, "burst_s": 120, "batch_triples": 250},
    "10b": {"base_entities": 1_000_000_000, "views": 100, "write_tps": 10_000, "burst_s": 180, "batch_triples": 500},
}

EX = "http://example.org/inc/"
RDF_NS = "http://www.w3.org/1999/02/22-rdf-syntax-ns#"
RDF_TYPE = f"{RDF_NS}type"
RDFS_SUBCLASS = "http://www.w3.org/2000/01/rdf-schema#subClassOf"

SHACL_GUARD_TTL = f"""@prefix ex: <{EX}> .
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .

ex:ItemShape a sh:NodeShape ;
  sh:targetClass ex:Item ;
  sh:property [ sh:path ex:category ; sh:minCount 1 ; sh:maxCount 1 ] ;
  sh:property [ sh:path ex:amount ; sh:datatype xsd:integer ; sh:minInclusive 0 ] .
"""


def build_views(count: int = 100) -> list[tuple[str, str, str]]:
    """Return list of (name, family, sparql_query) across 5 balanced view families."""
    views: list[tuple[str, str, str]] = []
    prefix = f"PREFIX ex: <{EX}>\nPREFIX rdf: <{RDF_NS}>\n"
    for idx in range(count):
        fam_i = idx % 5
        cat = idx % 20
        if fam_i == 0:
            q = (
                prefix
                + f"SELECT ?s ?amt WHERE {{ ?s a ex:Item ; ex:category ex:cat{cat} ; ex:amount ?amt . }}"
            )
            views.append((f"v_bgp_{idx:03d}", "bgp", q))
        elif fam_i == 1:
            q = (
                prefix
                + f"SELECT ?s WHERE {{ ?s a ex:Item ; ex:category ex:cat{cat} . "
                + "FILTER EXISTS { ?s ex:verified true . } }"
            )
            views.append((f"v_exists_{idx:03d}", "correlated_exists", q))
        elif fam_i == 2:
            q = (
                prefix
                + f"SELECT ?bucket (COUNT(?s) AS ?cnt) (SUM(?amt) AS ?tot) WHERE {{ "
                + f"?s a ex:Item ; ex:category ex:cat{cat} ; ex:bucket ?bucket ; ex:amount ?amt . }} "
                + "GROUP BY ?bucket"
            )
            views.append((f"v_groupby_{idx:03d}", "group_by", q))
        elif fam_i == 3:
            q = (
                prefix
                + f"SELECT ?s ?amt ?note WHERE {{ ?s a ex:Item ; ex:category ex:cat{cat} ; ex:amount ?amt . "
                + "OPTIONAL { ?s ex:note ?note . } }"
            )
            views.append((f"v_optional_{idx:03d}", "optional", q))
        else:
            q = (
                prefix
                + f"SELECT ?s ?amt WHERE {{ ?s a ex:SuperItem ; ex:category ex:cat{cat} ; ex:amount ?amt . }}"
            )
            views.append((f"v_entailed_{idx:03d}", "entailed_rdfs", q))
    return views


def stream_base_ntriples(entities: int, seed: int) -> Iterator[str]:
    rng = sc.SplitMix64(seed)
    yield f"<{EX}Item> <{RDFS_SUBCLASS}> <{EX}SuperItem> .\n"
    for i in range(entities):
        s = f"<{EX}item/{i}>"
        cat = i % 20
        bucket = i % 64
        amt = rng.next_int(1000)
        yield f"{s} <{RDF_TYPE}> <{EX}Item> .\n"
        yield f"{s} <{EX}category> <{EX}cat{cat}> .\n"
        yield f'{s} <{EX}bucket> "{bucket}"^^<http://www.w3.org/2001/XMLSchema#integer> .\n'
        yield f'{s} <{EX}amount> "{amt}"^^<http://www.w3.org/2001/XMLSchema#integer> .\n'
        if i % 3 == 0:
            yield f'{s} <{EX}verified> "true"^^<http://www.w3.org/2001/XMLSchema#boolean> .\n'
        if i % 5 == 0:
            yield f'{s} <{EX}note> "note-{i}" .\n'


def feed_base(pipe: Any, entities: int, seed: int) -> None:
    buf: list[str] = []
    for line in stream_base_ntriples(entities, seed):
        buf.append(line)
        if len(buf) >= 1024:
            pipe.write("".join(buf).encode("utf-8"))
            buf.clear()
    if buf:
        pipe.write("".join(buf).encode("utf-8"))


def _make_insert_batch(start_id: int, n_items: int, seed: int) -> str:
    rng = sc.SplitMix64(seed + start_id)
    lines = ["INSERT DATA {"]
    for j in range(n_items):
        eid = start_id + j
        s = f"<{EX}burst/{eid}>"
        cat = eid % 20
        bucket = eid % 64
        amt = rng.next_int(500)
        lines.append(f"  {s} <{RDF_TYPE}> <{EX}Item> .")
        lines.append(f"  {s} <{EX}category> <{EX}cat{cat}> .")
        lines.append(f'  {s} <{EX}bucket> "{bucket}"^^<http://www.w3.org/2001/XMLSchema#integer> .')
        lines.append(f'  {s} <{EX}amount> "{amt}"^^<http://www.w3.org/2001/XMLSchema#integer> .')
    lines.append("}")
    return "\n".join(lines)


def _fetch_json(url: str, timeout_s: float = 10.0) -> dict[str, Any] | None:
    try:
        with urllib.request.urlopen(url, timeout=timeout_s) as resp:
            if resp.status == 200:
                return json.loads(resp.read().decode("utf-8"))
    except Exception:  # noqa: BLE001
        pass
    return None


def _wait_views_current(base_url: str, expected: int, timeout_s: float) -> tuple[bool, int, int]:
    """Poll GET /$/views/bench until all views are current (commits==0) or timeout.

    Returns (all_current, total_state_bytes, suspended_or_failed_count).
    """
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        data = _fetch_json(f"{base_url}/$/views/bench", timeout_s=10.0)
        if data and isinstance(data.get("views"), list):
            views = data["views"]
            bad = sum(1 for v in views if v.get("state") in ("suspended", "failed"))
            state_bytes = sum(int(v.get("stateBytes") or 0) for v in views)
            pending = sum(
                1 for v in views
                if v.get("state") in ("building", "behind") or int(v.get("commits") or 0) > 0
            )
            if len(views) >= expected and pending == 0 and bad == 0:
                return True, state_bytes, bad
            if bad > 0 and pending == 0:
                return False, state_bytes, bad
        time.sleep(0.05)
    data = _fetch_json(f"{base_url}/$/views/bench", timeout_s=10.0)
    views = data.get("views", []) if data else []
    bad = sum(1 for v in views if v.get("state") in ("suspended", "failed"))
    state_bytes = sum(int(v.get("stateBytes") or 0) for v in views)
    return False, state_bytes, bad


def _eval_sparkles(cfg: dict[str, Any], args: argparse.Namespace, out_dir: Path, port: int) -> dict[str, Any]:
    b = sc.find_tool(args.binary)
    if not b:
        return sc.unavailable_entry("sparkles", "sparkles binary not found")
    bin_path = sc.stage_binary(b, out_dir)
    store = sc.allocate_store_dir(out_dir, "sparkles")
    logs = out_dir / "logs"
    use_systemd = sc.enforce_memory_cap_policy(args)
    allow_uncapped = args.allow_uncapped
    metrics: dict[str, Any] = {}

    load_res = sc.run_managed_command(
        [bin_path, "load", "--create", "--format", "nt", "--loc", str(store), "-"],
        logs / "inc-load-sparkles.log",
        timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
        use_systemd=use_systemd, allow_uncapped=allow_uncapped, disk_paths=[store],
        feeder=lambda p: feed_base(p, cfg["base_entities"], args.seed),
    )
    metrics["load"] = {"status": load_res.status, "elapsed_s": load_res.elapsed_s, "resources": load_res.resources}
    if load_res.status != sc.STATUS_OK:
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
        return {"name": "sparkles", "status": load_res.status, "note": load_res.note, "metrics": metrics, "answer_digests": {}}

    # Enable RDFS entailment schema file for entailed_rdfs views
    rdfs_file = out_dir / "rdfs-schema.ttl"
    rdfs_file.write_text(
        f"@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n"
        f"@prefix ex: <{EX}> .\n"
        f"ex:Item rdfs:subClassOf ex:SuperItem .\n",
        encoding="utf-8",
    )

    # Enable SHACL write guard (reject mode)
    shapes_file = out_dir / "guard-shapes.ttl"
    shapes_file.write_text(SHACL_GUARD_TTL, encoding="utf-8")
    guard_res = sc.run_managed_command(
        [bin_path, "validation", "--loc", str(store), "--mode", "reject", "--timeout", "60", "--shapes", str(shapes_file)],
        logs / "inc-guard-sparkles.log",
        timeout_s=args.timeout_s, memory_cap_gb=args.memory_cap_gb,
        use_systemd=use_systemd, allow_uncapped=allow_uncapped,
    )
    metrics["guard_enable"] = {"status": guard_res.status, "elapsed_s": guard_res.elapsed_s, "note": guard_res.note}

    # Register 100 incremental views offline before serving
    views = build_views(cfg["views"])
    t_reg0 = time.monotonic()
    reg_ok = 0
    for vname, _, vq in views:
        vr = sc.run_managed_command(
            [bin_path, "views", "put", "--loc", str(store), vname, vq],
            logs / "inc-views-put.log",
            timeout_s=args.timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
        )
        if vr.status == sc.STATUS_OK:
            reg_ok += 1
    metrics["views_registered"] = {"requested": len(views), "succeeded": reg_ok, "elapsed_s": round(time.monotonic() - t_reg0, 3)}

    # --views-memory-mb and --rdfs belong AFTER `serve`.
    views_mem_mb = max(512, (args.memory_cap_gb - 6) * 256)
    serve_cmd = [
        bin_path, "--result-cache-mb", "0",
        "serve", "--loc", f"bench={store}",
        "--rdfs", f"bench={rdfs_file}",
        "--views-memory-mb", str(views_mem_mb),
        "--host", "127.0.0.1", "--port", str(port),
    ]
    base_url = f"http://127.0.0.1:{port}"
    upd_url = f"{base_url}/bench/update"
    sparql_url = f"{base_url}/bench/sparql"
    ready_url = f"{base_url}/api/v1/server/ready"
    srv = sc.start_managed_server(
        "inc-sparkles", serve_cmd, port, sparql_url, ready_url,
        logs / "inc-serve-sparkles.log",
        memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped, disk_paths=[store],
    )
    try:
        ok, st = srv.wait_ready(timeout_s=min(300.0, float(args.timeout_s)))
        if not ok:
            return {"name": "sparkles", "status": st, "note": f"server not ready ({st})", "metrics": metrics, "answer_digests": {}}

        init_ok, init_bytes, init_bad = _wait_views_current(base_url, reg_ok, min(120.0, float(args.timeout_s)))
        metrics["initial_views_sync"] = {"all_current": init_ok, "state_bytes": init_bytes, "bad_views": init_bad}
        if not init_ok:
            return {
                "name": "sparkles",
                "status": sc.STATUS_ERROR,
                "note": f"initial view sync failed (bad_views={init_bad}, expected={reg_ok})",
                "metrics": metrics,
                "answer_digests": {},
            }

        # Drive serialized commit + view catch-up batches, recording update ACK,
        # post-ACK commit-to-view catch-up, and total submit-to-view latencies separately.
        items_per_batch = max(1, cfg["batch_triples"] // 4)
        batches_per_s = max(1.0, cfg["write_tps"] / (items_per_batch * 4))
        interval_s = 1.0 / batches_per_s
        ack_ms: list[float] = []
        c2v_ms: list[float] = []
        s2v_ms: list[float] = []
        errors = 0
        catchup_timeouts = 0
        triples_sent = 0
        last_state_bytes = init_bytes
        burst_t0 = time.monotonic()
        t_end = burst_t0 + cfg["burst_s"]
        seq = 0
        while time.monotonic() < t_end:
            tick = time.monotonic()
            upd = _make_insert_batch(seq * items_per_batch, items_per_batch, args.seed)
            seq += 1
            try:
                t_send = time.perf_counter()
                code, _, ms, _ = sc.sparql_request(upd_url, upd, is_update=True, timeout_s=args.timeout_s)
                t_ack = time.perf_counter()
                if 200 <= code < 300:
                    ack_ms.append(ms)
                    triples_sent += items_per_batch * 4
                    synced, sb, _ = _wait_views_current(base_url, reg_ok, min(30.0, float(args.timeout_s)))
                    t_sync = time.perf_counter()
                    last_state_bytes = sb
                    if synced:
                        c2v_ms.append((t_sync - t_ack) * 1000.0)
                        s2v_ms.append((t_sync - t_send) * 1000.0)
                    else:
                        catchup_timeouts += 1
                else:
                    errors += 1
            except Exception:  # noqa: BLE001
                errors += 1
            rem = interval_s - (time.monotonic() - tick)
            if rem > 0:
                time.sleep(rem)
        burst_elapsed_s = max(0.001, time.monotonic() - burst_t0)

        # Compare one incremental view read vs equivalent full recompute query
        view_read_q = (
            "PREFIX view: <urn:x-sparkles:view#>\n"
            'SELECT * WHERE { SERVICE view:read { [] view:name "v_groupby_002" ; view:bind ?bucket, ?cnt, ?tot } }\n'
        )
        c_vr, _, inc_read_ms, _ = sc.sparql_request(sparql_url, view_read_q, timeout_s=args.timeout_s)
        c_fr, _, recompute_ms, _ = sc.sparql_request(sparql_url, views[2][2], timeout_s=args.timeout_s)
        stats = _fetch_json(f"{base_url}/$/stats/bench")
        metrics["burst"] = {
            "mode": "serialized-commit-and-catchup",
            "target_tps": cfg["write_tps"],
            "achieved_tps": round(triples_sent / burst_elapsed_s, 2),
            "triples_committed": triples_sent,
            "batches": seq,
            "errors": errors,
            "catchup_timeouts": catchup_timeouts,
            "update_ack_latency": sc.latency_summary(ack_ms),
            "commit_to_view_latency": sc.latency_summary(c2v_ms),
            "submit_to_view_latency": sc.latency_summary(s2v_ms),
            "view_state_bytes": last_state_bytes,
            "view_read_status": c_vr,
            "view_read_ms": round(inc_read_ms, 3),
            "full_recompute_status": c_fr,
            "full_recompute_ms": round(recompute_ms, 3),
            "server_stats": stats,
        }
    finally:
        metrics["serve_resources"] = srv.stop()
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
    all_ok = (
        init_ok
        and guard_res.status == sc.STATUS_OK
        and reg_ok == len(views)
        and errors == 0
        and catchup_timeouts == 0
        and c_vr == 200
        and c_fr == 200
    )
    return {
        "name": "sparkles",
        "status": sc.STATUS_OK if all_ok else "partial",
        "note": "" if all_ok else f"reg_ok={reg_ok}/{len(views)} errors={errors} catchup_timeouts={catchup_timeouts}",
        "metrics": metrics,
        "answer_digests": {},
    }


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="scale_incremental.py",
        description="100 active incremental views + SHACL/ShEx write guards under sustained write bursts.",
    )
    sc.add_standard_args(
        p, "incremental",
        default_comparators=DEFAULT_COMPARATORS,
        allowed_comparators=ALLOWED_COMPARATORS,
    )
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    comps = sc.parse_comparators(args.comparators, ALLOWED_COMPARATORS)
    cfg = dict(SCALES[args.scale])
    out_dir = sc.prepare_out_dir("incremental", args.scale, args.out, allow_overwrite=args.allow_overwrite)

    if args.dry_run:
        views = build_views(cfg["views"])
        s1 = list(stream_base_ntriples(5, args.seed))
        s2 = list(stream_base_ntriples(5, args.seed))
        assert s1 == s2 and len(views) == 100, "incremental generator/view determinism failed"
        fam_counts: dict[str, int] = {}
        for _, fam, _ in views:
            fam_counts[fam] = fam_counts.get(fam, 0) + 1
        results = {}
        for comp in comps:
            if comp == "sparkles":
                avail = sc.find_tool(args.binary) is not None
                cmds = ["sparkles load --create --format nt -", "sparkles validation --mode reject", f"register {len(views)} views + {cfg['write_tps']} triples/s burst (serve --rdfs --views-memory-mb)"]
            elif comp == "feldera":
                avail = sc.find_tool(os.environ.get("FELDERA_BIN", ""), "fda", "pipeline-manager") is not None
                cmds = ["feldera SQL materialized view pipeline comparison"]
            elif comp == "oxigraph":
                avail = sc.find_tool(os.environ.get("OXIGRAPH", ""), "oxigraph") is not None
                cmds = ["oxigraph full-recompute baseline (no native incremental views)"]
            else:
                avail = sc.find_tool(os.environ.get("FUSEKI", ""), "fuseki-server") is not None
                cmds = ["fuseki full-recompute baseline (no native incremental views)"]
            results[comp] = sc.dry_run_entry(comp, avail, cmds)
        rec, man, status = sc.write_run_record(
            out_dir, suite="incremental", scale=args.scale, args=args,
            scale_config=cfg, comparators=results,
            extra={"view_families": fam_counts, "sample_lines": len(s1)},
        )
        sc.log(f"[dry-run] incremental ({args.scale}) wrote {rec} and {man}")
        return sc.exit_code_for_status(status)

    sc.enforce_memory_cap_policy(args)
    results = {}
    for i, comp in enumerate(comps):
        if comp == "sparkles":
            results[comp] = _eval_sparkles(cfg, args, out_dir, args.port_base + i + 1)
        elif comp == "feldera":
            results[comp] = sc.unavailable_entry(comp, "feldera pipeline manager hook requires running Feldera instance (FELDERA_URL)")
        else:
            results[comp] = sc.unavailable_entry(comp, f"{comp} lacks native incremental SPARQL views; run full-recompute baseline via scale_core.py")

    rec, man, status = sc.write_run_record(
        out_dir, suite="incremental", scale=args.scale, args=args,
        scale_config=cfg, comparators=results,
    )
    sc.log(f"incremental ({args.scale}) status={status} -> {rec} ({man})")
    return sc.exit_code_for_status(status)


if __name__ == "__main__":
    raise SystemExit(main())
