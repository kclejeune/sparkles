#!/usr/bin/env python3
"""Vector Search & GraphRAG scale benchmark (768-dimensional vectors).

Streams an entity -> document chunk -> citation KG alongside L2-normalized
768-dim embeddings (or reads raw float32 vectors via --vectors). Measures HNSW
build time, hot RSS, recall@10 vs exact ground truth, QPS, and end-to-end
GraphRAG queries combining 2-3 hop KG traversal, BM25 text match, HNSW kNN,
and ACL/provenance filters.

Comparators: sparkles, qdrant (vector-only HTTP), faiss (vector-only), qlever (KG-only).
"""

from __future__ import annotations

import argparse
import array
import json
import math
import os
import shutil
import struct
import sys
import time
import urllib.request
from pathlib import Path
from typing import Any, Iterator

sys.path.insert(0, str(Path(__file__).resolve().parent))
import scale_common as sc  # noqa: E402

ALLOWED_COMPARATORS = ("sparkles", "qdrant", "faiss", "qlever")
DEFAULT_COMPARATORS = ("sparkles", "qdrant", "faiss", "qlever")

# Suite labels select tiers. The largest raw embedding matrix uses 2.86 GiB,
# leaving room for HNSW, construction scratch, text search and the store.
SCALES: dict[str, dict[str, Any]] = {
    "smoke": {"vectors": 2_000, "dim": 768, "kg_entities": 500, "queries": 25, "k": 10, "ef_search": 64, "est_vec_gib": 0.01},
    "100m": {"vectors": 100_000, "dim": 768, "kg_entities": 10_000_000, "queries": 500, "k": 10, "ef_search": 128, "est_vec_gib": 0.29},
    "1b": {"vectors": 500_000, "dim": 768, "kg_entities": 100_000_000, "queries": 1000, "k": 10, "ef_search": 128, "est_vec_gib": 1.43},
    "10b": {"vectors": 1_000_000, "dim": 768, "kg_entities": 1_000_000_000, "queries": 1000, "k": 10, "ef_search": 256, "est_vec_gib": 2.86},
}

VEC_PRED = "urn:x-bench:emb"
TEXT_PRED = "http://schema.org/text"
CITES_PRED = "http://example.org/cites"
MENTIONS_PRED = "http://example.org/mentions"
ACL_PRED = "http://example.org/aclGroup"
PROV_PRED = "http://www.w3.org/ns/prov#wasDerivedFrom"


def _to_f32_list(vec: list[float]) -> list[float]:
    """Round-trip through IEEE 754 binary32 so Sparkles and Qdrant share identical values."""
    packed = struct.pack(f"<{len(vec)}f", *vec)
    return list(struct.unpack(f"<{len(vec)}f", packed))


def make_unit_vector(rng: sc.SplitMix64, dim: int) -> list[float]:
    raw = [rng.next_gaussian() for _ in range(dim)]
    norm = math.sqrt(sum(v * v for v in raw)) or 1.0
    return _to_f32_list([v / norm for v in raw])


def format_vec_literal(vec: list[float]) -> str:
    return "[" + ",".join(f"{v:.9g}" for v in vec) + "]"


def _iter_vectors(n_vectors: int, dim: int, seed: int, vectors_file: Path | None) -> Iterator[list[float]]:
    if vectors_file is not None:
        if not vectors_file.is_file():
            raise FileNotFoundError(f"vectors file not found: {vectors_file}")
        count = 0
        for vec in _read_f32_vectors(vectors_file, dim, n_vectors):
            count += 1
            yield vec
        if count < n_vectors:
            raise ValueError(f"vectors file {vectors_file} yielded {count} vectors (< requested {n_vectors}) for dim={dim}")
        return
    rng = sc.SplitMix64(seed)
    for _ in range(n_vectors):
        yield make_unit_vector(rng, dim)


def stream_graphrag_ntriples(
    n_vectors: int, dim: int, n_entities: int, seed: int, vectors_file: Path | None = None
) -> Iterator[str]:
    rng = sc.SplitMix64(seed ^ 0x51F15EED)
    acl_groups = ("public", "team-a", "team-b", "restricted")
    for i, vec in enumerate(_iter_vectors(n_vectors, dim, seed, vectors_file)):
        chunk = f"<http://example.org/chunk/{i}>"
        ent = i % max(1, n_entities)
        cited = rng.next_int(max(1, n_vectors))
        acl = acl_groups[rng.next_int(len(acl_groups))]
        src = rng.next_int(max(1, n_entities // 4))
        yield f"{chunk} <{MENTIONS_PRED}> <http://example.org/entity/{ent}> .\n"
        yield f"{chunk} <{CITES_PRED}> <http://example.org/chunk/{cited}> .\n"
        yield f'{chunk} <{ACL_PRED}> "{acl}" .\n'
        yield f"{chunk} <{PROV_PRED}> <http://example.org/source/{src}> .\n"
        yield f'{chunk} <{TEXT_PRED}> "distributed graph retrieval chunk {i} citing entity {ent}"@en .\n'
        yield f'{chunk} <{VEC_PRED}> "{format_vec_literal(vec)}"^^<urn:x-sparkles:vector> .\n'


def feed_graphrag(
    pipe: Any, n_vectors: int, dim: int, n_entities: int, seed: int, vectors_file: Path | None = None
) -> None:
    buf: list[str] = []
    for line in stream_graphrag_ntriples(n_vectors, dim, n_entities, seed, vectors_file=vectors_file):
        buf.append(line)
        if len(buf) >= 256:
            pipe.write("".join(buf).encode("utf-8"))
            buf.clear()
    if buf:
        pipe.write("".join(buf).encode("utf-8"))


def build_query_vectors(n_queries: int, dim: int, seed: int) -> list[str]:
    rng = sc.SplitMix64(seed ^ 0xA5A5A5A5)
    return [format_vec_literal(make_unit_vector(rng, dim)) for _ in range(n_queries)]


def _read_f32_vectors(path: Path, dim: int, limit: int) -> Iterator[list[float]]:
    nbytes = dim * 4
    with path.open("rb") as fh:
        for _ in range(limit):
            raw = fh.read(nbytes)
            if len(raw) < nbytes:
                break
            arr = array.array("f")
            arr.frombytes(raw)
            if sys.byteorder != "little":
                arr.byteswap()
            yield list(arr)


def _sparkles_vector_query(vec_lit: str, k: int, opt: str) -> str:
    return (
        "SELECT ?s ?score WHERE {\n"
        f'  (?s ?score) <urn:x-sparkles:vectorSearch> (<{VEC_PRED}> "{vec_lit}"^^<urn:x-sparkles:vector> {k} "{opt}") .\n'
        "}\n"
    )


def _sparkles_graphrag_query(vec_lit: str, k: int, ef: int) -> str:
    return (
        "PREFIX text: <http://jena.apache.org/text#>\n"
        "PREFIX prov: <http://www.w3.org/ns/prov#>\n"
        "SELECT ?chunk ?ent ?cited ?src ?vscore WHERE {\n"
        f'  (?chunk ?vscore) <urn:x-sparkles:vectorSearch> (<{VEC_PRED}> "{vec_lit}"^^<urn:x-sparkles:vector> {k} "ef:{ef}") .\n'
        f'  (?chunk ?tscore) text:query ("distributed graph" {k * 4}) .\n'
        f"  ?chunk <{ACL_PRED}> \"public\" ;\n"
        f"         <{PROV_PRED}> ?src ;\n"
        f"         <{MENTIONS_PRED}> ?ent ;\n"
        f"         <{CITES_PRED}>/<{CITES_PRED}> ?cited .\n"
        "}\n"
        f"LIMIT {k}\n"
    )


def _eval_sparkles(
    tools: dict[str, str],
    cfg: dict[str, Any],
    args: argparse.Namespace,
    out_dir: Path,
    port: int,
    vectors_file: Path | None,
) -> dict[str, Any]:
    store = sc.allocate_store_dir(out_dir, "sparkles")
    logs = out_dir / "logs"
    use_systemd = sc.enforce_memory_cap_policy(args)
    allow_uncapped = args.allow_uncapped
    bin_path = sc.stage_binary(tools["bin"], out_dir)
    metrics: dict[str, Any] = {"vectors_source": str(vectors_file) if vectors_file else f"synthetic:seed={args.seed}"}

    load_res = sc.run_managed_command(
        [bin_path, "load", "--create", "--format", "nt", "--loc", str(store), "-"],
        logs / "graphrag-load-sparkles.log",
        timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
        use_systemd=use_systemd, allow_uncapped=allow_uncapped,
        unit_name="graphrag-load-sparkles", disk_paths=[store],
        feeder=lambda p: feed_graphrag(p, cfg["vectors"], cfg["dim"], cfg["kg_entities"], args.seed, vectors_file=vectors_file),
    )
    metrics["load"] = {"status": load_res.status, "elapsed_s": load_res.elapsed_s, "resources": load_res.resources}
    if load_res.status != sc.STATUS_OK:
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
        return {"name": "sparkles", "status": load_res.status, "note": load_res.note, "metrics": metrics, "answer_digests": {}}

    text_res = sc.run_managed_command(
        [bin_path, "index", "text", "build", "--loc", str(store), "--predicate", TEXT_PRED, "--language", "en"],
        logs / "graphrag-text-sparkles.log",
        timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
        use_systemd=use_systemd, allow_uncapped=allow_uncapped, disk_paths=[store],
    )
    metrics["text_index"] = {"status": text_res.status, "elapsed_s": text_res.elapsed_s, "resources": text_res.resources}
    if text_res.status != sc.STATUS_OK:
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
        return {"name": "sparkles", "status": text_res.status, "note": f"text index failed: {text_res.note}", "metrics": metrics, "answer_digests": {}}

    vec_mem_mb = max(1024, (args.memory_cap_gb - 4) * 1024)
    vec_res = sc.run_managed_command(
        [
            bin_path, "--vector-memory-mb", str(vec_mem_mb),
            "index", "vector", "create", "--loc", str(store),
            "--name", "emb", "--predicate", VEC_PRED, "--dim", str(cfg["dim"]),
            "--m", str(args.hnsw_m), "--ef-construction", str(args.ef_construction),
        ],
        logs / "graphrag-hnsw-sparkles.log",
        timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
        use_systemd=use_systemd, allow_uncapped=allow_uncapped,
        unit_name="graphrag-hnsw-sparkles", disk_paths=[store],
    )
    metrics["hnsw_build"] = {"status": vec_res.status, "elapsed_s": vec_res.elapsed_s, "resources": vec_res.resources}
    if vec_res.status != sc.STATUS_OK:
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
        return {"name": "sparkles", "status": vec_res.status, "note": vec_res.note, "metrics": metrics, "answer_digests": {}}

    serve_cmd = [
        bin_path, "--vector-memory-mb", str(vec_mem_mb), "--result-cache-mb", "0",
        "serve", "--loc", f"bench={store}", "--host", "127.0.0.1", "--port", str(port),
        "--timeout", str(args.timeout_s),
    ]
    endpoint = f"http://127.0.0.1:{port}/bench/sparql"
    ready = f"http://127.0.0.1:{port}/api/v1/server/ready"
    srv = sc.start_managed_server(
        "graphrag-sparkles", serve_cmd, port, endpoint, ready,
        logs / "graphrag-serve-sparkles.log",
        memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped,
        disk_paths=[store],
    )
    try:
        ok, st = srv.wait_ready(timeout_s=min(600.0, float(args.timeout_s)))
        if not ok:
            return {"name": "sparkles", "status": st, "note": f"server not ready ({st})", "metrics": metrics, "answer_digests": {}}

        qvecs = build_query_vectors(cfg["queries"], cfg["dim"], args.seed)
        k, ef = cfg["k"], cfg["ef_search"]
        truth_sets: list[set[str]] = []
        exact_ms: list[float] = []
        hnsw_sets: list[set[str]] = []
        hnsw_ms: list[float] = []
        rag_ms: list[float] = []
        rag_errors = 0

        for vl in qvecs:
            c1, b1, ms1, _ = sc.sparql_request(endpoint, _sparkles_vector_query(vl, k, "exact:true"), timeout_s=args.timeout_s)
            if c1 == 200:
                rows = set(b1.decode("utf-8", errors="replace").splitlines()[1:]) - {""}
                truth_sets.append(rows)
                exact_ms.append(ms1)
            else:
                rag_errors += 1
            c2, b2, ms2, _ = sc.sparql_request(endpoint, _sparkles_vector_query(vl, k, f"ef:{ef}"), timeout_s=args.timeout_s)
            if c2 == 200:
                rows = set(b2.decode("utf-8", errors="replace").splitlines()[1:]) - {""}
                hnsw_sets.append(rows)
                hnsw_ms.append(ms2)
            else:
                rag_errors += 1
            c3, _, ms3, _ = sc.sparql_request(endpoint, _sparkles_graphrag_query(vl, k, ef), timeout_s=args.timeout_s)
            if c3 == 200:
                rag_ms.append(ms3)
            else:
                rag_errors += 1

        hits = sum(len(a & b) for a, b in zip(hnsw_sets, truth_sets))
        denom = sum(len(b) for b in truth_sets) or 1
        total_hnsw_s = sum(hnsw_ms) / 1000.0 or 1.0
        metrics["recall_at_k"] = round(hits / denom, 4)
        metrics["hnsw_qps"] = round(len(hnsw_ms) / total_hnsw_s, 2)
        metrics["exact_latency"] = sc.latency_summary(exact_ms)
        metrics["hnsw_latency"] = sc.latency_summary(hnsw_ms)
        metrics["graphrag_e2e_latency"] = sc.latency_summary(rag_ms)
        metrics["query_errors"] = rag_errors
        q_status = sc.STATUS_OK if rag_errors == 0 else "partial"
    finally:
        metrics["serve_resources"] = srv.stop()
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
    return {"name": "sparkles", "status": q_status, "note": "" if rag_errors == 0 else f"{rag_errors} query errors", "metrics": metrics, "answer_digests": {}}


def _check_qdrant(endpoint: str) -> bool:
    if not endpoint:
        return False
    try:
        with urllib.request.urlopen(f"{endpoint.rstrip('/')}/collections", timeout=3.0) as resp:
            return 200 <= resp.status < 300
    except Exception:  # noqa: BLE001
        return False


def _run_qdrant(endpoint: str, cfg: dict[str, Any], args: argparse.Namespace, vectors_file: Path | None) -> dict[str, Any]:
    base = endpoint.rstrip("/")
    coll = f"sparkles_bench_{args.scale}"
    req = urllib.request.Request(
        f"{base}/collections/{coll}",
        data=json.dumps({"vectors": {"size": cfg["dim"], "distance": "Cosine"}}).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="PUT",
    )
    t0 = time.monotonic()
    with urllib.request.urlopen(req, timeout=args.timeout_s) as resp:
        _ = resp.read()
    batch_sz = 100
    pts: list[dict[str, Any]] = []
    for idx, vec in enumerate(_iter_vectors(cfg["vectors"], cfg["dim"], args.seed, vectors_file)):
        pts.append({"id": idx, "vector": vec})
        if len(pts) >= batch_sz:
            ureq = urllib.request.Request(
                f"{base}/collections/{coll}/points?wait=true",
                data=json.dumps({"points": pts}).encode("utf-8"),
                headers={"Content-Type": "application/json"},
                method="PUT",
            )
            with urllib.request.urlopen(ureq, timeout=args.timeout_s) as resp:
                _ = resp.read()
            pts.clear()
    if pts:
        ureq = urllib.request.Request(
            f"{base}/collections/{coll}/points?wait=true",
            data=json.dumps({"points": pts}).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="PUT",
        )
        with urllib.request.urlopen(ureq, timeout=args.timeout_s) as resp:
            _ = resp.read()
    build_s = time.monotonic() - t0
    qrng = sc.SplitMix64(args.seed ^ 0xA5A5A5A5)
    search_ms: list[float] = []
    for _ in range(cfg["queries"]):
        qv = make_unit_vector(qrng, cfg["dim"])
        sreq = urllib.request.Request(
            f"{base}/collections/{coll}/points/search",
            data=json.dumps({"vector": qv, "limit": cfg["k"]}).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        ts = time.perf_counter()
        with urllib.request.urlopen(sreq, timeout=args.timeout_s) as resp:
            _ = resp.read()
        search_ms.append((time.perf_counter() - ts) * 1000.0)
    return {
        "name": "qdrant",
        "status": sc.STATUS_OK,
        "note": "vector-only comparator using identical vector stream",
        "metrics": {"build_s": round(build_s, 3), "hnsw_latency": sc.latency_summary(search_ms)},
        "answer_digests": {},
    }


def _check_faiss() -> bool:
    try:
        import importlib.util
        return importlib.util.find_spec("faiss") is not None
    except Exception:  # noqa: BLE001
        return False


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="scale_graphrag.py",
        description="Vector HNSW (768-dim) & end-to-end GraphRAG scale benchmark.",
    )
    sc.add_standard_args(
        p, "graphrag",
        default_comparators=DEFAULT_COMPARATORS,
        allowed_comparators=ALLOWED_COMPARATORS,
    )
    p.add_argument("--vector-count", type=int, help="override the number of generated or file-backed vectors")
    p.add_argument("--kg-entities", type=int, help="override the entity ID space")
    p.add_argument("--vectors", default="", help="optional raw float32 binary vector file")
    p.add_argument("--hnsw-m", type=int, default=16, help="HNSW graph degree M (default: 16)")
    p.add_argument("--ef-construction", type=int, default=128, help="HNSW efConstruction (default: 128)")
    p.add_argument("--qdrant-url", default=os.environ.get("QDRANT_URL", ""), help="optional Qdrant HTTP URL")
    return p


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    comps = sc.parse_comparators(args.comparators, ALLOWED_COMPARATORS)
    cfg = dict(SCALES[args.scale])
    if args.vector_count is not None:
        if args.vector_count < 1:
            parser.error("--vector-count must be positive")
        cfg["vectors"] = args.vector_count
        cfg["est_vec_gib"] = cfg["vectors"] * cfg["dim"] * 4 / 2**30
    if args.kg_entities is not None:
        if args.kg_entities < 1:
            parser.error("--kg-entities must be positive")
        cfg["kg_entities"] = args.kg_entities
    out_dir = sc.prepare_out_dir("graphrag", args.scale, args.out, allow_overwrite=args.allow_overwrite)
    vectors_file = Path(args.vectors).expanduser().resolve() if args.vectors else None
    if vectors_file is not None:
        cfg["external_vectors"] = str(vectors_file)

    if args.dry_run:
        s1 = list(stream_graphrag_ntriples(2, 16, 10, args.seed))
        s2 = list(stream_graphrag_ntriples(2, 16, 10, args.seed))
        assert s1 == s2 and len(s1) > 0, "graphrag generator determinism failed"
        results = {}
        for comp in comps:
            if comp == "sparkles":
                avail = sc.find_tool(args.binary) is not None
                cmds = [
                    "sparkles load --create --format nt --loc <store> -  # streamed KG + 768-dim vectors",
                    "sparkles index text build --loc <store> --predicate http://schema.org/text",
                    f"sparkles index vector create --dim {cfg['dim']} --m {args.hnsw_m} --ef-construction {args.ef_construction}",
                ]
            elif comp == "qdrant":
                avail = _check_qdrant(args.qdrant_url)
                cmds = [f"qdrant PUT /collections/sparkles_bench_{args.scale} (vector-only)"]
            elif comp == "faiss":
                avail = _check_faiss()
                cmds = ["faiss IndexHNSWFlat build + search (vector-only)"]
            else:
                avail = sc.find_tool(os.environ.get("QSERVER", ""), "qlever-server") is not None
                cmds = ["qlever KG-only 2-3 hop citation traversal"]
            results[comp] = sc.dry_run_entry(comp, avail, cmds)
        rec, man, status = sc.write_run_record(
            out_dir, suite="graphrag", scale=args.scale, args=args,
            scale_config=cfg, comparators=results,
            extra={"sample_lines": len(s1)},
        )
        sc.log(f"[dry-run] graphrag ({args.scale}) wrote {rec} and {man}")
        return sc.exit_code_for_status(status)

    sc.enforce_memory_cap_policy(args)
    results = {}
    for i, comp in enumerate(comps):
        if comp == "sparkles":
            b = sc.find_tool(args.binary)
            results[comp] = (
                _eval_sparkles({"bin": b}, cfg, args, out_dir, args.port_base + i + 1, vectors_file)
                if b else sc.unavailable_entry(comp, "sparkles binary not found")
            )
        elif comp == "qdrant":
            results[comp] = (
                _run_qdrant(args.qdrant_url, cfg, args, vectors_file)
                if _check_qdrant(args.qdrant_url)
                else sc.unavailable_entry(comp, "set --qdrant-url to a running Qdrant instance")
            )
        elif comp == "faiss":
            results[comp] = (
                sc.unavailable_entry(comp, "faiss detected; pass dedicated vector harness or external runner for 10M-100M build")
                if _check_faiss()
                else sc.unavailable_entry(comp, "faiss python package not installed (stdlib-only host)")
            )
        else:
            results[comp] = sc.unavailable_entry(comp, "qlever KG-only hook requires pre-materialized KG dump via scale_core.py")

    rec, man, status = sc.write_run_record(
        out_dir, suite="graphrag", scale=args.scale, args=args,
        scale_config=cfg, comparators=results,
    )
    sc.log(f"graphrag ({args.scale}) status={status} -> {rec} ({man})")
    return sc.exit_code_for_status(status)


if __name__ == "__main__":
    raise SystemExit(main())
