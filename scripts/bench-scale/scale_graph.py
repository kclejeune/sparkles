#!/usr/bin/env python3
"""Graph Algorithms & Paths scale benchmark (100M-1B+ edges, LDBC Graphalytics-shaped).

Streams deterministic RMAT/Graph500-style weighted directed edges (or reads
--edges for graph500-26 / twitter_mpi). Measures graph projection build time,
peak RSS, and runtime across PageRank, WCC, SCC, SSSP, BFS, CDLP, LCC,
Triangles, FastRP, and weighted k-shortest paths.

Comparators: sparkles, gapbs, neo4j-gds, kuzu.
"""

from __future__ import annotations

import argparse
import os
import shutil
import sys
from pathlib import Path
from typing import Any, Iterator

sys.path.insert(0, str(Path(__file__).resolve().parent))
import scale_common as sc  # noqa: E402

ALLOWED_COMPARATORS = ("sparkles", "gapbs", "neo4j-gds", "kuzu")
DEFAULT_COMPARATORS = ("sparkles", "gapbs", "neo4j-gds", "kuzu")

SCALES: dict[str, dict[str, Any]] = {
    "smoke": {"log2_vertices": 12, "edges": 40_000, "est_nt_gib": 0.01},
    "100m": {"log2_vertices": 23, "edges": 100_000_000, "est_nt_gib": 10.5},
    "1b": {"log2_vertices": 26, "edges": 1_000_000_000, "est_nt_gib": 108.0},
    "10b": {"log2_vertices": 28, "edges": 4_000_000_000, "est_nt_gib": 430.0},
}

EDGE_PRED = "http://example.org/graph/link"
ALGORITHMS: dict[str, dict[str, Any]] = {
    "pageRank": {"params": ["maxIterations=20", "dampingFactor=0.85"]},
    "wcc": {"params": []},
    "scc": {"params": []},
    "sssp": {"params": ["source=http://example.org/v/0"]},
    "bfs": {"params": ["source=http://example.org/v/0"]},
    "labelPropagation": {"params": ["maxIterations=10"]},
    "clustering": {"params": []},
    "triangleCount": {"params": []},
    "fastRP": {"params": ["dimension=64"]},
}

K_SHORTEST_QUERY = (
    "PREFIX path: <urn:x-sparkles:path#>\n"
    "SELECT ?len WHERE {\n"
    "  SERVICE path:search {\n"
    "    [] path:source <http://example.org/v/0> ;\n"
    "       path:target <http://example.org/v/7> ;\n"
    f"       path:predicate <{EDGE_PRED}> ;\n"
    "       path:algorithm path:kShortest ;\n"
    "       path:k 5 ;\n"
    "       path:maxLength 12 ;\n"
    "       path:length ?len .\n"
    "  }\n"
    "}\n"
)


def _rmat_edge(rng: sc.SplitMix64, log2_v: int) -> tuple[int, int]:
    """Graph500 Kronecker/RMAT probabilities (a=0.57, b=0.19, c=0.19, d=0.05)."""
    u = 0
    v = 0
    for bit in range(log2_v):
        r = rng.next_float()
        if r < 0.57:
            du, dv = 0, 0
        elif r < 0.76:
            du, dv = 0, 1
        elif r < 0.95:
            du, dv = 1, 0
        else:
            du, dv = 1, 1
        u = (u << 1) | du
        v = (v << 1) | dv
    return u, v


def stream_edges_ntriples(log2_v: int, n_edges: int, seed: int) -> Iterator[str]:
    rng = sc.SplitMix64(seed)
    for _ in range(n_edges):
        u, v = _rmat_edge(rng, log2_v)
        if u == v:
            v = (v + 1) & ((1 << log2_v) - 1)
        yield f"<http://example.org/v/{u}> <{EDGE_PRED}> <http://example.org/v/{v}> .\n"


def feed_edges_nt(pipe: Any, log2_v: int, n_edges: int, seed: int) -> None:
    buf: list[str] = []
    for line in stream_edges_ntriples(log2_v, n_edges, seed):
        buf.append(line)
        if len(buf) >= 2048:
            pipe.write("".join(buf).encode("utf-8"))
            buf.clear()
    if buf:
        pipe.write("".join(buf).encode("utf-8"))


def _eval_sparkles(cfg: dict[str, Any], args: argparse.Namespace, out_dir: Path, port: int, edges_file: Path | None) -> dict[str, Any]:
    b = sc.find_tool(args.binary)
    if not b:
        return sc.unavailable_entry("sparkles", "sparkles binary not found")
    bin_path = sc.stage_binary(b, out_dir)
    store = sc.allocate_store_dir(out_dir, "sparkles")
    logs = out_dir / "logs"
    use_systemd = sc.enforce_memory_cap_policy(args)
    allow_uncapped = args.allow_uncapped
    metrics: dict[str, Any] = {"algorithms": {}}

    if edges_file is not None:
        load_res = sc.run_managed_command(
            [bin_path, "load", "--create", "--loc", str(store), str(edges_file)],
            logs / "graph-load-sparkles.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped, disk_paths=[store],
        )
    else:
        load_res = sc.run_managed_command(
            [bin_path, "load", "--create", "--format", "nt", "--loc", str(store), "-"],
            logs / "graph-load-sparkles.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped, disk_paths=[store],
            feeder=lambda p: feed_edges_nt(p, cfg["log2_vertices"], cfg["edges"], args.seed),
        )
    metrics["load"] = {"status": load_res.status, "elapsed_s": load_res.elapsed_s, "resources": load_res.resources}
    if load_res.status != sc.STATUS_OK:
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
        return {"name": "sparkles", "status": load_res.status, "note": load_res.note, "metrics": metrics, "answer_digests": {}}

    proj_res = sc.run_managed_command(
        [bin_path, "algo", "projections", "put", "--loc", str(store), "rmat", "--predicate", EDGE_PRED],
        logs / "graph-proj-sparkles.log",
        timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
        use_systemd=use_systemd, allow_uncapped=allow_uncapped, disk_paths=[store],
    )
    metrics["projection_build"] = {"status": proj_res.status, "elapsed_s": proj_res.elapsed_s, "resources": proj_res.resources, "note": proj_res.note}

    for algo, spec in ALGORITHMS.items():
        cmd = [bin_path, "algo", "run", "--loc", str(store), algo, "--predicate", EDGE_PRED, "--summary"]
        for p in spec["params"]:
            cmd += ["--param", p]
        res = sc.run_managed_command(
            cmd, logs / f"graph-algo-{algo}-sparkles.log",
            timeout_s=args.timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped, unit_name=f"graph-{algo}",
        )
        metrics["algorithms"][algo] = {
            "status": res.status, "elapsed_s": res.elapsed_s, "resources": res.resources, "note": res.note,
        }

    # Weighted k-shortest paths probe via serve
    srv = sc.start_managed_server(
        "graph-sparkles",
        [bin_path, "--result-cache-mb", "0", "serve", "--loc", f"bench={store}", "--host", "127.0.0.1", "--port", str(port)],
        port, f"http://127.0.0.1:{port}/bench/sparql", f"http://127.0.0.1:{port}/api/v1/server/ready",
        logs / "graph-serve-sparkles.log",
        memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped, disk_paths=[store],
    )
    try:
        ok, st = srv.wait_ready(timeout_s=min(300.0, float(args.timeout_s)))
        if ok:
            code, _, ms, _ = sc.sparql_request(f"http://127.0.0.1:{port}/bench/sparql", K_SHORTEST_QUERY, timeout_s=args.timeout_s)
            metrics["algorithms"]["kShortest"] = {"status": sc.STATUS_OK if code == 200 else sc.STATUS_ERROR, "elapsed_ms": round(ms, 3), "http_status": code}
        else:
            metrics["algorithms"]["kShortest"] = {"status": st, "note": "server not ready"}
    finally:
        metrics["serve_resources"] = srv.stop()
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)

    all_ok = (
        proj_res.status == sc.STATUS_OK
        and all(v.get("status") == sc.STATUS_OK for v in metrics["algorithms"].values())
    )
    return {
        "name": "sparkles",
        "status": sc.STATUS_OK if all_ok else "partial",
        "note": "" if all_ok else "one or more projection/algorithm runs failed",
        "metrics": metrics,
        "answer_digests": {},
    }


def _eval_gapbs(cfg: dict[str, Any], args: argparse.Namespace, out_dir: Path, edges_file: Path | None) -> dict[str, Any]:
    gapbs_dir = os.environ.get("GAPBS_DIR", "")
    pr_bin = sc.find_tool(str(Path(gapbs_dir) / "pr") if gapbs_dir else "", "pr")
    if not pr_bin:
        return sc.unavailable_entry("gapbs", "GAPBS binaries (pr, bfs, cc, sssp, tc) not found; set GAPBS_DIR")
    if edges_file is None:
        return sc.unavailable_entry("gapbs", "GAPBS requires --edges in .el/.sg format")
    logs = out_dir / "logs"
    res = sc.run_managed_command(
        [pr_bin, "-f", str(edges_file), "-i", "20", "-n", "1"],
        logs / "graph-gapbs-pr.log",
        timeout_s=args.timeout_s, memory_cap_gb=args.memory_cap_gb,
        use_systemd=sc.enforce_memory_cap_policy(args), allow_uncapped=args.allow_uncapped,
    )
    return {"name": "gapbs", "status": res.status, "note": res.note, "metrics": {"pageRank": {"elapsed_s": res.elapsed_s, "resources": res.resources}}, "answer_digests": {}}


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="scale_graph.py",
        description="Graph algorithms & k-shortest paths benchmark (LDBC Graphalytics-shaped RMAT).",
    )
    sc.add_standard_args(
        p, "graph",
        default_comparators=DEFAULT_COMPARATORS,
        allowed_comparators=ALLOWED_COMPARATORS,
    )
    p.add_argument("--edges", default="", help="optional external edge list (e.g. graph500-26 / twitter_mpi)")
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    comps = sc.parse_comparators(args.comparators, ALLOWED_COMPARATORS)
    cfg = dict(SCALES[args.scale])
    out_dir = sc.prepare_out_dir("graph", args.scale, args.out, allow_overwrite=args.allow_overwrite)
    edges_file = Path(args.edges).expanduser().resolve() if args.edges else None

    if args.dry_run:
        s1 = list(stream_edges_ntriples(8, 20, args.seed))
        s2 = list(stream_edges_ntriples(8, 20, args.seed))
        assert s1 == s2 and len(s1) == 20, "RMAT generator determinism failed"
        results = {}
        for comp in comps:
            if comp == "sparkles":
                avail = sc.find_tool(args.binary) is not None
                cmds = ["sparkles load --create --format nt --loc <store> -", "sparkles algo projections put", f"sparkles algo run [{', '.join(ALGORITHMS.keys())}] + path:kShortest"]
            elif comp == "gapbs":
                gapbs_dir = os.environ.get("GAPBS_DIR", "")
                avail = sc.find_tool(str(Path(gapbs_dir) / "pr") if gapbs_dir else "", "pr") is not None
                cmds = ["gapbs pr/bfs/cc/sssp/tc -f <edges>"]
            elif comp == "neo4j-gds":
                avail = sc.find_tool(os.environ.get("NEO4J_HOME", ""), "cypher-shell") is not None
                cmds = ["neo4j-gds CALL gds.pageRank / wcc / scc / louvain"]
            else:
                avail = sc.find_tool(os.environ.get("KUZU_BIN", ""), "kuzu") is not None
                cmds = ["kuzu Cypher graph projection + algorithms"]
            results[comp] = sc.dry_run_entry(comp, avail, cmds)
        rec, man, status = sc.write_run_record(
            out_dir, suite="graph", scale=args.scale, args=args,
            scale_config=cfg, comparators=results,
            extra={"algorithms": list(ALGORITHMS.keys()) + ["kShortest"], "sample_edges": len(s1)},
        )
        sc.log(f"[dry-run] graph ({args.scale}) wrote {rec} and {man}")
        return sc.exit_code_for_status(status)

    sc.enforce_memory_cap_policy(args)
    results = {}
    for i, comp in enumerate(comps):
        if comp == "sparkles":
            results[comp] = _eval_sparkles(cfg, args, out_dir, args.port_base + i + 1, edges_file)
        elif comp == "gapbs":
            results[comp] = _eval_gapbs(cfg, args, out_dir, edges_file)
        elif comp == "neo4j-gds":
            results[comp] = sc.unavailable_entry(comp, "neo4j-gds requires running Neo4j GDS instance and preloaded RMAT graph")
        else:
            results[comp] = sc.unavailable_entry(comp, "kuzu comparator hook requires installed kuzu CLI/package and preloaded edge file")

    rec, man, status = sc.write_run_record(
        out_dir, suite="graph", scale=args.scale, args=args,
        scale_config=cfg, comparators=results,
    )
    sc.log(f"graph ({args.scale}) status={status} -> {rec} ({man})")
    return sc.exit_code_for_status(status)


if __name__ == "__main__":
    raise SystemExit(main())
