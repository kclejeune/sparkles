#!/usr/bin/env python3
"""WDBench-style Wikidata + WCOJ cyclic + RPQ property-path benchmark harness.

Streams deterministic Wikidata-shaped N-Triples (entity labels in multiple
languages, taxonomic hierarchies, high-fanout hubs, planted triangles,
4-cliques, and diamonds) directly into loaders and evaluates:
- WDBench-style BGPs, OPTIONALs, LANG/REGEX filters, and COUNT(DISTINCT)
- Cyclic worst-case optimal join (WCOJ) patterns: triangles, 4-cliques, diamonds
- Regular path queries (RPQs): `*`, `+`, `?`, and high-fanout hub reachability

Comparators: sparkles, qlever, millenniumdb, virtuoso, oxigraph, jena,
and opt-in graphdb (private local evaluation only; never enabled by default).
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
import tempfile
from pathlib import Path
from typing import Any, Iterator

sys.path.insert(0, str(Path(__file__).resolve().parent))
import scale_common as sc  # noqa: E402

DEFAULT_COMPARATORS = ("sparkles", "qlever", "millenniumdb", "virtuoso", "oxigraph", "jena")
ALLOWED_COMPARATORS = (*DEFAULT_COMPARATORS, "graphdb")

SCALES: dict[str, dict[str, Any]] = {
    "smoke": {"entities": 4_000, "cliques": 120, "hubs": 8, "tax_depth": 6, "warm_runs": 3},
    "10m": {"entities": 500_000, "cliques": 2_500, "hubs": 32, "tax_depth": 10, "warm_runs": 5},
    "100m": {"entities": 5_000_000, "cliques": 10_000, "hubs": 64, "tax_depth": 12, "warm_runs": 5},
    "1b": {"entities": 50_000_000, "cliques": 25_000, "hubs": 128, "tax_depth": 14, "warm_runs": 3},
}

WD = "http://www.wikidata.org/entity/"
WDT = "http://www.wikidata.org/prop/direct/"
RDFS_LABEL = "http://www.w3.org/2000/01/rdf-schema#label"
SCHEMA_DESC = "http://schema.org/description"

PREFIXES = (
    f"PREFIX wd: <{WD}>\n"
    f"PREFIX wdt: <{WDT}>\n"
    "PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>\n"
    "PREFIX schema: <http://schema.org/>\n"
)

QUERIES: dict[str, str] = {
    "wdb-single-bgp": PREFIXES + """
SELECT ?s WHERE {
  ?s wdt:P31 wd:Q5 .
}
ORDER BY ASC(?s)
LIMIT 500
""",
    "wdb-star-join": PREFIXES + """
SELECT ?s ?occ ?ctry ?place WHERE {
  ?s wdt:P31 wd:Q5 ;
     wdt:P106 ?occ ;
     wdt:P27 ?ctry ;
     wdt:P19 ?place .
}
ORDER BY ASC(?s) ASC(?occ) ASC(?ctry) ASC(?place)
LIMIT 500
""",
    "wdb-optional-multilang": PREFIXES + """
SELECT ?s ?en ?de WHERE {
  ?s wdt:P31 wd:Q5 ;
     rdfs:label ?en .
  FILTER(LANG(?en) = "en")
  OPTIONAL { ?s rdfs:label ?de . FILTER(LANG(?de) = "de") }
}
ORDER BY ASC(?s)
LIMIT 500
""",
    "wdb-regex-filter": PREFIXES + """
SELECT ?s ?label WHERE {
  ?s wdt:P31 wd:Q5 ;
     rdfs:label ?label .
  FILTER(LANG(?label) = "en" && REGEX(?label, "^Entity_1[0-9]{2}$"))
}
ORDER BY ASC(?s)
LIMIT 500
""",
    "wdb-agg-count-distinct": PREFIXES + """
SELECT ?occ (COUNT(DISTINCT ?s) AS ?cnt) WHERE {
  ?s wdt:P31 wd:Q5 ;
     wdt:P106 ?occ .
}
GROUP BY ?occ
ORDER BY DESC(?cnt) ASC(?occ)
LIMIT 50
""",
    "wcoj-triangle": PREFIXES + """
SELECT ?a ?b ?c WHERE {
  ?a wdt:P47 ?b .
  ?b wdt:P47 ?c .
  ?c wdt:P47 ?a .
}
ORDER BY ASC(?a) ASC(?b) ASC(?c)
LIMIT 500
""",
    "wcoj-4-clique": PREFIXES + """
SELECT ?a ?b ?c ?d WHERE {
  ?a wdt:P47 ?b ; wdt:P47 ?c ; wdt:P47 ?d .
  ?b wdt:P47 ?c ; wdt:P47 ?d .
  ?c wdt:P47 ?d .
}
ORDER BY ASC(?a) ASC(?b) ASC(?c) ASC(?d)
LIMIT 200
""",
    "wcoj-diamond": PREFIXES + """
SELECT ?a ?b ?c ?d WHERE {
  ?a wdt:P47 ?b ; wdt:P47 ?c .
  ?b wdt:P47 ?d .
  ?c wdt:P47 ?d .
  ?b wdt:P47 ?c .
  FILTER(?a != ?d)
}
ORDER BY ASC(?a) ASC(?b) ASC(?c) ASC(?d)
LIMIT 500
""",
    "rpq-star": PREFIXES + """
SELECT ?sub WHERE {
  ?sub wdt:P279* wd:Q1 .
}
ORDER BY ASC(?sub)
LIMIT 500
""",
    "rpq-plus": PREFIXES + """
SELECT ?place WHERE {
  ?place wdt:P131+ wd:Q900 .
}
ORDER BY ASC(?place)
LIMIT 500
""",
    "rpq-question": PREFIXES + """
SELECT ?s ?occ WHERE {
  wd:Q1000 wdt:P106? ?occ .
  BIND(wd:Q1000 AS ?s)
}
ORDER BY ASC(?occ)
""",
    "rpq-hub-reach": PREFIXES + """
SELECT (COUNT(DISTINCT ?x) AS ?reached) WHERE {
  wd:Q800 wdt:P361+ ?x .
}
""",
}

OCCUPATIONS = tuple(f"wd:Q{100 + i}" for i in range(40))
COUNTRIES = tuple(f"wd:Q{200 + i}" for i in range(25))


def stream_ntriples(cfg: dict[str, Any], seed: int) -> Iterator[str]:
    """Deterministically stream Wikidata-shaped N-Triples with planted cliques, hubs, and hierarchies."""
    rng = sc.SplitMix64(seed)
    entities = cfg["entities"]
    cliques = cfg["cliques"]
    hubs = cfg["hubs"]
    tax_depth = cfg["tax_depth"]

    # Taxonomic P279 tree rooted at Q1
    tax_nodes = 1 + (1 << min(tax_depth, 8))
    for i in range(2, tax_nodes + 1):
        parent = i // 2
        yield f"<{WD}Q{i}> <{WDT}P279> <{WD}Q{parent}> .\n"
        yield f'<{WD}Q{i}> <{RDFS_LABEL}> "Class_{i}"@en .\n'

    # Administrative P131 chain rooted at Q900
    for i in range(1, 65):
        parent = 900 if i <= 4 else 900 + ((i - 1) // 4)
        yield f"<{WD}Q{900 + i}> <{WDT}P131> <{WD}Q{parent}> .\n"

    # High-fanout hubs (Q800 .. Q800+hubs-1) connected via P361
    for h in range(hubs):
        if h > 0:
            yield f"<{WD}Q{800 + h - 1}> <{WDT}P361> <{WD}Q{800 + h}> .\n"

    # Planted 4-cliques (also yield triangles and diamonds) with directed ordering + reverse for 3-cycles
    for c in range(cliques):
        base = 10_000 + c * 4
        nodes = [f"<{WD}Q{base + k}>" for k in range(4)]
        for i in range(4):
            for j in range(4):
                if i != j:
                    yield f"{nodes[i]} <{WDT}P47> {nodes[j]} .\n"

    # Main entities starting at Q1000
    for idx in range(entities):
        qid = 1000 + idx
        s = f"<{WD}Q{qid}>"
        occ = 100 + rng.next_int(len(OCCUPATIONS))
        ctry = 200 + rng.next_int(len(COUNTRIES))
        place = 901 + rng.next_int(64)
        cls = 2 + rng.next_int(tax_nodes - 1)
        year = 1920 + rng.next_int(100)
        yield f"{s} <{WDT}P31> <{WD}Q5> .\n"
        yield f"{s} <{WDT}P31> <{WD}Q{cls}> .\n"
        yield f"{s} <{WDT}P106> <{WD}Q{occ}> .\n"
        yield f"{s} <{WDT}P27> <{WD}Q{ctry}> .\n"
        yield f"{s} <{WDT}P19> <{WD}Q{place}> .\n"
        yield f'{s} <{WDT}P569> "{year}-01-01T00:00:00Z"^^<http://www.w3.org/2001/XMLSchema#dateTime> .\n'
        yield f'{s} <{RDFS_LABEL}> "Entity_{idx}"@en .\n'
        if idx % 2 == 0:
            yield f'{s} <{RDFS_LABEL}> "Entitaet_{idx}"@de .\n'
        if idx % 3 == 0:
            yield f'{s} <{RDFS_LABEL}> "Entite_{idx}"@fr .\n'
            yield f'{s} <{SCHEMA_DESC}> "Synthetic item {idx} for WDBench"@en .\n'
        if idx % 10 == 0:
            hub = 800 + rng.next_int(hubs)
            yield f"<{WD}Q{hub}> <{WDT}P361> {s} .\n"


def _feed_nt(pipe: Any, cfg: dict[str, Any], seed: int) -> None:
    buf: list[str] = []
    for line in stream_ntriples(cfg, seed):
        buf.append(line)
        if len(buf) >= 1024:
            pipe.write("".join(buf).encode("utf-8"))
            buf.clear()
    if buf:
        pipe.write("".join(buf).encode("utf-8"))


def _materialize_nt(out_dir: Path, cfg: dict[str, Any], seed: int) -> tuple[Path, int]:
    out_dir.mkdir(parents=True, exist_ok=True)
    count = 0
    with tempfile.NamedTemporaryFile(
        prefix="wdbench-", suffix=".nt", dir=str(out_dir), delete=False, buffering=1 << 20
    ) as fh:
        path = Path(fh.name)
        try:
            buf: list[str] = []
            for line in stream_ntriples(cfg, seed):
                count += 1
                buf.append(line)
                if len(buf) >= 2048:
                    fh.write("".join(buf).encode("utf-8"))
                    buf.clear()
            if buf:
                fh.write("".join(buf).encode("utf-8"))
        except BaseException:
            path.unlink(missing_ok=True)
            raise
    return path, count


def _measure_queries(
    endpoint_url: str,
    warm_runs: int,
    timeout_s: int,
    extra_fields: dict[str, str] | None = None,
) -> tuple[dict[str, Any], dict[str, Any], str]:
    timings: dict[str, Any] = {}
    digests: dict[str, Any] = {}
    for qname, qtext in QUERIES.items():
        try:
            code, body, _, _ = sc.sparql_request(
                endpoint_url, qtext, timeout_s=timeout_s, extra_fields=extra_fields
            )
        except Exception as exc:  # noqa: BLE001
            st = sc.STATUS_TIMEOUT if "timed out" in str(exc).lower() else sc.STATUS_ERROR
            timings[qname] = {"status": st, "note": str(exc)}
            continue
        if code != 200:
            low = body[:512].decode("utf-8", errors="replace").lower()
            st = sc.STATUS_OOM if "memory" in low or "oom" in low else sc.STATUS_ERROR
            timings[qname] = {"status": st, "http_status": code, "note": body[:200].decode("utf-8", errors="replace")}
            continue
        digests[qname] = sc.digest_tsv_answer(body)
        samples: list[float] = []
        q_status = sc.STATUS_OK
        for _ in range(warm_runs):
            try:
                c2, _, ms, _ = sc.sparql_request(
                    endpoint_url, qtext, timeout_s=timeout_s, extra_fields=extra_fields
                )
                if c2 == 200:
                    samples.append(ms)
                else:
                    q_status = sc.STATUS_ERROR
                    break
            except Exception as exc:  # noqa: BLE001
                q_status = sc.STATUS_TIMEOUT if "timed out" in str(exc).lower() else sc.STATUS_ERROR
                timings[qname] = {"status": q_status, "note": str(exc)}
                break
        if qname not in timings:
            timings[qname] = {"status": q_status, "latency": sc.latency_summary(samples)}
    overall = sc.STATUS_OK if all(v.get("status") == sc.STATUS_OK for v in timings.values()) else "partial"
    return timings, digests, overall


def _resolve_tool(comp: str, args: argparse.Namespace) -> dict[str, str] | None:
    if comp == "sparkles":
        b = sc.find_tool(args.binary)
        return {"bin": b} if b else None
    if comp == "qlever":
        qi = sc.find_tool(os.environ.get("QINDEX", ""), "qlever-index")
        qs = sc.find_tool(os.environ.get("QSERVER", ""), "qlever-server")
        return {"index": qi, "server": qs} if qi and qs else None
    if comp == "millenniumdb":
        mdb = sc.find_tool(os.environ.get("MDB", ""), "mdb")
        return {"bin": mdb} if mdb else None
    if comp == "virtuoso":
        vt = sc.find_tool(os.environ.get("VIRTUOSO_T", ""), "virtuoso-t")
        isql = sc.find_tool(os.environ.get("ISQL", ""), "isql", "isql-vt")
        return {"server": vt, "isql": isql} if vt and isql else None
    if comp == "oxigraph":
        ox = sc.find_tool(os.environ.get("OXIGRAPH", ""), "oxigraph")
        return {"bin": ox} if ox else None
    if comp == "jena":
        ld = sc.find_tool(os.environ.get("TDBLOADER", ""), "tdb2.tdbloader", "tdb2.xloader")
        sv = sc.find_tool(os.environ.get("FUSEKI", ""), "fuseki-server")
        return {"loader": ld, "server": sv} if ld and sv else None
    if comp == "graphdb":
        gdb = sc.graphdb_resolve_config(args)
        return gdb if gdb["available"] else None
    return None


def _run_comparator(
    comp: str,
    tools: dict[str, Any],
    cfg: dict[str, Any],
    args: argparse.Namespace,
    out_dir: Path,
    port: int,
    data_file: Path | None,
    *,
    core_pin: str | None = None,
) -> dict[str, Any]:
    if comp == "graphdb":
        if data_file is None:
            return sc.unavailable_entry(comp, "graphdb requires materialized data (--materialize-data or automatic temp file)")
        metrics: dict[str, Any] = {"edition": tools["edition"]}
        try:
            sc.graphdb_clear_repo(
                tools["statements_url"],
                allow_wipe=bool(getattr(args, "graphdb_allow_wipe", False)),
                timeout_s=float(args.timeout_s),
            )
            with data_file.open("r", encoding="utf-8") as fh:
                code, body, load_ms = sc.graphdb_load_stream(
                    tools["statements_url"],
                    fh,
                    content_type="application/n-triples",
                    timeout_s=float(args.load_timeout_s),
                )
        except Exception as exc:  # noqa: BLE001
            return {"name": comp, "status": sc.STATUS_ERROR, "note": str(exc), "metrics": metrics, "answer_digests": {}}
        metrics["load"] = {"status": sc.STATUS_OK if 200 <= code < 300 else sc.STATUS_ERROR, "elapsed_s": round(load_ms / 1000.0, 4), "http_status": code}
        if not (200 <= code < 300):
            return {"name": comp, "status": sc.STATUS_ERROR, "note": body[:200].decode("utf-8", errors="replace"), "metrics": metrics, "answer_digests": {}}
        timings, digests, q_status = _measure_queries(tools["endpoint_url"], cfg["warm_runs"], args.timeout_s)
        metrics["queries"] = timings
        return {"name": comp, "status": q_status, "note": "", "metrics": metrics, "answer_digests": digests}

    if comp in ("millenniumdb", "virtuoso"):
        return sc.unavailable_entry(comp, f"{comp} external hook requires preconfigured server/import script")

    store = sc.allocate_store_dir(out_dir, comp)
    srv_data = sc.allocate_store_dir(out_dir, f"{comp}-srv-data") if comp == "sparkles" else None
    logs = out_dir / "logs"
    use_systemd = sc.enforce_memory_cap_policy(args)
    allow_uncapped = args.allow_uncapped
    metrics = {}
    env = os.environ.copy()

    if comp == "sparkles":
        bin_path = sc.stage_binary(tools["bin"], out_dir)
        load_cmd = sc.apply_core_pin([bin_path, "load", "--create", "--format", "nt", "--loc", str(store), "-"], core_pin)
        load_res = sc.run_managed_command(
            load_cmd, logs / "wdbench-load-sparkles.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            unit_name="wdbench-load-sparkles", disk_paths=[store],
            feeder=lambda p: _feed_nt(p, cfg, args.seed),
        )
        serve_cmd = sc.apply_core_pin(
            [
                bin_path, "--result-cache-mb", "0", "serve",
                "--data", str(srv_data),
                "--loc", f"bench={store}", "--host", "127.0.0.1", "--port", str(port),
                "--timeout", str(args.timeout_s),
            ],
            core_pin,
        )
        endpoint_url = f"http://127.0.0.1:{port}/bench/sparql"
        ready_url = f"http://127.0.0.1:{port}/api/v1/server/ready"
        extra_fields = None
    elif comp == "oxigraph":
        load_cmd = [tools["bin"], "load", "--location", str(store), "--format", "nt"]
        load_res = sc.run_managed_command(
            load_cmd, logs / "wdbench-load-oxigraph.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            unit_name="wdbench-load-oxigraph", disk_paths=[store],
            feeder=lambda p: _feed_nt(p, cfg, args.seed),
        )
        serve_cmd = [
            tools["bin"], "serve", "--location", str(store),
            "--bind", f"127.0.0.1:{port}", "--timeout-s", str(args.timeout_s),
        ]
        endpoint_url = f"http://127.0.0.1:{port}/query"
        ready_url = f"http://127.0.0.1:{port}/query?query=ASK%7B%7D"
        extra_fields = None
    elif comp == "qlever":
        if data_file is None:
            shutil.rmtree(store, ignore_errors=True)
            return sc.unavailable_entry(comp, "qlever-index requires materialized N-Triples file")
        (store / "settings.json").write_text(
            json.dumps({"num-triples-per-batch": 1_000_000, "ascii-prefixes-only": False}), encoding="utf-8"
        )
        load_res = sc.run_managed_command(
            [tools["index"], "-i", "bench", "-F", "nt", "-f", str(data_file), "-p", "true", "-s", "settings.json"],
            logs / "wdbench-load-qlever.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            unit_name="wdbench-load-qlever", cwd=store, disk_paths=[store],
        )
        serve_cmd = [
            tools["server"], "-i", "bench", "-p", str(port),
            "-m", f"{max(2, args.memory_cap_gb - 4)}G", "-c", "2G", "-e", "0B",
            "-s", f"{args.timeout_s}s", "-j", str(os.cpu_count() or 4),
        ]
        endpoint_url = f"http://127.0.0.1:{port}/"
        ready_url = f"http://127.0.0.1:{port}/?cmd=stats"
        extra_fields = {}
    else:  # jena
        if data_file is None:
            shutil.rmtree(store, ignore_errors=True)
            return sc.unavailable_entry(comp, "tdb2.tdbloader requires materialized N-Triples file")
        env.pop("JAVA_HOME", None)
        load_res = sc.run_managed_command(
            [tools["loader"], "--loc", str(store), str(data_file)],
            logs / "wdbench-load-jena.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            unit_name="wdbench-load-jena", env=env, disk_paths=[store],
        )
        env["JVM_ARGS"] = f"-Xmx{max(2, args.memory_cap_gb - 4)}G"
        serve_cmd = [tools["server"], f"--timeout={args.timeout_s * 1000}", "--port", str(port), "--loc", str(store), "/bench"]
        endpoint_url = f"http://127.0.0.1:{port}/bench/sparql"
        ready_url = f"http://127.0.0.1:{port}/$/ping"
        extra_fields = None

    metrics["load"] = {
        "status": load_res.status,
        "elapsed_s": load_res.elapsed_s,
        "exit_code": load_res.exit_code,
        "disk_bytes": sc.dir_bytes(store),
        "resources": load_res.resources,
        "systemd_enforced": load_res.systemd_enforced,
        "note": load_res.note,
    }
    if load_res.status != sc.STATUS_OK:
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
            if srv_data is not None:
                shutil.rmtree(srv_data, ignore_errors=True)
        entry = {"name": comp, "status": load_res.status, "note": f"load failed: {load_res.note}", "metrics": metrics, "answer_digests": {}}
        if comp == "sparkles" and core_pin:
            entry["core_pin"] = core_pin
        return entry

    srv = sc.start_managed_server(
        f"wdbench-{comp}", serve_cmd, port, endpoint_url, ready_url,
        logs / f"wdbench-serve-{comp}.log",
        memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped,
        cwd=store if comp == "qlever" else None, env=env, disk_paths=[store],
    )
    try:
        ok, st = srv.wait_ready(timeout_s=min(300.0, float(args.timeout_s)))
        if not ok:
            entry = {"name": comp, "status": st, "note": f"server not ready ({st})", "metrics": metrics, "answer_digests": {}}
            if comp == "sparkles" and core_pin:
                entry["core_pin"] = core_pin
            return entry
        timings, digests, q_status = _measure_queries(endpoint_url, cfg["warm_runs"], args.timeout_s, extra_fields=extra_fields)
        metrics["queries"] = timings
    finally:
        metrics["serve_resources"] = srv.stop()
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
            if srv_data is not None:
                shutil.rmtree(srv_data, ignore_errors=True)

    entry = {"name": comp, "status": q_status, "note": "", "metrics": metrics, "answer_digests": digests}
    if comp == "sparkles" and core_pin:
        entry["core_pin"] = core_pin
    return entry


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="scale_wdbench.py",
        description="WDBench-style Wikidata + WCOJ cyclic + RPQ property-path benchmark harness.",
    )
    sc.add_standard_args(
        p, "wdbench",
        default_comparators=DEFAULT_COMPARATORS,
        allowed_comparators=ALLOWED_COMPARATORS,
        scale_choices=sc.HONEST_SCALE_CHOICES,
    )
    p.add_argument("--materialize-data", action="store_true", help="materialize N-Triples file for file-based peers")
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    comps = sc.parse_comparators(args.comparators, ALLOWED_COMPARATORS)
    cfg = dict(SCALES[args.scale])
    out_dir = sc.prepare_out_dir("wdbench", args.scale, args.out, allow_overwrite=args.allow_overwrite)
    core_pin = sc.graphdb_sparkles_core_pin(comps, args)

    if args.dry_run:
        sample_cfg = {"entities": 20, "cliques": 2, "hubs": 2, "tax_depth": 3, "warm_runs": 1}
        s1 = list(stream_ntriples(sample_cfg, args.seed))
        s2 = list(stream_ntriples(sample_cfg, args.seed))
        assert s1 == s2 and len(s1) > 0, "wdbench generator determinism check failed"
        results = {}
        for comp in comps:
            tools = _resolve_tool(comp, args)
            cmds = [f"{comp}: load Wikidata/WCOJ/RPQ graph ({cfg['entities']:,} entities, {cfg['cliques']} 4-cliques)"]
            entry = sc.dry_run_entry(comp, tools is not None, cmds)
            if comp == "sparkles" and core_pin:
                entry["core_pin"] = core_pin
            results[comp] = entry
        rec, man, status = sc.write_run_record(
            out_dir, suite="wdbench", scale=args.scale, args=args,
            scale_config=cfg, comparators=results,
            extra={"queries": list(QUERIES.keys()), "sample_lines": len(s1)},
        )
        sc.log(f"[dry-run] wdbench ({args.scale}) wrote {rec} and {man}")
        return sc.exit_code_for_status(status)

    sc.enforce_memory_cap_policy(args)
    needs_file = args.materialize_data or any(c in ("qlever", "jena", "graphdb") for c in comps)
    data_file: Path | None = None
    try:
        if needs_file:
            data_file, n_triples = _materialize_nt(out_dir, cfg, args.seed)
            cfg["generated_triples"] = n_triples
        results = {}
        for i, comp in enumerate(comps):
            tools = _resolve_tool(comp, args)
            if tools is None:
                reason = sc.graphdb_resolve_config(args)["reason"] if comp == "graphdb" else "required executable not found on PATH or flag"
                results[comp] = sc.unavailable_entry(comp, reason)
                continue
            sc.log(f"running wdbench comparator: {comp} (scale={args.scale}, cap={args.memory_cap_gb} GiB)")
            results[comp] = _run_comparator(
                comp, tools, cfg, args, out_dir, args.port_base + i + 1, data_file, core_pin=core_pin
            )
    finally:
        if data_file is not None and not args.keep_data:
            data_file.unlink(missing_ok=True)

    verification = sc.verify_answer_digests(results, reference="sparkles")
    rec, man, status = sc.write_run_record(
        out_dir, suite="wdbench", scale=args.scale, args=args,
        scale_config=cfg, comparators=results, verification=verification,
        extra={"queries": list(QUERIES.keys())},
    )
    sc.log(f"wdbench ({args.scale}) status={status} -> {rec} ({man})")
    return sc.exit_code_for_status(status)


if __name__ == "__main__":
    raise SystemExit(main())
