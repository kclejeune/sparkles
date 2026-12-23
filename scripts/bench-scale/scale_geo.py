#!/usr/bin/env python3
"""GeoSPARQL / Spatial scale benchmark.

Streams OSM-shaped WKT POINT features and multi-ring administrative POLYGON
boundaries (with inner exclusion rings) or reads --input. Measures spatial
index build time, peak RSS, on-disk size, point-in-polygon (PIP), sfTouches,
sfIntersects, distance/kNN joins, and combined SPARQL attribute joins.

Comparators: sparkles, postgis, qlever (GeoSPARQL).
"""

from __future__ import annotations

import argparse
import json
import math
import os
import shutil
import sys
import time
from pathlib import Path
from typing import Any, Iterator

sys.path.insert(0, str(Path(__file__).resolve().parent))
import scale_common as sc  # noqa: E402

ALLOWED_COMPARATORS = ("sparkles", "postgis", "qlever")
DEFAULT_COMPARATORS = ("sparkles", "postgis", "qlever")

# Suite labels select tiers. Keep the largest synthetic tier at 10M
# geometries, leaving over 400 bytes per geometry in a 4 GiB index budget.
SCALES: dict[str, dict[str, Any]] = {
    "smoke": {"points": 10_000, "polygons": 100, "est_nt_gib": 0.01, "warm_runs": 3},
    "100m": {"points": 995_000, "polygons": 5_000, "est_nt_gib": 0.6, "warm_runs": 5},
    "1b": {"points": 4_975_000, "polygons": 25_000, "est_nt_gib": 3.0, "warm_runs": 3},
    "10b": {"points": 9_950_000, "polygons": 50_000, "est_nt_gib": 6.0, "warm_runs": 3},
}

GEO = "http://www.opengis.net/ont/geosparql#"
GEOF = "http://www.opengis.net/def/function/geosparql/"
UOM = "http://www.opengis.net/def/uom/OGC/1.0/"
EX = "http://example.org/geo/"

QUERIES: dict[str, str] = {
    "point-in-polygon": (
        f"PREFIX geo: <{GEO}>\nPREFIX geof: <{GEOF}>\n"
        "SELECT (COUNT(?pt) AS ?cnt) WHERE {\n"
        f"  <{EX}poly/0> geo:hasGeometry/geo:asWKT ?pw .\n"
        "  ?pt a <http://example.org/geo/POI> ; geo:hasGeometry/geo:asWKT ?w .\n"
        "  FILTER(geof:sfWithin(?w, ?pw))\n"
        "}\n"
    ),
    "sf-touches": (
        f"PREFIX geo: <{GEO}>\nPREFIX geof: <{GEOF}>\n"
        "SELECT ?a ?b WHERE {\n"
        "  ?a a <http://example.org/geo/AdminRegion> ; geo:hasGeometry/geo:asWKT ?wa .\n"
        "  ?b a <http://example.org/geo/AdminRegion> ; geo:hasGeometry/geo:asWKT ?wb .\n"
        "  FILTER(?a != ?b && geof:sfTouches(?wa, ?wb))\n"
        "} LIMIT 500\n"
    ),
    "sf-intersects-join": (
        f"PREFIX geo: <{GEO}>\nPREFIX geof: <{GEOF}>\n"
        "SELECT ?pt ?reg WHERE {\n"
        "  ?reg a <http://example.org/geo/AdminRegion> ; geo:hasGeometry/geo:asWKT ?rw .\n"
        "  ?pt a <http://example.org/geo/POI> ; geo:hasGeometry/geo:asWKT ?pw .\n"
        "  FILTER(geof:sfIntersects(?pw, ?rw))\n"
        "} LIMIT 1000\n"
    ),
    "distance-knn": (
        f"PREFIX geo: <{GEO}>\nPREFIX geof: <{GEOF}>\nPREFIX uom: <{UOM}>\n"
        "SELECT ?pt ?d WHERE {\n"
        "  ?pt a <http://example.org/geo/POI> ; geo:hasGeometry/geo:asWKT ?w .\n"
        f'  BIND(geof:distance(?w, "POINT(8.54 47.37)"^^geo:wktLiteral, uom:metre) AS ?d)\n'
        "} ORDER BY ASC(?d) LIMIT 50\n"
    ),
    "attr-spatial-join": (
        f"PREFIX geo: <{GEO}>\nPREFIX geof: <{GEOF}>\nPREFIX ex: <{EX}>\n"
        "SELECT ?pt ?cat ?reg WHERE {\n"
        "  ?pt a ex:POI ; ex:category \"hospital\" ; geo:hasGeometry/geo:asWKT ?pw .\n"
        "  ?reg a ex:AdminRegion ; ex:level 2 ; geo:hasGeometry/geo:asWKT ?rw .\n"
        "  FILTER(geof:sfWithin(?pw, ?rw))\n"
        "} LIMIT 500\n"
    ),
}

POI_CATS = ("hospital", "school", "station", "cafe", "park", "library", "shop", "museum")


def _ring_polygon_wkt(cx: float, cy: float, half: float, hole_ratio: float = 0.25) -> str:
    outer = (
        f"({cx - half:.6f} {cy - half:.6f}, {cx + half:.6f} {cy - half:.6f}, "
        f"{cx + half:.6f} {cy + half:.6f}, {cx - half:.6f} {cy + half:.6f}, "
        f"{cx - half:.6f} {cy - half:.6f})"
    )
    ih = half * hole_ratio
    inner = (
        f"({cx - ih:.6f} {cy - ih:.6f}, {cx - ih:.6f} {cy + ih:.6f}, "
        f"{cx + ih:.6f} {cy + ih:.6f}, {cx + ih:.6f} {cy - ih:.6f}, "
        f"{cx - ih:.6f} {cy - ih:.6f})"
    )
    return f"POLYGON({outer}, {inner})"


def stream_geo_ntriples(n_points: int, n_polygons: int, seed: int) -> Iterator[str]:
    rng = sc.SplitMix64(seed)
    grid = max(1, int(math.ceil(math.sqrt(max(1, n_polygons)))))
    span = 12.0  # lon [2..14], lat [42..54]
    cell = span / grid
    for pid in range(n_polygons):
        gx = pid % grid
        gy = pid // grid
        cx = 2.0 + (gx + 0.5) * cell
        cy = 42.0 + (gy + 0.5) * cell
        level = 1 if pid % 10 == 0 else 2
        wkt = _ring_polygon_wkt(cx, cy, cell * 0.5)
        reg = f"<{EX}poly/{pid}>"
        geom = f"<{EX}poly-geom/{pid}>"
        yield f"{reg} <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <{EX}AdminRegion> .\n"
        yield f'{reg} <{EX}level> "{level}"^^<http://www.w3.org/2001/XMLSchema#integer> .\n'
        yield f"{reg} <{GEO}hasGeometry> {geom} .\n"
        yield f'{geom} <{GEO}asWKT> "{wkt}"^^<{GEO}wktLiteral> .\n'
    for i in range(n_points):
        lon = 2.0 + rng.next_float() * span
        lat = 42.0 + rng.next_float() * span
        cat = POI_CATS[rng.next_int(len(POI_CATS))]
        pt = f"<{EX}poi/{i}>"
        geom = f"<{EX}poi-geom/{i}>"
        yield f"{pt} <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <{EX}POI> .\n"
        yield f'{pt} <{EX}category> "{cat}" .\n'
        yield f"{pt} <{GEO}hasGeometry> {geom} .\n"
        yield f'{geom} <{GEO}asWKT> "POINT({lon:.6f} {lat:.6f})"^^<{GEO}wktLiteral> .\n'


def feed_geo(pipe: Any, n_points: int, n_polygons: int, seed: int) -> None:
    buf: list[str] = []
    for line in stream_geo_ntriples(n_points, n_polygons, seed):
        buf.append(line)
        if len(buf) >= 1024:
            pipe.write("".join(buf).encode("utf-8"))
            buf.clear()
    if buf:
        pipe.write("".join(buf).encode("utf-8"))


def _run_sparql_suite(endpoint: str, runs: int, timeout_s: int, extra: dict[str, str] | None = None) -> tuple[dict[str, Any], dict[str, Any], str]:
    timings: dict[str, Any] = {}
    digests: dict[str, Any] = {}
    for qname, qtext in QUERIES.items():
        try:
            code, body, _, _ = sc.sparql_request(endpoint, qtext, timeout_s=timeout_s, extra_fields=extra)
        except Exception as exc:  # noqa: BLE001
            timings[qname] = {"status": sc.STATUS_TIMEOUT if "timed out" in str(exc).lower() else sc.STATUS_ERROR, "note": str(exc)}
            continue
        if code != 200:
            timings[qname] = {"status": sc.STATUS_ERROR, "http_status": code, "note": body[:200].decode("utf-8", errors="replace")}
            continue
        digests[qname] = sc.digest_tsv_answer(body)
        samples: list[float] = []
        fail_note = ""
        for _ in range(runs):
            try:
                c2, _, ms, _ = sc.sparql_request(endpoint, qtext, timeout_s=timeout_s, extra_fields=extra)
            except Exception as exc:  # noqa: BLE001
                fail_note = str(exc)
                break
            if c2 != 200:
                fail_note = f"HTTP {c2}"
                break
            samples.append(ms)
        ok_all = len(samples) == runs
        timings[qname] = {
            "status": sc.STATUS_OK if ok_all else sc.STATUS_ERROR,
            "completed_runs": len(samples),
            "expected_runs": runs,
            "note": "" if ok_all else fail_note,
            "latency": sc.latency_summary(samples),
        }
    st = sc.STATUS_OK if all(v.get("status") == sc.STATUS_OK for v in timings.values()) else "partial"
    return timings, digests, st


def _eval_sparkles(cfg: dict[str, Any], args: argparse.Namespace, out_dir: Path, port: int, input_file: Path | None) -> dict[str, Any]:
    b = sc.find_tool(args.binary)
    if not b:
        return sc.unavailable_entry("sparkles", "sparkles binary not found")
    bin_path = sc.stage_binary(b, out_dir)
    store = sc.allocate_store_dir(out_dir, "sparkles")
    logs = out_dir / "logs"
    use_systemd = sc.enforce_memory_cap_policy(args)
    allow_uncapped = args.allow_uncapped
    metrics: dict[str, Any] = {}

    if input_file is not None:
        load_res = sc.run_managed_command(
            [bin_path, "load", "--create", "--loc", str(store), str(input_file)],
            logs / "geo-load-sparkles.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped, disk_paths=[store],
        )
    else:
        load_res = sc.run_managed_command(
            [bin_path, "load", "--create", "--format", "nt", "--loc", str(store), "-"],
            logs / "geo-load-sparkles.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped, disk_paths=[store],
            feeder=lambda p: feed_geo(p, cfg["points"], cfg["polygons"], args.seed),
        )
    metrics["load"] = {"status": load_res.status, "elapsed_s": load_res.elapsed_s, "resources": load_res.resources}
    if load_res.status != sc.STATUS_OK:
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
        return {"name": "sparkles", "status": load_res.status, "note": load_res.note, "metrics": metrics, "answer_digests": {}}

    build_res = sc.run_managed_command(
        [bin_path, "index", "geo", "build", "--loc", str(store)],
        logs / "geo-build-sparkles.log",
        timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
        use_systemd=use_systemd, allow_uncapped=allow_uncapped, disk_paths=[store],
    )
    metrics["spatial_index_build"] = {"status": build_res.status, "elapsed_s": build_res.elapsed_s, "resources": build_res.resources}
    if build_res.status != sc.STATUS_OK:
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
        return {"name": "sparkles", "status": build_res.status, "note": build_res.note, "metrics": metrics, "answer_digests": {}}

    serve_cmd = [
        bin_path, "--result-cache-mb", "0", "serve",
        "--loc", f"bench={store}", "--host", "127.0.0.1", "--port", str(port), "--timeout", str(args.timeout_s),
    ]
    endpoint = f"http://127.0.0.1:{port}/bench/sparql"
    ready = f"http://127.0.0.1:{port}/$/geo/bench"
    srv = sc.start_managed_server(
        "geo-sparkles", serve_cmd, port, endpoint, ready, logs / "geo-serve-sparkles.log",
        memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped, disk_paths=[store],
    )
    try:
        ok, st = srv.wait_ready(timeout_s=min(600.0, float(args.timeout_s)))
        if not ok:
            return {"name": "sparkles", "status": st, "note": f"server not ready ({st})", "metrics": metrics, "answer_digests": {}}
        timings, digests, q_st = _run_sparql_suite(endpoint, cfg["warm_runs"], args.timeout_s)
        metrics["queries"] = timings
    finally:
        metrics["serve_resources"] = srv.stop()
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
    return {"name": "sparkles", "status": q_st, "note": "", "metrics": metrics, "answer_digests": digests}


def _eval_postgis(cfg: dict[str, Any], args: argparse.Namespace) -> dict[str, Any]:
    dsn = args.postgis_dsn or os.environ.get("POSTGIS_DSN", "")
    psql = sc.find_tool("psql")
    if not dsn or not psql:
        return sc.unavailable_entry("postgis", "set --postgis-dsn and ensure psql is installed")
    queries = {
        "pip": "SELECT count(*) FROM bench_poi p JOIN bench_poly r ON r.id = 0 AND ST_Within(p.geom, r.geom);",
        "touches": "SELECT a.id, b.id FROM bench_poly a JOIN bench_poly b ON a.id < b.id AND ST_Touches(a.geom, b.geom) LIMIT 500;",
        "intersects": "SELECT p.id, r.id FROM bench_poi p JOIN bench_poly r ON ST_Intersects(p.geom, r.geom) LIMIT 1000;",
        "knn": "SELECT id FROM bench_poi ORDER BY geom <-> ST_SetSRID(ST_MakePoint(8.54, 47.37), 4326) LIMIT 50;",
    }
    timings: dict[str, Any] = {}
    for name, sql in queries.items():
        t0 = time.perf_counter()
        res = sc.run_managed_command(
            [psql, dsn, "-v", "ON_ERROR_STOP=1", "-Atc", sql],
            Path(os.devnull), timeout_s=args.timeout_s, memory_cap_gb=0, use_systemd=False,
        )
        timings[name] = {"status": res.status, "elapsed_ms": round((time.perf_counter() - t0) * 1000.0, 3), "note": res.note}
    all_ok = all(v.get("status") == sc.STATUS_OK for v in timings.values())
    return {
        "name": "postgis",
        "status": sc.STATUS_OK if all_ok else "partial",
        "note": "queries preloaded bench_poi/bench_poly tables" if all_ok else "one or more PostGIS queries failed",
        "metrics": {"queries": timings},
        "answer_digests": {},
    }


def _eval_qlever_geo(cfg: dict[str, Any], args: argparse.Namespace, out_dir: Path, port: int, input_file: Path | None) -> dict[str, Any]:
    qi = sc.find_tool(os.environ.get("QINDEX", ""), "qlever-index")
    qs = sc.find_tool(os.environ.get("QSERVER", ""), "qlever-server")
    if not qi or not qs:
        return sc.unavailable_entry("qlever", "qlever-index / qlever-server not found")
    if input_file is None:
        return sc.unavailable_entry("qlever", "qlever GeoSPARQL comparator requires --input N-Triples dump on NVMe")
    store = sc.allocate_store_dir(out_dir, "qlever")
    logs = out_dir / "logs"
    use_systemd = sc.enforce_memory_cap_policy(args)
    allow_uncapped = args.allow_uncapped
    (store / "settings.json").write_text(json.dumps({"num-triples-per-batch": 1_000_000}), encoding="utf-8")
    load_res = sc.run_managed_command(
        [qi, "-i", "bench", "-F", "nt", "-f", str(input_file), "-p", "true", "-s", "settings.json"],
        logs / "geo-load-qlever.log", timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
        use_systemd=use_systemd, allow_uncapped=allow_uncapped, cwd=store, disk_paths=[store],
    )
    if load_res.status != sc.STATUS_OK:
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
        return {"name": "qlever", "status": load_res.status, "note": load_res.note, "metrics": {"load": {"status": load_res.status, "elapsed_s": load_res.elapsed_s}}, "answer_digests": {}}
    srv = sc.start_managed_server(
        "geo-qlever",
        [qs, "-i", "bench", "-p", str(port), "-m", f"{max(2, args.memory_cap_gb - 4)}G", "-c", "2G", "-e", "0B", "-s", f"{args.timeout_s}s"],
        port, f"http://127.0.0.1:{port}/", f"http://127.0.0.1:{port}/?cmd=stats",
        logs / "geo-serve-qlever.log", memory_cap_gb=args.memory_cap_gb,
        use_systemd=use_systemd, allow_uncapped=allow_uncapped, cwd=store, disk_paths=[store],
    )
    metrics: dict[str, Any] = {"load": {"elapsed_s": load_res.elapsed_s}}
    digests: dict[str, Any] = {}
    q_st = sc.STATUS_ERROR
    note = ""
    try:
        ok, st = srv.wait_ready(timeout_s=min(600.0, float(args.timeout_s)))
        if not ok:
            q_st = st
            note = f"server not ready ({st})"
        else:
            timings, digests, q_st = _run_sparql_suite(f"http://127.0.0.1:{port}/", cfg["warm_runs"], args.timeout_s, extra={})
            metrics["queries"] = timings
    finally:
        metrics["serve_resources"] = srv.stop()
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
    return {"name": "qlever", "status": q_st, "note": note, "metrics": metrics, "answer_digests": digests}


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="scale_geo.py",
        description="GeoSPARQL / spatial index benchmark with points and multi-ring polygons.",
    )
    sc.add_standard_args(
        p, "geo",
        default_comparators=DEFAULT_COMPARATORS,
        allowed_comparators=ALLOWED_COMPARATORS,
    )
    p.add_argument("--points", type=int, help="override the synthetic point count")
    p.add_argument("--polygons", type=int, help="override the synthetic polygon count")
    p.add_argument("--input", default="", help="optional OSM/GeoSPARQL N-Triples dump")
    p.add_argument("--postgis-dsn", default="", help="optional PostgreSQL/PostGIS DSN")
    return p


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    comps = sc.parse_comparators(args.comparators, ALLOWED_COMPARATORS)
    cfg = dict(SCALES[args.scale])
    for name in ("points", "polygons"):
        value = getattr(args, name)
        if value is not None:
            if value < 1:
                parser.error(f"--{name} must be positive")
            cfg[name] = value
    geometries = cfg["points"] + cfg["polygons"]
    cfg["synthetic_input_triples"] = 4 * geometries
    if args.points is not None or args.polygons is not None:
        cfg["est_nt_gib"] = (640 * cfg["points"] + 896 * cfg["polygons"]) / 2**30
    out_dir = sc.prepare_out_dir("geo", args.scale, args.out, allow_overwrite=args.allow_overwrite)
    input_file = Path(args.input).expanduser().resolve() if args.input else None

    if args.dry_run:
        s1 = list(stream_geo_ntriples(5, 4, args.seed))
        s2 = list(stream_geo_ntriples(5, 4, args.seed))
        assert s1 == s2 and len(s1) > 0, "geo generator determinism failed"
        results = {}
        for comp in comps:
            if comp == "sparkles":
                avail = sc.find_tool(args.binary) is not None
                cmds = ["sparkles load --create --format nt --loc <store> -", "sparkles index geo build --loc <store>"]
            elif comp == "postgis":
                avail = bool((args.postgis_dsn or os.environ.get("POSTGIS_DSN")) and sc.find_tool("psql"))
                cmds = ["psql <dsn> ST_Within / ST_Touches / ST_Intersects / <-> kNN"]
            else:
                avail = bool(sc.find_tool(os.environ.get("QINDEX", ""), "qlever-index") and sc.find_tool(os.environ.get("QSERVER", ""), "qlever-server"))
                cmds = ["qlever-index + qlever-server GeoSPARQL queries"]
            results[comp] = sc.dry_run_entry(comp, avail, cmds)
        rec, man, status = sc.write_run_record(
            out_dir, suite="geo", scale=args.scale, args=args,
            scale_config=cfg, comparators=results,
            extra={"queries": list(QUERIES.keys()), "sample_lines": len(s1)},
        )
        sc.log(f"[dry-run] geo ({args.scale}) wrote {rec} and {man}")
        return sc.exit_code_for_status(status)

    sc.enforce_memory_cap_policy(args)
    results = {}
    for i, comp in enumerate(comps):
        if comp == "sparkles":
            results[comp] = _eval_sparkles(cfg, args, out_dir, args.port_base + i + 1, input_file)
        elif comp == "postgis":
            results[comp] = _eval_postgis(cfg, args)
        else:
            results[comp] = _eval_qlever_geo(cfg, args, out_dir, args.port_base + i + 1, input_file)

    verification = sc.verify_answer_digests(results, reference="sparkles")
    rec, man, status = sc.write_run_record(
        out_dir, suite="geo", scale=args.scale, args=args,
        scale_config=cfg, comparators=results, verification=verification,
    )
    sc.log(f"geo ({args.scale}) status={status} -> {rec} ({man})")
    return sc.exit_code_for_status(status)


if __name__ == "__main__":
    raise SystemExit(main())
