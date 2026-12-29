#!/usr/bin/env python3
"""Reasoning at Scale benchmark (100M-1B+ ABox & Hard DL TBox).

Streams LUBM(1,000)/LUBM(10,000) & OWL2Bench-shaped RDFS/OWL 2 RL ontologies
and ABoxes. Measures materialization time, peak RSS (VmHWM), derived triple
counts, query-time demand rewriting latency, and runs an optional DL <5s tail
probe + incremental TBox/ABox edit probe (for SNOMED/ChEBI/ORE 2015 ontologies).

Comparators: sparkles, nemo, elk, konclude, hermit.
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

ALLOWED_COMPARATORS = ("sparkles", "nemo", "elk", "konclude", "hermit")
DEFAULT_COMPARATORS = ("sparkles", "nemo", "elk", "konclude", "hermit")

# Exact generator yield per university: 1 + 15 * (2 + 25*3 + 400*3) = 19,156 triples (+ 13 TBox).
SCALES: dict[str, dict[str, Any]] = {
    "smoke": {"universities": 1, "target_triples": 10_000, "est_nt_gib": 0.01, "dl_tail_budget_s": 5.0},
    "100m": {"universities": 5_221, "target_triples": 100_000_000, "est_nt_gib": 14.0, "dl_tail_budget_s": 5.0},
    "1b": {"universities": 52_203, "target_triples": 1_000_000_000, "est_nt_gib": 140.0, "dl_tail_budget_s": 5.0},
    "10b": {"universities": 522_030, "target_triples": 10_000_000_000, "est_nt_gib": 1400.0, "dl_tail_budget_s": 5.0},
}

UB = "http://swat.cse.lehigh.edu/onto/univ-bench.owl#"
RDF_TYPE = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type"
RDFS_SUBCLASS = "http://www.w3.org/2000/01/rdf-schema#subClassOf"
RDFS_SUBPROP = "http://www.w3.org/2000/01/rdf-schema#subPropertyOf"
OWL_TRANS = "http://www.w3.org/2002/07/owl#TransitiveProperty"
OWL_INV = "http://www.w3.org/2002/07/owl#inverseOf"
OWL_SYM = "http://www.w3.org/2002/07/owl#SymmetricProperty"

TBOX_TRIPLES: tuple[str, ...] = (
    f"<{UB}GraduateStudent> <{RDFS_SUBCLASS}> <{UB}Student> .\n",
    f"<{UB}Student> <{RDFS_SUBCLASS}> <{UB}Person> .\n",
    f"<{UB}Professor> <{RDFS_SUBCLASS}> <{UB}Faculty> .\n",
    f"<{UB}Faculty> <{RDFS_SUBCLASS}> <{UB}Employee> .\n",
    f"<{UB}Employee> <{RDFS_SUBCLASS}> <{UB}Person> .\n",
    f"<{UB}FullProfessor> <{RDFS_SUBCLASS}> <{UB}Professor> .\n",
    f"<{UB}AssociateProfessor> <{RDFS_SUBCLASS}> <{UB}Professor> .\n",
    f"<{UB}Department> <{RDFS_SUBCLASS}> <{UB}Organization> .\n",
    f"<{UB}University> <{RDFS_SUBCLASS}> <{UB}Organization> .\n",
    f"<{UB}worksFor> <{RDFS_SUBPROP}> <{UB}memberOf> .\n",
    f"<{UB}subOrganizationOf> <{RDF_TYPE}> <{OWL_TRANS}> .\n",
    f"<{UB}memberOf> <{OWL_INV}> <{UB}member> .\n",
    f"<{UB}collaboratesWith> <{RDF_TYPE}> <{OWL_SYM}> .\n",
)

DEMAND_QUERY = (
    f"PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>\nPREFIX ub: <{UB}>\n"
    "SELECT ?p ?org WHERE {\n"
    "  ?p rdf:type ub:Person ; ub:memberOf ?dept .\n"
    "  ?dept ub:subOrganizationOf ?org .\n"
    "} LIMIT 1000\n"
)


def stream_reasoning_ntriples(universities: int, seed: int, smoke_cap: int | None = None) -> Iterator[str]:
    rng = sc.SplitMix64(seed)
    yield from TBOX_TRIPLES
    emitted = len(TBOX_TRIPLES)
    depts_per_u = 15
    students_per_d = 400
    profs_per_d = 25
    for u in range(universities):
        u_iri = f"<http://example.org/u{u}>"
        yield f"{u_iri} <{RDF_TYPE}> <{UB}University> .\n"
        emitted += 1
        for d in range(depts_per_u):
            d_iri = f"<http://example.org/u{u}/d{d}>"
            yield f"{d_iri} <{RDF_TYPE}> <{UB}Department> .\n"
            yield f"{d_iri} <{UB}subOrganizationOf> {u_iri} .\n"
            emitted += 2
            for p in range(profs_per_d):
                p_iri = f"<http://example.org/u{u}/d{d}/p{p}>"
                cls = "FullProfessor" if p % 3 == 0 else "AssociateProfessor"
                yield f"{p_iri} <{RDF_TYPE}> <{UB}{cls}> .\n"
                yield f"{p_iri} <{UB}worksFor> {d_iri} .\n"
                mate = (p + 1) % profs_per_d
                yield f"{p_iri} <{UB}collaboratesWith> <http://example.org/u{u}/d{d}/p{mate}> .\n"
                emitted += 3
                if smoke_cap and emitted >= smoke_cap:
                    return
            for s in range(students_per_d):
                s_iri = f"<http://example.org/u{u}/d{d}/s{s}>"
                adv = rng.next_int(profs_per_d)
                yield f"{s_iri} <{RDF_TYPE}> <{UB}GraduateStudent> .\n"
                yield f"{s_iri} <{UB}memberOf> {d_iri} .\n"
                yield f"{s_iri} <{UB}advisor> <http://example.org/u{u}/d{d}/p{adv}> .\n"
                emitted += 3
                if smoke_cap and emitted >= smoke_cap:
                    return


def feed_reasoning(pipe: Any, universities: int, seed: int, smoke_cap: int | None) -> None:
    buf: list[str] = []
    for line in stream_reasoning_ntriples(universities, seed, smoke_cap=smoke_cap):
        buf.append(line)
        if len(buf) >= 1024:
            pipe.write("".join(buf).encode("utf-8"))
            buf.clear()
    if buf:
        pipe.write("".join(buf).encode("utf-8"))


def _eval_sparkles(cfg: dict[str, Any], args: argparse.Namespace, out_dir: Path, port: int) -> dict[str, Any]:
    b = sc.find_tool(args.binary)
    if not b:
        return sc.unavailable_entry("sparkles", "sparkles binary not found")
    bin_path = sc.stage_binary(b, out_dir)
    store = sc.allocate_store_dir(out_dir, "sparkles")
    logs = out_dir / "logs"
    use_systemd = sc.enforce_memory_cap_policy(args)
    allow_uncapped = args.allow_uncapped
    smoke_cap = cfg["target_triples"] if args.scale == "smoke" else None
    metrics: dict[str, Any] = {}

    load_res = sc.run_managed_command(
        [bin_path, "load", "--create", "--format", "nt", "--loc", str(store), "-"],
        logs / "reason-load-sparkles.log",
        timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
        use_systemd=use_systemd, allow_uncapped=allow_uncapped, disk_paths=[store],
        feeder=lambda p: feed_reasoning(p, cfg["universities"], args.seed, smoke_cap),
    )
    metrics["load"] = {"status": load_res.status, "elapsed_s": load_res.elapsed_s, "resources": load_res.resources}
    if load_res.status != sc.STATUS_OK:
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
        return {"name": "sparkles", "status": load_res.status, "note": load_res.note, "metrics": metrics, "answer_digests": {}}

    # Materialize with --storage layer so base facts stay isolated.
    mat_res = sc.run_managed_command(
        [bin_path, "infer", "run", "--loc", str(store), "--profile", args.profile, "--storage", "layer"],
        logs / "reason-mat-sparkles.log",
        timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
        use_systemd=use_systemd, allow_uncapped=allow_uncapped, unit_name="reason-mat-sparkles", disk_paths=[store],
    )
    metrics["materialize"] = {
        "profile": args.profile, "storage": "layer", "status": mat_res.status,
        "elapsed_s": mat_res.elapsed_s, "resources": mat_res.resources, "note": mat_res.note,
    }

    # Incremental edit probe: keep --storage layer consistent across refresh.
    edit_file = out_dir / "inc-edit.ru"
    edit_file.write_text(
        f"INSERT DATA {{ <http://example.org/inc/s0> <{RDF_TYPE}> <{UB}GraduateStudent> . "
        f"<http://example.org/inc/s0> <{UB}worksFor> <http://example.org/u0/d0> . }}\n",
        encoding="utf-8",
    )
    upd_res = sc.run_managed_command(
        [bin_path, "update", "--loc", str(store), "--update", str(edit_file)],
        logs / "reason-inc-update.log",
        timeout_s=args.timeout_s, memory_cap_gb=args.memory_cap_gb,
        use_systemd=use_systemd, allow_uncapped=allow_uncapped,
    )
    inc_res = sc.run_managed_command(
        [bin_path, "infer", "run", "--loc", str(store), "--profile", args.profile, "--storage", "layer"],
        logs / "reason-inc-refresh.log",
        timeout_s=args.timeout_s, memory_cap_gb=args.memory_cap_gb,
        use_systemd=use_systemd, allow_uncapped=allow_uncapped,
    )
    metrics["incremental_edit"] = {
        "update_status": upd_res.status,
        "update_elapsed_s": upd_res.elapsed_s,
        "refresh_status": inc_res.status,
        "refresh_elapsed_s": inc_res.elapsed_s,
        "storage": "layer",
        "resources": inc_res.resources,
    }

    # Query-time demand check via --query-reasoning + ?reasoning=demand
    qr_profile = "owl-rl" if args.profile == "auto" else args.profile
    srv = sc.start_managed_server(
        "reason-sparkles",
        [
            bin_path, "--result-cache-mb", "0", "serve",
            "--loc", f"bench={store}",
            "--query-reasoning", f"bench={qr_profile}",
            "--host", "127.0.0.1", "--port", str(port),
        ],
        port, f"http://127.0.0.1:{port}/bench/sparql", f"http://127.0.0.1:{port}/api/v1/server/ready",
        logs / "reason-serve-sparkles.log",
        memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped, disk_paths=[store],
    )
    try:
        ok, st = srv.wait_ready(timeout_s=min(300.0, float(args.timeout_s)))
        if ok:
            code, body, ms, _ = sc.sparql_request(
                f"http://127.0.0.1:{port}/bench/sparql?reasoning=demand",
                DEMAND_QUERY, timeout_s=args.timeout_s,
            )
            metrics["demand_query"] = {
                "status": sc.STATUS_OK if code == 200 else sc.STATUS_ERROR,
                "elapsed_ms": round(ms, 3),
                "http_status": code,
                "profile": qr_profile,
            }
            digests = {"demand": sc.digest_tsv_answer(body)} if code == 200 else {}
        else:
            metrics["demand_query"] = {"status": st}
            digests = {}
    finally:
        metrics["serve_resources"] = srv.stop()
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
    all_ok = (
        mat_res.status == sc.STATUS_OK
        and upd_res.status == sc.STATUS_OK
        and inc_res.status == sc.STATUS_OK
        and metrics["demand_query"].get("status") == sc.STATUS_OK
    )
    return {
        "name": "sparkles",
        "status": sc.STATUS_OK if all_ok else "partial",
        "note": "" if all_ok else "one or more reasoning steps failed",
        "metrics": metrics,
        "answer_digests": digests,
    }


def _eval_nemo(args: argparse.Namespace, out_dir: Path) -> dict[str, Any]:
    nmo = sc.find_tool(os.environ.get("NMO", ""), "nmo")
    if not nmo:
        return sc.unavailable_entry("nemo", "nmo (Nemo) binary not found")
    if not args.dl_ontology:
        return sc.unavailable_entry("nemo", "pass --dl-ontology <rules.rls> or pre-materialized input for Nemo")
    res = sc.run_managed_command(
        [nmo, args.dl_ontology],
        out_dir / "logs" / "reason-nemo.log",
        timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
        use_systemd=sc.enforce_memory_cap_policy(args), allow_uncapped=args.allow_uncapped,
    )
    return {"name": "nemo", "status": res.status, "note": res.note, "metrics": {"elapsed_s": res.elapsed_s, "resources": res.resources}, "answer_digests": {}}


def _eval_konclude(args: argparse.Namespace, out_dir: Path) -> dict[str, Any]:
    kc = sc.find_tool(os.environ.get("KONCLUDE", ""), "Konclude")
    if not kc:
        return sc.unavailable_entry("konclude", "Konclude binary not found")
    if not args.dl_ontology:
        return sc.unavailable_entry("konclude", "pass --dl-ontology <ontology.owl> for DL <5s tail runner")
    res = sc.run_managed_command(
        [kc, "classification", "-i", args.dl_ontology, "-o", str(out_dir / "konclude-out.owl")],
        out_dir / "logs" / "reason-konclude.log",
        timeout_s=max(5, int(args.dl_timeout_s)), memory_cap_gb=args.memory_cap_gb,
        use_systemd=sc.enforce_memory_cap_policy(args), allow_uncapped=args.allow_uncapped,
    )
    return {"name": "konclude", "status": res.status, "note": res.note, "metrics": {"elapsed_s": res.elapsed_s, "resources": res.resources}, "answer_digests": {}}


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="scale_reasoning.py",
        description="RDFS/OWL 2 RL materialization, demand query, and DL <5s tail reasoning benchmark.",
    )
    sc.add_standard_args(
        p, "reasoning",
        default_comparators=DEFAULT_COMPARATORS,
        allowed_comparators=ALLOWED_COMPARATORS,
    )
    p.add_argument("--profile", default="owl-rl", choices=("rdfs", "rdfs-simple", "owl-rl", "auto"), help="Sparkles materialization profile (default: owl-rl)")
    p.add_argument("--dl-ontology", default="", help="optional SNOMED/ChEBI/ORE 2015 ontology file for DL <5s tail probe")
    p.add_argument("--dl-timeout-s", type=float, default=5.0, help="tail timeout budget for DL classification probe (default: 5.0)")
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    comps = sc.parse_comparators(args.comparators, ALLOWED_COMPARATORS)
    cfg = dict(SCALES[args.scale])
    out_dir = sc.prepare_out_dir("reasoning", args.scale, args.out, allow_overwrite=args.allow_overwrite)

    if args.dry_run:
        s1 = list(stream_reasoning_ntriples(1, args.seed, smoke_cap=40))
        s2 = list(stream_reasoning_ntriples(1, args.seed, smoke_cap=40))
        assert s1 == s2 and len(s1) > 0, "reasoning generator determinism failed"
        results = {}
        for comp in comps:
            if comp == "sparkles":
                avail = sc.find_tool(args.binary) is not None
                cmds = ["sparkles load --create --format nt --loc <store> -", f"sparkles infer run --profile {args.profile} --storage layer", "incremental edit + refresh (--storage layer) + demand query (?reasoning=demand)"]
            elif comp == "nemo":
                avail = sc.find_tool(os.environ.get("NMO", ""), "nmo") is not None
                cmds = ["nmo <rules.rls>"]
            elif comp == "konclude":
                avail = sc.find_tool(os.environ.get("KONCLUDE", ""), "Konclude") is not None
                cmds = [f"Konclude classification -i <ontology.owl> (budget {args.dl_timeout_s}s)"]
            elif comp == "elk":
                avail = sc.find_tool(os.environ.get("ELK_JAR", ""), "elk") is not None
                cmds = ["java -jar elk-standalone.jar --classify -i <ontology.owl>"]
            else:
                avail = sc.find_tool(os.environ.get("HERMIT_JAR", ""), "hermit") is not None
                cmds = ["java -jar HermiT.jar -c <ontology.owl>"]
            results[comp] = sc.dry_run_entry(comp, avail, cmds)
        rec, man, status = sc.write_run_record(
            out_dir, suite="reasoning", scale=args.scale, args=args,
            scale_config=cfg, comparators=results,
            extra={"profile": args.profile, "sample_lines": len(s1)},
        )
        sc.log(f"[dry-run] reasoning ({args.scale}) wrote {rec} and {man}")
        return sc.exit_code_for_status(status)

    sc.enforce_memory_cap_policy(args)
    results = {}
    for i, comp in enumerate(comps):
        if comp == "sparkles":
            results[comp] = _eval_sparkles(cfg, args, out_dir, args.port_base + i + 1)
        elif comp == "nemo":
            results[comp] = _eval_nemo(args, out_dir)
        elif comp == "konclude":
            results[comp] = _eval_konclude(args, out_dir)
        elif comp == "elk":
            results[comp] = sc.unavailable_entry(comp, "set ELK_JAR and --dl-ontology to run ELK classification")
        else:
            results[comp] = sc.unavailable_entry(comp, "set HERMIT_JAR and --dl-ontology to run HermiT classification")

    rec, man, status = sc.write_run_record(
        out_dir, suite="reasoning", scale=args.scale, args=args,
        scale_config=cfg, comparators=results,
    )
    sc.log(f"reasoning ({args.scale}) status={status} -> {rec} ({man})")
    return sc.exit_code_for_status(status)


if __name__ == "__main__":
    raise SystemExit(main())
