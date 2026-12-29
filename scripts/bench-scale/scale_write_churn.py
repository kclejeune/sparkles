#!/usr/bin/env python3
"""Sustained random small-write/delete churn benchmark harness.

Preloads a base dataset and drives waves of 1-triple and 10-triple commits
(50% INSERT DATA / 50% DELETE DATA), measuring:
- Commit latency p50 / p95 / p99 / p99.9 / max (1-triple and 10-triple)
- Write amplification (store growth bytes / logical N-Triples payload bytes)
- Compaction elapsed time and post-compaction commit tail latency
- Server RSS growth and exact final live triple count verification

Comparators: sparkles, oxigraph, jena, and opt-in graphdb
(private local evaluation only; never enabled by default).
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
import time
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any, Iterator

sys.path.insert(0, str(Path(__file__).resolve().parent))
import scale_common as sc  # noqa: E402

DEFAULT_COMPARATORS = ("sparkles", "oxigraph", "jena")
ALLOWED_COMPARATORS = (*DEFAULT_COMPARATORS, "graphdb")

SCALES: dict[str, dict[str, Any]] = {
    "smoke": {"base_entities": 2_000, "commits_1t": 120, "commits_10t": 60, "post_compact_commits": 30},
    "10m": {"base_entities": 100_000, "commits_1t": 1_000, "commits_10t": 500, "post_compact_commits": 200},
    "100m": {"base_entities": 1_000_000, "commits_1t": 5_000, "commits_10t": 2_000, "post_compact_commits": 500},
    "1b": {"base_entities": 10_000_000, "commits_1t": 10_000, "commits_10t": 5_000, "post_compact_commits": 1_000},
}

EX = "http://example.org/churn/"
PRED_VAL = f"<{EX}val>"


def stream_base_nt(base_entities: int) -> Iterator[str]:
    for i in range(base_entities):
        yield f'<{EX}e/{i}> {PRED_VAL} "base_{i}" .\n'


def _feed_base(pipe: Any, base_entities: int) -> None:
    buf: list[str] = []
    for line in stream_base_nt(base_entities):
        buf.append(line)
        if len(buf) >= 1024:
            pipe.write("".join(buf).encode("utf-8"))
            buf.clear()
    if buf:
        pipe.write("".join(buf).encode("utf-8"))


def _build_churn_ops(
    base_entities: int,
    n_commits: int,
    batch_size: int,
    seed: int,
    seq_offset: int,
) -> tuple[list[tuple[str, str, int]], int]:
    """Return list of (kind, sparql_update, payload_bytes) and expected final triple count."""
    rng = sc.SplitMix64(seed)
    live: set[int] = set(range(base_entities))
    next_id = base_entities + seq_offset
    ops: list[tuple[str, str, int]] = []
    live_list = list(live)
    for _ in range(n_commits):
        do_delete = (rng.next_int(2) == 1) and len(live_list) >= batch_size
        triples: list[str] = []
        if do_delete:
            for _ in range(batch_size):
                idx = rng.next_int(len(live_list))
                eid = live_list[idx]
                live_list[idx] = live_list[-1]
                live_list.pop()
                live.remove(eid)
                lbl = f"base_{eid}" if eid < base_entities else f"ins_{eid}"
                triples.append(f'<{EX}e/{eid}> {PRED_VAL} "{lbl}" .')
            upd = "DELETE DATA { " + " ".join(triples) + " }"
            kind = "delete"
        else:
            for _ in range(batch_size):
                eid = next_id
                next_id += 1
                live.add(eid)
                live_list.append(eid)
                triples.append(f'<{EX}e/{eid}> {PRED_VAL} "ins_{eid}" .')
            upd = "INSERT DATA { " + " ".join(triples) + " }"
            kind = "insert"
        payload_bytes = sum(len(t.encode("utf-8")) + 1 for t in triples)
        ops.append((kind, upd, payload_bytes))
    return ops, len(live)


def _run_churn_wave(
    update_url: str,
    ops: list[tuple[str, str, int]],
    timeout_s: float,
) -> tuple[dict[str, Any], int, int, int]:
    lat_ms: list[float] = []
    ins_ms: list[float] = []
    del_ms: list[float] = []
    payload_bytes = 0
    errors = 0
    for kind, upd, pbytes in ops:
        try:
            code, _, ms, _ = sc.sparql_request(update_url, upd, is_update=True, timeout_s=timeout_s)
        except Exception:  # noqa: BLE001
            errors += 1
            continue
        if not (200 <= code < 300):
            errors += 1
            continue
        lat_ms.append(ms)
        payload_bytes += pbytes
        if kind == "insert":
            ins_ms.append(ms)
        else:
            del_ms.append(ms)
    summary = {
        "commits_ok": len(lat_ms),
        "errors": errors,
        "logical_payload_bytes": payload_bytes,
        "all_latency": sc.latency_summary(lat_ms),
        "insert_latency": sc.latency_summary(ins_ms),
        "delete_latency": sc.latency_summary(del_ms),
    }
    return summary, len(lat_ms), errors, payload_bytes


def _query_count(endpoint_url: str, timeout_s: float) -> tuple[int | None, str]:
    q = f"SELECT (COUNT(*) AS ?c) WHERE {{ ?s {PRED_VAL} ?o . }}"
    try:
        code, body, _, _ = sc.sparql_request(endpoint_url, q, timeout_s=timeout_s)
    except Exception as exc:  # noqa: BLE001
        return None, str(exc)
    if code != 200:
        return None, f"HTTP {code}: {body[:200].decode('utf-8', errors='replace')}"
    lines = body.decode("utf-8", errors="replace").strip().splitlines()
    if len(lines) < 2:
        return None, f"empty TSV response: {body[:120]!r}"
    tok = lines[1].strip().strip('"').split("^^")[0].strip('"')
    try:
        return int(tok), ""
    except ValueError:
        return None, f"unparseable count: {lines[1]!r}"


def _trigger_compact(url: str, timeout_s: float, *, poll_interval_s: float = 0.05) -> dict[str, Any]:
    req = urllib.request.Request(url, data=b"", method="POST")
    t0 = time.perf_counter()
    deadline = t0 + max(1.0, timeout_s)
    try:
        with urllib.request.urlopen(req, timeout=timeout_s) as resp:
            raw = resp.read()
            http_status = resp.status
    except Exception as exc:  # noqa: BLE001
        return {"status": sc.STATUS_ERROR, "elapsed_s": round(time.perf_counter() - t0, 4), "note": str(exc)}
    text = raw.decode("utf-8", errors="replace")
    if http_status == 202:
        try:
            task = json.loads(text)
        except Exception as exc:  # noqa: BLE001
            return {"status": sc.STATUS_ERROR, "http_status": 202, "elapsed_s": round(time.perf_counter() - t0, 4), "note": f"invalid 202 task JSON: {exc}"}
        task_id = task.get("id") if isinstance(task, dict) else None
        if not task_id:
            return {"status": sc.STATUS_ERROR, "http_status": 202, "elapsed_s": round(time.perf_counter() - t0, 4), "note": f"missing task id in 202 response: {text[:120]}"}
        parsed = urllib.parse.urlparse(url)
        task_url = f"{parsed.scheme}://{parsed.netloc}/$/tasks/{urllib.parse.quote(str(task_id), safe='')}"
        while time.monotonic() < deadline:
            rem = max(1.0, deadline - time.monotonic())
            try:
                with urllib.request.urlopen(task_url, timeout=min(10.0, rem)) as tresp:
                    tbody = json.loads(tresp.read().decode("utf-8", errors="replace"))
            except Exception as exc:  # noqa: BLE001
                return {"status": sc.STATUS_ERROR, "http_status": 202, "task_id": task_id, "elapsed_s": round(time.perf_counter() - t0, 4), "note": f"task poll failed: {exc}"}
            state = str(tbody.get("state", "")).lower()
            if state == "done":
                ok = tbody.get("success", True) is not False
                return {
                    "status": sc.STATUS_OK if ok else sc.STATUS_ERROR,
                    "http_status": 202,
                    "task_id": task_id,
                    "task_state": state,
                    "elapsed_s": round(time.perf_counter() - t0, 4),
                    "note": str(tbody.get("message") or ""),
                }
            if state in ("failed", "cancelled", "canceled"):
                return {
                    "status": sc.STATUS_ERROR,
                    "http_status": 202,
                    "task_id": task_id,
                    "task_state": state,
                    "elapsed_s": round(time.perf_counter() - t0, 4),
                    "note": str(tbody.get("message") or f"task ended in state={state}"),
                }
            time.sleep(poll_interval_s)
        return {
            "status": sc.STATUS_TIMEOUT,
            "http_status": 202,
            "task_id": task_id,
            "elapsed_s": round(time.perf_counter() - t0, 4),
            "note": f"compaction task {task_id} timed out after {timeout_s}s",
        }
    return {
        "status": sc.STATUS_OK if 200 <= http_status < 300 else sc.STATUS_ERROR,
        "http_status": http_status,
        "elapsed_s": round(time.perf_counter() - t0, 4),
        "note": text[:120],
    }


def _run_waves(
    comp: str,
    query_url: str,
    update_url: str,
    compact_url: str,
    store: Path | None,
    cfg: dict[str, Any],
    args: argparse.Namespace,
) -> tuple[dict[str, Any], str, str]:
    ops_1t, live_after_1t = _build_churn_ops(cfg["base_entities"], cfg["commits_1t"], 1, args.seed, 0)
    ops_10t, live_after_10t = _build_churn_ops(live_after_1t, cfg["commits_10t"], 10, args.seed + 1, cfg["commits_1t"] + 1000)
    # Build 10t and post-compact deterministically from base=0 inserts so deletes never mismatch base labels
    rng_post = cfg["base_entities"] + cfg["commits_1t"] + 1000 + cfg["commits_10t"] * 10 + 1000
    ops_post: list[tuple[str, str, int]] = []
    for k in range(cfg["post_compact_commits"]):
        eid = rng_post + k
        triple = f'<{EX}e/{eid}> {PRED_VAL} "post_{eid}" .'
        ops_post.append(("insert", f"INSERT DATA {{ {triple} }}", len(triple.encode("utf-8")) + 1))

    # Recompute exact count for ops_1t + ops_10t cleanly using a single tracked set
    exact_live = cfg["base_entities"]
    live_set: set[str] = {f"base_{i}" for i in range(cfg["base_entities"])}
    rng = sc.SplitMix64(args.seed)
    live_items = sorted(live_set)
    next_idx = cfg["base_entities"]

    def make_wave(n_commits: int, batch: int, tag: str) -> list[tuple[str, str, int]]:
        nonlocal next_idx
        wave: list[tuple[str, str, int]] = []
        for _ in range(n_commits):
            do_del = (rng.next_int(2) == 1) and len(live_items) >= batch
            triples: list[str] = []
            if do_del:
                for _ in range(batch):
                    pos = rng.next_int(len(live_items))
                    lbl = live_items[pos]
                    live_items[pos] = live_items[-1]
                    live_items.pop()
                    live_set.remove(lbl)
                    eid = lbl.split("_", 1)[1]
                    triples.append(f'<{EX}e/{eid}> {PRED_VAL} "{lbl}" .')
                wave.append(("delete", "DELETE DATA { " + " ".join(triples) + " }", sum(len(t.encode("utf-8")) + 1 for t in triples)))
            else:
                for _ in range(batch):
                    eid = next_idx
                    next_idx += 1
                    lbl = f"{tag}_{eid}"
                    live_set.add(lbl)
                    live_items.append(lbl)
                    triples.append(f'<{EX}e/{eid}> {PRED_VAL} "{lbl}" .')
                wave.append(("insert", "INSERT DATA { " + " ".join(triples) + " }", sum(len(t.encode("utf-8")) + 1 for t in triples)))
        return wave

    del ops_1t, ops_10t, live_after_1t, live_after_10t, exact_live
    wave_1t = make_wave(cfg["commits_1t"], 1, "w1")
    wave_10t = make_wave(cfg["commits_10t"], 10, "w10")
    wave_post = make_wave(cfg["post_compact_commits"], 1, "wp")
    expected_final = len(live_set)

    disk_before = sc.dir_bytes(store) if store is not None else 0
    w1_sum, _, w1_err, w1_bytes = _run_churn_wave(update_url, wave_1t, float(args.timeout_s))
    w10_sum, _, w10_err, w10_bytes = _run_churn_wave(update_url, wave_10t, float(args.timeout_s))
    disk_after_churn = sc.dir_bytes(store) if store is not None else 0

    compact_info: dict[str, Any] = {"status": sc.STATUS_SKIPPED, "note": "not supported via HTTP"}
    if compact_url:
        compact_info = _trigger_compact(compact_url, float(args.timeout_s))

    wp_sum, _, wp_err, wp_bytes = _run_churn_wave(update_url, wave_post, float(args.timeout_s))
    disk_after_compact = sc.dir_bytes(store) if store is not None else 0

    total_logical = max(1, w1_bytes + w10_bytes)
    write_amp = round(max(0, disk_after_churn - disk_before) / total_logical, 3) if store is not None else None
    got_count, count_err = _query_count(query_url, float(args.timeout_s))
    count_ok = (got_count == expected_final)

    metrics = {
        "disk_before_bytes": disk_before,
        "disk_after_churn_bytes": disk_after_churn,
        "disk_after_compact_bytes": disk_after_compact,
        "write_amplification": write_amp,
        "wave_1_triple": w1_sum,
        "wave_10_triple": w10_sum,
        "compaction": compact_info,
        "post_compact_1_triple": wp_sum,
        "expected_final_triples": expected_final,
        "observed_final_triples": got_count,
        "count_match": count_ok,
        "count_error": count_err,
        "post_logical_bytes": wp_bytes,
    }
    total_errors = w1_err + w10_err + wp_err
    compact_ok = compact_info.get("status") in (sc.STATUS_OK, sc.STATUS_SKIPPED)
    if not compact_ok:
        return metrics, sc.STATUS_ERROR, f"compaction failed: {compact_info.get('note', compact_info.get('status'))}"
    if not count_ok:
        return metrics, sc.STATUS_ERROR, f"final count mismatch: expected {expected_final}, got {got_count} ({count_err})"
    if total_errors > 0:
        return metrics, "partial", f"{total_errors} write commit(s) failed during churn"
    return metrics, sc.STATUS_OK, ""


def _resolve_tool(comp: str, args: argparse.Namespace) -> dict[str, Any] | None:
    if comp == "sparkles":
        b = sc.find_tool(args.binary)
        return {"bin": b} if b else None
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
    *,
    core_pin: str | None = None,
) -> dict[str, Any]:
    if comp == "graphdb":
        try:
            sc.graphdb_clear_repo(
                tools["statements_url"],
                allow_wipe=bool(getattr(args, "graphdb_allow_wipe", False)),
                timeout_s=float(args.timeout_s),
            )
            code, body, load_ms = sc.graphdb_load_stream(
                tools["statements_url"],
                stream_base_nt(cfg["base_entities"]),
                content_type="application/n-triples",
                timeout_s=float(args.load_timeout_s),
            )
        except Exception as exc:  # noqa: BLE001
            return {"name": comp, "status": sc.STATUS_ERROR, "note": str(exc), "metrics": {}, "answer_digests": {}}
        if not (200 <= code < 300):
            return {"name": comp, "status": sc.STATUS_ERROR, "note": body[:200].decode("utf-8", errors="replace"), "metrics": {}, "answer_digests": {}}
        metrics, status, note = _run_waves(comp, tools["endpoint_url"], tools["statements_url"], "", None, cfg, args)
        metrics["load_elapsed_s"] = round(load_ms / 1000.0, 4)
        metrics["edition"] = tools["edition"]
        return {"name": comp, "status": status, "note": note, "metrics": metrics, "answer_digests": {}}

    store = sc.allocate_store_dir(out_dir, comp)
    srv_data = sc.allocate_store_dir(out_dir, f"{comp}-srv-data") if comp == "sparkles" else None
    logs = out_dir / "logs"
    use_systemd = sc.enforce_memory_cap_policy(args)
    allow_uncapped = args.allow_uncapped
    env = os.environ.copy()

    if comp == "sparkles":
        bin_path = sc.stage_binary(tools["bin"], out_dir)
        load_cmd = sc.apply_core_pin([bin_path, "load", "--create", "--format", "nt", "--loc", str(store), "-"], core_pin)
        load_res = sc.run_managed_command(
            load_cmd, logs / "churn-load-sparkles.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            unit_name="churn-load-sparkles", disk_paths=[store],
            feeder=lambda p: _feed_base(p, cfg["base_entities"]),
        )
        serve_cmd = sc.apply_core_pin(
            [
                bin_path, "--result-cache-mb", "0", "serve", "--no-auto-compact",
                "--data", str(srv_data),
                "--loc", f"bench={store}", "--host", "127.0.0.1", "--port", str(port),
                "--timeout", str(args.timeout_s),
            ],
            core_pin,
        )
        q_url = f"http://127.0.0.1:{port}/bench/sparql"
        u_url = f"http://127.0.0.1:{port}/bench/update"
        c_url = f"http://127.0.0.1:{port}/$/compact/bench"
        r_url = f"http://127.0.0.1:{port}/api/v1/server/ready"
    elif comp == "oxigraph":
        load_res = sc.run_managed_command(
            [tools["bin"], "load", "--location", str(store), "--format", "nt"],
            logs / "churn-load-oxigraph.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            unit_name="churn-load-oxigraph", disk_paths=[store],
            feeder=lambda p: _feed_base(p, cfg["base_entities"]),
        )
        serve_cmd = [tools["bin"], "serve", "--location", str(store), "--bind", f"127.0.0.1:{port}", "--timeout-s", str(args.timeout_s)]
        q_url = f"http://127.0.0.1:{port}/query"
        u_url = f"http://127.0.0.1:{port}/update"
        c_url = ""
        r_url = f"http://127.0.0.1:{port}/query?query=ASK%7B%7D"
    else:  # jena
        shutil.rmtree(store, ignore_errors=True)
        return sc.unavailable_entry(comp, "jena churn requires external base file loader setup")

    if load_res.status != sc.STATUS_OK:
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
            if srv_data is not None:
                shutil.rmtree(srv_data, ignore_errors=True)
        entry = {"name": comp, "status": load_res.status, "note": f"load failed: {load_res.note}", "metrics": {"load": load_res.resources}, "answer_digests": {}}
        if comp == "sparkles" and core_pin:
            entry["core_pin"] = core_pin
        return entry

    srv = sc.start_managed_server(
        f"churn-{comp}", serve_cmd, port, q_url, r_url,
        logs / f"churn-serve-{comp}.log",
        memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped,
        env=env, disk_paths=[store],
    )
    try:
        ok, st = srv.wait_ready(timeout_s=min(300.0, float(args.timeout_s)))
        if not ok:
            entry = {"name": comp, "status": st, "note": f"server not ready ({st})", "metrics": {}, "answer_digests": {}}
            if comp == "sparkles" and core_pin:
                entry["core_pin"] = core_pin
            return entry
        metrics, status, note = _run_waves(comp, q_url, u_url, c_url, store, cfg, args)
        metrics["load_elapsed_s"] = load_res.elapsed_s
    finally:
        metrics_res = srv.stop()
        if not args.keep_data:
            shutil.rmtree(store, ignore_errors=True)
            if srv_data is not None:
                shutil.rmtree(srv_data, ignore_errors=True)
    metrics["serve_resources"] = metrics_res
    entry = {"name": comp, "status": status, "note": note, "metrics": metrics, "answer_digests": {}}
    if comp == "sparkles" and core_pin:
        entry["core_pin"] = core_pin
    return entry


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="scale_write_churn.py",
        description="Sustained random small-write/delete churn benchmark (1-triple and 10-triple commits).",
    )
    sc.add_standard_args(
        p, "write_churn",
        default_comparators=DEFAULT_COMPARATORS,
        allowed_comparators=ALLOWED_COMPARATORS,
        scale_choices=sc.HONEST_SCALE_CHOICES,
    )
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    comps = sc.parse_comparators(args.comparators, ALLOWED_COMPARATORS)
    cfg = dict(SCALES[args.scale])
    out_dir = sc.prepare_out_dir("write_churn", args.scale, args.out, allow_overwrite=args.allow_overwrite)
    core_pin = sc.graphdb_sparkles_core_pin(comps, args)

    if args.dry_run:
        sample = list(stream_base_nt(10))
        assert len(sample) == 10
        results = {}
        for comp in comps:
            tools = _resolve_tool(comp, args)
            cmds = [
                f"{comp}: preload {cfg['base_entities']:,} triples",
                f"{comp}: {cfg['commits_1t']} 1-triple + {cfg['commits_10t']} 10-triple 50/50 insert/delete commits",
                f"{comp}: compact + {cfg['post_compact_commits']} post-compaction commits + exact COUNT(*) check",
            ]
            entry = sc.dry_run_entry(comp, tools is not None, cmds)
            if comp == "sparkles" and core_pin:
                entry["core_pin"] = core_pin
            results[comp] = entry
        rec, man, status = sc.write_run_record(
            out_dir, suite="write_churn", scale=args.scale, args=args,
            scale_config=cfg, comparators=results,
        )
        sc.log(f"[dry-run] write_churn ({args.scale}) wrote {rec} and {man}")
        return sc.exit_code_for_status(status)

    sc.enforce_memory_cap_policy(args)
    results = {}
    for i, comp in enumerate(comps):
        tools = _resolve_tool(comp, args)
        if tools is None:
            reason = sc.graphdb_resolve_config(args)["reason"] if comp == "graphdb" else "required executable not found on PATH or flag"
            results[comp] = sc.unavailable_entry(comp, reason)
            continue
        sc.log(f"running write_churn comparator: {comp} (scale={args.scale}, cap={args.memory_cap_gb} GiB)")
        results[comp] = _run_comparator(comp, tools, cfg, args, out_dir, args.port_base + i + 1, core_pin=core_pin)

    rec, man, status = sc.write_run_record(
        out_dir, suite="write_churn", scale=args.scale, args=args,
        scale_config=cfg, comparators=results,
    )
    sc.log(f"write_churn ({args.scale}) status={status} -> {rec} ({man})")
    return sc.exit_code_for_status(status)


if __name__ == "__main__":
    raise SystemExit(main())
