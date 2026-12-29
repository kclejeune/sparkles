#!/usr/bin/env python3
"""Multi-tenant server density and high named-graph cardinality benchmark.

Phase A (Multi-tenant density):
- Creates N persistent datasets (smoke: 20; 10m: 50; 100m: 100; 1b: 200) via
  `POST /$/datasets?dbName=t{i}&dbType=tdb2`.
- Loads a small dataset into each via SPARQL UPDATE.
- Measures idle RSS/dataset, active RSS/dataset, and open file descriptors.
- Restarts the server against the same `--data` directory and measures
  cold-open ready time and per-dataset first-query p50/p95/p99.

Phase B (High named-graph cardinality):
- Streams G distinct named graphs (smoke: 500; 10m: 2,500; 100m: 10,000; 1b: 100,000)
  as N-Quads via `sparkles load --create --format nq --loc <store> -`.
- Measures `COUNT(DISTINCT ?g)`, `GRAPH ?g` lookup latency, and GSP
  `PUT`/`GET`/`DELETE` churn on `/{ds}/data?graph=<iri>`.

Comparators: sparkles, jena, and opt-in graphdb
(private local evaluation only; never enabled by default).
"""

from __future__ import annotations

import argparse
import http.client
import os
import shutil
import sys
import time
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any, Iterator

sys.path.insert(0, str(Path(__file__).resolve().parent))
import scale_common as sc  # noqa: E402

DEFAULT_COMPARATORS = ("sparkles", "jena")
ALLOWED_COMPARATORS = (*DEFAULT_COMPARATORS, "graphdb")

SCALES: dict[str, dict[str, Any]] = {
    "smoke": {"datasets": 20, "triples_per_ds": 25, "graphs": 500, "triples_per_graph": 4, "gsp_ops": 30},
    "10m": {"datasets": 50, "triples_per_ds": 200, "graphs": 2_500, "triples_per_graph": 10, "gsp_ops": 100},
    "100m": {"datasets": 100, "triples_per_ds": 500, "graphs": 10_000, "triples_per_graph": 10, "gsp_ops": 200},
    "1b": {"datasets": 200, "triples_per_ds": 1_000, "graphs": 100_000, "triples_per_graph": 10, "gsp_ops": 300},
}

EX = "http://example.org/mt/"


def stream_named_graphs_nq(num_graphs: int, triples_per_graph: int) -> Iterator[str]:
    for g in range(num_graphs):
        giri = f"<{EX}g/{g}>"
        for k in range(triples_per_graph):
            yield f'<{EX}s/{g}/{k}> <{EX}v> "{k}"^^<http://www.w3.org/2001/XMLSchema#integer> {giri} .\n'


def _feed_nq(pipe: Any, num_graphs: int, triples_per_graph: int) -> None:
    buf: list[str] = []
    for line in stream_named_graphs_nq(num_graphs, triples_per_graph):
        buf.append(line)
        if len(buf) >= 1024:
            pipe.write("".join(buf).encode("utf-8"))
            buf.clear()
    if buf:
        pipe.write("".join(buf).encode("utf-8"))


def _tree_rss_and_fds(root_pid: int) -> tuple[int, int]:
    rss_total = 0
    fd_total = 0
    for pid in sc._child_pids(root_pid):
        r, _ = sc.read_proc_rss_kib(pid)
        rss_total += r * 1024
        try:
            fd_total += len(os.listdir(f"/proc/{pid}/fd"))
        except OSError:
            pass
    return rss_total, fd_total


def _gsp_request(method: str, url: str, body: bytes = b"", content_type: str = "", timeout_s: float = 30.0) -> tuple[int, bytes, float]:
    parsed = urllib.parse.urlparse(url)
    host = parsed.hostname or "127.0.0.1"
    port = parsed.port or 80
    path = parsed.path + (f"?{parsed.query}" if parsed.query else "")
    conn = http.client.HTTPConnection(host, port, timeout=timeout_s)
    t0 = time.perf_counter()
    try:
        headers: dict[str, str] = {}
        if content_type:
            headers["Content-Type"] = content_type
        conn.request(method, path, body=body if method in ("PUT", "POST") else None, headers=headers)
        resp = conn.getresponse()
        data = resp.read()
        ms = (time.perf_counter() - t0) * 1000.0
        return resp.status, data, ms
    finally:
        conn.close()


def _parse_single_int(body: bytes) -> int | None:
    lines = body.decode("utf-8", errors="replace").strip().splitlines()
    if len(lines) < 2:
        return None
    tok = lines[1].strip().strip('"').split("^^")[0].strip('"')
    try:
        return int(tok)
    except ValueError:
        return None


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
    data_dir = sc.allocate_store_dir(out_dir, "mt-data")
    ng_store = sc.allocate_store_dir(out_dir, "mt-graphs")
    ng_data = sc.allocate_store_dir(out_dir, "mt-graphs-data")
    logs = out_dir / "logs"
    use_systemd = sc.enforce_memory_cap_policy(args)
    allow_uncapped = args.allow_uncapped
    metrics: dict[str, Any] = {}
    errors: list[str] = []

    try:
        # ---- Phase A: Multi-tenant server density ----
        serve_cmd = sc.apply_core_pin(
            [
                bin_path, "--result-cache-mb", "0", "serve",
                "--data", str(data_dir), "--host", "127.0.0.1", "--port", str(port),
                "--timeout", str(args.timeout_s),
            ],
            core_pin,
        )
        srv = sc.start_managed_server(
            "mt-sparkles", serve_cmd, port,
            f"http://127.0.0.1:{port}/$/datasets",
            f"http://127.0.0.1:{port}/api/v1/server/ready",
            logs / "mt-serve-sparkles.log",
            memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            disk_paths=[data_dir],
        )
        try:
            ok, st = srv.wait_ready(timeout_s=min(300.0, float(args.timeout_s)))
            if not ok:
                return {"name": "sparkles", "status": st, "note": f"mt server not ready ({st})", "metrics": metrics, "answer_digests": {}}
            base_rss, base_fds = _tree_rss_and_fds(srv.proc.pid) if srv.proc else (0, 0)
            create_ms: list[float] = []
            for i in range(cfg["datasets"]):
                name = f"t{i}"
                req = urllib.request.Request(
                    f"http://127.0.0.1:{port}/$/datasets?dbName={name}&dbType=tdb2",
                    data=b"",
                    method="POST",
                )
                t0 = time.perf_counter()
                try:
                    with urllib.request.urlopen(req, timeout=float(args.timeout_s)) as resp:
                        resp.read()
                        if 200 <= resp.status < 300:
                            create_ms.append((time.perf_counter() - t0) * 1000.0)
                        else:
                            errors.append(f"create {name} HTTP {resp.status}")
                            break
                except Exception as exc:  # noqa: BLE001
                    errors.append(f"create {name} failed: {exc}")
                    break
                triples = " ".join(f'<{EX}{name}/e/{k}> <{EX}k> "{k}" .' for k in range(cfg["triples_per_ds"]))
                uc, _, _, _ = sc.sparql_request(
                    f"http://127.0.0.1:{port}/{name}/update",
                    f"INSERT DATA {{ {triples} }}",
                    is_update=True, timeout_s=float(args.timeout_s),
                )
                if not (200 <= uc < 300):
                    errors.append(f"seed {name} HTTP {uc}")
                    break
            idle_rss, idle_fds = _tree_rss_and_fds(srv.proc.pid) if srv.proc else (0, 0)
            active_ms: list[float] = []
            for i in range(len(create_ms)):
                qc, _, qms, _ = sc.sparql_request(
                    f"http://127.0.0.1:{port}/t{i}/sparql",
                    f"SELECT (COUNT(*) AS ?c) WHERE {{ ?s <{EX}k> ?v . }}",
                    timeout_s=float(args.timeout_s),
                )
                if qc == 200:
                    active_ms.append(qms)
                else:
                    errors.append(f"query t{i} HTTP {qc}")
            active_rss, active_fds = _tree_rss_and_fds(srv.proc.pid) if srv.proc else (0, 0)
        finally:
            srv.stop()

        # Restart to measure cold-open across all N datasets
        cold_port = sc.pick_free_port(port + 1)
        cold_cmd = sc.apply_core_pin(
            [
                bin_path, "--result-cache-mb", "0", "serve",
                "--data", str(data_dir), "--host", "127.0.0.1", "--port", str(cold_port),
                "--timeout", str(args.timeout_s),
            ],
            core_pin,
        )
        cold_srv = sc.start_managed_server(
            "mt-cold-sparkles", cold_cmd, cold_port,
            f"http://127.0.0.1:{cold_port}/$/datasets",
            f"http://127.0.0.1:{cold_port}/api/v1/server/ready",
            logs / "mt-cold-serve-sparkles.log",
            memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            disk_paths=[data_dir],
        )
        cold_first_q_ms: list[float] = []
        cold_ready_s = 0.0
        try:
            ok, st = cold_srv.wait_ready(timeout_s=min(300.0, float(args.timeout_s)))
            cold_ready_s = cold_srv.ready_s
            if not ok:
                errors.append(f"cold restart failed ({st})")
            else:
                for i in range(len(create_ms)):
                    qc, _, qms, _ = sc.sparql_request(
                        f"http://127.0.0.1:{cold_port}/t{i}/sparql",
                        f"SELECT (COUNT(*) AS ?c) WHERE {{ ?s <{EX}k> ?v . }}",
                        timeout_s=float(args.timeout_s),
                    )
                    if qc == 200:
                        cold_first_q_ms.append(qms)
                    else:
                        errors.append(f"cold query t{i} HTTP {qc}")
        finally:
            cold_srv.stop()

        n_ds = max(1, len(create_ms))
        metrics["multitenant"] = {
            "datasets_created": len(create_ms),
            "create_latency": sc.latency_summary(create_ms),
            "base_rss_bytes": base_rss,
            "idle_rss_bytes": idle_rss,
            "idle_rss_per_ds_mib": round(max(0, idle_rss - base_rss) / n_ds / (1 << 20), 3),
            "active_rss_bytes": active_rss,
            "active_rss_per_ds_mib": round(max(0, active_rss - base_rss) / n_ds / (1 << 20), 3),
            "base_open_fds": base_fds,
            "idle_open_fds": idle_fds,
            "active_open_fds": active_fds,
            "fds_per_ds": round(max(0, active_fds - base_fds) / n_ds, 2),
            "cold_restart_ready_s": cold_ready_s,
            "cold_first_query_latency": sc.latency_summary(cold_first_q_ms),
            "active_query_latency": sc.latency_summary(active_ms),
        }

        # ---- Phase B: High named-graph cardinality + GSP churn ----
        nq_res = sc.run_managed_command(
            sc.apply_core_pin([bin_path, "load", "--create", "--format", "nq", "--loc", str(ng_store), "-"], core_pin),
            logs / "mt-graphs-load-sparkles.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            unit_name="mt-graphs-load-sparkles", disk_paths=[ng_store],
            feeder=lambda p: _feed_nq(p, cfg["graphs"], cfg["triples_per_graph"]),
        )
        if nq_res.status != sc.STATUS_OK:
            errors.append(f"named-graph load failed: {nq_res.note}")
        else:
            ng_port = sc.pick_free_port(port + 2)
            ng_srv = sc.start_managed_server(
                "mt-graphs-sparkles",
                sc.apply_core_pin(
                    [
                        bin_path, "--result-cache-mb", "0", "serve",
                        "--data", str(ng_data),
                        "--loc", f"graphs={ng_store}", "--host", "127.0.0.1", "--port", str(ng_port),
                        "--timeout", str(args.timeout_s),
                    ],
                    core_pin,
                ),
                ng_port,
                f"http://127.0.0.1:{ng_port}/graphs/sparql",
                f"http://127.0.0.1:{ng_port}/api/v1/server/ready",
                logs / "mt-graphs-serve-sparkles.log",
                memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped,
                disk_paths=[ng_store],
            )
            try:
                ok, st = ng_srv.wait_ready(timeout_s=min(300.0, float(args.timeout_s)))
                if not ok:
                    errors.append(f"ng server not ready ({st})")
                else:
                    gc_code, gc_body, gc_ms, _ = sc.sparql_request(
                        f"http://127.0.0.1:{ng_port}/graphs/sparql",
                        "SELECT (COUNT(DISTINCT ?g) AS ?ng) WHERE { GRAPH ?g { ?s ?p ?o } }",
                        timeout_s=float(args.timeout_s),
                    )
                    got_ng = _parse_single_int(gc_body) if gc_code == 200 else None
                    if got_ng != cfg["graphs"]:
                        errors.append(f"named graph count mismatch: expected {cfg['graphs']}, got {got_ng}")

                    put_ms: list[float] = []
                    get_ms: list[float] = []
                    del_ms: list[float] = []
                    for k in range(cfg["gsp_ops"]):
                        g_iri = f"{EX}churn/{k}"
                        gsp_url = f"http://127.0.0.1:{ng_port}/graphs/data?graph={urllib.parse.quote(g_iri, safe='')}"
                        body = f'<{EX}cs/{k}> <{EX}cv> "{k}" .\n'.encode("utf-8")
                        pc, _, pms = _gsp_request("PUT", gsp_url, body=body, content_type="application/n-triples", timeout_s=float(args.timeout_s))
                        if 200 <= pc < 300:
                            put_ms.append(pms)
                        else:
                            errors.append(f"GSP PUT {k} HTTP {pc}")
                            continue
                        gc2, _, gms2 = _gsp_request("GET", gsp_url, timeout_s=float(args.timeout_s))
                        if gc2 == 200:
                            get_ms.append(gms2)
                        else:
                            errors.append(f"GSP GET {k} HTTP {gc2}")
                        dc, _, dms = _gsp_request("DELETE", gsp_url, timeout_s=float(args.timeout_s))
                        if 200 <= dc < 300:
                            del_ms.append(dms)
                        else:
                            errors.append(f"GSP DELETE {k} HTTP {dc}")
                    metrics["named_graphs"] = {
                        "load_elapsed_s": nq_res.elapsed_s,
                        "expected_graphs": cfg["graphs"],
                        "observed_graphs": got_ng,
                        "count_query_ms": round(gc_ms, 3),
                        "gsp_put_latency": sc.latency_summary(put_ms),
                        "gsp_get_latency": sc.latency_summary(get_ms),
                        "gsp_delete_latency": sc.latency_summary(del_ms),
                    }
            finally:
                metrics["ng_serve_resources"] = ng_srv.stop()
    finally:
        if not args.keep_data:
            shutil.rmtree(data_dir, ignore_errors=True)
            shutil.rmtree(ng_store, ignore_errors=True)
            shutil.rmtree(ng_data, ignore_errors=True)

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
        prog="scale_multitenant.py",
        description="Multi-tenant dataset density and high named-graph cardinality + GSP churn benchmark.",
    )
    sc.add_standard_args(
        p, "multitenant",
        default_comparators=DEFAULT_COMPARATORS,
        allowed_comparators=ALLOWED_COMPARATORS,
        scale_choices=sc.HONEST_SCALE_CHOICES,
    )
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    comps = sc.parse_comparators(args.comparators, ALLOWED_COMPARATORS)
    cfg = dict(SCALES[args.scale])
    out_dir = sc.prepare_out_dir("multitenant", args.scale, args.out, allow_overwrite=args.allow_overwrite)
    core_pin = sc.graphdb_sparkles_core_pin(comps, args)

    if args.dry_run:
        sample = list(stream_named_graphs_nq(5, 2))
        assert len(sample) == 10
        results = {}
        for comp in comps:
            if comp == "sparkles":
                avail = bool(sc.find_tool(args.binary))
            elif comp == "jena":
                avail = bool(sc.find_tool(os.environ.get("FUSEKI", ""), "fuseki-server"))
            else:
                avail = bool(sc.graphdb_resolve_config(args)["available"])
            entry = sc.dry_run_entry(
                comp, avail,
                [f"{comp}: {cfg['datasets']} datasets density + {cfg['graphs']} named graphs + {cfg['gsp_ops']} GSP cycles"],
            )
            if comp == "sparkles" and core_pin:
                entry["core_pin"] = core_pin
            results[comp] = entry
        rec, man, status = sc.write_run_record(
            out_dir, suite="multitenant", scale=args.scale, args=args,
            scale_config=cfg, comparators=results,
        )
        sc.log(f"[dry-run] multitenant ({args.scale}) wrote {rec} and {man}")
        return sc.exit_code_for_status(status)

    sc.enforce_memory_cap_policy(args)
    results = {}
    for i, comp in enumerate(comps):
        if comp == "sparkles":
            sc.log(f"running multitenant comparator: sparkles (scale={args.scale})")
            results[comp] = _eval_sparkles(cfg, args, out_dir, args.port_base + i * 5 + 1, core_pin=core_pin)
        elif comp == "graphdb":
            gdb = sc.graphdb_resolve_config(args)
            results[comp] = sc.unavailable_entry(comp, gdb["reason"] or "graphdb multi-tenant benchmark requires admin repo-creation credentials")
        else:
            sv = sc.find_tool(os.environ.get("FUSEKI", ""), "fuseki-server")
            results[comp] = sc.unavailable_entry(comp, "fuseki-server not found" if not sv else "jena multi-tenant hook requires assembler template config")

    rec, man, status = sc.write_run_record(
        out_dir, suite="multitenant", scale=args.scale, args=args,
        scale_config=cfg, comparators=results,
    )
    sc.log(f"multitenant ({args.scale}) status={status} -> {rec} ({man})")
    return sc.exit_code_for_status(status)


if __name__ == "__main__":
    raise SystemExit(main())
