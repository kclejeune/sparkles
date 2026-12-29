#!/usr/bin/env python3
"""Complex SHACL and ShEx validation 1:1 benchmark harness.

Generates deterministic RDF data with conformant and intentionally violating
entities exercising:
- Recursive shapes (Person -> parent -> Person)
- Property paths (sh:zeroOrMorePath, sh:alternativePath)
- Logical & qualified shapes (sh:not, sh:qualifiedValueShape + sh:qualifiedMinCount)
- sh:sparql constraint (SHACL)
- Equivalent recursive ShExC schema + shape map
- Full validation and incremental/targeted validation after mutation

Comparators: sparkles, jena-shacl, pyshacl, and opt-in graphdb
(private local evaluation only; never enabled by default).
"""

from __future__ import annotations

import argparse
import http.client
import json
import os
import shutil
import sys
import tempfile
import time
import urllib.parse
from pathlib import Path
from typing import Any, Iterator

sys.path.insert(0, str(Path(__file__).resolve().parent))
import scale_common as sc  # noqa: E402

DEFAULT_COMPARATORS = ("sparkles", "jena-shacl", "pyshacl")
ALLOWED_COMPARATORS = (*DEFAULT_COMPARATORS, "graphdb")

SCALES: dict[str, dict[str, Any]] = {
    "smoke": {"entities": 400, "viol_every": 20, "target_count": 10},
    "10m": {"entities": 10_000, "viol_every": 50, "target_count": 50},
    "100m": {"entities": 50_000, "viol_every": 100, "target_count": 100},
    "1b": {"entities": 200_000, "viol_every": 200, "target_count": 200},
}

EX = "http://example.org/val/"

SHACL_SHAPES = f"""@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
@prefix ex: <{EX}> .

ex:PersonShape a sh:NodeShape ;
  sh:targetClass ex:Person ;
  sh:property [
    sh:path [ sh:alternativePath ( ex:name ex:fullName ) ] ;
    sh:minCount 1 ;
    sh:datatype xsd:string ;
  ] ;
  sh:property [
    sh:path ex:age ;
    sh:minCount 1 ;
    sh:maxCount 1 ;
    sh:datatype xsd:integer ;
    sh:minInclusive 0 ;
    sh:maxInclusive 150 ;
  ] ;
  sh:property [
    sh:path ex:parent ;
    sh:node ex:PersonShape ;
  ] ;
  sh:property [
    sh:path [ sh:zeroOrMorePath ex:parent ] ;
    sh:minCount 1 ;
  ] ;
  sh:property [
    sh:path ex:tag ;
    sh:qualifiedValueShape [ sh:datatype xsd:string ; sh:pattern "^[a-z]+$" ] ;
    sh:qualifiedMinCount 1 ;
  ] ;
  sh:not [
    sh:property [ sh:path ex:banned ; sh:hasValue true ] ;
  ] ;
  sh:sparql [
    sh:message "age must be strictly positive when active" ;
    sh:select \"\"\"
      PREFIX ex: <{EX}>
      SELECT $this WHERE {{
        $this ex:active true ; ex:age ?a .
        FILTER(?a <= 0)
      }}
    \"\"\" ;
  ] .
"""

SHEX_SCHEMA = f"""PREFIX ex: <{EX}>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>

start = @ex:PersonShape

ex:PersonShape {{
  (ex:name xsd:string | ex:fullName xsd:string) ;
  ex:age xsd:integer MinInclusive 0 MaxInclusive 150 ;
  ex:parent @ex:PersonShape* ;
  ex:tag xsd:string /^[a-z]+$/ + ;
  ex:banned [true] {{0}} ;
  ex:active xsd:boolean ?
}}
"""


def stream_data_nt(n_entities: int, viol_every: int) -> tuple[Iterator[str], int]:
    expected_bad = n_entities // viol_every

    def _gen() -> Iterator[str]:
        for i in range(n_entities):
            s = f"<{EX}p/{i}>"
            is_bad = (i % viol_every == 0)
            yield f"{s} <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <{EX}Person> .\n"
            yield f'{s} <{EX}name> "Person_{i}" .\n'
            age = 0 if is_bad else (20 + (i % 60))
            yield f'{s} <{EX}age> "{age}"^^<http://www.w3.org/2001/XMLSchema#integer> .\n'
            yield f'{s} <{EX}active> "true"^^<http://www.w3.org/2001/XMLSchema#boolean> .\n'
            yield f'{s} <{EX}tag> "member" .\n'
            if is_bad:
                yield f'{s} <{EX}banned> "true"^^<http://www.w3.org/2001/XMLSchema#boolean> .\n'
            if i > 0 and i % 4 != 0:
                parent_idx = i - 1
                if parent_idx % viol_every == 0:
                    # Keep recursive parent chain mostly conformant except direct violations
                    parent_idx = max(1, parent_idx - 1)
                if parent_idx != i:
                    yield f"{s} <{EX}parent> <{EX}p/{parent_idx}> .\n"

    return _gen(), expected_bad


def _run_sparkles_cli_validation(
    cmd: list[str],
    log_path: Path,
    *,
    timeout_s: float,
    memory_cap_gb: int,
    use_systemd: bool,
    allow_uncapped: bool,
    unit_name: str,
) -> tuple[int, str, float, str]:
    res = sc.run_managed_command(
        cmd,
        log_path,
        timeout_s=timeout_s,
        memory_cap_gb=memory_cap_gb,
        use_systemd=use_systemd,
        allow_uncapped=allow_uncapped,
        unit_name=unit_name,
    )
    out = log_path.read_text(encoding="utf-8", errors="replace") if log_path.is_file() else ""
    rc = res.exit_code if res.exit_code is not None else -1
    return rc, out, res.elapsed_s, res.status


def _post_validation(url: str, body: str, content_type: str, timeout_s: float) -> tuple[int, bytes, float]:
    parsed = urllib.parse.urlparse(url)
    host = parsed.hostname or "127.0.0.1"
    port = parsed.port or 80
    path = parsed.path + (f"?{parsed.query}" if parsed.query else "")
    conn = http.client.HTTPConnection(host, port, timeout=timeout_s)
    t0 = time.perf_counter()
    try:
        conn.request("POST", path, body=body.encode("utf-8"), headers={"Content-Type": content_type})
        resp = conn.getresponse()
        data = resp.read()
        return resp.status, data, (time.perf_counter() - t0) * 1000.0
    finally:
        conn.close()


def _parse_shacl_conforms(text: str) -> bool | None:
    try:
        obj = json.loads(text)
        if isinstance(obj, dict) and isinstance(obj.get("conforms"), bool):
            return obj["conforms"]
    except Exception:  # noqa: BLE001
        pass
    low = text.lower()
    if '"conforms": false' in low or '"conforms":false' in low:
        return False
    if '"conforms": true' in low or '"conforms":true' in low:
        return True
    return None


def _extract_raw_shex_results(text: str) -> list[Any] | None:
    try:
        obj = json.loads(text)
    except Exception:  # noqa: BLE001
        return None
    if isinstance(obj, list):
        return obj
    if isinstance(obj, dict):
        results = obj.get("results") if "results" in obj else obj.get("associations")
        if isinstance(results, list):
            return results
    return None


def _extract_shex_results(text: str) -> list[dict[str, Any]] | None:
    raw = _extract_raw_shex_results(text)
    if raw is None:
        return None
    return [r for r in raw if isinstance(r, dict)]


def _parse_shex_nonconformant(text: str) -> int | None:
    results = _extract_shex_results(text)
    if results is None:
        return None
    return sum(1 for r in results if str(r.get("status", "")).lower() == "nonconformant")


def _extract_iri_value(field: Any) -> str:
    if isinstance(field, dict):
        if field.get("type") != "uri":
            return ""
        val = field.get("value")
        return val.strip().strip("<>") if isinstance(val, str) else ""
    if isinstance(field, str):
        return field.strip().strip("<>")
    return ""


def _verify_shex_targeted_verdict(
    text: str,
    *,
    expected_node: str,
    expected_shape: str,
    expected_status: str = "nonconformant",
) -> tuple[bool, str]:
    """Require exactly one raw ShEx result matching exact URI node, URI shape, and status."""
    raw_results = _extract_raw_shex_results(text)
    if raw_results is None:
        return False, "unparseable ShEx JSON report"
    if len(raw_results) != 1:
        return False, f"expected exactly 1 ShEx result, got {len(raw_results)}"
    entry = raw_results[0]
    if not isinstance(entry, dict):
        return False, f"expected ShEx result object, got {type(entry).__name__}"
    node = _extract_iri_value(entry.get("node"))
    shape = _extract_iri_value(entry.get("shape"))
    status = str(entry.get("status", "")).strip().lower()
    if node != expected_node:
        return False, f"node mismatch: expected {expected_node!r}, got {node!r}"
    if shape != expected_shape:
        return False, f"shape mismatch: expected {expected_shape!r}, got {shape!r}"
    if status != expected_status.lower():
        return False, f"status mismatch: expected {expected_status!r}, got {status!r}"
    return True, ""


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
    store = sc.allocate_store_dir(out_dir, "sparkles")
    srv_data = sc.allocate_store_dir(out_dir, "sparkles-data")
    logs = out_dir / "logs"
    use_systemd = sc.enforce_memory_cap_policy(args)
    allow_uncapped = args.allow_uncapped
    with tempfile.NamedTemporaryFile(
        prefix="shapes-", suffix=".ttl", dir=str(out_dir), mode="w", encoding="utf-8", delete=False
    ) as sf:
        sf.write(SHACL_SHAPES)
        shapes_path = Path(sf.name)
    with tempfile.NamedTemporaryFile(
        prefix="schema-", suffix=".shex", dir=str(out_dir), mode="w", encoding="utf-8", delete=False
    ) as xf:
        xf.write(SHEX_SCHEMA)
        shex_path = Path(xf.name)
    errors: list[str] = []
    metrics: dict[str, Any] = {}

    gen, expected_bad = stream_data_nt(cfg["entities"], cfg["viol_every"])
    try:
        def _feed(pipe: Any) -> None:
            buf: list[str] = []
            for ln in gen:
                buf.append(ln)
                if len(buf) >= 1024:
                    pipe.write("".join(buf).encode("utf-8"))
                    buf.clear()
            if buf:
                pipe.write("".join(buf).encode("utf-8"))

        load_res = sc.run_managed_command(
            sc.apply_core_pin([bin_path, "load", "--create", "--format", "nt", "--loc", str(store), "-"], core_pin),
            logs / "val-load-sparkles.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            unit_name="val-load-sparkles", disk_paths=[store],
            feeder=_feed,
        )
        if load_res.status != sc.STATUS_OK:
            return {"name": "sparkles", "status": load_res.status, "note": load_res.note, "metrics": metrics, "answer_digests": {}}

        # Full SHACL CLI validation (expects exit 1 = nonconformant)
        rc_sh, out_sh, el_sh, st_sh = _run_sparkles_cli_validation(
            sc.apply_core_pin([bin_path, "shacl", "validate", "--loc", str(store), "--shapes", str(shapes_path), "--format", "json"], core_pin),
            logs / "val-shacl-cli.log",
            timeout_s=float(args.timeout_s),
            memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd,
            allow_uncapped=allow_uncapped,
            unit_name="val-shacl-cli",
        )
        conforms_sh = _parse_shacl_conforms(out_sh)
        if st_sh in (sc.STATUS_OOM, sc.STATUS_TIMEOUT) or rc_sh not in (0, 1):
            errors.append(f"shacl cli exit {rc_sh} (status={st_sh})")
        elif conforms_sh is not False:
            errors.append(f"shacl cli expected conforms=false, got {conforms_sh} (exit={rc_sh})")
        metrics["shacl_full_cli"] = {"exit_code": rc_sh, "conforms": conforms_sh, "elapsed_s": round(el_sh, 4), "expected_bad_nodes": expected_bad}

        # Full ShEx CLI validation (expects exit 1 = nonconformant)
        shex_map = f"{{FOCUS a <{EX}Person>}}@<{EX}PersonShape>"
        rc_sx, out_sx, el_sx, st_sx = _run_sparkles_cli_validation(
            sc.apply_core_pin([bin_path, "shex", "validate", "--loc", str(store), "--schema", str(shex_path), "--shape-map", shex_map, "--format", "json"], core_pin),
            logs / "val-shex-cli.log",
            timeout_s=float(args.timeout_s),
            memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd,
            allow_uncapped=allow_uncapped,
            unit_name="val-shex-cli",
        )
        nonconf_sx = _parse_shex_nonconformant(out_sx)
        if st_sx in (sc.STATUS_OOM, sc.STATUS_TIMEOUT) or rc_sx not in (0, 1):
            errors.append(f"shex cli exit {rc_sx} (status={st_sx})")
        elif rc_sx != 1:
            errors.append(f"shex cli expected exit 1 (nonconformant), got {rc_sx}")
        elif nonconf_sx != expected_bad:
            errors.append(f"shex cli nonconformant count mismatch: expected {expected_bad}, got {nonconf_sx}")
        metrics["shex_full_cli"] = {
            "exit_code": rc_sx,
            "nonconformant_count": nonconf_sx,
            "expected_bad_nodes": expected_bad,
            "elapsed_s": round(el_sx, 4),
        }

        # HTTP incremental / targeted SHACL & ShEx validation
        srv = sc.start_managed_server(
            "val-sparkles",
            sc.apply_core_pin(
                [
                    bin_path, "--result-cache-mb", "0", "serve",
                    "--data", str(srv_data),
                    "--loc", f"bench={store}", "--host", "127.0.0.1", "--port", str(port),
                    "--timeout", str(args.timeout_s),
                ],
                core_pin,
            ),
            port,
            f"http://127.0.0.1:{port}/bench/shacl",
            f"http://127.0.0.1:{port}/api/v1/server/ready",
            logs / "val-serve-sparkles.log",
            memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            disk_paths=[store],
        )
        try:
            ok, st = srv.wait_ready(timeout_s=min(300.0, float(args.timeout_s)))
            if not ok:
                errors.append(f"validation server not ready ({st})")
            else:
                # Validate a known-clean target node (index 1 -> conformant if parent clean) and known-bad target node (index 0)
                t_qs = "&".join(f"target={urllib.parse.quote(f'{EX}p/{k}', safe='')}" for k in range(min(cfg["target_count"], cfg["entities"])))
                c_inc, b_inc, ms_inc = _post_validation(
                    f"http://127.0.0.1:{port}/bench/shacl?format=json&{t_qs}",
                    SHACL_SHAPES, "text/turtle", float(args.timeout_s),
                )
                inc_conforms = _parse_shacl_conforms(b_inc.decode("utf-8", errors="replace"))
                if c_inc != 200 or inc_conforms is not False:
                    errors.append(f"shacl incremental HTTP {c_inc}, conforms={inc_conforms}")
                metrics["shacl_incremental_http"] = {"http_status": c_inc, "conforms": inc_conforms, "elapsed_ms": round(ms_inc, 3)}

                # Incremental ShEx on single node p/0 (bad)
                exp_node = f"{EX}p/0"
                exp_shape = f"{EX}PersonShape"
                sx_qs = urllib.parse.urlencode({"format": "json", "node": f"<{exp_node}>", "shape": f"<{exp_shape}>"})
                c_sxi, b_sxi, ms_sxi = _post_validation(
                    f"http://127.0.0.1:{port}/bench/shex?{sx_qs}",
                    SHEX_SCHEMA, "text/shex", float(args.timeout_s),
                )
                sxi_text = b_sxi.decode("utf-8", errors="replace")
                sxi_nonconf = _parse_shex_nonconformant(sxi_text)
                verdict_ok, verdict_err = _verify_shex_targeted_verdict(
                    sxi_text,
                    expected_node=exp_node,
                    expected_shape=exp_shape,
                    expected_status="nonconformant",
                )
                if c_sxi != 200:
                    errors.append(f"shex incremental HTTP {c_sxi}: {sxi_text[:120]}")
                elif not verdict_ok:
                    errors.append(f"shex incremental targeted verdict failed: {verdict_err}")
                metrics["shex_incremental_http"] = {
                    "http_status": c_sxi,
                    "nonconformant_count": sxi_nonconf,
                    "verdict_match": verdict_ok,
                    "elapsed_ms": round(ms_sxi, 3),
                }
        finally:
            metrics["serve_resources"] = srv.stop()
    finally:
        shapes_path.unlink(missing_ok=True)
        shex_path.unlink(missing_ok=True)
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
            shutil.rmtree(srv_data, ignore_errors=True)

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
        prog="scale_shacl_shex.py",
        description="Complex SHACL & ShEx validation benchmark (recursive, paths, qualified, SPARQL, full + incremental).",
    )
    sc.add_standard_args(
        p, "shacl_shex",
        default_comparators=DEFAULT_COMPARATORS,
        allowed_comparators=ALLOWED_COMPARATORS,
        scale_choices=sc.HONEST_SCALE_CHOICES,
    )
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    comps = sc.parse_comparators(args.comparators, ALLOWED_COMPARATORS)
    cfg = dict(SCALES[args.scale])
    out_dir = sc.prepare_out_dir("shacl_shex", args.scale, args.out, allow_overwrite=args.allow_overwrite)
    core_pin = sc.graphdb_sparkles_core_pin(comps, args)

    if args.dry_run:
        gen, bad = stream_data_nt(40, 20)
        lines = list(gen)
        assert len(lines) > 0 and bad == 2
        results = {}
        for comp in comps:
            if comp == "sparkles":
                avail = bool(sc.find_tool(args.binary))
            elif comp == "jena-shacl":
                avail = bool(sc.find_tool(os.environ.get("JENA_SHACL", ""), "shacl"))
            elif comp == "pyshacl":
                avail = bool(sc.find_tool("pyshacl"))
            else:
                avail = bool(sc.graphdb_resolve_config(args)["available"])
            entry = sc.dry_run_entry(comp, avail, [f"{comp}: full + incremental SHACL/ShEx over {cfg['entities']} entities"])
            if comp == "sparkles" and core_pin:
                entry["core_pin"] = core_pin
            results[comp] = entry
        rec, man, status = sc.write_run_record(
            out_dir, suite="shacl_shex", scale=args.scale, args=args,
            scale_config=cfg, comparators=results,
        )
        sc.log(f"[dry-run] shacl_shex ({args.scale}) wrote {rec} and {man}")
        return sc.exit_code_for_status(status)

    sc.enforce_memory_cap_policy(args)
    results = {}
    for i, comp in enumerate(comps):
        if comp == "sparkles":
            sc.log(f"running shacl_shex comparator: sparkles (scale={args.scale})")
            results[comp] = _eval_sparkles(cfg, args, out_dir, args.port_base + i + 1, core_pin=core_pin)
        elif comp == "graphdb":
            gdb = sc.graphdb_resolve_config(args)
            results[comp] = sc.unavailable_entry(comp, gdb["reason"] or "graphdb SHACL validation requires pre-configured SHACL SAIL repository")
        elif comp == "jena-shacl":
            tool = sc.find_tool(os.environ.get("JENA_SHACL", ""), "shacl")
            results[comp] = sc.unavailable_entry(comp, "jena shacl CLI not found" if not tool else "jena-shacl requires materialized N-Triples hook")
        else:
            tool = sc.find_tool("pyshacl")
            results[comp] = sc.unavailable_entry(comp, "pyshacl not installed" if not tool else "pyshacl requires materialized N-Triples hook")

    rec, man, status = sc.write_run_record(
        out_dir, suite="shacl_shex", scale=args.scale, args=args,
        scale_config=cfg, comparators=results,
    )
    sc.log(f"shacl_shex ({args.scale}) status={status} -> {rec} ({man})")
    return sc.exit_code_for_status(status)


if __name__ == "__main__":
    raise SystemExit(main())
