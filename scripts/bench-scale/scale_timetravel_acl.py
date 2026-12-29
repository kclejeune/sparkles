#!/usr/bin/env python3
"""Deep commit history, time-travel AS OF, and fine-grained ACL masking benchmark.

Phase A (Time-travel & history):
- Creates a deep commit history (smoke: 200; 10m: 2,000; 100m: 10,000; 1b: 50,000).
- Measures storage growth bytes/commit, `POST /{ds}/sparql?at=commit:<seq>`
  latency at early vs. mid vs. HEAD commits (verifying exact row counts),
  `GET /{ds}/diff`, and `GET /{ds}/history`.

Phase B (Fine-grained visibility / ACL masking):
- Restarts Sparkles with `--auth-config` using real `[[protections]]` rules
  over `ex:Internal` (49% of entities) and `ex:Secret` (50% of entities),
  leaving `ex:Public` (1%) visible to all.
- Benchmarks identical queries using three SHA-256-hashed API tokens:
  - `u0` (lifts both -> 0% masked, expects 100%)
  - `u50` (lifts `internal` -> 50% masked, expects 50%)
  - `u99` (lifts none -> 99% masked, expects 1%)

Comparators: sparkles, fluree.
"""

from __future__ import annotations

import argparse
import hashlib
import http.client
import json
import os
import shutil
import sys
import tempfile
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
import scale_common as sc  # noqa: E402

DEFAULT_COMPARATORS = ("sparkles", "fluree")
ALLOWED_COMPARATORS = ("sparkles", "fluree")

SCALES: dict[str, dict[str, Any]] = {
    "smoke": {"commits": 200, "acl_entities": 1_000, "warm_runs": 5},
    "10m": {"commits": 2_000, "acl_entities": 20_000, "warm_runs": 7},
    "100m": {"commits": 10_000, "acl_entities": 100_000, "warm_runs": 7},
    "1b": {"commits": 50_000, "acl_entities": 500_000, "warm_runs": 5},
}

EX = "http://example.org/tt/"
RDF_TYPE = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type"


def _http_get_json(url: str, timeout_s: float = 60.0) -> tuple[int, Any, float]:
    import time
    t0 = time.perf_counter()
    try:
        with urllib.request.urlopen(url, timeout=timeout_s) as resp:
            raw = resp.read()
            ms = (time.perf_counter() - t0) * 1000.0
            try:
                return resp.status, json.loads(raw.decode("utf-8")), ms
            except Exception:  # noqa: BLE001
                return resp.status, raw.decode("utf-8", errors="replace"), ms
    except Exception as exc:  # noqa: BLE001
        return 0, str(exc), 0.0


def _sparql_auth_request(
    endpoint_url: str,
    query: str,
    token: str,
    timeout_s: float = 60.0,
) -> tuple[int, bytes, float]:
    import time
    parsed = urllib.parse.urlparse(endpoint_url)
    host = parsed.hostname or "127.0.0.1"
    port = parsed.port or 80
    path = parsed.path + (f"?{parsed.query}" if parsed.query else "")
    conn = http.client.HTTPConnection(host, port, timeout=timeout_s)
    t0 = time.perf_counter()
    try:
        conn.request(
            "POST",
            path,
            body=query.encode("utf-8"),
            headers={
                "Content-Type": "application/sparql-query",
                "Accept": "text/tab-separated-values",
                "Authorization": f"Bearer {token}",
            },
        )
        resp = conn.getresponse()
        body = resp.read()
        ms = (time.perf_counter() - t0) * 1000.0
        return resp.status, body, ms
    finally:
        conn.close()


def _parse_single_int(body: bytes) -> int | None:
    lines = body.decode("utf-8", errors="replace").strip().splitlines()
    if len(lines) < 2:
        return None
    tok = lines[1].strip().strip('"').split("^^")[0].strip('"')
    try:
        return int(tok)
    except ValueError:
        return None


def _sha256_token(token: str) -> str:
    return "sha256:" + hashlib.sha256(token.encode("utf-8")).hexdigest()


def _write_acl_auth_config(path: Path) -> dict[str, str]:
    # Sparkles API tokens require `spk_` followed by 43 characters.
    tokens = {
        "mask0": "spk_benchMask0000000000000000000000000000000000",
        "mask50": "spk_benchMask5000000000000000000000000000000000",
        "mask99": "spk_benchMask9900000000000000000000000000000000",
    }
    toml = f"""version = 1

[[protections]]
name = "internal"
dataset = "acl"
classes = ["{EX}Internal"]

[[protections]]
name = "secret"
dataset = "acl"
classes = ["{EX}Secret"]

[roles.r_mask0]
datasets = {{ acl = "read" }}
[[roles.r_mask0.grants]]
dataset = "acl"
level = "read"
lifts = ["internal", "secret"]

[roles.r_mask50]
datasets = {{ acl = "read" }}
[[roles.r_mask50.grants]]
dataset = "acl"
level = "read"
lifts = ["internal"]

[roles.r_mask99]
datasets = {{ acl = "read" }}

[[tokens]]
name = "u_mask0"
hash = "{_sha256_token(tokens['mask0'])}"
roles = ["r_mask0"]

[[tokens]]
name = "u_mask50"
hash = "{_sha256_token(tokens['mask50'])}"
roles = ["r_mask50"]

[[tokens]]
name = "u_mask99"
hash = "{_sha256_token(tokens['mask99'])}"
roles = ["r_mask99"]
"""
    path.write_text(toml, encoding="utf-8")
    os.chmod(path, 0o600)
    return tokens


def _feed_acl_nt(pipe: Any, n_entities: int) -> tuple[int, int, int]:
    """Emit n_entities partitioned 1% Public, 49% Internal, 50% Secret."""
    n_pub = max(1, n_entities // 100)
    n_secret = n_entities // 2
    n_internal = n_entities - n_pub - n_secret
    buf: list[str] = []
    for i in range(n_entities):
        if i < n_pub:
            cls = f"{EX}Public"
        elif i < n_pub + n_internal:
            cls = f"{EX}Internal"
        else:
            cls = f"{EX}Secret"
        s = f"<{EX}item/{i}>"
        buf.append(f"{s} <{RDF_TYPE}> <{cls}> .\n")
        buf.append(f'{s} <{EX}val> "{i}"^^<http://www.w3.org/2001/XMLSchema#integer> .\n')
        if len(buf) >= 1024:
            pipe.write("".join(buf).encode("utf-8"))
            buf.clear()
    if buf:
        pipe.write("".join(buf).encode("utf-8"))
    return n_pub, n_internal, n_secret


def _eval_sparkles(cfg: dict[str, Any], args: argparse.Namespace, out_dir: Path, port: int) -> dict[str, Any]:
    b = sc.find_tool(args.binary)
    if not b:
        return sc.unavailable_entry("sparkles", "sparkles binary not found")
    bin_path = sc.stage_binary(b, out_dir)
    tt_store = sc.allocate_store_dir(out_dir, "sparkles-tt")
    tt_data = sc.allocate_store_dir(out_dir, "sparkles-tt-data")
    acl_store = sc.allocate_store_dir(out_dir, "sparkles-acl")
    acl_data = sc.allocate_store_dir(out_dir, "sparkles-acl-data")
    logs = out_dir / "logs"
    use_systemd = sc.enforce_memory_cap_policy(args)
    allow_uncapped = args.allow_uncapped
    metrics: dict[str, Any] = {}
    errors: list[str] = []

    try:
        # ---- Phase A: Deep commit history & AS OF time-travel ----
        init_res = sc.run_managed_command(
            [bin_path, "load", "--create", "--format", "nt", "--loc", str(tt_store), "-"],
            logs / "tt-load-sparkles.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            unit_name="tt-load-sparkles", disk_paths=[tt_store],
            feeder=lambda p: p.write(f'<{EX}seed> <{EX}step> "0"^^<http://www.w3.org/2001/XMLSchema#integer> .\n'.encode("utf-8")),
        )
        if init_res.status != sc.STATUS_OK:
            return {"name": "sparkles", "status": init_res.status, "note": f"init load failed: {init_res.note}", "metrics": metrics, "answer_digests": {}}

        disk_before = sc.dir_bytes(tt_store)
        srv = sc.start_managed_server(
            "tt-sparkles",
            [
                bin_path, "--result-cache-mb", "0", "serve", "--no-auto-compact",
                "--data", str(tt_data),
                "--loc", f"tt={tt_store}", "--host", "127.0.0.1", "--port", str(port),
                "--timeout", str(args.timeout_s),
            ],
            port,
            f"http://127.0.0.1:{port}/tt/sparql",
            f"http://127.0.0.1:{port}/api/v1/server/ready",
            logs / "tt-serve-sparkles.log",
            memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            disk_paths=[tt_store],
        )
        try:
            ok, st = srv.wait_ready(timeout_s=min(300.0, float(args.timeout_s)))
            if not ok:
                return {"name": "sparkles", "status": st, "note": f"tt server not ready ({st})", "metrics": metrics, "answer_digests": {}}

            commit_ms: list[float] = []
            commit_seqs: list[int] = []
            base_code, base_log, _ = _http_get_json(f"http://127.0.0.1:{port}/$/commits/tt?limit=1", float(args.timeout_s))
            base_seq = 1
            if base_code == 200 and isinstance(base_log, dict):
                commits_arr = base_log.get("commits") or base_log.get("items") or []
                if commits_arr and isinstance(commits_arr[0], dict) and isinstance(commits_arr[0].get("seq"), int):
                    base_seq = commits_arr[0]["seq"]

            for step in range(1, cfg["commits"] + 1):
                upd = f'INSERT DATA {{ <{EX}c/{step}> <{EX}step> "{step}"^^<http://www.w3.org/2001/XMLSchema#integer> . }}'
                c_code, _, ms, _ = sc.sparql_request(f"http://127.0.0.1:{port}/tt/update", upd, is_update=True, timeout_s=float(args.timeout_s))
                if not (200 <= c_code < 300):
                    errors.append(f"commit {step} failed with HTTP {c_code}")
                    break
                commit_ms.append(ms)
                commit_seqs.append(base_seq + step)

            disk_after = sc.dir_bytes(tt_store)
            growth_bytes = max(0, disk_after - disk_before)
            early_seq = commit_seqs[min(4, len(commit_seqs) - 1)] if commit_seqs else base_seq
            mid_seq = commit_seqs[len(commit_seqs) // 2] if commit_seqs else base_seq
            head_seq = commit_seqs[-1] if commit_seqs else base_seq
            count_q = f"SELECT (COUNT(*) AS ?c) WHERE {{ ?s <{EX}step> ?v . }}"

            as_of_results: dict[str, Any] = {}
            for label, seq, expected in (
                ("early", early_seq, 1 + (early_seq - base_seq)),
                ("mid", mid_seq, 1 + (mid_seq - base_seq)),
                ("head", head_seq, 1 + (head_seq - base_seq)),
            ):
                samples: list[float] = []
                got_cnt: int | None = None
                for _ in range(cfg["warm_runs"]):
                    qc, qb, qms, _ = sc.sparql_request(
                        f"http://127.0.0.1:{port}/tt/sparql?at=commit:{seq}", count_q, timeout_s=float(args.timeout_s)
                    )
                    if qc == 200:
                        samples.append(qms)
                        got_cnt = _parse_single_int(qb)
                    else:
                        errors.append(f"as_of {label} (commit:{seq}) HTTP {qc}")
                        break
                ok_cnt = (got_cnt == expected)
                if not ok_cnt:
                    errors.append(f"as_of {label} mismatch: expected {expected}, got {got_cnt}")
                as_of_results[label] = {
                    "commit_seq": seq,
                    "expected_count": expected,
                    "observed_count": got_cnt,
                    "match": ok_cnt,
                    "latency": sc.latency_summary(samples),
                }

            diff_code, _, diff_ms = _http_get_json(
                f"http://127.0.0.1:{port}/tt/diff?from=commit:{early_seq}&to=commit:{mid_seq}",
                float(args.timeout_s),
            )
            hist_code, _, hist_ms = _http_get_json(
                f"http://127.0.0.1:{port}/tt/history?from=commit:{early_seq}&to=commit:{mid_seq}&limit=100",
                float(args.timeout_s),
            )
            if diff_code != 200:
                errors.append(f"diff HTTP {diff_code}")
            if hist_code != 200:
                errors.append(f"history HTTP {hist_code}")

            metrics["time_travel"] = {
                "commits_completed": len(commit_ms),
                "commit_latency": sc.latency_summary(commit_ms),
                "disk_before_bytes": disk_before,
                "disk_after_bytes": disk_after,
                "bytes_per_commit": round(growth_bytes / max(1, len(commit_ms)), 2),
                "as_of": as_of_results,
                "diff_ms": round(diff_ms, 3),
                "diff_http": diff_code,
                "history_ms": round(hist_ms, 3),
                "history_http": hist_code,
            }
        finally:
            metrics["tt_serve_resources"] = srv.stop()

        # ---- Phase B: Fine-grained visibility / ACL masking (0%, 50%, 99%) ----
        n_ent = cfg["acl_entities"]
        expected_counts = {
            "mask0": n_ent,
            "mask50": max(1, n_ent // 100) + (n_ent - max(1, n_ent // 100) - n_ent // 2),
            "mask99": max(1, n_ent // 100),
        }
        acl_load = sc.run_managed_command(
            [bin_path, "load", "--create", "--format", "nt", "--loc", str(acl_store), "-"],
            logs / "acl-load-sparkles.log",
            timeout_s=args.load_timeout_s, memory_cap_gb=args.memory_cap_gb,
            use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            unit_name="acl-load-sparkles", disk_paths=[acl_store],
            feeder=lambda p: _feed_acl_nt(p, n_ent),
        )
        if acl_load.status != sc.STATUS_OK:
            return {"name": "sparkles", "status": acl_load.status, "note": f"acl load failed: {acl_load.note}", "metrics": metrics, "answer_digests": {}}

        with tempfile.NamedTemporaryFile(
            prefix="acl-auth-", suffix=".toml", dir=str(out_dir), delete=False
        ) as af:
            auth_cfg_path = Path(af.name)
        tokens = _write_acl_auth_config(auth_cfg_path)
        acl_port = sc.pick_free_port(port + 1)
        acl_srv = sc.start_managed_server(
            "acl-sparkles",
            [
                bin_path, "--result-cache-mb", "0", "serve",
                "--data", str(acl_data),
                "--auth-config", str(auth_cfg_path),
                "--loc", f"acl={acl_store}", "--host", "127.0.0.1", "--port", str(acl_port),
                "--timeout", str(args.timeout_s),
            ],
            acl_port,
            f"http://127.0.0.1:{acl_port}/acl/sparql",
            f"http://127.0.0.1:{acl_port}/api/v1/server/ready",
            logs / "acl-serve-sparkles.log",
            memory_cap_gb=args.memory_cap_gb, use_systemd=use_systemd, allow_uncapped=allow_uncapped,
            disk_paths=[acl_store],
        )
        try:
            ok, st = acl_srv.wait_ready(timeout_s=min(300.0, float(args.timeout_s)))
            if not ok:
                return {"name": "sparkles", "status": st, "note": f"acl server not ready ({st})", "metrics": metrics, "answer_digests": {}}
            acl_q = f"SELECT (COUNT(?s) AS ?c) WHERE {{ ?s <{EX}val> ?v . }}"
            acl_results: dict[str, Any] = {}
            base_p50 = None
            for mode in ("mask0", "mask50", "mask99"):
                samples = []
                got_cnt = None
                for _ in range(cfg["warm_runs"]):
                    qc, qb, qms = _sparql_auth_request(
                        f"http://127.0.0.1:{acl_port}/acl/sparql", acl_q, tokens[mode], float(args.timeout_s)
                    )
                    if qc == 200:
                        samples.append(qms)
                        got_cnt = _parse_single_int(qb)
                    else:
                        errors.append(f"acl {mode} HTTP {qc}: {qb[:120].decode('utf-8', errors='replace')}")
                        break
                exp = expected_counts[mode]
                match = (got_cnt == exp)
                if not match:
                    errors.append(f"acl {mode} count mismatch: expected {exp}, got {got_cnt}")
                lat = sc.latency_summary(samples)
                if mode == "mask0" and lat["p50_ms"] > 0:
                    base_p50 = lat["p50_ms"]
                acl_results[mode] = {
                    "expected_count": exp,
                    "observed_count": got_cnt,
                    "match": match,
                    "latency": lat,
                    "overhead_vs_mask0": round(lat["p50_ms"] / base_p50, 3) if base_p50 else None,
                }
            metrics["acl_masking"] = acl_results
        finally:
            metrics["acl_serve_resources"] = acl_srv.stop()
            auth_cfg_path.unlink(missing_ok=True)
    finally:
        if not args.keep_data:
            shutil.rmtree(tt_store, ignore_errors=True)
            shutil.rmtree(tt_data, ignore_errors=True)
            shutil.rmtree(acl_store, ignore_errors=True)
            shutil.rmtree(acl_data, ignore_errors=True)

    status = sc.STATUS_OK if not errors else sc.STATUS_ERROR
    return {"name": "sparkles", "status": status, "note": "; ".join(errors[:4]), "metrics": metrics, "answer_digests": {}}


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="scale_timetravel_acl.py",
        description="Deep commit history, AS OF time-travel, diff/history, and ACL visibility masking benchmark.",
    )
    sc.add_standard_args(
        p, "timetravel_acl",
        default_comparators=DEFAULT_COMPARATORS,
        allowed_comparators=ALLOWED_COMPARATORS,
        scale_choices=sc.HONEST_SCALE_CHOICES,
    )
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    comps = sc.parse_comparators(args.comparators, ALLOWED_COMPARATORS)
    cfg = dict(SCALES[args.scale])
    out_dir = sc.prepare_out_dir("timetravel_acl", args.scale, args.out, allow_overwrite=args.allow_overwrite)

    if args.dry_run:
        results = {}
        for comp in comps:
            avail = bool(sc.find_tool(args.binary)) if comp == "sparkles" else bool(sc.find_tool(os.environ.get("FLUREE", ""), "fluree"))
            cmds = [
                f"{comp}: {cfg['commits']} commits -> AS OF early/mid/HEAD + diff/history",
                f"{comp}: ACL masking at 0%, 50%, 99% over {cfg['acl_entities']} entities",
            ]
            results[comp] = sc.dry_run_entry(comp, avail, cmds)
        rec, man, status = sc.write_run_record(
            out_dir, suite="timetravel_acl", scale=args.scale, args=args,
            scale_config=cfg, comparators=results,
        )
        sc.log(f"[dry-run] timetravel_acl ({args.scale}) wrote {rec} and {man}")
        return sc.exit_code_for_status(status)

    sc.enforce_memory_cap_policy(args)
    results = {}
    for i, comp in enumerate(comps):
        if comp == "sparkles":
            sc.log(f"running timetravel_acl comparator: sparkles (scale={args.scale})")
            results[comp] = _eval_sparkles(cfg, args, out_dir, args.port_base + i * 2 + 1)
        else:
            fl = sc.find_tool(os.environ.get("FLUREE", ""), "fluree")
            if not fl:
                results[comp] = sc.unavailable_entry(comp, "fluree binary not found on PATH or FLUREE")
            else:
                results[comp] = sc.unavailable_entry(comp, "fluree time-travel/ACL hook requires pre-configured ledger credentials")

    rec, man, status = sc.write_run_record(
        out_dir, suite="timetravel_acl", scale=args.scale, args=args,
        scale_config=cfg, comparators=results,
    )
    sc.log(f"timetravel_acl ({args.scale}) status={status} -> {rec} ({man})")
    return sc.exit_code_for_status(status)


if __name__ == "__main__":
    raise SystemExit(main())
