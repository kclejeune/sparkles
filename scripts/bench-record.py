#!/usr/bin/env python3
"""Build, check and describe the common benchmark record (docs/specs/X06 §6 and §7).

    bench-record.py manifest  --out manifest.json --suite NAME [options]
    bench-record.py finish    manifest.json
    bench-record.py build     --suite NAME --scale LABEL --results DIR --manifest FILE --out record.json
    bench-record.py validate  record.json...

`manifest` writes the run manifest at the start of a run: the commit of the scripts' checkout,
the commit of the Sparkles binary when it is known, and the binary
hash, every engine's version, binary hash and license, the version of the hyperfine that times
the run, the host, the memory limit, the CPU pinning, the data hashes and the start time. `finish` adds the end time.

`build` turns the files a harness leaves in a results directory into one record. It reads

* `<query>.json`: hyperfine's output, one result per engine (warm runs), in the JSON of
  hyperfine 1 or 2 (scripts/bench_hyperfine.py). The files
  `update-latency.json` and `throughput*.json` are read as the modes `update` and
  `throughput`, with the query name taken from the file,
* `cold.json` and `cold-runs.json`: the restarts of bench.sh's cold mode,
* `answers.json`: the answer fingerprints of bench-answers.py,
* `qmph.json` and `qmph-<variant>.json`: query mixes per hour, `{engine: {clients: {"qmph": …, …}}}` (bench-bsbm.sh),
* `load.json`, `load-details.json`, `rss.json` and `mem.json`: loads and memory,
* `inference.json`: the materialization of the LUBM and OWL2Bench suites,
* `longwrite.json`: the long write runs of bench-longwrite.sh (mode `longrun`),
* `extra.json`: optional `{"settings": {…}, "results": [ … ]}` merged into the record.

`--reuse ENGINE=PRIOR_MANIFEST` marks an engine whose results were carried over from an
earlier run instead of measured again (docs/specs/X06 section 8, rule 1). The prior run must
name the same host and, when the current manifest lists the engine, the same engine version
and binary hash, or the build stops. The record's `manifest.reused` keeps the prior run's
window, binary and scripts for that engine, and each of its results gets `"reused": true`.

Which queries count is decided by `--queries` (a list of names). Without it every `*.json` file
in the directory that is not one of the files above is taken as a query, and so is every query
name in `answers.json`, which gives a query that was only answer-checked its answer result.

`validate` checks a record against the shape below and exits with status 1 on the first
file that does not conform.

Record 3 (every field is required unless marked optional):

    record      3 for new records; versions 1 and 2 are still read, and unknown versions are refused
    suite       string, for example "bsbm-explore"
    scale       string, for example "10m"
    manifest    object (see `manifest`)
    settings    object: warmup, runs, timer, resultCache (others optional)
    results     list of
        engine       sparkles | jena | qlever | fluree | oxigraph | …
        query        string
        mode         warm | cold | update | throughput | qmph | load | answer | longrun
                     (answer: a query that was only answer-checked, with no timing;
                     longrun: a long write run, whose samples are per-minute medians and
                     whose write result carries the per-minute `series`)
        clients      integer
        durability   synced | written | memory | null
        status       ok | timeout | error | oom | answer-disagreement | wrong-answer
        samples_ms   list of numbers (optional for throughput results)
        median_ms    number or null
        p95_ms       number or null
        answer       {rows, hash, agrees} or null; agrees is true, false or null (no majority)
        qps, qmph    numbers (optional; throughput results)
    load        optional: {engine: {seconds, max_rss_kib, index_bytes}}
    memory      optional: {engine: {rss_after_mib, peak_mib, cache_mib}}
    inference   optional (LUBM, OWL2Bench): {profile: {seconds, max_rss_kib, derived_triples,
                peak_bytes, …}, jena-<reasoner>: {status, seconds, closure_triples, …}, notes}
"""

import argparse
import datetime
import hashlib
import json
import math
import os
import platform
import re
import shlex
import statistics
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import bench_hyperfine  # noqa: E402

# Version 3 distinguishes unresolved answer disagreements from failed data oracles.
# Versions 1 and 2 remain readable; older tools refuse the new version cleanly.
RECORD = 3
KNOWN_RECORDS = (1, 2, 3)
ENGINE_NAMES = {"jena-fuseki": "jena", "jena-tdb2": "jena"}
LICENSES = {
    "sparkles": "the repository's",
    "jena": "Apache-2.0",
    "qlever": "Apache-2.0",
    "oxigraph": "MIT OR Apache-2.0",
    "fluree": "BUSL-1.1",
}
# written (OS cache), synced or memory: docs/specs/X06 §5.1, from each engine's documentation
DURABILITY = {"sparkles": "synced", "jena": "synced", "oxigraph": "written", "qlever": "memory", "fluree": "synced"}
STATUSES = {"ok", "timeout", "error", "oom", "answer-disagreement", "wrong-answer"}
MODES = {"warm", "cold", "update", "throughput", "qmph", "load", "answer", "longrun"}
AUX = {"load", "load-details", "answers", "answer-validation", "sp2b-oracle", "mem", "rss", "rss-probe", "churn", "mixed",
       "cold", "cold-runs", "qmph", "extra", "manifest", "record", "update-latency", "inference", "longwrite", "restarts"}
SP2B_ORACLE_QUERIES = {"q4", "q5a", "q6", "q8", "q12b"}
CURL_TIMEOUT = 28
MAX_TIME_S = None  # the harness's request limit in seconds, set by `build --max-time`


def engine_name(n):
    return ENGINE_NAMES.get(n, n)


def now():
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def run(cmd, **kw):
    try:
        return subprocess.run(cmd, capture_output=True, text=True, timeout=20, **kw).stdout.strip()
    except (OSError, subprocess.SubprocessError):
        return ""


def percentile(xs, q):
    """Nearest-rank percentile, so that p95 of ten samples is the largest."""
    s = sorted(xs)
    return s[max(0, math.ceil(q * len(s)) - 1)]


# ------------------------------------------------------------------------- manifest
def host_info(path):
    cpu = ""
    try:
        for line in open("/proc/cpuinfo"):
            if line.startswith("model name"):
                cpu = line.split(":", 1)[1].strip()
                break
    except OSError:
        cpu = platform.processor()
    mem_kib = 0
    try:
        for line in open("/proc/meminfo"):
            if line.startswith("MemTotal:"):
                mem_kib = int(line.split()[1])
                break
    except OSError:
        pass
    fs = run(["findmnt", "-T", path, "-no", "SOURCE,FSTYPE,OPTIONS"]).split(None, 2)
    disk = ""
    if fs and fs[0].startswith("/dev/"):
        disk = run(["lsblk", "-no", "MODEL", fs[0]]).splitlines()[0:1]
        disk = disk[0].strip() if disk else ""
    return {
        "name": os.environ.get("BENCH_HOST") or platform.node(),
        "cpu": cpu,
        "cpus": os.cpu_count(),
        "ram_mib": mem_kib // 1024,
        "disk_model": disk,
        "kernel": platform.release(),
        "filesystem": fs[1] if len(fs) > 1 else "",
        "mount_options": fs[2] if len(fs) > 2 else "",
    }


def version_of(path, args):
    out = run([path, *args]) if path and os.path.exists(path) else ""
    return out.splitlines()[0] if out else "unknown"


def nix_package(path):
    """(store path, package name, version) when the binary lives in the Nix store, else None.
    Store paths look like /nix/store/<hash>-<name>-<version>/bin/<binary>."""
    real = os.path.realpath(path)
    parts = real.split("/")
    if len(parts) < 4 or parts[1:3] != ["nix", "store"]:
        return None
    store = "/".join(parts[:4])
    package = parts[3].split("-", 1)[1] if "-" in parts[3] else parts[3]
    m = re.match(r".*?-(\d[\w.+]*)$", package)
    return store, package, m.group(1) if m else None


def cmd_manifest(a):
    m = {"suite": a.suite, "started": now(), "ended": None, "host": host_info(a.workdir)}
    sp = {"binary": a.sparkles, "version": version_of(a.sparkles, ["--version"])}
    if a.sparkles and os.path.exists(a.sparkles):
        sp["sha256"] = sha256(a.sparkles)
    # The commit of the checkout that holds these scripts says nothing about the binary, which
    # may be a release or a build of another revision. The binary's own commit is recorded only
    # when the caller knows it (--binary-commit, or SPARKLES_COMMIT in the environment).
    here = os.path.dirname(os.path.abspath(__file__))
    sp["scripts_commit"] = run(["git", "-C", here, "rev-parse", "HEAD"]) or "unknown"
    if run(["git", "-C", here, "status", "--porcelain", "--untracked-files=no"]):
        sp["scripts_commit"] += "+dirty"
    sp["binary_commit"] = a.binary_commit or os.environ.get("SPARKLES_COMMIT") or None
    m["sparkles"] = sp
    engines = {}
    for spec in a.engine:
        name, _, path = spec.partition("=")
        name = engine_name(name)
        e = {"license": LICENSES.get(name, "unknown"), "binary": path}
        if path and os.path.exists(path):
            e["sha256"] = sha256(path)
            e["version"] = version_of(path, ["--version"])
            store = nix_package(path)
            if store:
                # a package from nixpkgs is identified by its store path, and its version is the
                # package's when the binary does not report a real one
                e["store_path"], e["package"], pkg_version = store
                e["reported_version"] = e["version"]
                if pkg_version and (e["version"] == "unknown" or "unknown" in e["version"]):
                    e["version"] = pkg_version
        else:
            e["version"] = "unknown"
        engines[name] = e
    m["engines"] = engines
    if a.hyperfine:
        m["hyperfine"] = version_of(a.hyperfine, ["--version"])
    m["memory_limit"] = a.memory_limit or None
    m["client_cpu"] = a.client_cpu or None
    data = {}
    # name=path[|license[|params]] hashed here, name=sha256:… recorded as given, and
    # --data-path path[|license[|params]] named by the file's base name, which may itself
    # contain "=" (DBpedia's file names do, and name=path would split them there)
    specs = [(spec.partition("=")[0], spec.partition("=")[2]) for spec in a.data]
    specs += [(os.path.basename(spec.partition("|")[0]), spec) for spec in a.data_path]
    for name, rest in specs:
        path, _, extra = rest.partition("|")
        lic, _, params = extra.partition("|")
        d = {"license": lic or "unknown", "params": params or None}
        if path.startswith("sha256:"):
            d["sha256"] = path[7:]
        elif os.path.exists(path):
            d["sha256"] = sha256(path)
            d["bytes"] = os.path.getsize(path)
        data[name] = d
    m["data"] = data
    m["license_check"] = {
        "gpl_benchmark_allowed": os.environ.get("SPARKLES_ALLOW_GPL_BENCHMARK") == "1",
        "notes": a.license_note or [],
    }
    with open(a.out, "w") as f:
        json.dump(m, f, indent=1)
    print(a.out)


def cmd_finish(a):
    m = json.load(open(a.manifest))
    m["ended"] = now()
    json.dump(m, open(a.manifest, "w"), indent=1)


# ----------------------------------------------------------------------------- build
def load_json(d, name):
    p = os.path.join(d, name)
    return json.load(open(p)) if os.path.exists(p) else None


def answer_algorithm(answer):
    """The fingerprint contract, including legacy records that have no explicit marker."""
    value = answer.get("value") or answer.get("exact") or answer.get("hash")
    if value and value.startswith("row-sha256-v1:"):
        inferred = "row-sha256-v1"
    elif value and ":" in value:
        raise ValueError("unknown answer fingerprint algorithm: " + value.split(":", 1)[0])
    elif not value or (value.isdecimal() and len(value) != 16):
        inferred = "row-count-v1"
    else:
        inferred = "canonical-sha256-v1"
    explicit = answer.get("algorithm")
    if explicit is not None:
        if explicit not in {"row-sha256-v1", "canonical-sha256-v1", "row-count-v1"}:
            raise ValueError("unknown answer fingerprint algorithm: " + str(explicit))
        if explicit != inferred and not answer.get("instances"):
            raise ValueError("incompatible fingerprint algorithms in answer metadata")
    return explicit or inferred


def _validate_bound_verdict(q, e, v, verdict, validation, source_hashes, allowed_statuses):
    matched = verdict.get("fingerprint", {})
    policy = expected_oracle_policy(q)
    if ((validation or {}).get("source_sha256") not in source_hashes
            or not v.get("query_sha256")
            or verdict.get("query_sha256") != v["query_sha256"]
            or any(matched.get(k) != v.get(k) for k in ("rows", "exact", "value", "order"))
            or verdict.get("status") not in allowed_statuses
            or policy is None or verdict.get("policy") != policy):
        raise ValueError(f"stale or invalid data-oracle verdict for {q}/{e}")


def is_bound_algorithm_mismatch(q, e, v, validation=None, source_hashes=()):
    """Return True when a cryptographically bound oracle receipt marks this capture as an algorithm mismatch."""
    verdict = ((validation or {}).get("queries", {}).get(q) or {}).get(e)
    if verdict is None or verdict.get("status") != "algorithm-mismatch":
        return False
    _validate_bound_verdict(q, e, v, verdict, validation, source_hashes, {"algorithm-mismatch"})
    return True


def compatible_fingerprints(answers, validation=None, source_hashes=()):
    """Refuse retained captures with different algorithms before any majority vote."""
    if validation is not None and validation.get("version") != 1:
        raise ValueError("unknown answer-validation version")
    for query, per in (answers or {}).items():
        algorithms = {
            answer_algorithm(value)
            for engine, value in per.items()
            if value.get("rows") != "error"
            and value.get("exact") != "unchecked"
            and value.get("value") != "unchecked"
            and not is_bound_algorithm_mismatch(query, engine, value, validation, source_hashes)
        }
        if len(algorithms) > 1:
            raise ValueError(f"{query}: incompatible fingerprint algorithms {sorted(algorithms)}; "
                             "rerun answer checks for every engine")


def expected_oracle_policy(query):
    if query.startswith("bi-q4-"):
        return "binary32-price-ratio-equivalence"
    if query.startswith("bi-q5-"):
        return "binary32-avg-price-equivalence"
    if query.startswith("bi-q6-"):
        return "binary32-summation-equivalence"
    if query.startswith("bi-q7-"):
        return "legal-inner-limit-ties"
    if query in SP2B_ORACLE_QUERIES:
        return "sp2bench-source-triple-reconstruction-v1"
    return None


def fingerprints(answers, validation=None, source_hashes=()):
    """Per query and engine: (rows, hash, agrees). Agreement is with the majority of the engines
    that answered, on the digest by value; None when there is no majority. A bound data oracle overrides this screen."""
    if validation is not None and validation.get("version") != 1:
        raise ValueError("unknown answer-validation version")
    compatible_fingerprints(answers, validation, source_hashes)
    out = {}
    for q, per in (answers or {}).items():
        # The DESCRIBE sentinel records an intentionally skipped comparison. It
        # must neither become a fingerprint nor vote for a majority.
        # Bound algorithm-mismatch cells are also excluded before voting.
        ok = {
            e: v for e, v in per.items()
            if v.get("rows") != "error"
            and v.get("exact") != "unchecked"
            and v.get("value") != "unchecked"
            and not is_bound_algorithm_mismatch(q, e, v, validation, source_hashes)
        }
        digest = {e: (v.get("value") or v.get("exact") or str(v.get("rows"))) + ("/" + v["order"] if v.get("order") else "")
                  for e, v in ok.items()}
        vals = list(digest.values())
        ref = None
        if vals:
            counts = sorted((vals.count(v) for v in set(vals)), reverse=True)
            top = max(set(vals), key=vals.count)
            if len(vals) == 1:
                ref = top
            elif counts[0] > 1 and (len(counts) == 1 or counts[1] < counts[0]):
                ref = top
        for e, v in per.items():
            en = engine_name(e)
            if e not in ok:
                out[q, en] = None
            else:
                agrees = None if ref is None or len(vals) == 1 else digest[e] == ref
                entry = {"rows": v["rows"], "hash": digest[e], "agrees": agrees, "algorithm": answer_algorithm(v)}
                if "first_row" in v:
                    entry["first_row"] = v["first_row"]
                if "last_row" in v:
                    entry["last_row"] = v["last_row"]
                out[q, en] = entry
                verdict = ((validation or {}).get("queries", {}).get(q) or {}).get(e)
                if verdict is not None:
                    _validate_bound_verdict(q, e, v, verdict, validation, source_hashes, {"ok", "disagrees"})
                    out[q, en]["agrees"] = verdict["status"] == "ok"
                    verification = {"method": "data-oracle", "policy": verdict["policy"],
                        "source_sha256": validation["source_sha256"], "query_sha256": verdict["query_sha256"]}
                    if verdict["status"] == "disagrees" and verdict.get("problems"):
                        verification["problems"] = verdict["problems"][:5]
                    out[q, en]["verification"] = verification
    return out


def answer_error_extra(answers, query, engine, validation=None, source_hashes=()):
    """Extract structured failure diagnostics from answers.json or validated algorithm-mismatch receipts."""
    per = (answers or {}).get(query) or {}
    raw_key = engine if engine in per else next((e for e in per if engine_name(e) == engine), None)
    raw = per.get(raw_key) if raw_key is not None else None
    if isinstance(raw, dict) and raw.get("rows") == "error":
        extra = {}
        if raw.get("failure_class"):
            extra["failure_class"] = raw["failure_class"]
        if raw.get("http_status") is not None:
            extra["http_status"] = raw["http_status"]
        reasons = []
        if raw.get("error"):
            reasons.append(raw["error"])
        if raw.get("response_snippet"):
            reasons.append(raw["response_snippet"])
        if reasons:
            extra["status_reasons"] = reasons
        return extra
    if (isinstance(raw, dict) and raw.get("exact") != "unchecked" and raw.get("value") != "unchecked"
            and is_bound_algorithm_mismatch(query, raw_key, raw, validation, source_hashes)):
        verdict = ((validation or {}).get("queries", {}).get(query) or {}).get(raw_key) or {}
        extra = {"failure_class": "fingerprint-algorithm-mismatch"}
        if verdict.get("problems"):
            extra["status_reasons"] = list(verdict["problems"][:5])
        return extra
    return {}


def _finite_number(x):
    return isinstance(x, (int, float)) and not isinstance(x, bool) and math.isfinite(x)


def latency_stats(samples_ms):
    if not samples_ms:
        return {"min_ms": None, "median_ms": None, "p95_ms": None, "p99_ms": None,
                "max_ms": None, "mean_ms": None, "stddev_ms": None}
    if any(not _finite_number(x) for x in samples_ms):
        raise ValueError("latency samples must be finite numbers")
    return {
        "min_ms": round(min(samples_ms), 3),
        "median_ms": round(statistics.median(samples_ms), 3),
        "p95_ms": round(percentile(samples_ms, 0.95), 3),
        "p99_ms": round(percentile(samples_ms, 0.99), 3),
        "max_ms": round(max(samples_ms), 3),
        "mean_ms": round(statistics.mean(samples_ms), 3),
        "stddev_ms": round(statistics.stdev(samples_ms) if len(samples_ms) > 1 else 0.0, 3),
    }


def _parse_cli_flag(arg_string, flag):
    if not arg_string:
        return None
    try:
        parts = shlex.split(arg_string)
    except ValueError:
        parts = arg_string.split()
    found = None
    for i, part in enumerate(parts):
        if part == flag and i + 1 < len(parts):
            found = parts[i + 1]
        elif part.startswith(flag + "="):
            found = part.split("=", 1)[1]
    return found


def build_resource_limits(manifest, settings, max_time_s):
    limits = {}
    mem_limit = (manifest or {}).get("memory_limit")
    if mem_limit:
        limits["serverMemoryMax"] = mem_limit
    req_timeout = max_time_s if max_time_s is not None else settings.get("maxTimeSeconds")
    if req_timeout is not None:
        try:
            val = float(req_timeout)
            if math.isfinite(val):
                limits["requestTimeoutSeconds"] = val
        except (ValueError, TypeError):
            pass
    for src, dst in (
        ("serverTimeoutSeconds", "serverTimeoutSeconds"),
        ("bsbmMaxTimeSeconds", "driverWallBudgetSeconds"),
        ("bsbmKillAfterSeconds", "driverKillAfterSeconds"),
        ("jenaHeap", "jenaHeap"),
        ("jenaStack", "jenaStack"),
        ("qleverMemory", "qleverMemory"),
    ):
        val = settings.get(src)
        if val is not None and val != "":
            limits[dst] = val
    sp_args = settings.get("sparklesArgs")
    if isinstance(sp_args, str) and sp_args.strip():
        for flag, dst, conv in (
            ("--query-memory-mb", "sparklesQueryMemoryMb", int),
            ("--total-query-memory-mb", "sparklesTotalQueryMemoryMb", int),
            ("--query-admission-wait", "sparklesQueryAdmissionWaitSeconds", float),
            ("--spill", "sparklesSpill", str),
            ("--spill-max-mb", "sparklesSpillMaxMb", int),
            ("--query-spill-mb", "sparklesQuerySpillMb", int),
            ("--max-result-mb", "sparklesMaxResultMb", int),
            ("--max-rows", "sparklesMaxRows", int),
            ("--max-rows-produced", "sparklesMaxRowsProduced", int),
            ("--memory-profile", "sparklesMemoryProfile", str),
        ):
            raw = _parse_cli_flag(sp_args, flag)
            if raw is not None:
                try:
                    parsed = conv(raw)
                    if isinstance(parsed, float) and not math.isfinite(parsed):
                        continue
                    limits[dst] = parsed
                except ValueError:
                    limits[dst] = raw
    return limits


def status_of(codes, samples_s, answer):
    """Distinguish a failed oracle from an unresolved fingerprint disagreement.
    A failed run is a timeout when curl gave up (exit 28)
    or when it took as long as the harness's request limit (--max-time), which is how a server's
    own timeout shows, since it answers with an HTTP error."""
    failed = [(c, t) for c, t in zip(codes or [], samples_s) if c != 0]
    if failed:
        limit = MAX_TIME_S * 0.95 if MAX_TIME_S else None
        if all(c == CURL_TIMEOUT or (limit is not None and t >= limit) for c, t in failed):
            return "timeout"
        return "error"
    if answer is not None and answer["agrees"] is False:
        return "wrong-answer" if answer.get("verification", {}).get("method") == "data-oracle" else "answer-disagreement"
    return "ok"


def result(engine, query, mode, samples_s, codes, answer, clients=1, **extra):
    ok = [s * 1000 for s, c in zip(samples_s, codes or [0] * len(samples_s)) if c == 0]
    st = status_of(codes, samples_s, answer)
    stats = latency_stats(ok)
    r = {
        "engine": engine,
        "query": query,
        "mode": mode,
        "clients": clients,
        "durability": DURABILITY.get(engine) if mode in ("update",) else None,
        "samples_ms": [round(x, 3) for x in ok],
        **stats,
        "answer": answer,
        "status": st,
    }
    r.update(extra)
    return r


def load_hyperfine(d, name):
    """hyperfine's JSON in d, in the hyperfine 1 layout whichever version wrote it."""
    return bench_hyperfine.load(os.path.join(d, name))


def hyperfine_results(d, name, mode, fps, clients=1, query=None, answers=None, validation=None, source_hashes=()):
    j = load_hyperfine(d, name + ".json")
    out = []
    for r in (j or {}).get("results", []):
        en = engine_name(r["command"])
        q = query or name
        extra = (answer_error_extra(answers, q, en, validation=validation, source_hashes=source_hashes)
                 if fps.get((q, en)) is None else {})
        row = result(en, q, mode, r.get("times", []), r.get("exit_codes"), fps.get((q, en)), clients, **extra)
        if extra.get("failure_class") == "fingerprint-algorithm-mismatch" and row["status"] == "ok":
            row["status"] = "error"
        out.append(row)
    return out


def pool(results):
    """Results of the instances `<template>-<i>` of one template, as one result per template: the
    samples of all instances together, the worst status, and one answer for the whole template, whose
    hash covers each instance's name and hash, so a change in which instance gives which answer shows."""
    order = {"ok": 0, "answer-disagreement": 1, "wrong-answer": 2, "timeout": 3, "oom": 4, "error": 5}
    groups, out = {}, []
    for r in results:
        m = re.fullmatch(r"(.+)-(\d+)", r["query"])
        if r["mode"] not in ("warm", "cold", "answer") or not m:
            out.append(r)
            continue
        groups.setdefault((r["engine"], m.group(1), r["mode"], r["clients"]), []).append(r)
    for (engine, template, mode, clients), rs in groups.items():
        samples = [x for r in rs for x in r["samples_ms"]]
        answers = [r["answer"] for r in rs]
        answer = None
        if all(answers):
            agrees = None if any(x["agrees"] is None for x in answers) else all(x["agrees"] for x in answers)
            pairs = sorted(((int(re.fullmatch(r".+-(\d+)", r["query"]).group(1)), r["query"], r["answer"]) for r in rs),
                           key=lambda t: (t[0], t[1]))
            text = "\n".join(f"{name}\t{a['hash']}" for _, name, a in pairs)
            h = hashlib.sha256(text.encode()).hexdigest()[:16]
            algorithms = {answer_algorithm(x) for x in answers}
            if len(algorithms) > 1:
                raise ValueError(f"{template}: incompatible fingerprint algorithms across instances")
            answer = {"rows": sum(x["rows"] for x in answers), "hash": h, "agrees": agrees, "instances": len(rs),
                      "algorithm": next(iter(algorithms))}
            if "first_row" in pairs[0][2]:
                answer["first_row"] = pairs[0][2]["first_row"]
            if "last_row" in pairs[-1][2]:
                answer["last_row"] = pairs[-1][2]["last_row"]
            if all(x.get("verification", {}).get("method") == "data-oracle" for x in answers):
                answer["verification"] = {"method": "data-oracle",
                    "instances": {name: a["verification"] for _, name, a in pairs}}
        entry = {
            "engine": engine, "query": template, "mode": mode, "clients": clients,
            "durability": None, "samples_ms": samples,
            **latency_stats(samples),
            "answer": answer, "status": max((r["status"] for r in rs), key=order.get), "instances": len(rs),
        }
        reasons = list(dict.fromkeys(reason for r in rs for reason in r.get("status_reasons", [])))
        if reasons:
            entry["status_reasons"] = reasons[:10]
        fclasses = list(dict.fromkeys(r["failure_class"] for r in rs if r.get("failure_class")))
        if fclasses:
            entry["failure_class"] = fclasses[0]
        out.append(entry)
    return out


def longrun_results(lw):
    """The long write runs of scripts/bench-longwrite.sh: per engine one `longwrite-write` result
    (clients: the writers) and one `longwrite-read` result (clients: the readers). Their samples
    are the per-minute medians, and the write result carries the whole per-minute series, the
    compactions, the checks and the device flushes. The status is that of the state check at
    the end of the run; the check after a restart is kept as `check_reopen`, since an engine of
    the `memory` class loses its writes there by design."""
    out = []
    for e, v in (lw or {}).items():
        en = engine_name(e)
        s, st = v.get("series", []), v.get("settings", {})
        # the status and its reasons come from longrun.py merge (run_status)
        status = v.get("status") or "error"
        if status not in STATUSES:
            status = "error"
        # the first minute runs on a server that has not yet seen the read set, so the
        # samples are the per-minute medians from the second minute on
        s = [x for x in s if x.get("minute", 0) >= 1] or s
        for kind, clients in (("write", st.get("writers", 1)), ("read", st.get("readers", 1))):
            samples = [x[f"{kind}_p50_ms"] for x in s if x.get(f"{kind}_p50_ms") is not None]
            p99 = [x[f"{kind}_p99_ms"] for x in s if x.get(f"{kind}_p99_ms") is not None]
            r = {
                "engine": en, "query": f"longwrite-{kind}", "mode": "longrun", "clients": int(clients),
                "durability": v.get("durability") if kind == "write" else None,
                "samples_ms": samples,
                "median_ms": round(statistics.median(samples), 3) if samples else None,
                "p95_ms": round(percentile(samples, 0.95), 3) if samples else None,
                "p99_ms_median": round(statistics.median(p99), 3) if p99 else None,
                "answer": None, "status": status, "status_reasons": v.get("status_reasons", []),
                "qps": round(v["totals"][f"{kind}s"] / st["seconds"], 2) if st.get("seconds") else None,
            }
            if kind == "write":
                r.update({k: v.get(k) for k in ("series", "compactions", "compaction_counters", "check",
                                                 "check_crash", "check_reopen", "restart_s", "crash_restart_s",
                                                 "device", "flush_disks", "device_writes", "device_flushes",
                                                 "device_seconds", "device_baseline", "device_writes_net",
                                                 "device_flushes_net", "totals", "settings", "stopped_early")})
            out.append(r)
    return out


def cmd_build(a):
    global MAX_TIME_S
    MAX_TIME_S = float(a.max_time) if a.max_time else None
    d = a.results
    man = json.load(open(a.manifest)) if a.manifest else {}
    answers = load_json(d, "answers.json")
    validation = load_json(d, "answer-validation.json")
    source_hashes = {v.get("sha256") for v in man.get("data", {}).values() if v.get("sha256")}
    fps = fingerprints(answers, validation, source_hashes)
    names = a.queries if a.queries is not None else sorted({f[:-5] for f in os.listdir(d)
                                 if f.endswith(".json") and f[:-5] not in AUX and not f.startswith("throughput")
                                 and not f.startswith("run-") and not f.startswith("qmph-")
                                 and not f.endswith((".new.json", ".hf.json"))} | set(answers or {}))
    results = []
    for n in names:
        results += hyperfine_results(d, n, "warm", fps, answers=answers, validation=validation, source_hashes=source_hashes)
    # a query that was answer-checked and not timed (ANSWERS_ONLY) still gets its fingerprint
    timed = {(r["engine"], r["query"]) for r in results}
    for q in names:
        for e, v in ((answers or {}).get(q) or {}).items():
            en = engine_name(e)
            if (en, q) in timed:
                continue
            fp = fps.get((q, en))
            diag = answer_error_extra(answers, q, en, validation=validation, source_hashes=source_hashes)
            if v.get("rows") == "error":
                st = "timeout" if v.get("failure_class") == "timeout" else "error"
            elif diag.get("failure_class") == "fingerprint-algorithm-mismatch":
                st = "error"
            else:
                st = status_of([], [], fp)
            row = {"engine": en, "query": q, "mode": "answer", "clients": 1, "durability": None,
                   "samples_ms": [], **latency_stats([]), "answer": fp, "status": st}
            row.update(diag)
            results.append(row)
    results += hyperfine_results(d, "update-latency", "update", fps, answers=answers, validation=validation, source_hashes=source_hashes)
    for f in sorted(os.listdir(d)):
        if f.startswith("throughput") and f.endswith(".json") and not f.endswith((".new.json", ".hf.json")):
            j = load_hyperfine(d, f)
            q = f[:-5] if f != "throughput.json" else "star-join"
            for r in j["results"]:
                en = engine_name(r["command"])
                reqs = int(a.throughput_requests) if a.throughput_requests else None
                ok = [t for t, c in zip(r.get("times", []), r.get("exit_codes", [0] * len(r.get("times", [])))) if c == 0]
                extra = {}
                if reqs and ok:
                    extra["qps"] = round(reqs / statistics.median(ok), 1)
                results.append(result(en, q, "throughput", r.get("times", []), r.get("exit_codes"), None,
                                      int(a.throughput_clients), **extra))
    cold = load_json(d, "cold.json") or {}
    cold_runs = load_json(d, "cold-runs.json") or {}
    for e, per in cold.items():
        en = engine_name(e)
        for q, med in per.items():
            runs = cold_runs.get(e, {}).get(q, {})
            times = runs.get("times") or ([med] if med != "error" else ["error"])
            num = [isinstance(t, (int, float)) for t in times]
            extra = (answer_error_extra(answers, q, en, validation=validation, source_hashes=source_hashes)
                     if fps.get((q, en)) is None else {})
            rec = result(en, q, "cold", [t if n else 0 for t, n in zip(times, num)],
                         [0 if n else (CURL_TIMEOUT if t == "timeout" else 1) for t, n in zip(times, num)],
                         fps.get((q, en)), **extra)
            if extra.get("failure_class") == "fingerprint-algorithm-mismatch" and rec["status"] == "ok":
                rec["status"] = "error"
            if runs.get("ready"):
                rec["ready_s"] = runs["ready"]
            results.append(rec)
    # qmph.json holds the standard mix, qmph-<variant>.json a variant of it (BSBM's mix without DESCRIBE and CONSTRUCT)
    for qf in sorted(f for f in os.listdir(d) if f == "qmph.json" or (f.startswith("qmph-") and f.endswith(".json"))):
        for e, per in (load_json(d, qf) or {}).items():
            en = engine_name(e)
            for clients, v in per.items():
                results.append({
                    "engine": en, "query": v.get("query", "mix"), "mode": "qmph", "clients": int(clients),
                    "durability": None, "samples_ms": [], "median_ms": None, "p95_ms": None, "answer": None,
                    "status": v.get("status", "ok"), "qmph": v.get("qmph"),
                    **{k: v[k] for k in ("qps", "runs", "timeouts", "seconds", "disagreeing_queries", "driver_status",
                                         "status_reasons", "failure_class", "error_excerpt", "completed_warmup_mixes",
                                         "completed_measured_mixes", "last_completed_measured_mix_index",
                                         "mix_latency_ms", "query_metrics", "timed_out_queries") if k in v},
                })
    results += longrun_results(load_json(d, "longwrite.json"))
    if a.pool_instances:
        results = pool(results)
    reused = reuse_engines(man, a.reuse or [])
    for r in results:
        if r["engine"] in reused:
            r["reused"] = True
    extra = load_json(d, "extra.json") or {}
    results += extra.get("results", [])
    settings = {"warmup": a.warmup, "runs": a.runs, "timer": a.timer, "resultCache": False,
                **extra.get("settings", {})}
    if "resourceLimits" not in settings:
        limits = build_resource_limits(man, settings, MAX_TIME_S)
        if limits:
            settings["resourceLimits"] = limits
    rec = {
        "record": RECORD,
        "suite": a.suite,
        "scale": a.scale,
        "manifest": man,
        "settings": settings,
        "results": results,
    }
    load = load_json(d, "load-details.json")
    if load:
        rec["load"] = {engine_name(e): v for e, v in load.items()}
    inference = load_json(d, "inference.json")
    if inference:
        rec["inference"] = inference
    mem = {}
    for e, v in (load_json(d, "rss.json") or {}).items():
        mem.setdefault(engine_name(e), {})["rss_after_mib"] = v
    for e, v in ((load_json(d, "mem.json") or {}).get("throughput_peak") or {}).items():
        mem.setdefault(engine_name(e), {})["peak_mib"] = v
    for e, v in ((load_json(d, "mem.json") or {}).get("block_cache") or {}).items():
        mem.setdefault(engine_name(e), {})["cache_mib"] = v
    if mem:
        rec["memory"] = mem
    problems = check(rec)
    if problems:
        sys.exit("the record does not conform: " + "; ".join(problems[:5]))
    json.dump(rec, open(a.out, "w"), indent=1, allow_nan=False)
    print(f"{a.out}: {len(results)} results")


def reuse_engines(man, specs):
    """Record in man["reused"] the engines whose results come from an earlier run, and refuse
    a reuse across hosts or engine versions (docs/specs/X06 section 8, rule 1)."""
    out = {}
    for spec in specs:
        name, _, path = spec.partition("=")
        if not name or not path:
            sys.exit(f"--reuse takes ENGINE=PRIOR_MANIFEST, not {spec!r}")
        name = engine_name(name)
        prior = json.load(open(path))
        here, there = (man.get("host") or {}).get("name"), (prior.get("host") or {}).get("name")
        if here and there and here != there:
            sys.exit(f"--reuse {name}: the prior run was on {there}, not {here}")
        if name == "sparkles":
            # a refresh measures Sparkles itself; only the comparison engines carry over
            sys.exit("--reuse sparkles: Sparkles' results are measured in every run and cannot be carried over")
        pe = (prior.get("engines") or {}).get(name)
        if pe is None:
            sys.exit(f"--reuse {name}: the prior manifest does not list {name}")
        ce = (man.get("engines") or {}).get(name)
        if ce:
            for k in ("version", "sha256"):
                if ce.get(k) and pe.get(k) and ce[k] != pe[k]:
                    sys.exit(f"--reuse {name}: its {k} changed from {pe[k]} to {ce[k]}")
        out[name] = {"started": prior.get("started"), "ended": prior.get("ended"), "host": there,
                     "scripts_commit": (prior.get("sparkles") or {}).get("scripts_commit"), "engine": pe}
    if out:
        man["reused"] = out
    return out


# --------------------------------------------------------------------------- validate
def check(rec):
    p = []
    if not isinstance(rec, dict):
        return ["not an object"]
    if rec.get("record") not in KNOWN_RECORDS:
        return [f"record version {rec.get('record')!r} is not one this tool knows ({', '.join(map(str, KNOWN_RECORDS))})"]
    if rec.get("record") == 1 and any(isinstance(r, dict) and r.get("mode") == "longrun"
                                      for r in rec.get("results") or []):
        p.append("mode longrun needs record 2")
    for k, t in (("suite", str), ("scale", str), ("manifest", dict), ("settings", dict), ("results", list)):
        if not isinstance(rec.get(k), t):
            p.append(f"{k} must be a {t.__name__}")
    if p:
        return p
    for k in ("warmup", "runs", "timer", "resultCache"):
        if k not in rec["settings"]:
            p.append(f"settings.{k} is missing")
    for i, r in enumerate(rec["results"]):
        w = f"results[{i}]"
        if not isinstance(r, dict):
            p.append(f"{w} is not an object")
            continue
        for k in ("engine", "query", "mode", "clients", "durability", "status", "answer"):
            if k not in r:
                p.append(f"{w}.{k} is missing")
        if r.get("mode") not in MODES:
            p.append(f"{w}.mode {r.get('mode')!r} is not one of {sorted(MODES)}")
        if r.get("status") not in STATUSES:
            p.append(f"{w}.status {r.get('status')!r} is not one of {sorted(STATUSES)}")
        if r.get("durability") not in (None, "synced", "written", "memory"):
            p.append(f"{w}.durability is not synced, written, memory or null")
        if not isinstance(r.get("clients"), int):
            p.append(f"{w}.clients must be an integer")
        for k in ("min_ms", "median_ms", "p95_ms", "p99_ms", "max_ms", "mean_ms", "stddev_ms"):
            if k in r and r[k] is not None and not _finite_number(r[k]):
                p.append(f"{w}.{k} must be a finite number or null")
        s = r.get("samples_ms", [])
        if not isinstance(s, list) or not all(_finite_number(x) for x in s):
            p.append(f"{w}.samples_ms must be a list of finite numbers")
        ans = r.get("answer")
        if ans is not None and not (isinstance(ans, dict) and {"rows", "hash", "agrees"} <= set(ans)):
            p.append(f"{w}.answer must have rows, hash and agrees")
        if r.get("mode") in ("warm", "cold", "update") and r.get("status") == "ok" and not s:
            p.append(f"{w} is ok but has no samples")
    return p


def cmd_validate(a):
    bad = 0
    for f in a.files:
        problems = check(json.load(open(f)))
        for x in problems:
            print(f"{f}: {x}", file=sys.stderr)
        bad += bool(problems)
        if not problems:
            print(f"{f}: ok")
    sys.exit(1 if bad else 0)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)
    m = sub.add_parser("manifest")
    m.add_argument("--out", required=True)
    m.add_argument("--suite", required=True)
    m.add_argument("--sparkles", default="")
    m.add_argument("--binary-commit", default="", help="the commit the Sparkles binary was built from, if known")
    m.add_argument("--engine", action="append", default=[], help="name=path of an engine's binary")
    m.add_argument("--data", action="append", default=[],
                   help="name=path|license|params, or name=sha256:HEX|license|params")
    m.add_argument("--data-path", action="append", default=[],
                   help="path|license|params, named by the file's base name, which may contain =")
    m.add_argument("--memory-limit", default="")
    m.add_argument("--client-cpu", default="")
    m.add_argument("--workdir", default=".")
    m.add_argument("--license-note", action="append")
    m.add_argument("--hyperfine", default="", help="path of the hyperfine that times the run")
    m.set_defaults(f=cmd_manifest)
    f = sub.add_parser("finish")
    f.add_argument("manifest")
    f.set_defaults(f=cmd_finish)
    b = sub.add_parser("build")
    b.add_argument("--suite", required=True)
    b.add_argument("--scale", required=True)
    b.add_argument("--results", required=True)
    b.add_argument("--manifest", default="")
    b.add_argument("--out", required=True)
    b.add_argument("--queries", nargs="*")
    b.add_argument("--warmup", type=int, default=2)
    b.add_argument("--runs", type=int, default=10)
    b.add_argument("--timer", default="hyperfine+curl")
    b.add_argument("--pool-instances", action="store_true",
                   help="one result per template for queries named <template>-<i> (samples pooled)")
    b.add_argument("--max-time", default="", help="the request limit in seconds: a failed run that took this long is a timeout")
    b.add_argument("--throughput-requests", default="")
    b.add_argument("--throughput-clients", default="16")
    b.add_argument("--reuse", action="append", metavar="ENGINE=PRIOR_MANIFEST",
                   help="an engine whose results were carried over from the run of PRIOR_MANIFEST")
    b.set_defaults(f=cmd_build)
    v = sub.add_parser("validate")
    v.add_argument("files", nargs="+")
    v.set_defaults(f=cmd_validate)
    a = p.parse_args()
    a.f(a)


if __name__ == "__main__":
    main()
