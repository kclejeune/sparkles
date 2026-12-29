#!/usr/bin/env python3
"""Core Loading, Indexing & SPARQL scale benchmark (1B -> 10B+ triples).

Streams LUBM/WatDiv-shaped N-Triples directly into loaders (zero multi-hundred-GB
intermediate temp files unless --data-file is passed), measures bulk load time,
peak RSS (VmHWM), on-disk footprint, cold-open latency, and cold/warm SPARQL
query latency across point lookup, star join, multi-hop, aggregation,
ORDER BY/LIMIT, and OPTIONAL patterns.

Comparators: sparkles, qlever, jena (Fuseki TDB2), oxigraph, fluree.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
import tempfile
import time
from pathlib import Path
from typing import Any, Iterator

sys.path.insert(0, str(Path(__file__).resolve().parent))
import scale_common as sc  # noqa: E402

ALLOWED_COMPARATORS = ("sparkles", "qlever", "jena", "oxigraph", "fluree")
DEFAULT_COMPARATORS = ("sparkles", "qlever", "jena", "oxigraph", "fluree")

# Each entity contributes 14 triples and every fourth one adds a homepage.
# Targets refer to input lines before the store deduplicates repeated edges.
def input_triples(entities: int) -> int:
    return 14 * entities + (entities + 3) // 4


SCALES: dict[str, dict[str, Any]] = {
    "smoke": {"entities": 10_000, "target_triples": 100_000, "est_nt_gib": 0.01, "est_idx_gib": 0.02, "warm_runs": 3, "cold_runs": 1},
    "100m": {"entities": 10_000_000, "target_triples": 100_000_000, "est_nt_gib": 14.0, "est_idx_gib": 8.0, "warm_runs": 5, "cold_runs": 1},
    "1b": {"entities": 100_000_000, "target_triples": 1_000_000_000, "est_nt_gib": 145.0, "est_idx_gib": 75.0, "warm_runs": 5, "cold_runs": 1},
    "10b": {"entities": 701_754_386, "target_triples": 10_000_000_000, "est_nt_gib": 1360.0, "est_idx_gib": 480.0, "warm_runs": 3, "cold_runs": 1},
}

PREFIXES = (
    "PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>\n"
    "PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>\n"
    "PREFIX ub: <http://swat.cse.lehigh.edu/onto/univ-bench.owl#>\n"
    "PREFIX wd: <http://example.org/watdiv/>\n"
    "PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>\n"
)

QUERIES: dict[str, str] = {
    "point-lookup": PREFIXES + """
SELECT ?p ?o WHERE {
  <http://example.org/entity/42> ?p ?o .
}
""",
    "star-join": PREFIXES + """
SELECT ?s ?name ?email ?dept ?age WHERE {
  ?s rdf:type ub:GraduateStudent ;
     ub:name ?name ;
     ub:emailAddress ?email ;
     ub:memberOf ?dept ;
     wd:age ?age .
  FILTER(?age >= 25 && ?age <= 35)
}
LIMIT 1000
""",
    "multi-hop": PREFIXES + """
SELECT ?student ?advisor ?pub WHERE {
  ?student ub:advisor ?advisor .
  ?advisor ub:worksFor ?dept .
  ?dept ub:subOrganizationOf <http://example.org/univ/0> .
  ?pub ub:publicationAuthor ?student .
}
LIMIT 1000
""",
    "aggregation": PREFIXES + """
SELECT ?dept (COUNT(?s) AS ?cnt) (AVG(?score) AS ?avgScore) WHERE {
  ?s rdf:type ub:GraduateStudent ;
     ub:memberOf ?dept ;
     wd:score ?score .
}
GROUP BY ?dept
ORDER BY DESC(?cnt)
LIMIT 50
""",
    "order-by-limit": PREFIXES + """
SELECT ?pub ?year ?score WHERE {
  ?pub rdf:type ub:Publication ;
       wd:year ?year ;
       wd:score ?score .
}
ORDER BY DESC(?score) ASC(?year)
LIMIT 500
""",
    "optional-join": PREFIXES + """
SELECT ?s ?name ?homepage ?pub WHERE {
  ?s rdf:type ub:GraduateStudent ;
     ub:name ?name .
  OPTIONAL { ?s wd:homepage ?homepage . }
  OPTIONAL { ?pub ub:publicationAuthor ?s . }
}
LIMIT 1000
""",
}

FIRST_NAMES = ("Ada", "Alan", "Grace", "Linus", "Leslie", "Barbara", "Donald", "Ken", "Margaret", "Tim")
TOPICS = ("graphs", "indexes", "compaction", "queries", "vectors", "spatial", "reasoning", "storage")


def stream_ntriples(entities: int, seed: int) -> Iterator[str]:
    """Deterministically yield 14 or 15 LUBM/WatDiv-shaped N-Triples per entity."""
    rng = sc.SplitMix64(seed)
    n_univ = max(1, entities // 10_000)
    n_dept = max(2, entities // 500)
    n_prof = max(2, entities // 50)
    for eid in range(entities):
        subj = f"<http://example.org/entity/{eid}>"
        dept = eid % n_dept
        univ = dept % n_univ
        advisor = rng.next_int(n_prof)
        name = f"{FIRST_NAMES[rng.next_int(len(FIRST_NAMES))]}_{eid}"
        age = 20 + rng.next_int(45)
        score = rng.next_int(10000)
        year = 2000 + rng.next_int(27)
        topic = TOPICS[rng.next_int(len(TOPICS))]
        yield f"{subj} <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://swat.cse.lehigh.edu/onto/univ-bench.owl#GraduateStudent> .\n"
        yield f'{subj} <http://swat.cse.lehigh.edu/onto/univ-bench.owl#name> "{name}" .\n'
        yield f'{subj} <http://swat.cse.lehigh.edu/onto/univ-bench.owl#emailAddress> "u{eid}@univ{univ}.edu" .\n'
        yield f"{subj} <http://swat.cse.lehigh.edu/onto/univ-bench.owl#memberOf> <http://example.org/dept/{dept}> .\n"
        yield f"<http://example.org/dept/{dept}> <http://swat.cse.lehigh.edu/onto/univ-bench.owl#subOrganizationOf> <http://example.org/univ/{univ}> .\n"
        yield f"{subj} <http://swat.cse.lehigh.edu/onto/univ-bench.owl#advisor> <http://example.org/entity/{advisor}> .\n"
        yield f"<http://example.org/entity/{advisor}> <http://swat.cse.lehigh.edu/onto/univ-bench.owl#worksFor> <http://example.org/dept/{dept}> .\n"
        yield f'{subj} <http://example.org/watdiv/age> "{age}"^^<http://www.w3.org/2001/XMLSchema#integer> .\n'
        yield f'{subj} <http://example.org/watdiv/score> "{score}"^^<http://www.w3.org/2001/XMLSchema#integer> .\n'
        yield (
            f"<http://example.org/pub/{eid}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://swat.cse.lehigh.edu/onto/univ-bench.owl#Publication> .\n"
            f"<http://example.org/pub/{eid}> <http://swat.cse.lehigh.edu/onto/univ-bench.owl#publicationAuthor> {subj} .\n"
            f'<http://example.org/pub/{eid}> <http://example.org/watdiv/year> "{year}"^^<http://www.w3.org/2001/XMLSchema#integer> .\n'
            f'<http://example.org/pub/{eid}> <http://example.org/watdiv/score> "{score}"^^<http://www.w3.org/2001/XMLSchema#integer> .\n'
            f'<http://example.org/pub/{eid}> <http://example.org/watdiv/topic> "{topic}" .\n'
        )
        if eid % 4 == 0:
            yield f'{subj} <http://example.org/watdiv/homepage> "https://example.org/~u{eid}" .\n'


def feed_ntriples(stdin_pipe: Any, entities: int, seed: int) -> int:
    return _write_ntriples_stream(stdin_pipe, entities, seed)


def _write_ntriples_stream(fh: Any, entities: int, seed: int) -> int:
    count = 0
    buf: list[str] = []
    for chunk in stream_ntriples(entities, seed):
        count += chunk.count("\n")
        buf.append(chunk)
        if len(buf) >= 2048:
            fh.write("".join(buf).encode("utf-8"))
            buf.clear()
    if buf:
        fh.write("".join(buf).encode("utf-8"))
    return count


def write_data_file(path: Path, entities: int, seed: int) -> int:
    """Exclusively create path (never truncating an existing file) and stream N-Triples."""
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("xb", buffering=1 << 20) as fh:
        return _write_ntriples_stream(fh, entities, seed)


def materialize_unique_data_file(out_dir: Path, entities: int, seed: int) -> tuple[Path, int]:
    """Create a unique data-*.nt file inside out_dir so pre-existing data.nt is never touched."""
    out_dir.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(
        prefix="data-", suffix=".nt", dir=str(out_dir), delete=False, buffering=1 << 20
    ) as fh:
        data_path = Path(fh.name)
        try:
            count = _write_ntriples_stream(fh, entities, seed)
        except BaseException:
            data_path.unlink(missing_ok=True)
            raise
    return data_path, count


def _measure_queries(
    endpoint_url: str,
    warm_runs: int,
    timeout_s: int,
    extra_fields: dict[str, str] | None = None,
) -> tuple[dict[str, Any], dict[str, Any], str]:
    timings: dict[str, Any] = {}
    digests: dict[str, Any] = {}
    for qname, qtext in QUERIES.items():
        # Warm-up and answer capture
        try:
            code, body, _, _ = sc.sparql_request(
                endpoint_url, qtext, timeout_s=timeout_s, extra_fields=extra_fields
            )
        except Exception as exc:  # noqa: BLE001
            timings[qname] = {"status": sc.STATUS_TIMEOUT if "timed out" in str(exc).lower() else sc.STATUS_ERROR, "note": str(exc)}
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
    if comp == "jena":
        ld = sc.find_tool(os.environ.get("TDBLOADER", ""), "tdb2.tdbloader", "tdb2.xloader")
        sv = sc.find_tool(os.environ.get("FUSEKI", ""), "fuseki-server")
        return {"loader": ld, "server": sv} if ld and sv else None
    if comp == "oxigraph":
        ox = sc.find_tool(os.environ.get("OXIGRAPH", ""), "oxigraph")
        return {"bin": ox} if ox else None
    if comp == "fluree":
        fl = sc.find_tool(os.environ.get("FLUREE", ""), "fluree")
        return {"bin": fl} if fl else None
    return None


def _plan_commands(comp: str, cfg: dict[str, Any], out_dir: Path, port: int, tools: dict[str, str] | None) -> list[str]:
    store = out_dir / "stores" / comp
    data_hint = str(out_dir / "data.nt")
    if comp == "sparkles":
        b = tools["bin"] if tools else "sparkles"
        return [
            f"{b} load --create --format nt --loc {store} -  # streamed N-Triples ({cfg['target_triples']:,} target triples)",
            f"{b} --result-cache-mb 0 serve --loc bench={store} --port {port} --timeout 600",
        ]
    if comp == "qlever":
        qi = tools["index"] if tools else "qlever-index"
        qs = tools["server"] if tools else "qlever-server"
        return [
            f"{qi} -i bench -F nt -f {data_hint} -p true -s settings.json",
            f"{qs} -i bench -p {port} -m 16G -c 2G -e 0B -s 600s -j 16",
        ]
    if comp == "jena":
        ld = tools["loader"] if tools else "tdb2.tdbloader"
        sv = tools["server"] if tools else "fuseki-server"
        return [
            f"{ld} --loc {store} {data_hint}",
            f"JVM_ARGS=-Xmx16G {sv} --port {port} --loc {store} /bench",
        ]
    if comp == "oxigraph":
        ox = tools["bin"] if tools else "oxigraph"
        return [
            f"{ox} load --location {store} --format nt  # streamed stdin",
            f"{ox} serve --location {store} --bind 127.0.0.1:{port} --timeout-s 600",
        ]
    fl = tools["bin"] if tools else "fluree"
    return [
        f"{fl} create bench --from {data_hint} --chunk-size-mb 16",
        f"{fl} server run --listen-addr 127.0.0.1:{port} --storage-path {store}/.fluree/storage",
    ]


def _run_comparator(
    comp: str,
    tools: dict[str, str],
    cfg: dict[str, Any],
    args: argparse.Namespace,
    out_dir: Path,
    port: int,
    data_file: Path | None,
) -> dict[str, Any]:
    store = sc.allocate_store_dir(out_dir, comp)
    logs_dir = out_dir / "logs"
    use_systemd = sc.enforce_memory_cap_policy(args)
    allow_uncapped = args.allow_uncapped
    metrics: dict[str, Any] = {}
    env = os.environ.copy()

    def feed(pipe: Any) -> None:
        metrics["generated_triples"] = feed_ntriples(pipe, cfg["entities"], args.seed)

    # Load phase
    if comp == "sparkles":
        bin_path = sc.stage_binary(tools["bin"], out_dir)
        load_cmd = [bin_path, "load", "--create", "--loc", str(store)]
        if data_file is not None:
            load_cmd.append(str(data_file))
            load_res = sc.run_managed_command(
                load_cmd, logs_dir / "core-load-sparkles.log",
                timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
                use_systemd=use_systemd, allow_uncapped=allow_uncapped,
                unit_name="core-load-sparkles", disk_paths=[store],
            )
        else:
            load_cmd += ["--format", "nt", "-"]
            load_res = sc.run_managed_command(
                load_cmd, logs_dir / "core-load-sparkles.log",
                timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
                use_systemd=use_systemd, allow_uncapped=allow_uncapped,
                unit_name="core-load-sparkles", disk_paths=[store],
                feeder=feed,
            )
        serve_cmd = [
            bin_path, "--result-cache-mb", "0", "serve",
            "--loc", f"bench={store}", "--host", "127.0.0.1", "--port", str(port),
            "--timeout", str(args.timeout_s),
        ]
        endpoint_url = f"http://127.0.0.1:{port}/bench/sparql"
        ready_url = f"http://127.0.0.1:{port}/api/v1/server/ready"
        extra_fields = None
    elif comp == "oxigraph":
        load_cmd = [tools["bin"], "load", "--location", str(store), "--format", "nt"]
        if data_file is not None:
            load_cmd += ["--file", str(data_file)]
            load_res = sc.run_managed_command(
                load_cmd, logs_dir / "core-load-oxigraph.log",
                timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
                use_systemd=use_systemd, allow_uncapped=allow_uncapped,
                unit_name="core-load-oxigraph", disk_paths=[store],
            )
        else:
            load_res = sc.run_managed_command(
                load_cmd, logs_dir / "core-load-oxigraph.log",
                timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
                use_systemd=use_systemd, allow_uncapped=allow_uncapped,
                unit_name="core-load-oxigraph", disk_paths=[store],
                feeder=feed,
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
            return sc.unavailable_entry(comp, "qlever-index requires --data-file on NVMe (cannot consume anonymous stdin pipe cleanly)")
        (store / "settings.json").write_text(
            json.dumps({"num-triples-per-batch": 1_000_000, "ascii-prefixes-only": False}), encoding="utf-8"
        )
        load_cmd = [tools["index"], "-i", "bench", "-F", "nt", "-f", str(data_file), "-p", "true", "-s", "settings.json"]
        load_res = sc.run_managed_command(
            load_cmd, logs_dir / "core-load-qlever.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            unit_name="core-load-qlever", cwd=store, disk_paths=[store],
        )
        serve_cmd = [
            tools["server"], "-i", "bench", "-p", str(port),
            "-m", f"{max(2, args.memory_cap_gb - 4)}G", "-c", "2G", "-e", "0B",
            "-s", f"{args.timeout_s}s", "-j", str(os.cpu_count() or 4),
        ]
        endpoint_url = f"http://127.0.0.1:{port}/"
        ready_url = f"http://127.0.0.1:{port}/?cmd=stats"
        extra_fields = {}
    elif comp == "jena":
        if data_file is None:
            return sc.unavailable_entry(comp, "tdb2.tdbloader requires --data-file on NVMe")
        env.pop("JAVA_HOME", None)
        load_cmd = [tools["loader"], "--loc", str(store), str(data_file)]
        load_res = sc.run_managed_command(
            load_cmd, logs_dir / "core-load-jena.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            unit_name="core-load-jena", env=env, disk_paths=[store],
        )
        env["JVM_ARGS"] = f"-Xmx{max(2, args.memory_cap_gb - 4)}G"
        serve_cmd = [tools["server"], f"--timeout={args.timeout_s * 1000}", "--port", str(port), "--loc", str(store), "/bench"]
        endpoint_url = f"http://127.0.0.1:{port}/bench/sparql"
        ready_url = f"http://127.0.0.1:{port}/$/ping"
        extra_fields = None
    else:  # fluree
        if data_file is None:
            return sc.unavailable_entry(comp, "fluree create requires --data-file on NVMe")
        load_cmd = [tools["bin"], "create", "bench", "--from", str(data_file), "--chunk-size-mb", "16"]
        load_res = sc.run_managed_command(
            load_cmd, logs_dir / "core-load-fluree.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            unit_name="core-load-fluree", cwd=store, disk_paths=[store],
        )
        env["FLUREE_CACHE_MAX_MB"] = str(max(512, (args.memory_cap_gb - 4) * 512))
        env["FLUREE_PATH_MAX_VISITED"] = "20000000"
        serve_cmd = [
            tools["bin"], "server", "run",
            "--listen-addr", f"127.0.0.1:{port}",
            "--storage-path", str(store / ".fluree" / "storage"),
            "--log-level", "warn",
        ]
        endpoint_url = f"http://127.0.0.1:{port}/v1/fluree/query/bench:main"
        ready_url = f"http://127.0.0.1:{port}/health"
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
        return {"name": comp, "status": load_res.status, "note": f"load failed: {load_res.note}", "metrics": metrics, "answer_digests": {}}

    # Cold-open latency (evict page cache -> launch -> wait ready -> first ASK)
    evicted = sc.evict_page_cache(store)
    srv = sc.start_managed_server(
        f"core-{comp}", serve_cmd, port, endpoint_url, ready_url,
        logs_dir / f"core-serve-{comp}.log",
        memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped,
        cwd=store if comp in ("qlever", "fluree") else None,
        env=env, disk_paths=[store],
    )
    try:
        ok, st = srv.wait_ready(timeout_s=min(600.0, float(args.timeout_s)))
        metrics["cold_open"] = {"status": st, "ready_s": srv.ready_s, "evicted_files": evicted}
        if not ok:
            return {"name": comp, "status": st, "note": f"server failed to become ready ({st})", "metrics": metrics, "answer_digests": {}}
        timings, digests, q_status = _measure_queries(endpoint_url, cfg["warm_runs"], args.timeout_s, extra_fields=extra_fields)
        metrics["queries"] = timings
    finally:
        metrics["serve_resources"] = srv.stop()
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)

    return {
        "name": comp,
        "status": q_status,
        "note": "",
        "metrics": metrics,
        "answer_digests": digests,
    }


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="scale_core.py",
        description="Core loading, indexing, cold-open, and SPARQL stress benchmark (smoke -> 100m -> 1b -> 10b).",
    )
    sc.add_standard_args(
        p, "core",
        default_comparators=DEFAULT_COMPARATORS,
        allowed_comparators=ALLOWED_COMPARATORS,
    )
    p.add_argument("--universities", type=int, help="generate 10,000 entities per university (100000 gives 14.25B input triples)")
    p.add_argument(
        "--data-file",
        default="",
        help="optional path to reuse or materialize N-Triples on NVMe (required for QLever/Jena/Fluree)",
    )
    p.add_argument(
        "--materialize-data",
        action="store_true",
        help="write synthetic N-Triples to a unique <out>/data-*.nt file so file-based comparators can run",
    )
    return p


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    comps = sc.parse_comparators(args.comparators, ALLOWED_COMPARATORS)
    cfg = dict(SCALES[args.scale])
    if args.universities is not None:
        if args.universities < 1:
            parser.error("--universities must be positive")
        cfg["entities"] = args.universities * 10_000
        cfg["target_triples"] = input_triples(cfg["entities"])
        cfg["est_nt_gib"] = 1360 * cfg["target_triples"] / 10**10
        cfg["est_idx_gib"] = 480 * cfg["target_triples"] / 10**10
    cfg["synthetic_input_triples"] = input_triples(cfg["entities"])
    out_dir = sc.prepare_out_dir("core", args.scale, args.out, allow_overwrite=args.allow_overwrite)

    # Always validate streaming generator determinism on a bounded sample during --dry-run.
    if args.dry_run:
        sample_a = list(stream_ntriples(5, args.seed))
        sample_b = list(stream_ntriples(5, args.seed))
        sample_lines = sum(chunk.count("\n") for chunk in sample_a)
        assert sample_a == sample_b and sample_lines == input_triples(5), "generator determinism check failed"
        results: dict[str, dict[str, Any]] = {}
        for i, comp in enumerate(comps):
            tools = _resolve_tool(comp, args)
            cmds = _plan_commands(comp, cfg, out_dir, args.port_base + i + 1, tools)
            results[comp] = sc.dry_run_entry(comp, tools is not None, cmds)
        rec, man, status = sc.write_run_record(
            out_dir, suite="core", scale=args.scale, args=args,
            scale_config=cfg, comparators=results,
            extra={"queries": list(QUERIES.keys()), "sample_lines": sample_lines},
        )
        sc.log(f"[dry-run] core ({args.scale}) wrote {rec} and {man}")
        return sc.exit_code_for_status(status)

    sc.enforce_memory_cap_policy(args)

    data_file: Path | None = None
    created_data = False
    if args.data_file:
        data_file = Path(args.data_file).expanduser().resolve()
        if not data_file.is_file():
            sc.log(f"generating N-Triples into {data_file} ({cfg['entities']} entities)...")
            try:
                triples = write_data_file(data_file, cfg["entities"], args.seed)
                created_data = True
                cfg["generated_triples"] = triples
            except FileExistsError:
                pass
    elif args.materialize_data:
        data_file, triples = materialize_unique_data_file(out_dir, cfg["entities"], args.seed)
        sc.log(f"materialized N-Triples into {data_file} ({triples} triples)...")
        cfg["generated_triples"] = triples
        created_data = True

    results = {}
    try:
        for i, comp in enumerate(comps):
            tools = _resolve_tool(comp, args)
            if tools is None:
                sc.log(f"skipping {comp}: binary/tool unavailable")
                results[comp] = sc.unavailable_entry(comp, "required executable not found on PATH or flag")
                continue
            sc.log(f"running core comparator: {comp} (scale={args.scale}, cap={args.memory_cap_gb} GiB)")
            results[comp] = _run_comparator(comp, tools, cfg, args, out_dir, args.port_base + i + 1, data_file)
    finally:
        if created_data and data_file is not None and not args.keep_data:
            data_file.unlink(missing_ok=True)

    verification = sc.verify_answer_digests(results, reference="sparkles")
    rec, man, status = sc.write_run_record(
        out_dir, suite="core", scale=args.scale, args=args,
        scale_config=cfg, comparators=results, verification=verification,
        extra={"queries": list(QUERIES.keys())},
    )
    sc.log(f"core ({args.scale}) status={status} -> {rec} ({man})")
    return sc.exit_code_for_status(status)


if __name__ == "__main__":
    raise SystemExit(main())
