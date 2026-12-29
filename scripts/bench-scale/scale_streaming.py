#!/usr/bin/env python3
"""Large result-set HTTP streaming throughput benchmark (TSV and JSON).

Preloads a dataset with N rows (smoke: 20K; 10m: 100K; 100m: 500K; 1b: 1M) and
stream-reads SPARQL responses chunk-by-chunk using `http.client` WITHOUT
buffering the full response body in Python RAM. Measures:
- TTFB (ms to first non-empty body chunk)
- Sustained rows/sec and MiB/sec
- Server peak RSS and client RSS delta during streaming
- Exact streamed row count verification + streaming SHA-256

Comparators: sparkles, qlever, virtuoso, and opt-in graphdb
(private local evaluation only; never enabled by default).
"""

from __future__ import annotations

import argparse
import hashlib
import http.client
import os
import shutil
import sys
import time
import urllib.parse
from pathlib import Path
from typing import Any, Iterator

sys.path.insert(0, str(Path(__file__).resolve().parent))
import scale_common as sc  # noqa: E402

DEFAULT_COMPARATORS = ("sparkles", "qlever", "virtuoso")
ALLOWED_COMPARATORS = (*DEFAULT_COMPARATORS, "graphdb")

SCALES: dict[str, dict[str, Any]] = {
    "smoke": {"rows": 20_000, "runs": 2},
    "10m": {"rows": 100_000, "runs": 3},
    "100m": {"rows": 500_000, "runs": 3},
    "1b": {"rows": 1_000_000, "runs": 2},
}

EX = "http://example.org/stream/"
STREAM_QUERY = f"""
SELECT ?s ?label ?score WHERE {{
  ?s <{EX}label> ?label ;
     <{EX}score> ?score .
}}
"""


def stream_rows_nt(n_rows: int) -> Iterator[str]:
    for i in range(n_rows):
        s = f"<{EX}r/{i}>"
        yield f'{s} <{EX}label> "row_payload_{i:08d}_streaming_bench" .\n'
        yield f'{s} <{EX}score> "{i % 10000}"^^<http://www.w3.org/2001/XMLSchema#integer> .\n'


def _feed_nt(pipe: Any, n_rows: int) -> None:
    buf: list[str] = []
    for line in stream_rows_nt(n_rows):
        buf.append(line)
        if len(buf) >= 1024:
            pipe.write("".join(buf).encode("utf-8"))
            buf.clear()
    if buf:
        pipe.write("".join(buf).encode("utf-8"))


def _count_json_bindings_chunk(buf: bytes, state: dict[str, Any]) -> None:
    """Incremental O(1)-memory counter for objects inside `"bindings": [ ... ]`."""
    in_str = state["in_str"]
    esc = state["esc"]
    in_arr = state["in_arr"]
    depth = state["depth"]
    tail = state["tail"]
    rows = state["rows"]
    key = b'"bindings"'
    for b in buf:
        if in_str:
            if not in_arr:
                tail = (tail + bytes([b]))[-16:]
            if esc:
                esc = False
            elif b == 0x5C:  # backslash
                esc = True
            elif b == 0x22:  # quote
                in_str = False
            continue
        if b == 0x22:  # quote
            in_str = True
            tail = (tail + bytes([b]))[-16:]
            continue
        if not in_arr:
            if b in (0x20, 0x09, 0x0A, 0x0D):
                continue
            if b == 0x5B and key in tail:  # '[' after "bindings"
                in_arr = True
                depth = 0
                tail = b""
            else:
                tail = (tail + bytes([b]))[-16:]
            continue
        # Inside bindings array
        if b == 0x7B:  # '{'
            if depth == 0:
                rows += 1
            depth += 1
        elif b == 0x7D:  # '}'
            depth = max(0, depth - 1)
        elif b == 0x5D and depth == 0:  # ']'
            in_arr = False
    state["in_str"] = in_str
    state["esc"] = esc
    state["in_arr"] = in_arr
    state["depth"] = depth
    state["tail"] = tail
    state["rows"] = rows


def stream_sparql_measure(
    endpoint_url: str,
    query: str,
    accept: str,
    *,
    is_json: bool,
    timeout_s: float,
    chunk_size: int = 65_536,
) -> dict[str, Any]:
    """Stream-read response body in fixed chunks without buffering it in memory."""
    parsed = urllib.parse.urlparse(endpoint_url)
    host = parsed.hostname or "127.0.0.1"
    port = parsed.port or (443 if parsed.scheme == "https" else 80)
    path = parsed.path or "/"
    if parsed.query:
        path = f"{path}?{parsed.query}"
    cls = http.client.HTTPSConnection if parsed.scheme == "https" else http.client.HTTPConnection
    conn = cls(host, port, timeout=timeout_s)
    rss_before, _ = sc.read_proc_rss_kib(os.getpid())
    client_peak_rss = rss_before
    t0 = time.perf_counter()
    ttfb_ms: float | None = None
    total_bytes = 0
    tsv_newlines = 0
    last_byte = b""
    h = hashlib.sha256()
    jstate = {"in_str": False, "esc": False, "in_arr": False, "depth": 0, "tail": b"", "rows": 0}
    try:
        conn.request(
            "POST",
            path,
            body=query.encode("utf-8"),
            headers={"Content-Type": "application/sparql-query", "Accept": accept},
        )
        resp = conn.getresponse()
        status_code = resp.status
        if status_code != 200:
            err_body = resp.read(512)
            return {
                "status": sc.STATUS_ERROR,
                "http_status": status_code,
                "note": err_body.decode("utf-8", errors="replace"),
            }
        # Measure true first-byte TTFB before entering the 64 KiB streaming loop.
        first_byte = resp.read(1)
        if first_byte:
            ttfb_ms = (time.perf_counter() - t0) * 1000.0
            total_bytes += len(first_byte)
            h.update(first_byte)
            if is_json:
                _count_json_bindings_chunk(first_byte, jstate)
            else:
                tsv_newlines += first_byte.count(b"\n")
                last_byte = first_byte
        chunks = 0
        while first_byte:
            chunk = resp.read(chunk_size)
            if not chunk:
                break
            total_bytes += len(chunk)
            h.update(chunk)
            if is_json:
                _count_json_bindings_chunk(chunk, jstate)
            else:
                tsv_newlines += chunk.count(b"\n")
                last_byte = chunk[-1:]
            chunks += 1
            if chunks % 16 == 0:
                cur_rss, _ = sc.read_proc_rss_kib(os.getpid())
                if cur_rss > client_peak_rss:
                    client_peak_rss = cur_rss
        elapsed_s = max(1e-6, time.perf_counter() - t0)
        if is_json:
            rows = int(jstate["rows"])
        else:
            lines = tsv_newlines + (1 if total_bytes > 0 and last_byte != b"\n" else 0)
            rows = max(0, lines - 1)  # exclude TSV header row
        rss_after, _ = sc.read_proc_rss_kib(os.getpid())
        client_peak_rss = max(client_peak_rss, rss_after)
        return {
            "status": sc.STATUS_OK,
            "http_status": status_code,
            "ttfb_ms": round(ttfb_ms or 0.0, 3),
            "elapsed_s": round(elapsed_s, 4),
            "bytes": total_bytes,
            "rows": rows,
            "rows_per_sec": round(rows / elapsed_s, 1),
            "mib_per_sec": round((total_bytes / (1 << 20)) / elapsed_s, 2),
            "stream_sha256": h.hexdigest(),
            "client_rss_delta_mib": round(max(0, client_peak_rss - rss_before) / 1024.0, 2),
        }
    finally:
        conn.close()


def _measure_endpoint(endpoint_url: str, cfg: dict[str, Any], timeout_s: float) -> tuple[dict[str, Any], str, str]:
    formats = (
        ("tsv", "text/tab-separated-values", False),
        ("json", "application/sparql-results+json", True),
    )
    out: dict[str, Any] = {}
    errors: list[str] = []
    for fname, accept, is_json in formats:
        runs: list[dict[str, Any]] = []
        for _ in range(cfg["runs"]):
            res = stream_sparql_measure(endpoint_url, STREAM_QUERY, accept, is_json=is_json, timeout_s=timeout_s)
            runs.append(res)
            if res.get("status") != sc.STATUS_OK:
                errors.append(f"{fname} error: {res.get('note', res.get('http_status'))}")
                break
            if res.get("rows") != cfg["rows"]:
                errors.append(f"{fname} row mismatch: expected {cfg['rows']}, got {res.get('rows')}")
                res["status"] = sc.STATUS_ERROR
                break
        ok_runs = [r for r in runs if r.get("status") == sc.STATUS_OK]
        out[fname] = {
            "runs": runs,
            "median_rows_per_sec": sc.percentile([r["rows_per_sec"] for r in ok_runs], 50) if ok_runs else 0.0,
            "median_ttfb_ms": sc.percentile([r["ttfb_ms"] for r in ok_runs], 50) if ok_runs else 0.0,
            "median_mib_per_sec": sc.percentile([r["mib_per_sec"] for r in ok_runs], 50) if ok_runs else 0.0,
            "max_client_rss_delta_mib": max((r["client_rss_delta_mib"] for r in ok_runs), default=0.0),
        }
    return out, sc.STATUS_OK if not errors else sc.STATUS_ERROR, "; ".join(errors[:4])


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
        try:
            sc.graphdb_clear_repo(
                gdb["statements_url"],
                allow_wipe=bool(getattr(args, "graphdb_allow_wipe", False)),
                timeout_s=float(args.timeout_s),
            )
            code, body, load_ms = sc.graphdb_load_stream(
                gdb["statements_url"],
                stream_rows_nt(cfg["rows"]),
                content_type="application/n-triples",
                timeout_s=float(args.load_timeout_s),
            )
        except Exception as exc:  # noqa: BLE001
            return {"name": comp, "status": sc.STATUS_ERROR, "note": str(exc), "metrics": {}, "answer_digests": {}}
        if not (200 <= code < 300):
            return {"name": comp, "status": sc.STATUS_ERROR, "note": body[:200].decode("utf-8", errors="replace"), "metrics": {}, "answer_digests": {}}
        streams, status, note = _measure_endpoint(gdb["endpoint_url"], cfg, float(args.timeout_s))
        return {"name": comp, "status": status, "note": note, "metrics": {"edition": gdb["edition"], "load_elapsed_s": round(load_ms / 1000.0, 4), "streams": streams}, "answer_digests": {}}

    if comp == "qlever":
        qi = sc.find_tool(os.environ.get("QINDEX", ""), "qlever-index")
        qs = sc.find_tool(os.environ.get("QSERVER", ""), "qlever-server")
        if not (qi and qs):
            return sc.unavailable_entry(comp, "qlever-index/qlever-server not found")
        return sc.unavailable_entry(comp, "qlever streaming requires materialized N-Triples file hook")

    if comp == "virtuoso":
        return sc.unavailable_entry(comp, "virtuoso external hook requires preconfigured server")

    b = sc.find_tool(args.binary)
    if not b:
        return sc.unavailable_entry(comp, "sparkles binary not found")
    bin_path = sc.stage_binary(b, out_dir)
    store = sc.allocate_store_dir(out_dir, "sparkles")
    srv_data = sc.allocate_store_dir(out_dir, "sparkles-data")
    logs = out_dir / "logs"
    use_systemd = sc.enforce_memory_cap_policy(args)
    allow_uncapped = args.allow_uncapped

    load_res = sc.run_managed_command(
        sc.apply_core_pin([bin_path, "load", "--create", "--format", "nt", "--loc", str(store), "-"], core_pin),
        logs / "stream-load-sparkles.log",
        timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
        use_systemd=use_systemd, allow_uncapped=allow_uncapped,
        unit_name="stream-load-sparkles", disk_paths=[store],
        feeder=lambda p: _feed_nt(p, cfg["rows"]),
    )
    if load_res.status != sc.STATUS_OK:
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
            shutil.rmtree(srv_data, ignore_errors=True)
        entry = {"name": comp, "status": load_res.status, "note": load_res.note, "metrics": {}, "answer_digests": {}}
        if core_pin:
            entry["core_pin"] = core_pin
        return entry

    srv = sc.start_managed_server(
        "stream-sparkles",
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
        f"http://127.0.0.1:{port}/bench/sparql",
        f"http://127.0.0.1:{port}/api/v1/server/ready",
        logs / "stream-serve-sparkles.log",
        memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped,
        disk_paths=[store],
    )
    try:
        ok, st = srv.wait_ready(timeout_s=min(300.0, float(args.timeout_s)))
        if not ok:
            entry = {"name": comp, "status": st, "note": f"server not ready ({st})", "metrics": {}, "answer_digests": {}}
            if core_pin:
                entry["core_pin"] = core_pin
            return entry
        streams, status, note = _measure_endpoint(f"http://127.0.0.1:{port}/bench/sparql", cfg, float(args.timeout_s))
    finally:
        serve_res = srv.stop()
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
            shutil.rmtree(srv_data, ignore_errors=True)
    entry = {
        "name": comp,
        "status": status,
        "note": note,
        "metrics": {"load_elapsed_s": load_res.elapsed_s, "streams": streams, "serve_resources": serve_res},
        "answer_digests": {},
    }
    if core_pin:
        entry["core_pin"] = core_pin
    return entry


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="scale_streaming.py",
        description="Large result-set HTTP streaming throughput benchmark (TSV/JSON, TTFB, rows/sec, RSS).",
    )
    sc.add_standard_args(
        p, "streaming",
        default_comparators=DEFAULT_COMPARATORS,
        allowed_comparators=ALLOWED_COMPARATORS,
        scale_choices=sc.HONEST_SCALE_CHOICES,
    )
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    comps = sc.parse_comparators(args.comparators, ALLOWED_COMPARATORS)
    cfg = dict(SCALES[args.scale])
    out_dir = sc.prepare_out_dir("streaming", args.scale, args.out, allow_overwrite=args.allow_overwrite)
    core_pin = sc.graphdb_sparkles_core_pin(comps, args)

    if args.dry_run:
        # Sanity-check streaming JSON binding counter
        sample_json = b'{"head":{"vars":["s"]},"results":{"bindings":[{"s":{"type":"uri","value":"http://a/{1}"}},{"s":{"type":"uri","value":"http://b"}}]}}'
        st: dict[str, Any] = {"in_str": False, "esc": False, "in_arr": False, "depth": 0, "tail": b"", "rows": 0}
        _count_json_bindings_chunk(sample_json[:41], st)
        _count_json_bindings_chunk(sample_json[41:], st)
        assert st["rows"] == 2, f"json streaming counter bug: {st}"
        results = {}
        for comp in comps:
            avail = bool(sc.find_tool(args.binary)) if comp == "sparkles" else (
                bool(sc.graphdb_resolve_config(args)["available"]) if comp == "graphdb" else False
            )
            entry = sc.dry_run_entry(comp, avail, [f"{comp}: stream {cfg['rows']:,} TSV & JSON rows (chunked, O(1) client RAM)"])
            if comp == "sparkles" and core_pin:
                entry["core_pin"] = core_pin
            results[comp] = entry
        rec, man, status = sc.write_run_record(
            out_dir, suite="streaming", scale=args.scale, args=args,
            scale_config=cfg, comparators=results,
        )
        sc.log(f"[dry-run] streaming ({args.scale}) wrote {rec} and {man}")
        return sc.exit_code_for_status(status)

    sc.enforce_memory_cap_policy(args)
    results = {}
    for i, comp in enumerate(comps):
        sc.log(f"running streaming comparator: {comp} (scale={args.scale}, rows={cfg['rows']:,})")
        results[comp] = _run_comparator(comp, cfg, args, out_dir, args.port_base + i + 1, core_pin=core_pin)

    rec, man, status = sc.write_run_record(
        out_dir, suite="streaming", scale=args.scale, args=args,
        scale_config=cfg, comparators=results,
    )
    sc.log(f"streaming ({args.scale}) status={status} -> {rec} ({man})")
    return sc.exit_code_for_status(status)


if __name__ == "__main__":
    raise SystemExit(main())
