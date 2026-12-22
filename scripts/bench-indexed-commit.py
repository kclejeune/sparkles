#!/usr/bin/env python3
"""Native-host X09 section 17.9 gates. Run --help before allocating the quiet host.

Both alternatives run one externally built binary, with ordinary commits selected by
SPARKLES_GROUP_COMMIT=off. This script builds nothing and changes no engine configuration outside
its newly created directory. The caller holds the host's heavy lock for the whole run.
"""

import argparse
import collections
import concurrent.futures
import fcntl
import hashlib
import http.client
import http.server
import json
import math
import os
import pathlib
import re
import shutil
import signal
import socket
import stat
import statistics
import subprocess
import sys
import threading
import time
import uuid
from urllib.parse import parse_qs, urlsplit

FOAF_NAME = "http://xmlns.com/foaf/0.1/name"
GEO = "http://www.opengis.net/ont/geosparql#"
XSD = "http://www.w3.org/2001/XMLSchema#"
SENTINELS = 17
EMBED_PREDICATE = "urn:item86:embedding"
TEXT_QUERY = (
    "PREFIX text:<http://jena.apache.org/text#> "
    'SELECT (COUNT(*) AS ?n) WHERE { ?s text:query ("fixedsentinel" 100) }'
)
GEO_QUERY = (
    "PREFIX geo:<http://www.opengis.net/ont/geosparql#> "
    "PREFIX geof:<http://www.opengis.net/def/function/geosparql/> "
    "SELECT (COUNT(*) AS ?n) WHERE { ?s geo:asWKT ?w . "
    'FILTER(geof:sfWithin(?w, "POLYGON((-1 -1,1 -1,1 1,-1 1,-1 -1))"^^geo:wktLiteral)) }'
)


def digest(path):
    h = hashlib.sha256()
    with open(path, "rb") as src:
        for block in iter(lambda: src.read(1024 * 1024), b""):
            h.update(block)
    return h.hexdigest()


def save(path, value):
    pathlib.Path(path).write_text(json.dumps(value, indent=2) + "\n")


def vector(text):
    data = hashlib.sha256(text.encode()).digest()
    values = [(v - 127.5) / 127.5 for v in data[:8]]
    norm = math.sqrt(sum(v * v for v in values))
    return [v / norm for v in values]


def serve_provider(port):
    state = {"requests": 0, "inputs": 0}
    batches = collections.deque(maxlen=100000)
    lock = threading.Lock()

    class Provider(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *_):
            pass

        def reply(self, code, body):
            data = json.dumps(body).encode()
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            with lock:
                url = urlsplit(self.path)
                if url.path == "/batches":
                    after = int(parse_qs(url.query)["after"][0])
                    assert not batches or batches[0]["seq"] <= after + 1
                    self.reply(200, [b for b in batches if b["seq"] > after])
                else:
                    self.reply(200, dict(state))

        def do_POST(self):
            start_unix = time.time()
            try:
                data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                inputs = data["input"]
                if isinstance(inputs, str):
                    inputs = [inputs]
                if not isinstance(inputs, list) or not all(
                    isinstance(s, str) for s in inputs
                ):
                    raise ValueError("string inputs required")
                result = [
                    {"index": i, "object": "embedding", "embedding": vector(s)}
                    for i, s in enumerate(inputs)
                ]
                with lock:
                    state["requests"] += 1
                    state["inputs"] += len(inputs)
                    batches.append(
                        {
                            "seq": state["requests"],
                            "start_unix": start_unix,
                            "end_unix": time.time(),
                            "inputs": len(inputs),
                        }
                    )
                self.reply(
                    200,
                    {
                        "object": "list",
                        "model": "item86-deterministic",
                        "data": result,
                        "usage": {"prompt_tokens": 0, "total_tokens": 0},
                    },
                )
            except (ValueError, KeyError, TypeError):
                self.reply(400, {"error": "invalid embedding input"})

    http.server.ThreadingHTTPServer(("127.0.0.1", port), Provider).serve_forever()


def count_result(body):
    value = json.loads(body)
    assert value["head"]["vars"] == ["n"], "unexpected count variable"
    rows = value["results"]["bindings"]
    assert len(rows) == 1 and set(rows[0]) == {"n"}, "expected exactly one count"
    n = rows[0]["n"]
    assert n["type"] == "literal" and n.get("datatype") == XSD + "integer", (
        "integer count required"
    )
    result = int(n["value"])
    assert result >= 0, "nonnegative count required"
    return result


def query(port, text, conn=None):
    owned = conn is None
    conn = conn or http.client.HTTPConnection("127.0.0.1", port, timeout=60)
    try:
        conn.request(
            "POST",
            "/bench/sparql",
            text.encode(),
            {
                "Content-Type": "application/sparql-query",
                "Accept": "application/sparql-results+json",
            },
        )
        response = conn.getresponse()
        body = response.read()
        assert response.status == 200, (response.status, body[:200])
        return count_result(body)
    finally:
        if owned:
            conn.close()


def raw_request(port, path, body=None):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=60)
    try:
        conn.request(
            "GET" if body is None else "POST",
            path,
            None if body is None else json.dumps(body).encode(),
            {"Content-Type": "application/json", "Accept": "application/json"},
        )
        response = conn.getresponse()
        result = response.read()
        assert response.status == 200, (path, response.status, result[:200])
        return result
    finally:
        conn.close()


def metrics(port, directory):
    text = raw_request(port, "/$/metrics").decode()
    (directory / "metrics.txt").write_text(text)
    result = {}
    for line in text.splitlines():
        if line.startswith("sparkles_"):
            key, value = line.split()
            if 'dataset="bench"' in key:
                family = key.split("{", 1)[0]
                result[family] = result.get(family, 0) + float(value)
                if family == "sparkles_group_commit_fallbacks_total":
                    reason = re.search(r'reason="([^"]+)"', key).group(1)
                    result["fallback/" + reason] = result.get(
                        "fallback/" + reason, 0
                    ) + float(value)
    return result


def cpu_set(text):
    cpus = set()
    for part in text.split(","):
        limits = part.split("-")
        lo, hi = int(limits[0]), int(limits[-1])
        assert len(limits) <= 2 and 0 <= lo <= hi
        cpus.update(range(lo, hi + 1))
    return cpus


def executed_index_plan(port, text, operator, path):
    plan = json.loads(
        raw_request(
            port,
            "/bench/sparql/explain",
            {"query": text, "profile": "run", "describe": False},
        )
    )
    save(path, plan)
    assert plan.get("executed") is True, "index plan was not executed"
    nodes = [n for n in plan.get("nodes", []) if n.get("operator") == operator]
    assert nodes, "executed index operator missing: " + operator
    for node in nodes:
        assert node.get("complete") is True and node.get("partial") is False
        rows = node.get("actualRows")
        assert type(rows) is int and rows >= 0, "index actual rows missing"
        if operator == "SpatialScan":
            pending, matching = [plan.get("plan", {})], []
            while pending:
                current = pending.pop()
                if current.get("id") == node.get("id"):
                    matching.append(current)
                pending.extend(current.get("children", []))
            assert len(matching) == 1 and matching[0].get("operator") == operator
            counters = matching[0].get("counters", {})
            assert counters.get("index") == "ready", "spatial index was not ready"
            assert counters.get("fallback") is False, "spatial index used fallback"
    return plan


def publication_index_probe(index, operation, namespace, expected):
    if index == "text" and operation == "literal":
        return {
            "query": (
                "PREFIX text:<http://jena.apache.org/text#> "
                f'SELECT (COUNT(*) AS ?n) WHERE {{ ?s text:query ("value" {expected + 1}) }}'
            ),
            "expected": expected,
            "operator": "TextSearch",
        }
    if index == "geo" and operation == "geo":
        # The client's POINT(100+i%50 40+i%30) returns here every150 writes.
        return {
            "query": (
                "PREFIX geo:<http://www.opengis.net/ont/geosparql#> "
                "PREFIX geof:<http://www.opengis.net/def/function/geosparql/> "
                "SELECT (COUNT(*) AS ?n) WHERE { ?s geo:asWKT ?w . "
                'FILTER(geof:sfWithin(?w, "POLYGON((99.5 39.5,100.5 39.5,100.5 40.5,99.5 40.5,99.5 39.5))"^^geo:wktLiteral)) '
                f'FILTER(STRSTARTS(STR(?s), "urn:wb:{namespace}:")) }}'
            ),
            "expected": (expected + 149) // 150,
            "operator": "SpatialScan",
        }
    return None


def verify_index_publication(port, probe, directory):
    if probe is None:
        return
    save(directory / "index-publication.json", probe)
    (directory / "index-publication.rq").write_text(probe["query"] + "\n")
    assert query(port, probe["query"]) == probe["expected"]
    executed_index_plan(
        port,
        probe["query"],
        probe["operator"],
        directory / "index-publication-plan.json",
    )


def indexed_ready(args, index, directory):
    if index == "embed":
        caught_up(args)
        return canonical_embedding_ready(args, directory, embedding_count(args.port))
    if index == "geo":
        deadline = time.monotonic() + 120
        while time.monotonic() < deadline:
            status = get_json(args.port, "/$/geo/bench")
            if status["state"] == "ready":
                break
            time.sleep(0.1)
        else:
            raise TimeoutError("spatial index readiness")
    text = TEXT_QUERY if index == "text" else GEO_QUERY
    assert query(args.port, text) == SENTINELS
    executed_index_plan(
        args.port,
        text,
        "TextSearch" if index == "text" else "SpatialScan",
        directory / "reader-plan.json",
    )
    return None


def source_count(port):
    return query(
        port,
        f"SELECT (COUNT(*) AS ?n) WHERE {{?s ?p ?o FILTER(?p != <{EMBED_PREDICATE}>)}}",
    )


def embedding_count(port):
    return query(port, f"SELECT (COUNT(*) AS ?n) WHERE {{?s <{EMBED_PREDICATE}> ?o}}")


def read_history(port, after):
    commits, cursor = [], after
    while True:
        page = get_json(port, f"/$/commits/bench?after={cursor}&limit=1000")
        rows = page["commits"]
        if not rows:
            assert cursor == page["head"], "commit history is incomplete"
            return commits
        for row in rows:
            assert row["seq"] == cursor + 1, "gap in retained commit history"
            commits.append(row)
            cursor = row["seq"]
        if cursor == page["head"]:
            return commits


def verify_receipts(receipts, history, embedded):
    workload, seeds = receipts["workload"], receipts["seeds"]
    all_receipts = workload + seeds
    assert len(set(all_receipts)) == len(all_receipts), (
        "duplicate acknowledged receipts"
    )
    user = {c["seq"] for c in history if c["kind"] == "update"}
    assert set(all_receipts) == user, (
        "acknowledged receipts differ from recovered user history"
    )
    internal = [c for c in history if c["kind"] != "update"]
    assert not internal or embedded, "unexpected internal commits"
    assert all(
        c["kind"] == "embed" and c.get("message") == "embeddings of vector index docs"
        for c in internal
    ), "unverified internal commit"
    return len(internal)


def verify_recovered_history(live, recovered):
    fields = (
        "seq",
        "parent",
        "timestamp",
        "kind",
        "message",
        "digest",
        "inserted",
        "deleted",
        "quads",
    )

    def identity(history):
        return [tuple(c.get(field) for field in fields) for c in history]

    assert identity(live) == identity(recovered), (
        "durable commit history changed on reopen"
    )


def window_samples(samples, start, end, field="start"):
    return [s for s in samples if start <= s[field] <= end]


def get_json(port, path):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    try:
        conn.request("GET", path)
        r = conn.getresponse()
        body = r.read()
        assert r.status == 200, (path, r.status, body[:200])
        return json.loads(body)
    finally:
        conn.close()


def percentile(values, fraction):
    assert values, "no latency samples"
    values = sorted(values)
    return values[math.floor((len(values) - 1) * fraction + 0.5)]


def mixed_load_checks(result):
    target = result["write_rate"]
    assert target > 0, "mixed process requires a positive common offered rate"
    ratio = result["tps"] / target
    lag_limit = max(50, 2000 * 4 / target)
    return {
        "achieved_rate": {
            "requirement": "harness load quality",
            "target_tps": target,
            "achieved_tps": result["tps"],
            "ratio": ratio,
            "passed": 0.95 <= ratio <= 1.05,
        },
        "schedule_lag": {
            "requirement": "harness load quality; not an X09 numeric threshold",
            "max_ms": result["max_schedule_lag_ms"],
            "limit_ms": lag_limit,
            "passed": result["max_schedule_lag_ms"] <= lag_limit,
        },
    }


def rss_difference_certificate(variants):
    outer = [max(r["peak_rss_kib"] for r in variant) for variant in variants]
    result = {
        "delta_kib": outer[1] - outer[0],
        "certified_delta_upper_kib": None,
        "passed": False,
    }
    for variant in variants:
        for row in variant:
            components = row.get("rss_peak_components")
            if not isinstance(components, dict):
                result["reason"] = "missing RSS component receipts"
                return result
            lower = components.get("sampled_writer_interval_peak_kib")
            if lower is None or components.get("writer_interval_sample_count", 0) <= 0:
                result["reason"] = "no actual writer-interval RSS sample"
                return result
            assert 0 <= lower <= row["peak_rss_kib"]
            assert components["peak_rss_kib"] == row["peak_rss_kib"]
            assert 0 <= components["reset_hwm_outer_window_kib"] <= row["peak_rss_kib"]
    ordinary_lower = max(
        r["rss_peak_components"]["sampled_writer_interval_peak_kib"]
        for r in variants[0]
    )
    certified = outer[1] - ordinary_lower
    result.update(
        certified_delta_upper_kib=certified,
        ordinary_interval_sampled_lower_kib=ordinary_lower,
        grouped_outer_upper_kib=outer[1],
        passed=certified <= 65536,
    )
    return result


def summarize(results):
    assert not any(r.get("calibration", False) for r in results), (
        "calibration processes cannot enter acceptance summaries"
    )
    gates = []
    keys = sorted({(r["people"], r["index"], r["scenario"]) for r in results})
    for people, index, scenario in keys:
        rows = [
            r
            for r in results
            if (r["people"], r["index"], r["scenario"]) == (people, index, scenario)
        ]
        variants = [
            [r for r in rows if r["grouped"] == grouped] for grouped in (False, True)
        ]
        assert all(variants), "both alternatives required"
        checks = {}
        if scenario.startswith("serial-"):
            for metric in ("p50_ms", "p90_ms"):
                values = [
                    statistics.median(r["writers"][metric] for r in variant)
                    for variant in variants
                ]
                ratio = values[1] / values[0]
                checks[metric] = {"ratio": ratio, "passed": 0.95 <= ratio <= 1.05}
        else:
            checks["peak_rss"] = rss_difference_certificate(variants)
            if scenario == "writers":
                tps = [
                    statistics.median(r["tps"] for r in variant) for variant in variants
                ]
                checks["throughput"] = {
                    "ratio": tps[1] / tps[0],
                    "passed": tps[1] / tps[0] >= 1.5,
                }
            else:
                pacing = [mixed_load_checks(row) for row in rows]
                for name in ("achieved_rate", "schedule_lag"):
                    processes = [
                        {
                            "namespace": row.get("namespace"),
                            "grouped": row["grouped"],
                            "block": row.get("block"),
                            **check[name],
                        }
                        for row, check in zip(rows, pacing, strict=True)
                    ]
                    checks[name] = {
                        "processes": processes,
                        "passed": all(check["passed"] for check in processes),
                    }
                for metric in ("p50_ms", "p99_ms"):
                    values = [
                        statistics.median(r["readers"][metric] for r in variant)
                        for variant in variants
                    ]
                    checks[metric] = {
                        "ratio": values[1] / values[0],
                        "passed": values[1] / values[0] <= 1.10,
                    }
        gates.append(
            {
                "people": people,
                "index": index,
                "scenario": scenario,
                "processes_per_variant": len(variants[0]),
                "checks": checks,
                "passed": all(c["passed"] for c in checks.values()),
            }
        )
    return {"gates": gates, "passed": bool(gates) and all(g["passed"] for g in gates)}


def full_protocol(args):
    return (
        args.blocks >= 5
        and args.people == [100000, 1000000]
        and set(args.indexes) == {"text", "geo", "embed"}
        and len(args.scenarios) == 5
        and set(args.scenarios)
        == {"serial-literal", "serial-iri", "serial-delete", "writers", "mixed"}
        and args.serial_changes >= 2000
        and args.warmup >= 200
        and args.writer_changes == 50000
    )


def stop_owned(process):
    if process.poll() is None:
        process.terminate()
    try:
        process.wait(timeout=10)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait(timeout=5)


def run_client(command, directory, timeout=1800):
    with (directory / "client.stderr").open("wb") as err:
        process = subprocess.Popen(
            command, stdout=subprocess.PIPE, stderr=err, start_new_session=True
        )
        try:
            stdout, _ = process.communicate(timeout=timeout)
        except (subprocess.TimeoutExpired, KeyboardInterrupt):
            os.killpg(process.pid, signal.SIGKILL)
            stdout, _ = process.communicate(timeout=10)
            (directory / "client.stdout").write_bytes(stdout)
            save(
                directory / "client-exit.json",
                {"returncode": process.returncode, "forced": True},
            )
            raise
    (directory / "client.stdout").write_bytes(stdout)
    save(
        directory / "client-exit.json",
        {"returncode": process.returncode, "forced": False},
    )
    if process.returncode:
        raise subprocess.CalledProcessError(process.returncode, command, output=stdout)
    return stdout


def read_samples(port, text, expected, stop, samples, errors):
    due = time.monotonic()
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=60)
    try:
        while not stop.is_set():
            if stop.wait(max(0, due - time.monotonic())):
                break
            due += 1 / 25
            start = time.monotonic()
            start_unix = time.time()
            try:
                actual = query(port, text, conn)
                assert actual == expected, (actual, expected)
                end = time.monotonic()
                samples.append(
                    {
                        "start": start,
                        "start_unix": start_unix,
                        "end": end,
                        "ms": (end - start) * 1000,
                        "count": actual,
                    }
                )
            except (
                OSError,
                AssertionError,
                ValueError,
                KeyError,
                http.client.HTTPException,
            ) as exc:
                end = time.monotonic()
                samples.append(
                    {
                        "start": start,
                        "start_unix": start_unix,
                        "end": end,
                        "ms": (end - start) * 1000,
                        "error": str(exc),
                    }
                )
                errors.append(str(exc))
                stop.set()
    finally:
        conn.close()


def memory_samples(pid, stop, samples):
    while not stop.is_set():
        start_unix = time.time()
        text = pathlib.Path(f"/proc/{pid}/status").read_text()
        end_unix = time.time()
        rss = int(
            next(s for s in text.splitlines() if s.startswith("VmRSS:")).split()[1]
        )
        samples.append(
            {
                "time": time.monotonic(),
                "start_unix": start_unix,
                "end_unix": end_unix,
                "rss_kib": rss,
            }
        )
        stop.wait(0.1)


def writer_peak_rss(status, samples, start, end):
    assert math.isfinite(start) and math.isfinite(end) and 0 < start <= end
    hwm = int(next(s for s in status.splitlines() if s.startswith("VmHWM:")).split()[1])
    assert hwm >= 0
    inside = []
    for sample in samples:
        assert sample["rss_kib"] >= 0
        lo, hi = sample["start_unix"], sample["end_unix"]
        assert math.isfinite(lo) and math.isfinite(hi) and lo <= hi
        if start <= lo <= hi <= end:
            inside.append(sample["rss_kib"])
    sampled = max(inside) if inside else None
    return {
        "peak_rss_kib": max(hwm, sampled or 0),
        "reset_hwm_outer_window_kib": hwm,
        "sampled_writer_interval_peak_kib": sampled,
        "writer_interval_sample_count": len(inside),
        "write_start_unix": start,
        "write_end_unix": end,
        "hwm_scope": "reset before client startup; observed after client raw-output finalization",
    }


def reset_hwm(pid, directory):
    before = pathlib.Path(f"/proc/{pid}/status").read_text()
    pathlib.Path(f"/proc/{pid}/clear_refs").write_text("5\n")
    after = pathlib.Path(f"/proc/{pid}/status").read_text()
    (directory / "hwm-before-reset.txt").write_text(before)
    (directory / "hwm-after-reset.txt").write_text(after)


def probe_hwm(directory):
    # Prove reset support on an owned disposable child, including a peak above its
    # current RSS. A server whose startup peak equals RSS would not prove this.
    source = (
        'import sys; x=bytearray(b"x"*(32*1024*1024)); del x; '
        'print("ready",flush=True); sys.stdin.readline()'
    )
    child = subprocess.Popen(
        [sys.executable, "-c", source],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
    )
    try:
        assert child.stdout.readline().strip() == "ready"
        reset_hwm(child.pid, directory)
        before = (directory / "hwm-before-reset.txt").read_text()
        after = (directory / "hwm-after-reset.txt").read_text()
        old_peak = int(
            next(s for s in before.splitlines() if s.startswith("VmHWM:")).split()[1]
        )
        peak = int(
            next(s for s in after.splitlines() if s.startswith("VmHWM:")).split()[1]
        )
        current = int(
            next(s for s in after.splitlines() if s.startswith("VmRSS:")).split()[1]
        )
        assert old_peak - peak > 16384 and peak >= current, (
            "kernel did not reset peak RSS"
        )
        save(
            directory / "hwm-reset-probe.json",
            {
                "before_kib": old_peak,
                "after_kib": peak,
                "rss_kib": current,
                "passed": True,
            },
        )
    finally:
        child.stdin.close()
        child.wait(timeout=10)
        child.stdout.close()


def record_environment(directory):
    for name, command in (
        ("cpu.json", ["lscpu", "-J"]),
        ("cpu-topology.txt", ["lscpu", "-e=CPU,CORE,SOCKET,ONLINE"]),
        ("filesystem.json", ["findmnt", "-J", "-T", str(directory)]),
        (
            "devices.json",
            ["lsblk", "-J", "-o", "NAME,TYPE,FSTYPE,ROTA,MODEL,MOUNTPOINTS"],
        ),
    ):
        (directory / name).write_bytes(subprocess.check_output(command))
    (directory / "processes.txt").write_bytes(
        subprocess.check_output(["ps", "-eo", "pid,ppid,comm,pcpu,pmem"])
    )
    (directory / "meminfo.txt").write_text(pathlib.Path("/proc/meminfo").read_text())
    idle_before = pathlib.Path("/proc/diskstats").read_text()
    time.sleep(2)
    save(
        directory / "idle-diskstats.json",
        {
            "seconds": 2,
            "before": idle_before,
            "after": pathlib.Path("/proc/diskstats").read_text(),
        },
    )


def geometry_line(person):
    # All mutable/base geometries are outside the immutable sentinel window.
    return (
        f"<http://example.org/person/{person}> <{GEO}asWKT> "
        f'"POINT({100 + person % 50} {40 + person % 30})"^^<{GEO}wktLiteral> .\n'
    )


def generate(root, people, index):
    base = root / "base.nt"
    with base.open("wb") as out:
        subprocess.run(
            [
                sys.executable,
                str(pathlib.Path(__file__).with_name("gen-data.py")),
                str(people),
            ],
            stdout=out,
            check=True,
        )
    data = root / "data.nt"
    with base.open() as src, data.open("w") as out:
        for line in src:
            if index == "geo" and f"<{FOAF_NAME.removesuffix('name')}age>" in line:
                person = int(line.split("/person/", 1)[1].split(">", 1)[0])
                line = geometry_line(person)
            out.write(line)
        for i in range(SENTINELS):
            if index == "geo":
                out.write(
                    f'<urn:item86:sentinel:{i}> <{GEO}asWKT> "POINT(0 0)"^^<{GEO}wktLiteral> .\n'
                )
            else:
                out.write(
                    f'<urn:item86:sentinel:{i}> <{FOAF_NAME}> "fixedsentinel {i}" .\n'
                )
    with data.open() as rows:
        return sum(1 for _ in rows)


class Server:
    def __init__(self, args, store, directory, grouped, embedding=True):
        self.args, self.store, self.directory = args, store, directory
        self.closed = False
        self.unit = "sparkles-item86-" + uuid.uuid4().hex
        self.log = (directory / "server.log").open("wb")
        command = [
            "systemd-run",
            "--user",
            "--quiet",
            "--wait",
            "--pipe",
            "--service-type=exec",
            "--collect",
            f"--unit={self.unit}",
            "-p",
            "MemoryMax=12G",
            "-p",
            "MemorySwapMax=0",
            "-p",
            "TimeoutStopSec=30s",
            # a user service does not inherit this environment; pass a log filter on
            *(
                ["--setenv=RUST_LOG=" + os.environ["RUST_LOG"]]
                if os.environ.get("RUST_LOG")
                else []
            ),
            *(["--setenv=SPARKLES_GROUP_COMMIT=off"] if not grouped else []),
            "taskset",
            "-c",
            args.server_cpus,
            getattr(args, "server_binary", None) or args.binary,
            "--result-cache-mb",
            "0",
        ]
        command += [
            "serve",
            "--host",
            "127.0.0.1",
            "--data",
            str(directory / "srv"),
            "--loc",
            f"bench={store}",
            "--port",
            str(args.port),
            "--no-access-log",
            "--outbound-allow",
            "127.0.0.1/32",
            "--timeout",
            "600",
        ]
        if not embedding:
            command.append("--no-embedding")
        save(directory / "server-command.json", {"unit": self.unit, "command": command})
        self.process = subprocess.Popen(
            command, stdout=self.log, stderr=subprocess.STDOUT
        )
        self.pid = None
        try:
            deadline = time.monotonic() + 120
            while time.monotonic() < deadline:
                if self.process.poll() is not None:
                    raise RuntimeError(
                        "server exited; see " + str(directory / "server.log")
                    )
                try:
                    get_json(args.port, "/$/stats/bench")
                    break
                except (OSError, AssertionError, ValueError):
                    time.sleep(0.1)
            else:
                raise TimeoutError("server startup")
            properties = subprocess.check_output(
                [
                    "systemctl",
                    "--user",
                    "show",
                    self.unit,
                    "-p",
                    "MainPID",
                    "-p",
                    "MemoryMax",
                    "-p",
                    "MemorySwapMax",
                ],
                text=True,
                timeout=10,
            )
            (directory / "scope.txt").write_text(properties)
            props = dict(s.split("=", 1) for s in properties.splitlines())
            assert (
                int(props["MemoryMax"]) == 12 * 1024**3
                and props["MemorySwapMax"] == "0"
            )
            self.pid = int(props["MainPID"])
            assert self.pid > 0
            assert set(os.sched_getaffinity(self.pid)) == cpu_set(args.server_cpus)
            save(
                directory / "server-affinity.json",
                {"pid": self.pid, "cpus": sorted(os.sched_getaffinity(self.pid))},
            )
        except BaseException:
            self.close()
            raise

    def close(self):
        if self.closed:
            return
        forced = False
        try:
            try:
                result = subprocess.run(
                    ["systemctl", "--user", "stop", self.unit],
                    check=False,
                    capture_output=True,
                    timeout=40,
                )
                assert result.returncode == 0, result.stderr
            except (subprocess.TimeoutExpired, AssertionError):
                forced = True
                subprocess.run(
                    [
                        "systemctl",
                        "--user",
                        "kill",
                        "--kill-whom=all",
                        "--signal=KILL",
                        self.unit,
                    ],
                    check=False,
                    capture_output=True,
                    timeout=10,
                )
            stop_owned(self.process)
        finally:
            self.closed = True
            self.log.close()
            save(
                self.directory / "cleanup.json",
                {
                    "unit": self.unit,
                    "forced": forced,
                    "returncode": self.process.poll(),
                },
            )
        assert not forced, "server required forced cleanup; run is not accepted"


def caught_up(args):
    deadline = time.monotonic() + 600
    while time.monotonic() < deadline:
        status = get_json(args.port, "/$/vector/bench/docs")
        e = status["embedding"]
        if e["state"] == "idle" and e["appliedSeq"] == e["headSeq"]:
            return status
        if e["state"] in ("failed", "refused", "auth"):
            raise RuntimeError(str(status))
        time.sleep(0.2)
    raise TimeoutError("embedding worker catch-up")


def canonical_embedding_ready(args, directory, expected, *, embedding=True):
    """Require a persisted, complete seed graph, not merely an idle provider."""
    assert expected > 0
    deadline = time.monotonic() + 600
    observations = []
    while time.monotonic() < deadline:
        status = get_json(args.port, "/$/vector/bench/docs")
        observations.append({"time_unix": time.time(), "status": status})
        save(directory / "canonical-embedding-readiness.json", observations)
        overlay = status["overlay"]
        assert all(
            overlay[key] == 0 for key in ("inserts", "deletes", "indexed", "pending")
        ), "seed overlay must be empty"
        assert not overlay["overBudget"], "seed graph exceeded its budget"
        assert all(
            status["skipped"][key] == 0
            for key in ("malformed", "wrongDimension", "zeroNorm")
        ), "seed vectors were skipped"
        assert status["state"] in ("building", "ready"), status
        if status["state"] == "ready":
            files = status.get("files")
            assert isinstance(files, dict) and files.get("opened") is True, (
                "seed graph must reopen its persisted files"
            )
            assert files["bytes"] > 0 and status["memory"]["residency"] == "mmap", (
                "seed graph must have nonempty mapped files"
            )
            assert status["rows"] == expected, "seed vector base count"
            assert status["hnsw"]["nodes"] == expected, "seed graph count"
            provider = status["embedding"]
            assert provider["state"] == ("idle" if embedding else "disabled"), status
            if embedding:
                assert provider["appliedSeq"] == provider["headSeq"], status
                assert provider["backlog"] == 0, status
            return status
        time.sleep(0.2)
    raise TimeoutError("canonical embedding seed graph readiness")


def run_preparation_command(args, command, directory, timeout=600):
    """Bound offline seed maintenance with the same owned host resource limits."""
    directory.mkdir()
    unit = "sparkles-item86-" + uuid.uuid4().hex
    scoped = [
        "systemd-run",
        "--user",
        "--quiet",
        "--wait",
        "--pipe",
        "--service-type=exec",
        "--collect",
        f"--unit={unit}",
        "-p",
        "MemoryMax=12G",
        "-p",
        "MemorySwapMax=0",
        "-p",
        "TimeoutStopSec=30s",
        "-p",
        f"RuntimeMaxSec={timeout}s",
        "taskset",
        "-c",
        args.server_cpus,
        *command,
    ]
    save(directory / "command.json", {"unit": unit, "command": scoped})
    started = time.monotonic()
    samples = []
    forced = False
    with (directory / "command.log").open("wb") as out:
        process = subprocess.Popen(scoped, stdout=out, stderr=subprocess.STDOUT)
        try:
            while process.poll() is None:
                properties = subprocess.run(
                    [
                        "systemctl",
                        "--user",
                        "show",
                        unit,
                        "-p",
                        "MemoryPeak",
                        "-p",
                        "MemoryMax",
                        "-p",
                        "MemorySwapMax",
                        "-p",
                        "MainPID",
                    ],
                    capture_output=True,
                    text=True,
                    check=False,
                    timeout=10,
                )
                fields = dict(
                    line.split("=", 1)
                    for line in properties.stdout.splitlines()
                    if "=" in line
                )
                if fields.get("MemoryMax", "").isdigit():
                    assert int(fields["MemoryMax"]) == 12 * 1024**3
                    assert fields["MemorySwapMax"] == "0"
                    samples.append(
                        {"elapsed_seconds": time.monotonic() - started, **fields}
                    )
                    if (
                        fields.get("MainPID", "").isdigit()
                        and int(fields["MainPID"]) > 0
                    ):
                        try:
                            pid = int(fields["MainPID"])
                            # Do not inspect taskset before it applies affinity and execs.
                            if os.readlink(f"/proc/{pid}/exe") == os.path.realpath(
                                command[0]
                            ):
                                assert set(os.sched_getaffinity(pid)) == cpu_set(
                                    args.server_cpus
                                )
                        except (FileNotFoundError, ProcessLookupError):
                            pass  # A short preparation command may exit between reads.
                if time.monotonic() - started > timeout + 15:
                    raise TimeoutError("offline seed preparation command")
                time.sleep(0.1)
            assert process.returncode == 0, "offline seed preparation command failed"
        finally:
            try:
                subprocess.run(
                    ["systemctl", "--user", "stop", unit],
                    capture_output=True,
                    check=False,
                    timeout=40,
                )
                # A successfully collected unit may already be absent.
                active = subprocess.run(
                    ["systemctl", "--user", "is-active", unit],
                    capture_output=True,
                    check=False,
                    timeout=10,
                )
                assert active.returncode in (3, 4), (
                    "offline preparation service remains active"
                )
            except (subprocess.TimeoutExpired, AssertionError):
                forced = True
                subprocess.run(
                    [
                        "systemctl",
                        "--user",
                        "kill",
                        "--kill-whom=all",
                        "--signal=KILL",
                        unit,
                    ],
                    capture_output=True,
                    check=False,
                    timeout=10,
                )
            finally:
                try:
                    stop_owned(process)
                finally:
                    inactive = False
                    try:
                        final = subprocess.run(
                            ["systemctl", "--user", "is-active", unit],
                            capture_output=True,
                            check=False,
                            timeout=10,
                        )
                        inactive = final.returncode in (3, 4)
                    finally:
                        save(
                            directory / "cleanup.json",
                            {
                                "unit": unit,
                                "forced": forced,
                                "returncode": process.returncode,
                                "inactive": inactive,
                            },
                        )
                        save(
                            directory / "resources.json",
                            {
                                "elapsed_seconds": time.monotonic() - started,
                                "samples": samples,
                                "observed_peak_bytes": max(
                                    (
                                        int(s["MemoryPeak"])
                                        for s in samples
                                        if s.get("MemoryPeak", "").isdigit()
                                    ),
                                    default=None,
                                ),
                                "scope": "periodic systemd accounting observations during offline preparation; not an exact final process peak",
                            },
                        )
    assert not forced and inactive, (
        "offline preparation required forced or incomplete cleanup"
    )


def run_command(command, path):
    with path.open("wb") as out:
        subprocess.run(command, stdout=out, stderr=subprocess.STDOUT, check=True)


def unique_triples(directory):
    # gen-data.py can repeat a knows edge. A line count is not an RDF-set oracle.
    unique = directory / "unique.nt"
    try:
        canonical = re.compile(
            r'<[^<>\s]+> <[^<>\s]+> (?:<[^<>\s]+>|"(?:[^"\\\r\n]|\\["\\])*"(?:@[a-z]+|\^\^<[^<>\s]+>)?) \.\n'
        )
        with (directory / "data.nt").open(encoding="utf-8") as source:
            assert all(canonical.fullmatch(line) for line in source), (
                "fixture must be canonical one-statement N-Triples without comments"
            )
        subprocess.run(
            [
                "sort",
                "-u",
                "-S",
                "256M",
                "-T",
                str(directory),
                "-o",
                str(unique),
                str(directory / "data.nt"),
            ],
            env=os.environ | {"LC_ALL": "C"},
            check=True,
            timeout=600,
        )
        with unique.open("rb") as triples:
            return sum(1 for _ in triples)
    finally:
        unique.unlink(missing_ok=True)


def flush_owned_tree(root):
    """Finish bulk preparation/evidence writeback before the next timed process."""
    start = time.monotonic()
    if not stat.S_ISDIR(root.lstat().st_mode):
        raise ValueError("flush root must be an owned directory")
    files, directories, size = 0, 0, 0

    def walk_error(error):
        raise error

    for current, children, names in os.walk(
        root, topdown=False, followlinks=False, onerror=walk_error
    ):
        directory = pathlib.Path(current)
        for name in children:
            if not stat.S_ISDIR((directory / name).lstat().st_mode):
                raise ValueError("flush refuses a symlink or special directory")
        for name in sorted(names):
            fd = os.open(directory / name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
            try:
                info = os.fstat(fd)
                if not stat.S_ISREG(info.st_mode):
                    raise ValueError("flush refuses a symlink or special file")
                os.fsync(fd)
                size += info.st_size
                files += 1
            finally:
                os.close(fd)
        fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            os.fsync(fd)
            directories += 1
        finally:
            os.close(fd)
    return {
        "root": str(root),
        "files": files,
        "directories": directories,
        "bytes": size,
        "elapsed_seconds": time.monotonic() - start,
    }


def prepare(args, root, index, people):
    seed = root / "seed"
    if seed.exists():
        raise FileExistsError(seed)
    lines = generate(root, people, index)
    triples = unique_triples(root)
    run_command(
        [args.binary, "load", "--create", "--loc", str(seed), str(root / "data.nt")],
        root / "load.log",
    )
    if index in ("text", "geo"):
        command = [args.binary, index + "-index", "--loc", str(seed)]
    else:
        command = [
            args.binary,
            "vector",
            "create",
            "--loc",
            str(seed),
            "--name",
            "docs",
            "--predicate",
            "urn:item86:embedding",
            "--dim",
            "8",
            "--embed-model",
            "item86-deterministic",
            "--embed-from",
            FOAF_NAME,
            "--embed-url",
            f"http://127.0.0.1:{args.provider_port}/v1/embeddings",
        ]
    run_command(command, root / "index.log")
    bootstrap = root / "bootstrap"
    bootstrap.mkdir()
    server = Server(args, seed, bootstrap, True)
    try:
        # This first bootstrap deliberately creates all derived seed vectors. Its
        # live graph/overlay is canonicalized offline after the clean stop.
        ready = (
            caught_up(args)
            if index == "embed"
            else indexed_ready(args, index, bootstrap)
        )
        assert source_count(args.port) == triples
        if index == "embed":
            save(bootstrap / "embedding.json", ready)
            derived = embedding_count(args.port)
            assert derived == query(
                args.port, f"SELECT (COUNT(*) AS ?n) WHERE {{?s <{FOAF_NAME}> ?o}}"
            )
        else:
            text = TEXT_QUERY if index == "text" else GEO_QUERY
            assert query(args.port, text) == SENTINELS
            (root / "reader.rq").write_text(text + "\n")
            shutil.copyfile(bootstrap / "reader-plan.json", root / "reader-plan.json")
    finally:
        server.close()
    if index == "embed":
        run_preparation_command(
            args,
            [args.binary, "compact", "--loc", str(seed), "--partial", "off"],
            root / "compact-seed",
        )
        run_preparation_command(
            args,
            [args.binary, "vector", "rebuild", "--loc", str(seed), "--name", "docs"],
            root / "rebuild-seed",
        )
        validation = root / "canonical-seed"
        validation.mkdir()
        server = Server(args, seed, validation, True, embedding=False)
        try:
            assert source_count(args.port) == triples
            assert embedding_count(args.port) == derived
            canonical_embedding_ready(args, validation, derived, embedding=False)
        finally:
            server.close()
    save(
        root / "data.json",
        {
            "people": people,
            "index": index,
            "triples": triples,
            "input_lines": lines,
            "sha256": digest(root / "data.nt"),
        },
    )
    save(root / "preparation-sync.json", flush_owned_tree(root))
    return triples


def measure(
    args,
    cell,
    index,
    scenario,
    grouped,
    triples,
    run_id,
    write_rate,
    *,
    calibration=False,
):
    assert not calibration or scenario == "mixed"
    assert scenario != "mixed" or write_rate > 0 or calibration, (
        "only calibration may run unpaced mixed writers"
    )
    directory = cell / run_id
    directory.mkdir()
    try:
        return _measure(
            args,
            cell,
            index,
            scenario,
            grouped,
            triples,
            run_id,
            write_rate,
            calibration=calibration,
        )
    except BaseException as error:
        if directory.exists():
            save(
                directory / "failure.json",
                {"type": type(error).__name__, "error": str(error)},
            )
        raise
    finally:
        # Startup can fail before _measure reaches its service/reader cleanup block.
        if (directory / "store").exists():
            shutil.rmtree(directory / "store")
        try:
            save(directory / "evidence-sync.json", flush_owned_tree(directory))
        except BaseException as error:
            failure = {
                "type": type(error).__name__,
                "error": str(error),
                "phase": "evidence flush",
            }
            save(directory / "evidence-sync-failure.json", failure)
            if not (directory / "failure.json").exists():
                save(directory / "failure.json", failure)
            raise


def _measure(
    args,
    cell,
    index,
    scenario,
    grouped,
    triples,
    run_id,
    write_rate,
    *,
    calibration=False,
):
    directory = cell / run_id
    store = directory / "store"
    shutil.copytree(cell / "seed", store)
    save(directory / "clone-sync.json", flush_owned_tree(store))
    writes = getattr(args, "drive_probe", 0)
    probe = drive_probe(directory, writes) if writes else None
    server = Server(args, store, directory, grouped)
    stop = threading.Event()
    samples, errors, futures, memory = [], [], [], []
    pool = concurrent.futures.ThreadPoolExecutor(max_workers=3)
    namespace = "item86_" + uuid.uuid4().hex
    operation = (
        "geo"
        if index == "geo" and scenario != "serial-iri" and scenario != "serial-delete"
        else scenario.removeprefix("serial-")
    )
    if operation in ("writers", "mixed"):
        operation = "literal"
    changes = (
        args.serial_changes if scenario.startswith("serial-") else args.writer_changes
    )
    command = [
        "taskset",
        "-c",
        args.client_cpus,
        args.write_bench,
        "--addr",
        f"127.0.0.1:{args.port}",
        "--ds",
        "bench",
        "--run",
        namespace,
        "--people",
        str(args.current_people),
        "--changes",
        str(changes),
        "--op",
        operation,
        "--literal-predicate",
        FOAF_NAME,
        "--samples",
        str(directory / "writer-samples.tsv"),
        "--request-timings",
        str(directory / "request-timings.tsv"),
        "--receipts",
        str(directory / "receipts.json"),
    ]
    if index == "embed":
        command += ["--allow-receipt-gaps"]
    if getattr(args, "message", None):
        command += ["--message", args.message]
    command += (
        ["serial", "--warmup", str(args.warmup)]
        if scenario.startswith("serial-")
        else ["writers", "--clients", "4"]
    )
    if scenario == "mixed":
        command += ["--write-rate", str(write_rate)]
    try:
        before_embedding = indexed_ready(args, index, directory)
        before_head = get_json(args.port, "/$/commits/bench/head")["commit"]["seq"]
        before_derived = embedding_count(args.port) if index == "embed" else 0
        baseline = directory / "before"
        baseline.mkdir()
        before_counters = metrics(args.port, baseline)
        assert get_json(args.port, "/$/stats/bench")["groupCommit"] == grouped
        provider_before = get_json(args.provider_port, "/")
        reset_hwm(server.pid, directory)
        if scenario == "mixed":
            text = TEXT_QUERY if index == "text" else GEO_QUERY
            for _ in range(2):
                futures.append(
                    pool.submit(
                        read_samples, args.port, text, SENTINELS, stop, samples, errors
                    )
                )
        futures.append(pool.submit(memory_samples, server.pid, stop, memory))
        (directory / "disk-before.txt").write_text(
            pathlib.Path("/proc/diskstats").read_text()
        )
        start = time.monotonic()
        client_output = run_client(command, directory)
        end = time.monotonic()
        interval_status = pathlib.Path(f"/proc/{server.pid}/status").read_text()
        provider_after = get_json(args.provider_port, "/")
        stop.set()
        for future in futures:
            future.result()
        pool.shutdown(wait=True)
        assert not errors, errors
        result = json.loads(client_output)
        result["calibration"] = calibration
        assert (
            result["changes"] == changes
            and result["errors"] == 0
            and result["missing_receipts"] == 0
        )
        assert (result["receipts_contiguous"] or index == "embed") and result[
            "receipts_distinct"
        ]
        if scenario == "mixed":
            assert result["write_rate"] == write_rate
            # Numerical load failures remain failed gates, but must not prevent
            # receipt, index-publication and cold-recovery evidence collection.
            result["mixed_load_checks"] = (
                mixed_load_checks(result) if write_rate else None
            )
            save(directory / "mixed-load-checks.json", result["mixed_load_checks"])
        overlap = window_samples(
            samples, result["write_start_unix"], result["write_end_unix"], "start_unix"
        )
        save(directory / "reader-samples.json", samples)
        save(directory / "memory-samples.json", memory)
        if scenario == "mixed":
            assert len(overlap) >= 100, (
                "fewer than 100 reader observations during writes"
            )
            result["readers"] = {
                "n": len(overlap),
                "p50_ms": percentile([s["ms"] for s in overlap], 0.5),
                "p99_ms": percentile([s["ms"] for s in overlap], 0.99),
            }
        (directory / "disk-after.txt").write_text(
            pathlib.Path("/proc/diskstats").read_text()
        )
        status = interval_status
        (directory / "proc-status.txt").write_text(status)
        peak = writer_peak_rss(
            status, memory, result["write_start_unix"], result["write_end_unix"]
        )
        save(directory / "rss-peak.json", peak)
        result["peak_rss_kib"] = peak["peak_rss_kib"]
        result["rss_peak_components"] = peak
        after_embedding = caught_up(args) if index == "embed" else None
        history = read_history(args.port, before_head)
        receipts = json.loads((directory / "receipts.json").read_text())
        internal = verify_receipts(receipts, history, index == "embed")
        save(directory / "live-history.json", history)
        counters = metrics(args.port, directory)
        delta = {
            key: value - before_counters.get(key, 0) for key, value in counters.items()
        }
        assert delta.get("sparkles_group_commit_failures_total", 0) == 0
        for key, value in delta.items():
            if key.startswith("fallback/"):
                assert (
                    key == "fallback/kind"
                    and index == "embed"
                    and grouped
                    and value == internal
                ), "unexpected fallback"
        assert delta.get("sparkles_group_commit_fallbacks_total", 0) == (
            internal if grouped and index == "embed" else 0
        )
        admitted = delta.get("sparkles_group_commit_size_sum", 0)
        if not grouped:
            assert admitted == 0, "ordinary run admitted grouped commits"
        elif scenario == "writers" or (calibration and not write_rate):
            assert admitted > 0, "four-writer run admitted no grouped commits"
        result["grouped_admissions"] = admitted
        result["internal_embed_commits"] = internal
        syncs = delta.get("sparkles_commit_sync_seconds_count", 0)
        result["sync_mean_ms"] = (
            delta.get("sparkles_commit_sync_seconds_sum", 0) * 1000 / syncs
            if syncs
            else None
        )
        result["drive_probe"] = probe
        # The exact generated subject namespace gives an independent data oracle.
        expected = changes + (args.warmup if scenario.startswith("serial-") else 0)
        if scenario == "serial-delete":
            expected = 0
        check = (
            "SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o . "
            f'FILTER(STRSTARTS(STR(?s), "urn:wb:{namespace}:")) }}'
        )
        if operation in ("iri", "delete"):
            check = (
                f"SELECT (COUNT(*) AS ?n) WHERE {{ ?s <urn:wb:link:{namespace}> ?o }}"
            )
        elif index == "embed":
            check = (
                f"SELECT (COUNT(*) AS ?n) WHERE {{ ?s <{FOAF_NAME}> ?o . "
                f'FILTER(STRSTARTS(STR(?s), "urn:wb:{namespace}:")) }}'
            )
        assert query(args.port, check) == expected
        assert source_count(args.port) == triples + expected
        derived = embedding_count(args.port) if index == "embed" else 0
        assert derived == before_derived + (
            expected if index == "embed" and operation == "literal" else 0
        )
        assert (
            query(args.port, "SELECT (COUNT(*) AS ?n) WHERE {?s ?p ?o}")
            == triples + expected + derived
        )
        result["write_namespace_count"] = expected
        index_check = None
        if index == "text" and operation == "literal":
            index_check = (
                "PREFIX text:<http://jena.apache.org/text#> "
                f'SELECT (COUNT(*) AS ?n) WHERE {{ ?s text:query ("value" {expected + 1}) }}'
            )
        elif index == "geo" and operation == "geo":
            index_check = (
                "PREFIX geo:<http://www.opengis.net/ont/geosparql#> "
                "PREFIX geof:<http://www.opengis.net/def/function/geosparql/> "
                "SELECT (COUNT(*) AS ?n) WHERE { ?s geo:asWKT ?w . "
                'FILTER(geof:sfWithin(?w, "POLYGON((90 30,160 30,160 80,90 80,90 30))"^^geo:wktLiteral)) '
                f'FILTER(STRSTARTS(STR(?s), "urn:wb:{namespace}:")) }}'
            )
        if index_check:
            (directory / "publication.rq").write_text(index_check + "\n")
            assert query(args.port, index_check) == expected
        publication_probe = publication_index_probe(
            index, operation, namespace, expected
        )
        verify_index_publication(args.port, publication_probe, directory)
        if index == "embed":
            save(directory / "embedding-before.json", before_embedding)
            save(directory / "embedding-after.json", after_embedding)
            if operation == "literal":
                assert (
                    after_embedding["embedding"]["embedded"]
                    > before_embedding["embedding"]["embedded"]
                )
                batches = get_json(
                    args.provider_port, f"/batches?after={provider_before['requests']}"
                )
                save(directory / "provider-batches.json", batches)
                assert any(
                    result["write_start_unix"]
                    <= b["start_unix"]
                    <= result["write_end_unix"]
                    and b["inputs"] > 0
                    for b in batches
                ), "worker made no provider progress during the actual write interval"
            save(
                directory / "provider-window.json",
                {"before": provider_before, "after": provider_after},
            )
        server.close()
        reopen = directory / "reopen"
        reopen.mkdir()
        server = Server(args, store, reopen, grouped, embedding=index != "embed")
        if index != "embed":
            indexed_ready(args, index, reopen)
        assert query(args.port, check) == expected
        assert source_count(args.port) == triples + expected
        if index == "embed":
            assert embedding_count(args.port) == derived
        recovered_history = read_history(args.port, before_head)
        verify_recovered_history(history, recovered_history)
        verify_receipts(receipts, recovered_history, index == "embed")
        save(reopen / "history.json", recovered_history)
        if index_check:
            assert query(args.port, index_check) == expected
        verify_index_publication(args.port, publication_probe, reopen)
        if index in ("text", "geo"):
            assert (
                query(args.port, TEXT_QUERY if index == "text" else GEO_QUERY)
                == SENTINELS
            )
        result.update(
            {
                "grouped": grouped,
                "scenario": scenario,
                "index": index,
                "people": args.current_people,
                "elapsed": end - start,
                "namespace": namespace,
                "reopen": "passed",
            }
        )
        save(directory / "result.json", result)
        return result
    except BaseException as error:
        save(
            directory / "failure.json",
            {"type": type(error).__name__, "error": str(error)},
        )
        raise
    finally:
        stop.set()
        pool.shutdown(wait=True)
        save(directory / "reader-samples.json", samples)
        save(directory / "reader-errors.json", errors)
        save(directory / "memory-samples.json", memory)
        server.close()
        # Only this invocation's fresh cloned store is removed; raw receipts stay.
        shutil.rmtree(store)


def slow_state_capacity(tps, sync_mean_ms, slow_sync_ms):
    """Transactions/s of an ordinary writer whose commits take `slow_sync_ms` to sync.

    Ordinary commits are synchronized one after the other, so a process's time per
    commit is its mean synchronization time plus the rest of the commit. Replacing the
    measured mean by the drive's slow-state synchronization time gives the rate the
    same process sustains while the drive stays in that state. A process measured in the
    slow state keeps its own rate.
    """
    assert tps > 0 and sync_mean_ms >= 0 and slow_sync_ms >= 0
    per_commit = 1000.0 / tps
    return 1000.0 / (per_commit - sync_mean_ms + max(sync_mean_ms, slow_sync_ms))


def drive_probe(directory, writes):
    """Time `writes` 4 KiB write-through writes and as many writes with fdatasync.

    The drive's flush time moves between a fast and a slow state that lasts for
    minutes, so each process records the state it started in. The probe file lies in
    the process's directory on the store's device and is removed afterwards.
    """
    import mmap

    path = directory / "drive-probe.bin"
    block = mmap.mmap(-1, 4096)
    block.write(b"p" * 4096)
    fd = os.open(path, os.O_RDWR | os.O_CREAT | os.O_TRUNC, 0o600)
    try:
        for i in range(writes):
            os.pwrite(fd, block, i * 4096)
        os.fsync(fd)
        buffered = []
        for i in range(writes):
            t = time.perf_counter()
            os.pwrite(fd, block, i * 4096)
            os.fdatasync(fd)
            buffered.append((time.perf_counter() - t) * 1000)
    finally:
        os.close(fd)
    fd = os.open(path, os.O_RDWR | os.O_DIRECT | os.O_DSYNC)
    try:
        direct = []
        for i in range(writes):
            t = time.perf_counter()
            os.pwrite(fd, block, i * 4096)
            direct.append((time.perf_counter() - t) * 1000)
    finally:
        os.close(fd)
        path.unlink()
    result = {
        "writes": writes,
        "direct_p50_ms": statistics.median(direct),
        "fdatasync_p50_ms": statistics.median(buffered),
    }
    save(directory / "drive-probe.json", result)
    return result


def variant_order(args):
    """ABBA order of one block: ordinary and grouped commits of one build, or with
    --compare-binary the grouped path of two builds."""
    binary = getattr(args, "binary", None)
    if getattr(args, "compare_binary", None):
        a, b = ("A", binary, True), ("B", args.compare_binary, True)
    else:
        a, b = ("ordinary", binary, False), ("grouped", binary, True)
    return (a, b, b, a)


def validation_variants(args):
    """The two alternatives that a paced calibration validates, A and B of the order."""
    return variant_order(args)[:2]


def comparison_load_checks(results):
    """Load-quality verdict of an A/B of two builds, which judges no gate but must not
    accept a mixed process that missed its offered rate or its schedule."""
    rows = [r for r in results if r["scenario"] == "mixed"]
    failed = [
        {
            "namespace": r.get("namespace"),
            "block": r.get("block"),
            "variant": r.get("variant"),
            **{
                name: check
                for name, check in r["mixed_load_checks"].items()
                if not check["passed"]
            },
        }
        for r in rows
        if not all(check["passed"] for check in r["mixed_load_checks"].values())
    ]
    return {"mixed_processes": len(rows), "failed": failed, "passed": not failed}


def run_campaign(args, root):
    """Run every block of the matrix under ``root`` and judge it. Exits with status 3,
    after saving all evidence, when a gate or a load-quality check fails."""
    results = []
    order = variant_order(args)
    for people in args.people:
        args.current_people = people
        for index in args.indexes:
            cell = root / f"{index}-{people}"
            cell.mkdir()
            triples = prepare(args, cell, index, people)
            write_rate = args.write_rate
            if "mixed" in args.scenarios and index != "embed":
                write_rate = calibrate_mixed(args, cell, index, triples, write_rate)
            for block in range(args.blocks):
                for scenario in args.scenarios:
                    if index == "embed" and scenario == "mixed":
                        continue
                    for pos, (variant, binary, grouped) in enumerate(order):
                        args.server_binary = binary
                        result = measure(
                            args,
                            cell,
                            index,
                            scenario,
                            grouped,
                            triples,
                            f"b{block}-{scenario}-{pos}",
                            write_rate,
                        )
                        result["block"] = block
                        result["variant"] = variant
                        result["binary"] = binary
                        results.append(result)
                        save(root / "results.json", results)
                        if pos == 3 and not args.compare_binary:
                            save(root / "gate-summary.json", summarize(results))
                        print(json.dumps(result), flush=True)
    if args.compare_binary:
        # an A/B of two builds on the grouped path judges no gate, but its loads must
        # have held their schedule
        checks = comparison_load_checks(results)
        save(root / "load-checks.json", checks)
        save(
            root / "completed.json",
            {
                "finished_unix": time.time(),
                "processes": len(results),
                "load_checks_passed": checks["passed"],
            },
        )
        if not checks["passed"]:
            raise SystemExit(3)
        return results
    summary = summarize(results)
    save(root / "gate-summary.json", summary)
    save(
        root / "completed.json",
        {
            "finished_unix": time.time(),
            "processes": len(results),
            "gates_passed": summary["passed"],
            "full_protocol": full_protocol(args),
        },
    )
    if not summary["passed"]:
        raise SystemExit(3)
    return results


def calibrate_mixed(args, cell, index, triples, requested_rate):
    """Discover and validate one aggregate rate with the actual indexed readers."""
    assert index in ("text", "geo")
    receipt = {
        "requested_rate": requested_rate,
        "unpaced": [],
        "validation": [],
        "common_rate": requested_rate or None,
        "rate_fraction": args.rate_fraction,
        "achieved_rate_validated": False,
    }
    path = cell / "rate-calibration.json"
    save(path, receipt)
    rate = requested_rate
    if not rate:
        args.server_binary = getattr(args, "binary", None)
        for position, grouped in enumerate((False, True, True, False)):
            row = measure(
                args,
                cell,
                index,
                "mixed",
                grouped,
                triples,
                f"cal-unpaced-{position}",
                0,
                calibration=True,
            )
            receipt["unpaced"].append(row)
            save(path, receipt)
        slowest = min(row["tps"] for row in receipt["unpaced"])
        slow_sync = getattr(args, "slow_sync_ms", 0)
        if slow_sync:
            # The ordinary writer is the one bounded by the drive's flush time, and an
            # unpaced process can average the fast and the slow state (item 171).
            capacities = [
                slow_state_capacity(row["tps"], row["sync_mean_ms"], slow_sync)
                for row in receipt["unpaced"]
                if not row["grouped"]
            ]
            receipt["slow_sync_ms"] = slow_sync
            receipt["slow_state_capacity"] = capacities
            slowest = min([slowest, *capacities])
        rate = slowest * args.rate_fraction
        receipt["common_rate"] = rate
        save(path, receipt)
    for position, (variant, binary, grouped) in enumerate(validation_variants(args)):
        args.server_binary = binary
        row = measure(
            args,
            cell,
            index,
            "mixed",
            grouped,
            triples,
            f"cal-paced-{position}",
            rate,
            calibration=True,
        )
        row["variant"] = variant
        row["binary"] = binary
        receipt["validation"].append(row)
        save(path, receipt)
    receipt["achieved_rate_validated"] = all(
        row["mixed_load_checks"]["achieved_rate"]["passed"]
        for row in receipt["validation"]
    )
    save(path, receipt)
    assert receipt["achieved_rate_validated"], (
        "common mixed rate validation failed; preserving all calibration evidence"
    )
    return rate


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--provider", type=int, help=argparse.SUPPRESS)
    p.add_argument("--binary")
    p.add_argument(
        "--compare-binary",
        help="A/B mode: run the grouped path of --binary (A) and of this build (B) in "
        "ABBA blocks, judge no gate, and require --write-rate for mixed",
    )
    p.add_argument("--write-bench")
    p.add_argument("--out")
    p.add_argument("--source-commit")
    p.add_argument("--blocks", type=int, default=5)
    p.add_argument("--people", type=int, nargs="+", default=[100000, 1000000])
    p.add_argument(
        "--indexes",
        nargs="+",
        choices=["text", "geo", "embed"],
        default=["text", "geo", "embed"],
    )
    p.add_argument(
        "--scenarios",
        nargs="+",
        default=["serial-literal", "serial-iri", "serial-delete", "writers", "mixed"],
        choices=["serial-literal", "serial-iri", "serial-delete", "writers", "mixed"],
    )
    p.add_argument(
        "--message",
        help="the commit message of every update, which makes each commit write an "
        "annotation record",
    )
    p.add_argument("--serial-changes", type=int, default=2000)
    p.add_argument("--warmup", type=int, default=200)
    p.add_argument("--writer-changes", type=int, default=50000)
    p.add_argument(
        "--write-rate",
        type=float,
        default=0,
        help="fixed mixed rate; discover with active readers when zero; always validate both alternatives",
    )
    p.add_argument(
        "--rate-fraction",
        type=float,
        default=0.8,
        help="discovered mixed rate as a fraction of the slowest unpaced calibration process",
    )
    p.add_argument(
        "--slow-sync-ms",
        type=float,
        default=0,
        help="cap the discovered mixed rate at the ordinary writer's rate when each "
        "commit synchronization takes this long, the drive's slow state; 0 disables",
    )
    p.add_argument(
        "--drive-probe",
        type=int,
        default=64,
        help="write-through and fdatasync probe writes before each process; 0 disables",
    )
    p.add_argument("--port", type=int, default=3986)
    p.add_argument("--provider-port", type=int, default=3987)
    p.add_argument("--server-cpus", default="0-11")
    p.add_argument("--client-cpus", default="12-13")
    p.add_argument("--provider-cpus", default="14")
    p.add_argument(
        "--heavy-lock", default=str(pathlib.Path.home() / "lanes/.heavy.lock")
    )
    args = p.parse_args()
    if args.provider:
        serve_provider(args.provider)
        return
    for key in ("binary", "write_bench", "out", "source_commit"):
        assert getattr(args, key), "missing --" + key.replace("_", "-")
    assert args.blocks > 0 and min(args.people) > 0
    assert args.serial_changes > 0 and args.writer_changes > 0 and args.warmup >= 0
    assert math.isfinite(args.write_rate) and args.write_rate >= 0
    assert 0 < args.rate_fraction <= 1
    assert args.slow_sync_ms >= 0 and args.drive_probe >= 0
    server_cpus, client_cpus, provider_cpus = map(
        cpu_set, (args.server_cpus, args.client_cpus, args.provider_cpus)
    )
    assert (
        not server_cpus & client_cpus
        and not server_cpus & provider_cpus
        and not client_cpus & provider_cpus
    )
    os.sched_setaffinity(0, client_cpus)
    assert set(os.sched_getaffinity(0)) == client_cpus
    # Do not wait silently behind another lane, and do not benchmark without ownership.
    heavy_lock = open(args.heavy_lock, "a+")  # noqa: SIM115 -- Held across the full campaign and explicitly closed below.
    fcntl.flock(heavy_lock, fcntl.LOCK_EX | fcntl.LOCK_NB)

    def terminate(_signum, _frame):
        raise KeyboardInterrupt("campaign terminated")

    signal.signal(signal.SIGTERM, terminate)
    for port in (args.port, args.provider_port):
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", port))
    args.binary, args.write_bench = map(
        os.path.abspath, (args.binary, args.write_bench)
    )
    if args.compare_binary:
        args.compare_binary = os.path.abspath(args.compare_binary)
        assert "mixed" not in args.scenarios or args.write_rate, (
            "an A/B of mixed loads needs a fixed --write-rate"
        )
    root = pathlib.Path(args.out).resolve()
    root.mkdir(parents=True, exist_ok=False)
    save(
        root / "manifest.json",
        {
            "settings": vars(args),
            "binary_sha256": digest(args.binary),
            "compare_binary_sha256": digest(args.compare_binary)
            if args.compare_binary
            else None,
            "client_sha256": digest(args.write_bench),
            "harness_sha256": digest(__file__),
            "uname": os.uname()._asdict()
            if hasattr(os.uname(), "_asdict")
            else list(os.uname()),
            "started_unix": time.time(),
            "scope": "native storage; no injected sync delay",
        },
    )
    record_environment(root)
    save(root / "coordinator-affinity.json", {"cpus": sorted(os.sched_getaffinity(0))})
    probe_hwm(root)
    provider = subprocess.Popen(
        [
            "taskset",
            "-c",
            args.provider_cpus,
            sys.executable,
            os.path.abspath(__file__),
            "--provider",
            str(args.provider_port),
        ]
    )
    try:
        for _ in range(100):
            try:
                get_json(args.provider_port, "/")
                break
            except OSError:
                time.sleep(0.05)
        else:
            raise RuntimeError("provider startup")
        run_campaign(args, root)
    finally:
        try:
            stop_owned(provider)
        finally:
            heavy_lock.close()


if __name__ == "__main__":
    main()
