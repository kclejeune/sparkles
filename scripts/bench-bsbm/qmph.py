#!/usr/bin/env python3
"""Collect the BSBM test driver's runs in results/qmph.json and check them against each other.

    qmph.py <driver-output.xml> <qmph.json> <engine> <clients> <query-name> [<driver exit status> [<reason>]]
    qmph.py --check <qmph.json> [<comma-separated query numbers to leave out>]
    qmph.py --unanswered <qmph.json> <engine> <clients> <reason>

The first form adds one run. The driver (benchmark.testdriver.TestDriver) writes an XML file
with the query mixes per hour it measured and, per query, how often it ran, how many results
it returned on average and how often it timed out. The file qmph.json maps an engine and a
client count to {qmph, runs, seconds, timeouts, avgresults, query, status}, the form
scripts/bench-record.py reads. A missing or unreadable XML file, or a driver that exited with a
nonzero status, records status `error`, and a run in which any query timed out records `timeout`.
That outcome is also kept in `driver_status`. The bounded driver wrapper can record a whole-run
timeout even when the driver did not finish its XML. Reasons are kept in `status_reasons`.
Interrupted or failed driver processes do not report throughput. The third form fails a run
whose server no longer answered after it, keeping an earlier timeout or error.

The driver does not look at what a query returns, so a query that fails quickly, or that
answers wrongly and quickly, makes the query mixes per hour look better. The second form compares
the average result count of every query. The driver draws the same queries for a given number of
mixes and seed, whatever the number of clients, so a correct engine returns the same averages in
every run, up to a difference in the last digit, so averages that differ by at most 0.05 or 1%
count as equal. Only runs in which the driver succeeded without a timeout take part, and they are
compared only with runs that have the same mix count. Each engine casts one vote per query, and
only when its own runs agree, so an engine with more client counts does not outvote the others. When
only one engine has runs, its runs vote against each other. A run that differs from the majority on
any query gets status `answer-disagreement` and the numbers of those queries in `disagreeing_queries`. A run
that failed keeps its `error` or `timeout`, and every check starts again from `driver_status`, so
a label from an earlier check does not stay.
"""

import argparse
import json
import math
import os
import re
import statistics
import sys
import xml.etree.ElementTree as ET


def load(path):
    if os.path.exists(path):
        with open(path) as f:
            return json.load(f)
    return {}


def save(path, d):
    with open(path, "w") as f:
        json.dump(d, f, indent=1, allow_nan=False)


def _percentile(xs, q):
    ordered = sorted(xs)
    return ordered[max(0, math.ceil(q * len(ordered)) - 1)]


MIX_LINE_RE = re.compile(
    r"Thread\s+\d+:\s+query mix\s+(-?\d+):\s+([0-9.]+)ms,\s+total:\s+([0-9.]+)ms"
)
HTTP_CODE_RE = re.compile(
    r"(?:HTTP response code|status code|HTTP/1\.[01])[:\s]+(\d{3})", re.IGNORECASE
)


def _classify_http(code):
    if code == 507:
        return "http-507-budget"
    if code == 503:
        return "http-503-pool"
    if code in (406, 415):
        return "http-406-unsupported-format"
    if code in (408, 504):
        return "query-timeout"
    if code == 500:
        return "http-500-server-error"
    return f"http-{code}"


def parse_driver_log(log_path):
    """Extract mix progress, mix latency distribution, failure class and error snippet from a driver log."""
    if not log_path or not os.path.exists(log_path):
        return {}
    warmup = 0
    measured_ms = []
    last_measured = None
    error_lines = []
    in_error = False
    http_code = None
    has_connect_refused = False
    has_socket_timeout = False
    has_conn_reset = False
    has_query_exec_error = False
    try:
        with open(log_path, encoding="utf-8", errors="replace") as f:
            for raw in f:
                line = raw.strip()
                if not line:
                    continue
                m = MIX_LINE_RE.search(line)
                if m:
                    idx = int(m.group(1))
                    mix_ms = float(m.group(2))
                    if idx < 0:
                        warmup += 1
                    else:
                        if math.isfinite(mix_ms):
                            measured_ms.append(mix_ms)
                        last_measured = idx if last_measured is None else max(last_measured, idx)
                    continue
                if line.startswith("at ") or line.startswith("\tat "):
                    continue
                if http_code is None:
                    hm = HTTP_CODE_RE.search(line)
                    if hm:
                        http_code = int(hm.group(1))
                low = line.lower()
                if "connectexception" in low or "connection refused" in low:
                    has_connect_refused = True
                if "sockettimeoutexception" in low or "read timed out" in low or "connect timed out" in low:
                    has_socket_timeout = True
                if "connection reset" in low or "unexpected end of file" in low or "eofexception" in low:
                    has_conn_reset = True
                if "query execution error" in low:
                    has_query_exec_error = True
                if ("query execution error" in low or "exception" in low or "error" in low
                        or "http response code" in low or "status code" in low):
                    in_error = True
                if in_error and len(error_lines) < 4:
                    error_lines.append(line)
    except OSError:
        return {}
    info = {}
    if warmup or measured_ms:
        info["completed_warmup_mixes"] = warmup
        info["completed_measured_mixes"] = len(measured_ms)
        if last_measured is not None:
            info["last_completed_measured_mix_index"] = last_measured
    if measured_ms:
        info["mix_latency_ms"] = {
            "count": len(measured_ms),
            "min_ms": round(min(measured_ms), 3),
            "median_ms": round(statistics.median(measured_ms), 3),
            "p95_ms": round(_percentile(measured_ms, 0.95), 3),
            "p99_ms": round(_percentile(measured_ms, 0.99), 3),
            "max_ms": round(max(measured_ms), 3),
            "mean_ms": round(statistics.mean(measured_ms), 3),
            "stddev_ms": round(statistics.stdev(measured_ms) if len(measured_ms) > 1 else 0.0, 3),
        }
    if http_code is not None:
        info["failure_class"] = _classify_http(http_code)
    elif has_connect_refused:
        info["failure_class"] = "connection-refused"
    elif has_socket_timeout:
        info["failure_class"] = "query-timeout"
    elif has_conn_reset:
        info["failure_class"] = "connection-reset"
    elif has_query_exec_error:
        info["failure_class"] = "driver-query-error"
    if error_lines:
        info["error_excerpt"] = " | ".join(error_lines)[:300]
    return info


def _opt_float(elem, tag):
    text = elem.findtext(tag)
    if text is None or not text.strip():
        return None
    try:
        val = float(text)
    except (ValueError, TypeError):
        return None
    return val if math.isfinite(val) else None


def _opt_int(elem, tag):
    text = elem.findtext(tag)
    if text is None or not text.strip():
        return None
    try:
        return int(text)
    except (ValueError, TypeError):
        return None


def add(xml, out, engine, clients, name, exit_status, reason=None, *, timed_out=False, log_path=None, failure_class=None):
    entry = {"query": name, "status": "error", "driver_status": "error", "qmph": None}
    xml_ok = False
    timed_out_queries = []
    timeouts = 0
    bad_timeout_counter = False
    try:
        root = ET.parse(xml).getroot()
        mix = root.find("querymix")
        avg = {}
        query_metrics = {}
        for q in root.iter("query"):
            nr = q.get("nr")
            tc_elems = q.findall("timeoutcount")
            if not tc_elems:
                tc = 0
            elif len(tc_elems) > 1:
                bad_timeout_counter = True
                tc = 0
            else:
                tc_elem = tc_elems[0]
                raw_tc = (tc_elem.text or "").strip()
                if list(tc_elem) or not re.fullmatch(r"[0-9]+", raw_tc):
                    bad_timeout_counter = True
                    tc = 0
                else:
                    try:
                        tc = int(raw_tc)
                    except ValueError:
                        bad_timeout_counter = True
                        tc = 0
            timeouts += tc
            if tc > 0 and nr is not None:
                timed_out_queries.append(nr)
            execs = _opt_int(q, "executecount") or 0
            if execs > 0 and nr is not None:
                avg_val = _opt_float(q, "avgresults")
                if avg_val is not None:
                    avg[nr] = avg_val
                qm = {"executecount": execs, "timeoutcount": tc}
                for xml_tag, field, scale in (
                    ("aqet", "aqet_ms", 1000.0),
                    ("aqetg", "aqetg_ms", 1000.0),
                    ("minqet", "min_ms", 1000.0),
                    ("maxqet", "max_ms", 1000.0),
                    ("qps", "qps", 1.0),
                    ("avgresults", "avgresults", 1.0),
                ):
                    v = _opt_float(q, xml_tag)
                    if v is not None and math.isfinite(v * scale):
                        qm[field] = round(v * scale, 3)
                for xml_tag in ("minresults", "maxresults"):
                    v = _opt_int(q, xml_tag)
                    if v is not None:
                        qm[xml_tag] = v
                query_metrics[nr] = qm
        if timeouts:
            entry["timeouts"] = timeouts
            if timed_out_queries:
                entry["timed_out_queries"] = sorted(timed_out_queries, key=lambda x: int(x) if x.isdigit() else x)
        if bad_timeout_counter:
            raise ValueError("malformed or negative timeoutcount in driver XML")
        if mix is None:
            raise ValueError("missing querymix element")
        qmph = float(mix.findtext("qmph"))
        runs = int(mix.findtext("querymixruns"))
        seconds = float(mix.findtext("actualtotalruntime") or mix.findtext("totalruntime"))
        if not (math.isfinite(qmph) and qmph >= 0 and math.isfinite(seconds)):
            raise ValueError("non-finite or negative querymix metric")
        if not timeouts and not exit_status and not timed_out and (runs <= 0 or seconds <= 0):
            raise ValueError("successful driver run must have positive runs and runtime")
        status = "timeout" if timeouts else "ok"
        if exit_status:
            status = "error"
        entry = {"query": name, "status": status, "driver_status": status, "qmph": qmph, "runs": runs, "seconds": seconds,
                 "timeouts": timeouts, "avgresults": avg}
        xml_mix_lat = {}
        for xml_tag, field in (
            ("minquerymixruntime", "min_ms"),
            ("maxquerymixruntime", "max_ms"),
            ("cqet", "mean_ms"),
            ("cqetg", "geomean_ms"),
        ):
            v = _opt_float(mix, xml_tag)
            if v is not None and math.isfinite(v * 1000.0):
                xml_mix_lat[field] = round(v * 1000.0, 3)
        if xml_mix_lat:
            entry["mix_latency_ms"] = xml_mix_lat
        if query_metrics:
            entry["query_metrics"] = query_metrics
        if timed_out_queries:
            entry["timed_out_queries"] = sorted(timed_out_queries, key=lambda x: int(x) if x.isdigit() else x)
        xml_ok = True
    except (OSError, ET.ParseError, AttributeError, ValueError, TypeError):
        if timeouts:
            entry["status"] = entry["driver_status"] = "timeout"

    log_info = parse_driver_log(log_path)
    for k in ("completed_warmup_mixes", "completed_measured_mixes", "last_completed_measured_mix_index", "error_excerpt"):
        if k in log_info:
            entry[k] = log_info[k]
    if "mix_latency_ms" in log_info:
        merged = dict(log_info["mix_latency_ms"])
        if "mix_latency_ms" in entry:
            merged.update(entry["mix_latency_ms"])
        entry["mix_latency_ms"] = merged

    log_failure = log_info.get("failure_class")
    if timed_out:
        entry["status"] = entry["driver_status"] = "timeout"
    elif log_failure and entry["status"] == "ok":
        entry["status"] = entry["driver_status"] = "timeout" if log_failure == "query-timeout" else "error"
    if timed_out or exit_status or entry.get("timeouts", 0) > 0 or log_failure:
        entry["qmph"] = None

    if failure_class:
        entry["failure_class"] = failure_class
    elif timed_out:
        entry["failure_class"] = "wall-budget-timeout"
    elif entry.get("timeouts", 0) > 0:
        entry["failure_class"] = "query-timeout"
    elif log_failure:
        entry["failure_class"] = log_failure
    elif entry["status"] != "ok":
        if exit_status:
            entry["failure_class"] = "driver-error"
        elif not xml_ok:
            entry["failure_class"] = "invalid-xml"

    reasons = []
    if reason:
        reasons.append(reason)
    elif entry.get("timeouts", 0) > 0:
        qlist = ", ".join(entry.get("timed_out_queries", []))
        detail = f" on queries {qlist}" if qlist else ""
        reasons.append(f"{entry['timeouts']} driver query timeout(s){detail}")
    elif log_failure:
        excerpt = f": {log_info['error_excerpt']}" if log_info.get("error_excerpt") else ""
        reasons.append(f"driver log reported {log_failure}{excerpt}")
    if reasons:
        entry["status_reasons"] = reasons
    d = load(out)
    d.setdefault(engine, {})[clients] = entry
    save(out, d)
    print(f"{engine} x{clients}: {entry['status']}" + (f", {entry['qmph']:.0f} QMpH" if entry["qmph"] else ""))


def base_status(v):
    """The status the driver run itself earned: ok, timeout or error."""
    base = v.get("driver_status")
    if base is None:
        base = v.get("status")
    return base if base in ("ok", "timeout", "error") else "ok"


def agree(x, y):
    """Two average result counts agree within 0.05 or 1%, whichever is larger. The driver's
    averages of the same queries differ in the last digit between client counts (4.99 and 5.0
    for Explore's query 5 at 10M), so exact equality would flag correct runs."""
    return abs(x - y) <= max(0.05, 0.01 * max(abs(x), abs(y)))


def reference(votes):
    """The value most votes agree on, or None. Needs at least two votes and a strict plurality.
    Agreement within the tolerance is not transitive, so values can overlap: with 100, 101,
    102 and 103, both 101 and 102 have three supporters, but they leave out different votes.
    When the best supported values do not all have the same supporters, the query is left
    undecided rather than one of them picked."""
    if len(votes) < 2:
        return None
    supporters = [frozenset(i for i, w in enumerate(votes) if agree(v, w)) for v in votes]
    n = max(len(s) for s in supporters)
    tops = {s for s in supporters if len(s) == n}
    if n < 2 or len(tops) > 1:
        return None
    return votes[supporters.index(next(iter(tops)))]


def consistent(xs):
    return all(agree(xs[0], x) for x in xs)


def check(path, skip=()):
    d = load(path)
    for per in d.values():
        for v in per.values():
            v["driver_status"] = v["status"] = base_status(v)
            v.pop("disagreeing_queries", None)
    groups = {}
    for e, per in d.items():
        for c, v in per.items():
            if v["driver_status"] == "ok" and v.get("avgresults"):
                groups.setdefault(v.get("runs"), []).append((e, c, v))
    compared = bad = 0
    for runs in groups.values():
        compared += len(runs)
        engines = {e for e, _, _ in runs}
        majority = {}
        for nr in {nr for _, _, v in runs for nr in v["avgresults"] if nr not in skip}:
            per_engine = {}
            for e, _, v in runs:
                if nr in v["avgresults"]:
                    per_engine.setdefault(e, []).append(round(v["avgresults"][nr], 2))
            if len(engines) > 1:
                # an engine counts once, and only when its own runs agree
                ref = reference([xs[0] for xs in per_engine.values() if consistent(xs)])
            else:
                ref = reference(next(iter(per_engine.values())))
            if ref is not None:
                majority[nr] = ref
        for e, c, v in runs:
            diff = sorted((nr for nr, x in v["avgresults"].items() if nr in majority and not agree(x, majority[nr])),
                          key=int)
            if diff:
                v["status"] = "answer-disagreement"
                v["disagreeing_queries"] = diff
                bad += 1
                print(f"{e} x{c}: average result counts differ from the majority on queries {', '.join(diff)}")
    save(path, d)
    print(f"{compared} runs compared, {bad} disagree")


def unanswered(out, engine, clients, reason):
    """Fail a recorded run whose server stopped answering during it. A run that already
    failed keeps its status, and every run loses its throughput and gains the reason."""
    d = load(out)
    entry = d.setdefault(engine, {}).setdefault(clients, {"status": "error", "driver_status": "error"})
    if entry.get("driver_status", entry.get("status")) == "ok":
        entry["status"] = entry["driver_status"] = "error"
    entry["qmph"] = None
    entry.setdefault("failure_class", "server-unanswered")
    entry["status_reasons"] = entry.get("status_reasons", []) + [reason]
    save(out, d)
    print(f"{engine} x{clients}: {entry['status']}, {reason}")


if __name__ == "__main__":
    if sys.argv[1] == "--check":
        check(sys.argv[2], set(sys.argv[3].split(",")) if len(sys.argv) > 3 else set())
    elif sys.argv[1] == "--unanswered":
        unanswered(*sys.argv[2:6])
    else:
        ap = argparse.ArgumentParser(add_help=False)
        ap.add_argument("--log", default=None)
        ap.add_argument("--failure-class", default=None)
        ap.add_argument("--timed-out", action="store_true")
        opts, pos = ap.parse_known_args(sys.argv[1:])
        xml, out, engine, clients, name = pos[:5]
        add(xml, out, engine, clients, name, int(pos[5]) if len(pos) > 5 else 0,
            pos[6] if len(pos) > 6 else None, timed_out=opts.timed_out,
            log_path=opts.log, failure_class=opts.failure_class)
