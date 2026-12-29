#!/usr/bin/env python3
"""Full-Text & Entity Search scale benchmark (100M-1B+ literals).

Streams multilingual labels, abstracts, and entity records (or reads --input
DBpedia/Wikidata N-Triples dumps). Measures text index build time, peak RSS,
on-disk footprint, BM25 top-K (`text:query`), prefix/fuzzy entity typeahead
(`text:entity`), and filtered SPARQL + text joins.

Comparators: sparkles, qlever, jena (Fuseki jena-text/Lucene).
"""

from __future__ import annotations

import argparse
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

ALLOWED_COMPARATORS = ("sparkles", "qlever", "jena")
DEFAULT_COMPARATORS = ("sparkles", "qlever", "jena")

# ~3 literals (en label, multilingual label, abstract) + 2 structural triples per entity.
SCALES: dict[str, dict[str, Any]] = {
    "smoke": {"entities": 10_000, "target_literals": 30_000, "est_nt_gib": 0.01, "est_idx_gib": 0.01, "warm_runs": 3},
    "100m": {"entities": 34_000_000, "target_literals": 102_000_000, "est_nt_gib": 22.0, "est_idx_gib": 14.0, "warm_runs": 5},
    "1b": {"entities": 340_000_000, "target_literals": 1_020_000_000, "est_nt_gib": 220.0, "est_idx_gib": 130.0, "warm_runs": 5},
    "10b": {"entities": 3_400_000_000, "target_literals": 10_200_000_000, "est_nt_gib": 2200.0, "est_idx_gib": 1200.0, "warm_runs": 3},
}

RDFS_LABEL = "http://www.w3.org/2000/01/rdf-schema#label"
SCHEMA_DESC = "http://schema.org/description"
SCHEMA_NAME = "http://schema.org/name"
EX_CAT = "http://example.org/category"

LANGS = ("en", "de", "fr", "es", "ja")
ADJECTIVES = ("quantum", "distributed", "autonomous", "sparse", "layered", "alpine", "coastal", "neural", "compact", "canonical")
NOUNS = ("graph", "quokka", "engine", "observatory", "lattice", "theorem", "protocol", "meadow", "archive", "index")
CONTEXTS = (
    "optimized for streaming disk-backed lookup",
    "studied across multilingual encyclopedic corpora",
    "cataloged with high-precision lexical annotations",
    "linked to regional taxonomy and citation records",
    "evaluated under strict memory-capped cgroup workloads",
)

SPARKLES_QUERIES: dict[str, str] = {
    "bm25-top10": (
        "PREFIX text: <http://jena.apache.org/text#>\n"
        "SELECT ?s ?score ?lit WHERE {\n"
        '  (?s ?score ?lit) text:query ("quantum graph" 10) .\n'
        "}\n"
    ),
    "bm25-top100": (
        "PREFIX text: <http://jena.apache.org/text#>\n"
        "SELECT ?s ?score ?lit WHERE {\n"
        '  (?s ?score ?lit) text:query ("distributed index" 100) .\n'
        "}\n"
    ),
    "entity-prefix-typeahead": (
        "PREFIX text: <http://jena.apache.org/text#>\n"
        "SELECT ?s ?score ?rank WHERE {\n"
        '  (?s ?score ?rank) text:entity ("name:quan* AND body:graph" 20) .\n'
        "}\n"
    ),
    "entity-fuzzy-typeahead": (
        "PREFIX text: <http://jena.apache.org/text#>\n"
        "SELECT ?s ?score ?rank WHERE {\n"
        '  (?s ?score ?rank) text:entity ("name:quoka~1 AND body:marsupial" 20) .\n'
        "}\n"
    ),
    "filtered-sparql-text-join": (
        "PREFIX text: <http://jena.apache.org/text#>\n"
        "PREFIX ex: <http://example.org/>\n"
        "SELECT ?s ?score ?cat WHERE {\n"
        '  (?s ?score) text:query ("autonomous observatory" 50) .\n'
        "  ?s ex:category ?cat .\n"
        "  FILTER(?cat = ex:cat3 || ?cat = ex:cat7)\n"
        "}\n"
    ),
}

QLEVER_QUERIES: dict[str, str] = {
    "bm25-top10": (
        "PREFIX ql: <http://qlever.cs.uni-freiburg.de/builtin-functions/>\n"
        "SELECT ?s ?score ?lit WHERE {\n"
        "  ?lit ql:contains-entity ?s ;\n"
        '       ql:contains-word "quantum graph" .\n'
        "} LIMIT 10\n"
    ),
    "bm25-top100": (
        "PREFIX ql: <http://qlever.cs.uni-freiburg.de/builtin-functions/>\n"
        "SELECT ?s ?score ?lit WHERE {\n"
        "  ?lit ql:contains-entity ?s ;\n"
        '       ql:contains-word "distributed index" .\n'
        "} LIMIT 100\n"
    ),
    "filtered-sparql-text-join": (
        "PREFIX ql: <http://qlever.cs.uni-freiburg.de/builtin-functions/>\n"
        "PREFIX ex: <http://example.org/>\n"
        "SELECT ?s ?cat WHERE {\n"
        "  ?lit ql:contains-entity ?s ;\n"
        '       ql:contains-word "autonomous observatory" .\n'
        "  ?s ex:category ?cat .\n"
        "  FILTER(?cat = ex:cat3 || ?cat = ex:cat7)\n"
        "} LIMIT 50\n"
    ),
}

JENA_QUERIES: dict[str, str] = {
    "bm25-top10": SPARKLES_QUERIES["bm25-top10"],
    "bm25-top100": SPARKLES_QUERIES["bm25-top100"],
    "filtered-sparql-text-join": SPARKLES_QUERIES["filtered-sparql-text-join"],
}


def stream_text_ntriples(entities: int, seed: int) -> Iterator[str]:
    rng = sc.SplitMix64(seed)
    for eid in range(entities):
        subj = f"<http://example.org/ent/{eid}>"
        adj = ADJECTIVES[rng.next_int(len(ADJECTIVES))]
        noun = NOUNS[rng.next_int(len(NOUNS))]
        lang = LANGS[rng.next_int(len(LANGS))]
        ctx = CONTEXTS[rng.next_int(len(CONTEXTS))]
        cat = rng.next_int(16)
        extra = " marsupial" if noun == "quokka" else ""
        yield f'{subj} <{SCHEMA_NAME}> "{adj} {noun} {eid}"@en .\n'
        yield f'{subj} <{RDFS_LABEL}> "{adj}-{noun}-{eid}"@{lang} .\n'
        yield f'{subj} <{SCHEMA_DESC}> "The {adj} {noun}{extra} entry {eid} is {ctx}."@en .\n'
        yield f"{subj} <{EX_CAT}> <http://example.org/cat{cat}> .\n"


def feed_text(pipe: Any, entities: int, seed: int) -> None:
    buf: list[str] = []
    for line in stream_text_ntriples(entities, seed):
        buf.append(line)
        if len(buf) >= 1024:
            pipe.write("".join(buf).encode("utf-8"))
            buf.clear()
    if buf:
        pipe.write("".join(buf).encode("utf-8"))


def write_fuseki_text_config(cfg_path: Path, store_dir: Path, idx_dir: Path) -> None:
    cfg_path.write_text(
        f"""@prefix fuseki: <http://jena.apache.org/fuseki#> .
@prefix rdf:    <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix tdb2:   <http://jena.apache.org/2016/tdb#> .
@prefix text:   <http://jena.apache.org/text#> .

<#service> rdf:type fuseki:Service ;
    fuseki:name "bench" ;
    fuseki:endpoint [ fuseki:operation fuseki:query ; fuseki:name "sparql" ] ;
    fuseki:dataset <#text_dataset> .

<#text_dataset> rdf:type text:TextDataset ;
    text:dataset <#tdb_dataset> ;
    text:index <#lucene> .

<#tdb_dataset> rdf:type tdb2:DatasetTDB2 ;
    tdb2:location "{store_dir}" .

<#lucene> rdf:type text:TextIndexLucene ;
    text:directory <file:{idx_dir}> ;
    text:storeValues true ;
    text:multilingualSupport true ;
    text:entityMap <#entMap> .

<#entMap> rdf:type text:EntityMap ;
    text:entityField "uri" ;
    text:uidField "uid" ;
    text:defaultField "name" ;
    text:langField "lang" ;
    text:map (
        [ text:field "name" ; text:predicate <{SCHEMA_NAME}> ]
        [ text:field "label" ; text:predicate <{RDFS_LABEL}> ]
        [ text:field "body" ; text:predicate <{SCHEMA_DESC}> ]
    ) .
""",
        encoding="utf-8",
    )


def _resolve_tool(comp: str, args: argparse.Namespace) -> dict[str, str] | None:
    if comp == "sparkles":
        b = sc.find_tool(args.binary)
        return {"bin": b} if b else None
    if comp == "qlever":
        qi = sc.find_tool(os.environ.get("QINDEX", ""), "qlever-index")
        qs = sc.find_tool(os.environ.get("QSERVER", ""), "qlever-server")
        return {"index": qi, "server": qs} if qi and qs else None
    if comp == "jena":
        ld = sc.find_tool(os.environ.get("TDBLOADER", ""), "tdb2.tdbloader")
        sv = sc.find_tool(os.environ.get("FUSEKI", ""), "fuseki-server")
        jv = sc.find_tool(os.environ.get("JAVA", ""), "java")
        return {"loader": ld, "server": sv, "java": jv} if ld and sv and jv else None
    return None


def _run_queries(endpoint: str, queries: dict[str, str], runs: int, timeout_s: int, extra: dict[str, str] | None = None) -> tuple[dict[str, Any], dict[str, Any], str]:
    timings: dict[str, Any] = {}
    digests: dict[str, Any] = {}
    for qname, qtext in queries.items():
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


def _configure_sparkles_text_entities(base_url: str, language: str, timeout_s: float) -> tuple[bool, float, str]:
    """Configure Sparkles full-text + multi-field entities index via PUT /$/text/bench and wait for ready."""
    cfg_payload = {
        "predicates": [SCHEMA_NAME, RDFS_LABEL, SCHEMA_DESC],
        "languages": [language] if language else ["en"],
        "entities": {
            "fields": [
                {"name": "name", "predicates": [SCHEMA_NAME, RDFS_LABEL], "boost": 2.0},
                {"name": "body", "predicates": [SCHEMA_DESC]},
            ]
        },
    }
    t0 = time.monotonic()
    req = urllib.request.Request(
        f"{base_url}/$/text/bench",
        data=json.dumps(cfg_payload).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="PUT",
    )
    try:
        with urllib.request.urlopen(req, timeout=min(60.0, timeout_s)) as resp:
            if resp.status not in (200, 201, 202):
                return False, time.monotonic() - t0, f"PUT /$/text/bench returned HTTP {resp.status}"
    except Exception as exc:  # noqa: BLE001
        return False, time.monotonic() - t0, str(exc)

    deadline = t0 + timeout_s
    while time.monotonic() < deadline:
        try:
            with urllib.request.urlopen(f"{base_url}/$/text/bench", timeout=5.0) as resp:
                if resp.status == 200:
                    st = json.loads(resp.read().decode("utf-8"))
                    if st.get("enabled") and st.get("state") == "ready":
                        return True, round(time.monotonic() - t0, 3), ""
                    if st.get("state") == "failed":
                        return False, round(time.monotonic() - t0, 3), st.get("message", "text rebuild failed")
        except Exception:  # noqa: BLE001
            pass
        time.sleep(0.25)
    return False, round(time.monotonic() - t0, 3), "timeout waiting for text index ready"


def _run_comparator(
    comp: str,
    tools: dict[str, str],
    cfg: dict[str, Any],
    args: argparse.Namespace,
    out_dir: Path,
    port: int,
    input_file: Path | None,
) -> dict[str, Any]:
    store = sc.allocate_store_dir(out_dir, comp)
    logs_dir = out_dir / "logs"
    use_systemd = sc.enforce_memory_cap_policy(args)
    allow_uncapped = args.allow_uncapped
    metrics: dict[str, Any] = {}
    env = os.environ.copy()

    if comp == "sparkles":
        bin_path = sc.stage_binary(tools["bin"], out_dir)
        load_cmd = [bin_path, "load", "--create", "--loc", str(store)]
        if input_file is not None:
            load_cmd.append(str(input_file))
            load_res = sc.run_managed_command(
                load_cmd, logs_dir / "text-load-sparkles.log",
                timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
                use_systemd=use_systemd, allow_uncapped=allow_uncapped,
                unit_name="text-load-sparkles", disk_paths=[store],
            )
        else:
            load_cmd += ["--format", "nt", "-"]
            load_res = sc.run_managed_command(
                load_cmd, logs_dir / "text-load-sparkles.log",
                timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
                use_systemd=use_systemd, allow_uncapped=allow_uncapped,
                unit_name="text-load-sparkles", disk_paths=[store],
                feeder=lambda p: feed_text(p, cfg["entities"], args.seed),
            )
        metrics["load"] = {"status": load_res.status, "elapsed_s": load_res.elapsed_s, "resources": load_res.resources}
        if load_res.status != sc.STATUS_OK:
            if not args.keep_data:
                shutil.rmtree(store, ignore_errors=True)
            return {"name": comp, "status": load_res.status, "note": load_res.note, "metrics": metrics, "answer_digests": {}}

        serve_cmd = [
            bin_path, "--result-cache-mb", "0", "serve",
            "--loc", f"bench={store}", "--host", "127.0.0.1", "--port", str(port), "--timeout", str(args.timeout_s),
        ]
        endpoint = f"http://127.0.0.1:{port}/bench/sparql"
        ready = f"http://127.0.0.1:{port}/api/v1/server/ready"
        queries = SPARKLES_QUERIES
        extra = None
    elif comp == "qlever":
        if input_file is None:
            return sc.unavailable_entry(comp, "qlever-index requires --input dump file on NVMe")
        (store / "settings.json").write_text(json.dumps({"num-triples-per-batch": 1_000_000}), encoding="utf-8")
        load_res = sc.run_managed_command(
            [tools["index"], "-i", "bench", "-F", "nt", "-f", str(input_file), "-p", "true", "-s", "settings.json"],
            logs_dir / "text-load-qlever.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped, cwd=store, disk_paths=[store],
        )
        metrics["load"] = {"status": load_res.status, "elapsed_s": load_res.elapsed_s, "resources": load_res.resources}
        if load_res.status != sc.STATUS_OK:
            if not args.keep_data:
                shutil.rmtree(store, ignore_errors=True)
            return {"name": comp, "status": load_res.status, "note": load_res.note, "metrics": metrics, "answer_digests": {}}
        build_res = sc.run_managed_command(
            [tools["index"], "-i", "bench", "-A", "-W"],
            logs_dir / "text-build-qlever.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped, cwd=store, disk_paths=[store],
        )
        metrics["index_build"] = {"status": build_res.status, "elapsed_s": build_res.elapsed_s, "resources": build_res.resources}
        if build_res.status != sc.STATUS_OK:
            if not args.keep_data:
                shutil.rmtree(store, ignore_errors=True)
            return {"name": comp, "status": build_res.status, "note": build_res.note, "metrics": metrics, "answer_digests": {}}
        serve_cmd = [
            tools["server"], "-i", "bench", "-t", "-p", str(port),
            "-m", f"{max(2, args.memory_cap_gb - 4)}G", "-c", "2G", "-e", "0B",
            "-s", f"{args.timeout_s}s", "-j", str(os.cpu_count() or 4),
        ]
        endpoint = f"http://127.0.0.1:{port}/"
        ready = f"http://127.0.0.1:{port}/?cmd=stats"
        queries = QLEVER_QUERIES
        extra = {}
    else:  # jena-text
        if input_file is None:
            return sc.unavailable_entry(comp, "jena-text benchmark requires --input dump file on NVMe")
        env.pop("JAVA_HOME", None)
        tdb_dir = store / "tdb2"
        idx_dir = store / "lucene"
        cfg_file = store / "fuseki-text.ttl"
        write_fuseki_text_config(cfg_file, tdb_dir, idx_dir)
        load_res = sc.run_managed_command(
            [tools["loader"], "--loc", str(tdb_dir), str(input_file)],
            logs_dir / "text-load-jena.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped, env=env, disk_paths=[tdb_dir],
        )
        metrics["load"] = {"status": load_res.status, "elapsed_s": load_res.elapsed_s, "resources": load_res.resources}
        if load_res.status != sc.STATUS_OK:
            if not args.keep_data:
                shutil.rmtree(store, ignore_errors=True)
            return {"name": comp, "status": load_res.status, "note": load_res.note, "metrics": metrics, "answer_digests": {}}
        fhome = Path(tools["server"]).resolve().parent
        fjar = fhome / "fuseki-server.jar"
        if not fjar.is_file():
            fjar = fhome.parent / "fuseki-server.jar"
        if not fjar.is_file():
            if not args.keep_data:
                shutil.rmtree(store, ignore_errors=True)
            return sc.unavailable_entry(comp, "fuseki-server.jar not located alongside fuseki-server")
        build_res = sc.run_managed_command(
            [tools["java"], f"-Xmx{max(2, args.memory_cap_gb - 4)}G", "-cp", str(fjar), "jena.textindexer", f"--desc={cfg_file}"],
            logs_dir / "text-build-jena.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped, env=env, disk_paths=[idx_dir],
        )
        metrics["index_build"] = {
            "status": build_res.status, "elapsed_s": build_res.elapsed_s,
            "index_bytes": sc.dir_bytes(idx_dir), "resources": build_res.resources,
        }
        if build_res.status != sc.STATUS_OK:
            if not args.keep_data:
                shutil.rmtree(store, ignore_errors=True)
            return {"name": comp, "status": build_res.status, "note": build_res.note, "metrics": metrics, "answer_digests": {}}
        env["JVM_ARGS"] = f"-Xmx{max(2, args.memory_cap_gb - 4)}G"
        serve_cmd = [tools["server"], f"--config={cfg_file}", "--port", str(port)]
        endpoint = f"http://127.0.0.1:{port}/bench/sparql"
        ready = f"http://127.0.0.1:{port}/$/ping"
        queries = JENA_QUERIES
        extra = None

    srv = sc.start_managed_server(
        f"text-{comp}", serve_cmd, port, endpoint, ready, logs_dir / f"text-serve-{comp}.log",
        memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped,
        cwd=store if comp == "qlever" else None, env=env, disk_paths=[store],
    )
    try:
        ok, st = srv.wait_ready(timeout_s=min(600.0, float(args.timeout_s)))
        if not ok:
            return {"name": comp, "status": st, "note": f"server not ready ({st})", "metrics": metrics, "answer_digests": {}}
        if comp == "sparkles":
            tok, elapsed_s, note = _configure_sparkles_text_entities(
                f"http://127.0.0.1:{port}", args.language, float(args.load_timeout_s)
            )
            metrics["index_build"] = {
                "status": sc.STATUS_OK if tok else sc.STATUS_ERROR,
                "elapsed_s": elapsed_s,
                "index_bytes": sc.dir_bytes(store / "text"),
                "entities_configured": tok,
                "note": note,
            }
            if not tok:
                return {"name": comp, "status": sc.STATUS_ERROR, "note": f"text index config failed: {note}", "metrics": metrics, "answer_digests": {}}
        timings, digests, q_st = _run_queries(endpoint, queries, cfg["warm_runs"], args.timeout_s, extra=extra)
        metrics["queries"] = timings
    finally:
        metrics["serve_resources"] = srv.stop()
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
    return {"name": comp, "status": q_st, "note": "", "metrics": metrics, "answer_digests": digests}


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="scale_text.py",
        description="Full-text BM25 & entity prefix/fuzzy typeahead benchmark at 100M-1B+ literals.",
    )
    sc.add_standard_args(
        p, "text",
        default_comparators=DEFAULT_COMPARATORS,
        allowed_comparators=ALLOWED_COMPARATORS,
    )
    p.add_argument("--input", default="", help="optional external DBpedia/Wikidata N-Triples dump")
    p.add_argument("--language", default="en", help="Sparkles text analyzer language tag (default: en)")
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    comps = sc.parse_comparators(args.comparators, ALLOWED_COMPARATORS)
    cfg = dict(SCALES[args.scale])
    out_dir = sc.prepare_out_dir("text", args.scale, args.out, allow_overwrite=args.allow_overwrite)
    input_file = Path(args.input).expanduser().resolve() if args.input else None
    if input_file is not None:
        cfg["external_input"] = str(input_file)

    if args.dry_run:
        s1 = list(stream_text_ntriples(5, args.seed))
        s2 = list(stream_text_ntriples(5, args.seed))
        assert s1 == s2 and len(s1) > 0, "text generator determinism failed"
        results = {}
        for i, comp in enumerate(comps):
            tools = _resolve_tool(comp, args)
            cmds = [
                f"{comp}: load {'<input>' if input_file else 'streamed multilingual literals'}",
                f"{comp}: build full-text / entity index (language={args.language})",
                f"{comp}: serve on port {args.port_base + i + 1} and run {len(SPARKLES_QUERIES if comp == 'sparkles' else QLEVER_QUERIES)} queries",
            ]
            results[comp] = sc.dry_run_entry(comp, tools is not None, cmds)
        rec, man, status = sc.write_run_record(
            out_dir, suite="text", scale=args.scale, args=args,
            scale_config=cfg, comparators=results,
            extra={"sparkles_queries": list(SPARKLES_QUERIES.keys()), "sample_lines": len(s1)},
        )
        sc.log(f"[dry-run] text ({args.scale}) wrote {rec} and {man}")
        return sc.exit_code_for_status(status)

    sc.enforce_memory_cap_policy(args)
    results = {}
    for i, comp in enumerate(comps):
        tools = _resolve_tool(comp, args)
        if tools is None:
            results[comp] = sc.unavailable_entry(comp, "required executable not found")
            continue
        results[comp] = _run_comparator(comp, tools, cfg, args, out_dir, args.port_base + i + 1, input_file)

    verification = sc.verify_answer_digests(results, reference="sparkles")
    rec, man, status = sc.write_run_record(
        out_dir, suite="text", scale=args.scale, args=args,
        scale_config=cfg, comparators=results, verification=verification,
    )
    sc.log(f"text ({args.scale}) status={status} -> {rec} ({man})")
    return sc.exit_code_for_status(status)


if __name__ == "__main__":
    raise SystemExit(main())
