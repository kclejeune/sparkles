#!/usr/bin/env python3
"""RDF 1.2 / RDF-star statement-annotation benchmark harness.

Streams Wikidata-style base facts plus qualifier annotations and provenance
references using W3C RDF 1.2 triple-term reifications
(`_:r rdf:reifies <<( s p o )>> .`) and measures load time, disk footprint,
peak RSS, and query latency across base facts, qualifier filters, provenance
aggregations, combined base+annotation joins, and annotation point lookups.

Comparators: sparkles, oxigraph, jena, and opt-in graphdb
(private local evaluation only; never enabled by default).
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

DEFAULT_COMPARATORS = ("sparkles", "oxigraph", "jena")
ALLOWED_COMPARATORS = (*DEFAULT_COMPARATORS, "graphdb")

SCALES: dict[str, dict[str, Any]] = {
    "smoke": {"statements": 5_000, "warm_runs": 3},
    "10m": {"statements": 500_000, "warm_runs": 5},
    "100m": {"statements": 5_000_000, "warm_runs": 5},
    "1b": {"statements": 25_000_000, "warm_runs": 3},
}

WD = "http://www.wikidata.org/entity/"
WDT = "http://www.wikidata.org/prop/direct/"
PQ = "http://www.wikidata.org/prop/qualifier/"
PROV = "http://www.w3.org/ns/prov#"
RDF_REIFIES = "http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies"

PREFIXES = (
    f"PREFIX wd: <{WD}>\n"
    f"PREFIX wdt: <{WDT}>\n"
    f"PREFIX pq: <{PQ}>\n"
    f"PREFIX prov: <{PROV}>\n"
    "PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>\n"
)

QUERIES: dict[str, str] = {
    "rdf12-base-scan": PREFIXES + """
SELECT ?person ?org WHERE {
  ?person wdt:P108 ?org .
}
ORDER BY ASC(?person) ASC(?org)
LIMIT 500
""",
    "rdf12-qualifier-range": PREFIXES + """
SELECT ?person ?org ?start ?end WHERE {
  ?r rdf:reifies <<( ?person wdt:P108 ?org )>> ;
     pq:P580 ?start ;
     pq:P582 ?end .
  FILTER(?start >= 2010 && ?end <= 2022)
}
ORDER BY ASC(?person) ASC(?org) ASC(?start) ASC(?end)
LIMIT 500
""",
    "rdf12-provenance-agg": PREFIXES + """
SELECT ?src (COUNT(?r) AS ?cnt) WHERE {
  ?r rdf:reifies <<( ?person wdt:P108 ?org )>> ;
     prov:wasDerivedFrom ?src .
}
GROUP BY ?src
ORDER BY DESC(?cnt) ASC(?src)
""",
    "rdf12-combined-base-and-qual": PREFIXES + """
SELECT ?person ?org ?role ?src WHERE {
  ?person wdt:P108 ?org .
  ?r rdf:reifies <<( ?person wdt:P108 ?org )>> ;
     pq:P3831 ?role ;
     prov:wasDerivedFrom ?src .
}
ORDER BY ASC(?person) ASC(?org) ASC(?role) ASC(?src)
LIMIT 500
""",
    "rdf12-point-annotations": PREFIXES + """
SELECT ?p ?o WHERE {
  ?r rdf:reifies <<( wd:Q10000 wdt:P108 wd:Q100 )>> ;
     ?p ?o .
}
""",
}

ROLES = ("engineer", "researcher", "manager", "director", "analyst")
SOURCES = ("wd:Q9001", "wd:Q9002", "wd:Q9003", "wd:Q9004", "wd:Q9005")


def stream_rdf12_ttl(n_statements: int, seed: int) -> Iterator[str]:
    rng = sc.SplitMix64(seed)
    yield f"@prefix wd: <{WD}> .\n"
    yield f"@prefix wdt: <{WDT}> .\n"
    yield f"@prefix pq: <{PQ}> .\n"
    yield f"@prefix prov: <{PROV}> .\n"
    yield "@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .\n"
    yield "@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\n"
    for i in range(n_statements):
        person = f"wd:Q{10_000 + i}"
        org_id = 100 + (i % 50)
        org = f"wd:Q{org_id}"
        start = 1995 + rng.next_int(28)
        end = start + 1 + rng.next_int(10)
        role = ROLES[rng.next_int(len(ROLES))]
        src = SOURCES[rng.next_int(len(SOURCES))]
        yield f"{person} wdt:P108 {org} .\n"
        yield (
            f"_:r{i} rdf:reifies <<( {person} wdt:P108 {org} )>> ;\n"
            f'  pq:P580 "{start}"^^xsd:integer ;\n'
            f'  pq:P582 "{end}"^^xsd:integer ;\n'
            f'  pq:P3831 "{role}" ;\n'
            f"  prov:wasDerivedFrom {src} .\n"
        )


def _feed_ttl(pipe: Any, n_statements: int, seed: int) -> None:
    buf: list[str] = []
    for chunk in stream_rdf12_ttl(n_statements, seed):
        buf.append(chunk)
        if len(buf) >= 1024:
            pipe.write("".join(buf).encode("utf-8"))
            buf.clear()
    if buf:
        pipe.write("".join(buf).encode("utf-8"))


def _measure_queries(endpoint_url: str, warm_runs: int, timeout_s: float) -> tuple[dict[str, Any], dict[str, Any], str]:
    timings: dict[str, Any] = {}
    digests: dict[str, Any] = {}
    for qname, qtext in QUERIES.items():
        try:
            code, body, _, _ = sc.sparql_request(endpoint_url, qtext, timeout_s=timeout_s)
        except Exception as exc:  # noqa: BLE001
            timings[qname] = {"status": sc.STATUS_ERROR, "note": str(exc)}
            continue
        if code != 200:
            timings[qname] = {"status": sc.STATUS_ERROR, "http_status": code, "note": body[:200].decode("utf-8", errors="replace")}
            continue
        digests[qname] = sc.digest_tsv_answer(body)
        samples: list[float] = []
        ok = True
        for _ in range(warm_runs):
            c2, _, ms, _ = sc.sparql_request(endpoint_url, qtext, timeout_s=timeout_s)
            if c2 == 200:
                samples.append(ms)
            else:
                ok = False
                break
        timings[qname] = {"status": sc.STATUS_OK if ok else sc.STATUS_ERROR, "latency": sc.latency_summary(samples)}
    status = sc.STATUS_OK if all(v.get("status") == sc.STATUS_OK for v in timings.values()) else "partial"
    return timings, digests, status


def _run_comparator(
    comp: str,
    cfg: dict[str, Any],
    args: argparse.Namespace,
    out_dir: Path,
    port: int,
    *,
    core_pin: str | None = None,
) -> dict[str, Any]:
    if comp == "graphdb":
        gdb = sc.graphdb_resolve_config(args)
        if not gdb["available"]:
            return sc.unavailable_entry(comp, gdb["reason"])
        header = (
            f"@prefix wd: <{WD}> .\n"
            f"@prefix wdt: <{WDT}> .\n"
            f"@prefix pq: <{PQ}> .\n"
            f"@prefix prov: <{PROV}> .\n"
            "@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .\n"
            "@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\n"
        )
        body_chunks = (ln for ln in stream_rdf12_ttl(cfg["statements"], args.seed) if not ln.startswith("@prefix") and ln != "\n")
        try:
            sc.graphdb_clear_repo(
                gdb["statements_url"],
                allow_wipe=bool(getattr(args, "graphdb_allow_wipe", False)),
                timeout_s=float(args.timeout_s),
            )
            code, body, load_ms = sc.graphdb_load_stream(
                gdb["statements_url"],
                body_chunks,
                content_type="text/turtle",
                header=header,
                timeout_s=float(args.load_timeout_s),
            )
        except Exception as exc:  # noqa: BLE001
            return {"name": comp, "status": sc.STATUS_ERROR, "note": str(exc), "metrics": {}, "answer_digests": {}}
        if not (200 <= code < 300):
            return {"name": comp, "status": sc.STATUS_ERROR, "note": body[:200].decode("utf-8", errors="replace"), "metrics": {}, "answer_digests": {}}
        timings, digests, q_status = _measure_queries(gdb["endpoint_url"], cfg["warm_runs"], float(args.timeout_s))
        return {"name": comp, "status": q_status, "note": "", "metrics": {"edition": gdb["edition"], "load_elapsed_s": round(load_ms / 1000.0, 4), "queries": timings}, "answer_digests": digests}

    if comp == "oxigraph":
        ox = sc.find_tool(os.environ.get("OXIGRAPH", ""), "oxigraph")
        if not ox:
            return sc.unavailable_entry(comp, "oxigraph binary not found")
        store = sc.allocate_store_dir(out_dir, "oxigraph")
        logs = out_dir / "logs"
        use_systemd = sc.enforce_memory_cap_policy(args)
        load_res = sc.run_managed_command(
            [ox, "load", "--location", str(store), "--format", "ttl"],
            logs / "rdfstar-load-oxigraph.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=args.allow_uncapped,
            disk_paths=[store], feeder=lambda p: _feed_ttl(p, cfg["statements"], args.seed),
        )
        if load_res.status != sc.STATUS_OK:
            if not args.keep_data:
                shutil.rmtree(store, ignore_errors=True)
            return {"name": comp, "status": load_res.status, "note": load_res.note, "metrics": {}, "answer_digests": {}}
        srv = sc.start_managed_server(
            "rdfstar-oxigraph",
            [ox, "serve", "--location", str(store), "--bind", f"127.0.0.1:{port}", "--timeout-s", str(args.timeout_s)],
            port, f"http://127.0.0.1:{port}/query", f"http://127.0.0.1:{port}/query?query=ASK%7B%7D",
            logs / "rdfstar-serve-oxigraph.log",
            memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=args.allow_uncapped, disk_paths=[store],
        )
        try:
            ok, st = srv.wait_ready(timeout_s=min(300.0, float(args.timeout_s)))
            if not ok:
                return {"name": comp, "status": st, "note": f"oxigraph not ready ({st})", "metrics": {}, "answer_digests": {}}
            timings, digests, q_status = _measure_queries(f"http://127.0.0.1:{port}/query", cfg["warm_runs"], float(args.timeout_s))
        finally:
            sres = srv.stop()
            if not args.keep_data:
                shutil.rmtree(store, ignore_errors=True)
        return {"name": comp, "status": q_status, "note": "", "metrics": {"load_elapsed_s": load_res.elapsed_s, "queries": timings, "serve_resources": sres}, "answer_digests": digests}

    if comp == "jena":
        ld = sc.find_tool(os.environ.get("TDBLOADER", ""), "tdb2.tdbloader")
        return sc.unavailable_entry(comp, "tdb2.tdbloader not found" if not ld else "jena RDF 1.2 hook requires materialized .ttl file")

    b = sc.find_tool(args.binary)
    if not b:
        return sc.unavailable_entry(comp, "sparkles binary not found")
    bin_path = sc.stage_binary(b, out_dir)
    store = sc.allocate_store_dir(out_dir, "sparkles")
    srv_data = sc.allocate_store_dir(out_dir, "sparkles-data")
    logs = out_dir / "logs"
    use_systemd = sc.enforce_memory_cap_policy(args)
    load_res = sc.run_managed_command(
        sc.apply_core_pin([bin_path, "load", "--create", "--format", "ttl", "--loc", str(store), "-"], core_pin),
        logs / "rdfstar-load-sparkles.log",
        timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
        use_systemd=use_systemd, allow_uncapped=args.allow_uncapped,
        unit_name="rdfstar-load-sparkles", disk_paths=[store],
        feeder=lambda p: _feed_ttl(p, cfg["statements"], args.seed),
    )
    if load_res.status != sc.STATUS_OK:
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
            shutil.rmtree(srv_data, ignore_errors=True)
        entry = {"name": comp, "status": load_res.status, "note": load_res.note, "metrics": {}, "answer_digests": {}}
        if core_pin:
            entry["core_pin"] = core_pin
        return entry
    disk_bytes = sc.dir_bytes(store)
    srv = sc.start_managed_server(
        "rdfstar-sparkles",
        sc.apply_core_pin(
            [
                bin_path, "--result-cache-mb", "0", "serve",
                "--data", str(srv_data),
                "--loc", f"bench={store}", "--host", "127.0.0.1", "--port", str(port),
                "--timeout", str(args.timeout_s),
            ],
            core_pin,
        ),
        port, f"http://127.0.0.1:{port}/bench/sparql", f"http://127.0.0.1:{port}/api/v1/server/ready",
        logs / "rdfstar-serve-sparkles.log",
        memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=args.allow_uncapped, disk_paths=[store],
    )
    try:
        ok, st = srv.wait_ready(timeout_s=min(300.0, float(args.timeout_s)))
        if not ok:
            entry = {"name": comp, "status": st, "note": f"server not ready ({st})", "metrics": {}, "answer_digests": {}}
            if core_pin:
                entry["core_pin"] = core_pin
            return entry
        timings, digests, q_status = _measure_queries(f"http://127.0.0.1:{port}/bench/sparql", cfg["warm_runs"], float(args.timeout_s))
    finally:
        sres = srv.stop()
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
            shutil.rmtree(srv_data, ignore_errors=True)
    entry = {
        "name": comp,
        "status": q_status,
        "note": "",
        "metrics": {"load_elapsed_s": load_res.elapsed_s, "disk_bytes": disk_bytes, "queries": timings, "serve_resources": sres},
        "answer_digests": digests,
    }
    if core_pin:
        entry["core_pin"] = core_pin
    return entry


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="scale_rdfstar.py",
        description="RDF 1.2 / RDF-star triple-term reification & qualifier annotation benchmark.",
    )
    sc.add_standard_args(
        p, "rdfstar",
        default_comparators=DEFAULT_COMPARATORS,
        allowed_comparators=ALLOWED_COMPARATORS,
        scale_choices=sc.HONEST_SCALE_CHOICES,
    )
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    comps = sc.parse_comparators(args.comparators, ALLOWED_COMPARATORS)
    cfg = dict(SCALES[args.scale])
    out_dir = sc.prepare_out_dir("rdfstar", args.scale, args.out, allow_overwrite=args.allow_overwrite)
    core_pin = sc.graphdb_sparkles_core_pin(comps, args)

    if args.dry_run:
        sample = list(stream_rdf12_ttl(5, args.seed))
        assert any("rdf:reifies <<(" in s for s in sample)
        results = {}
        for comp in comps:
            avail = bool(sc.find_tool(args.binary)) if comp == "sparkles" else (
                bool(sc.graphdb_resolve_config(args)["available"]) if comp == "graphdb" else False
            )
            entry = sc.dry_run_entry(comp, avail, [f"{comp}: load {cfg['statements']:,} RDF 1.2 annotated statements"])
            if comp == "sparkles" and core_pin:
                entry["core_pin"] = core_pin
            results[comp] = entry
        rec, man, status = sc.write_run_record(
            out_dir, suite="rdfstar", scale=args.scale, args=args,
            scale_config=cfg, comparators=results, extra={"queries": list(QUERIES.keys())},
        )
        sc.log(f"[dry-run] rdfstar ({args.scale}) wrote {rec} and {man}")
        return sc.exit_code_for_status(status)

    sc.enforce_memory_cap_policy(args)
    results = {}
    for i, comp in enumerate(comps):
        sc.log(f"running rdfstar comparator: {comp} (scale={args.scale})")
        results[comp] = _run_comparator(comp, cfg, args, out_dir, args.port_base + i + 1, core_pin=core_pin)

    verification = sc.verify_answer_digests(results, reference="sparkles")
    rec, man, status = sc.write_run_record(
        out_dir, suite="rdfstar", scale=args.scale, args=args,
        scale_config=cfg, comparators=results, verification=verification,
        extra={"queries": list(QUERIES.keys())},
    )
    sc.log(f"rdfstar ({args.scale}) status={status} -> {rec} ({man})")
    return sc.exit_code_for_status(status)


if __name__ == "__main__":
    raise SystemExit(main())
