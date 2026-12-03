#!/usr/bin/env python3
"""Run, judge and summarize ORE 2015 DL comparisons against Konclude and HermiT
for classification (item 603), consistency and realization (item 792).

    ore-dl-bench.py run --task classification|consistency|realization
        --sparkles BIN --konclude BIN --files-dir DIR --out DIR
        [--list TSV] [--set dev|heldout|final] [--hermit BIN] [--hermit-dir DIR]
        [--threads 1,4] [--rounds 3] [--repeat 3] [--timeout 900]
        [--mem-max 13G] [--no-scope] [--el-only] [--limit N] [NAME ...]
    ore-dl-bench.py judge --task classification|consistency|realization
        --out DIR [--hermit-dir DIR] [--strict]
    ore-dl-bench.py analyze --task classification|consistency|realization
        --out DIR [--judge FILE] [--strata TSV] [--rows FILE]
    ore-dl-bench.py format --task classification|consistency|realization ROWS.jsonl

Methodology matches docs/benchmarks/el-classification/runs/2026-11-28-horn-konclude-atlas-a599af6a:
- Interleaved rounds alternating arm order (`sparkles konclude` on odd rounds,
  `konclude sparkles` on even rounds), one process per tool, ontology and thread count.
- Round 1 writes each tool's canonical output (taxonomy, consistency verdict or
  realization assertions) for answer-equivalence checking against HermiT (or Konclude
  where HermiT produced no reference).
- Sparkles' round time is `classifyMedianMs` (classification/consistency) or
  `totalReasonMedianMs` (realization, covering classify + realization extraction).
  Konclude's round time is `classifyMs[0]` / `consistencyMs[0]` / `realizeMs[0]`
  (total processing time minus parse time from Konclude's log). Process wall times
  (`readMs + classifyMs[0] (+ realizeMs[0])` vs Konclude `wallMs[0]`) are reported beside
  reasoning times.
"""

import argparse
import csv
import importlib.util
import json
import math
import os
import platform
import shutil
import statistics
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
TASKS = ("classification", "consistency", "realization")


def _load_script(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def parse_threads(spec):
    out = []
    for part in spec.split(","):
        part = part.strip()
        if not part:
            continue
        t = int(part)
        if t < 1:
            raise argparse.ArgumentTypeError("thread count must be positive")
        if t not in out:
            out.append(t)
    if not out:
        raise argparse.ArgumentTypeError("at least one thread count is required")
    return out


def load_file_list(list_path, set_filter=None):
    """Read ontology names and optional strata from a plain list or `ore-dl.py select` TSV."""
    names = []
    strata = {}
    with open(list_path, encoding="utf-8") as f:
        lines = [ln.rstrip("\r\n") for ln in f if ln.strip()]
    if not lines:
        return names, strata
    header = lines[0].split("\t")
    if header[0] == "file":
        for row in csv.DictReader(lines, delimiter="\t"):
            if set_filter and row.get("set") != set_filter:
                continue
            name = row["file"]
            names.append(name)
            if row.get("stratum"):
                strata[name] = row["stratum"]
    else:
        for ln in lines:
            name = ln.split("\t")[0].strip()
            if name:
                names.append(name)
    return names, strata


def stem(name):
    return name[:-4] if name.endswith((".owl", ".ofn", ".owx")) else name


def resolve_input_path(files_dir, name):
    direct = os.path.join(files_dir, name)
    if os.path.exists(direct):
        return direct
    for ext in (".owl", ".ofn", ".owx"):
        cand = os.path.join(files_dir, name + ext)
        if os.path.exists(cand):
            return cand
    return direct


def task_output_ext(tool, task):
    if task == "classification":
        return ".tax" if tool == "sparkles" else ".ofn"
    if task == "consistency":
        return ".cons"
    return ".real" if tool == "sparkles" else ".ofn"


def sparkles_command(binary, task, threads, repeat, input_path, out_file=None, el_only=False):
    cmd = [binary, "--threads", str(threads), "--repeat", str(repeat)]
    if task != "classification":
        cmd += ["--task", task]
    if el_only:
        cmd.append("--el-only")
    if out_file:
        if task == "classification":
            cmd += ["--taxonomy", out_file]
        elif task == "realization":
            cmd += ["--realization", out_file]
    cmd.append(input_path)
    return cmd


def konclude_command(binary, task, threads, input_path, out_file=None, raw_file=None):
    cmd = [
        sys.executable,
        "-I",
        os.path.join(HERE, "konclude.py"),
        "run",
        "--konclude",
        binary,
        "--task",
        task,
        "--threads",
        str(threads),
        "--repeat",
        "1",
    ]
    if out_file:
        if task == "classification":
            cmd += ["--taxonomy", out_file]
        elif task == "realization":
            cmd += ["--realization", out_file]
        else:
            cmd += ["--output", out_file]
    if raw_file:
        cmd += ["--raw", raw_file]
    cmd.append(input_path)
    return cmd


def hermit_command(binary, task, input_path, out_file=None):
    cmd = [binary, "--task", task, "--threads", "1", "--repeat", "1"]
    if out_file:
        if task == "classification":
            cmd += ["--taxonomy", out_file]
        elif task == "realization":
            cmd += ["--realization", out_file]
        else:
            cmd += ["--output", out_file]
    cmd.append(input_path)
    return cmd


def wrap_scoped(cmd, timeout_s, mem_max, use_scope):
    wrapped = []
    if use_scope and shutil.which("systemd-run"):
        wrapped += [
            "systemd-run",
            "--user",
            "--scope",
            "-q",
            "-p",
            f"MemoryMax={mem_max}",
            "-p",
            "MemorySwapMax=0",
            "-p",
            "OOMPolicy=continue",
        ]
    if timeout_s and timeout_s > 0:
        wrapped += ["timeout", str(timeout_s)]
    return wrapped + cmd


def run_one_process(cmd, out_json_path, err_path, env=None):
    t0 = time.monotonic()
    with open(out_json_path, "wb") as out_f, open(err_path, "wb") as err_f:
        proc = subprocess.run(cmd, stdout=out_f, stderr=err_f, env=env)
    wall_ms = round((time.monotonic() - t0) * 1000.0, 1)
    return proc.returncode, wall_ms


def load_last_json(path):
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            lines = [ln.strip() for ln in f if ln.strip()]
        return json.loads(lines[-1]) if lines else None
    except (OSError, ValueError):
        return None


def cmd_run(args):
    names = []
    strata = {}
    if args.list:
        names, strata = load_file_list(args.list, set_filter=args.set)
    for n in args.names:
        if n not in names:
            names.append(n)
    if args.limit is not None:
        names = names[: args.limit]
    if not names:
        raise SystemExit("no ontologies selected")

    os.makedirs(args.out, exist_ok=True)
    log_path = os.path.join(args.out, "log.txt")
    meta = {
        "task": args.task,
        "host": platform.node(),
        "rounds": args.rounds,
        "repeat": args.repeat,
        "threads": args.threads,
        "timeoutSeconds": args.timeout,
        "memMax": args.mem_max,
        "scoped": not args.no_scope,
        "sparkles": args.sparkles,
        "konclude": args.konclude,
        "hermit": args.hermit,
        "hermitDir": args.hermit_dir,
        "files": names,
        "strata": strata,
    }
    with open(os.path.join(args.out, "run-meta.json"), "w", encoding="utf-8") as f:
        json.dump(meta, f, indent=2, sort_keys=True)
        f.write("\n")

    use_scope = not args.no_scope
    with open(log_path, "a", encoding="utf-8") as log_f:
        # Optional live HermiT reference pass (once per ontology, single-threaded)
        if args.hermit:
            h_dir = os.path.join(args.out, "hermit")
            os.makedirs(h_dir, exist_ok=True)
            h_env = os.environ.copy()
            h_env.setdefault("JAVA_OPTS", f"-Xms{args.hermit_heap} -Xmx{args.hermit_heap} -XX:+UseG1GC")
            for name in names:
                base = stem(name)
                inp = resolve_input_path(args.files_dir, name)
                out_ext = task_output_ext("hermit", args.task)
                out_file = os.path.join(h_dir, f"{base}{out_ext}")
                cmd = wrap_scoped(
                    hermit_command(args.hermit, args.task, inp, out_file=out_file),
                    args.timeout,
                    args.mem_max,
                    use_scope,
                )
                rc, wall_ms = run_one_process(
                    cmd,
                    os.path.join(h_dir, f"{base}.json"),
                    os.path.join(h_dir, f"{base}.err"),
                    env=h_env,
                )
                log_f.write(f"r1 hermit {base} t1 status={rc} wallMs={wall_ms}\n")
                log_f.flush()

        for rnd in range(1, args.rounds + 1):
            order = ("sparkles", "konclude") if rnd % 2 == 1 else ("konclude", "sparkles")
            for name in names:
                base = stem(name)
                inp = resolve_input_path(args.files_dir, name)
                for t in args.threads:
                    for tool in order:
                        tool_dir = os.path.join(args.out, f"r{rnd}", tool)
                        os.makedirs(tool_dir, exist_ok=True)
                        ext = task_output_ext(tool, args.task)
                        out_file = os.path.join(tool_dir, f"{base}.t{t}{ext}") if rnd == 1 else None
                        raw_file = None
                        if tool == "sparkles":
                            cmd = sparkles_command(
                                args.sparkles,
                                args.task,
                                t,
                                args.repeat,
                                inp,
                                out_file=out_file,
                                el_only=args.el_only,
                            )
                        else:
                            if rnd > 1:
                                raw_suffix = ".konclude.txt" if args.task == "consistency" else ".konclude.owx"
                                raw_file = os.path.join(tool_dir, f"{base}.t{t}{raw_suffix}")
                            cmd = konclude_command(
                                args.konclude,
                                args.task,
                                t,
                                inp,
                                out_file=out_file,
                                raw_file=raw_file,
                            )
                        wrapped = wrap_scoped(cmd, args.timeout, args.mem_max, use_scope)
                        rc, wall_ms = run_one_process(
                            wrapped,
                            os.path.join(tool_dir, f"{base}.t{t}.json"),
                            os.path.join(tool_dir, f"{base}.t{t}.err"),
                        )
                        if tool == "sparkles" and args.task == "consistency" and rnd == 1 and rc == 0:
                            rep = load_last_json(os.path.join(tool_dir, f"{base}.t{t}.json"))
                            if rep and out_file:
                                verdict = rep.get("consistency") or (
                                    "consistent" if rep.get("consistent") else "inconsistent"
                                )
                                with open(out_file, "w", encoding="utf-8") as cf:
                                    cf.write(f"{verdict}\n")
                        if raw_file and os.path.exists(raw_file):
                            try:
                                os.remove(raw_file)
                            except OSError:
                                pass
                        log_f.write(f"r{rnd} {tool} {base} t{t} status={rc} wallMs={wall_ms}\n")
                        log_f.flush()
        log_f.write("TIME-DONE\n")
    return 0


def parse_log_statuses(log_path):
    statuses = {}
    if not os.path.exists(log_path):
        return statuses
    with open(log_path, encoding="utf-8", errors="replace") as f:
        for line in f:
            parts = line.strip().split()
            if len(parts) < 5 or not parts[0].startswith("r"):
                continue
            rnd, tool, name, tpart = parts[0], parts[1], parts[2], parts[3]
            if not tpart.startswith("t"):
                continue
            for p in parts[4:]:
                if p.startswith("status="):
                    statuses[(rnd, tool, name, int(tpart[1:]))] = int(p.split("=", 1)[1])
    return statuses


def find_hermit_ref(hermit_dir, name, task):
    if not hermit_dir:
        return None
    exts = (".txt", ".ofn", ".owl") if task == "classification" else (
        (".cons", ".json", ".txt", ".ofn") if task == "consistency" else (".ofn", ".real", ".txt")
    )
    for ext in exts:
        p = os.path.join(hermit_dir, f"{name}{ext}")
        if os.path.exists(p) and os.path.getsize(p) > 0:
            return p
    return None


def judge_run(out_dir, task, hermit_dir=None, strict=False, out_path=None):
    statuses = parse_log_statuses(os.path.join(out_dir, "log.txt"))
    s_dir = os.path.join(out_dir, "r1", "sparkles")
    k_dir = os.path.join(out_dir, "r1", "konclude")
    if hermit_dir is None and os.path.isdir(os.path.join(out_dir, "hermit")):
        hermit_dir = os.path.join(out_dir, "hermit")
    pairs = sorted(
        {
            (f.rsplit(".t", 1)[0], int(f.rsplit(".t", 1)[1].split(".")[0]))
            for d in (s_dir, k_dir)
            if os.path.isdir(d)
            for f in os.listdir(d)
            if f.endswith(".json") and ".t" in f
        }
    )
    dl_oracle = _load_script("dl_oracle", os.path.join(HERE, "dl-oracle.py"))
    el_oracle_path = os.path.join(ROOT, "scripts", "el-oracle.py")
    ours_compare_path = os.path.join(HERE, "ours-compare.py")
    rows = []
    for name, threads in pairs:
        s_status = statuses.get(("r1", "sparkles", name, threads), 0)
        k_status = statuses.get(("r1", "konclude", name, threads), 0)
        s_json = os.path.join(s_dir, f"{name}.t{threads}.json")
        s_err = os.path.join(s_dir, f"{name}.t{threads}.err")
        s_ext = task_output_ext("sparkles", task)
        k_ext = task_output_ext("konclude", task)
        s_out = os.path.join(s_dir, f"{name}.t{threads}{s_ext}")
        k_out = os.path.join(k_dir, f"{name}.t{threads}{k_ext}")
        if task == "consistency" and not (os.path.exists(k_out) and os.path.getsize(k_out) > 0):
            k_json = os.path.join(k_dir, f"{name}.t{threads}.json")
            if k_status == 0 and os.path.exists(k_json) and os.path.getsize(k_json) > 0:
                k_out = k_json
        k_ref = k_out if (k_status == 0 and os.path.exists(k_out) and os.path.getsize(k_out) > 0) else ""
        h_ref = find_hermit_ref(hermit_dir, name, task) or ""
        oc_cmd = [
            sys.executable,
            "-I",
            ours_compare_path,
            "--task",
            task,
            "--status",
            str(s_status),
            "--name",
            name,
            "--hermit",
            h_ref,
            "--konclude",
            k_ref,
            "--report",
            s_json,
            "--stderr",
            s_err,
        ]
        if task == "classification":
            oc_cmd += ["--taxonomy", s_out]
        elif task == "realization":
            oc_cmd += ["--realization", s_out]
        sj = json.loads(subprocess.check_output(oc_cmd, text=True))

        if not k_ref:
            kj = {"outcome": "failed", "status": k_status}
        elif not h_ref:
            kj = {"outcome": "no-reference"}
        elif task == "classification":
            eo_cmd = [sys.executable, "-I", el_oracle_path]
            if strict:
                eo_cmd.append("--strict")
            eo_cmd += [h_ref, k_ref]
            proc = subprocess.run(eo_cmd, capture_output=True, text=True)
            kj = json.loads(proc.stdout)
            kj["outcome"] = "equal" if proc.returncode == 0 else "differs"
        elif task == "consistency":
            kj = dl_oracle.compare_consistency(h_ref, k_ref)
            kj["outcome"] = "equal" if kj["agree"] else "differs"
        else:
            kj = dl_oracle.compare_realization(h_ref, k_ref, strict=strict)
            kj["outcome"] = "equal" if kj["agree"] else "differs"

        rows.append(
            {
                "task": task,
                "name": name,
                "threads": threads,
                "reference": "hermit" if h_ref else ("konclude" if k_ref else "none"),
                "sparkles": sj,
                "konclude": kj,
            }
        )
    target = out_path or os.path.join(out_dir, "judge.jsonl")
    with open(target, "w", encoding="utf-8") as f:
        for r in rows:
            f.write(json.dumps(r) + "\n")
    return rows


def sparkles_round_times(report, task):
    """Return `(reason_ms, process_ms)` from one Sparkles `el_classify` JSON report."""
    if not report:
        return None, None
    read_ms = report.get("readMs")
    if task == "realization":
        med = report.get("totalReasonMedianMs")
        if med is None and report.get("classifyMedianMs") is not None:
            med = report["classifyMedianMs"] + (report.get("realizeMedianMs") or 0.0)
        first_c = report.get("classifyMs", [None])[0]
        first_r = report.get("realizeMs", [0.0])[0] if report.get("realizeMs") else 0.0
        proc = (read_ms + first_c + first_r) if (read_ms is not None and first_c is not None) else None
        return med, proc
    med = report.get("classifyMedianMs")
    first_c = report.get("classifyMs", [None])[0]
    proc = (read_ms + first_c) if (read_ms is not None and first_c is not None) else None
    return med, proc


def konclude_round_times(report, task):
    """Return `(reason_ms, process_ms)` from one `konclude.py run` JSON report."""
    if not report:
        return None, None
    key = {"classification": "classifyMs", "consistency": "consistencyMs", "realization": "realizeMs"}[task]
    xs = report.get(key)
    reason = xs[0] if xs and xs[0] is not None else None
    ws = report.get("wallMs")
    wall = ws[0] if ws and ws[0] is not None else None
    return reason, wall


def analyze_run(out_dir, task, judge_path=None, strata_path=None, rows_path=None):
    judge_file = judge_path or os.path.join(out_dir, "judge.jsonl")
    judge = {}
    if os.path.exists(judge_file):
        with open(judge_file, encoding="utf-8") as f:
            for line in f:
                if line.strip():
                    j = json.loads(line)
                    judge[(j["name"], j["threads"])] = j
    strata = {}
    meta_path = os.path.join(out_dir, "run-meta.json")
    if os.path.exists(meta_path):
        with open(meta_path, encoding="utf-8") as mf:
            meta = json.load(mf)
        for k, v in meta.get("strata", {}).items():
            strata[stem(k)] = v
    if strata_path:
        _, loaded = load_file_list(strata_path)
        for k, v in loaded.items():
            strata[stem(k)] = v

    rounds = sorted(
        (d for d in os.listdir(out_dir) if d.startswith("r") and d[1:].isdigit()),
        key=lambda d: int(d[1:]),
    )
    r1_s = os.path.join(out_dir, "r1", "sparkles")
    r1_k = os.path.join(out_dir, "r1", "konclude")
    pairs = sorted(
        {
            (f.rsplit(".t", 1)[0], int(f.rsplit(".t", 1)[1].split(".")[0]))
            for d in (r1_s, r1_k)
            if os.path.isdir(d)
            for f in os.listdir(d)
            if f.endswith(".json") and ".t" in f
        }
    )
    rows = []
    for name, threads in pairs:
        s_ms, k_ms, sp_ms, kp_ms = [], [], [], []
        sr = None
        for r in rounds:
            a = load_last_json(os.path.join(out_dir, r, "sparkles", f"{name}.t{threads}.json"))
            b = load_last_json(os.path.join(out_dir, r, "konclude", f"{name}.t{threads}.json"))
            sm, sp = sparkles_round_times(a, task)
            km, kp = konclude_round_times(b, task)
            s_ms.append(sm)
            k_ms.append(km)
            if sp is not None:
                sp_ms.append(sp)
            if kp is not None:
                kp_ms.append(kp)
            if a and sr is None:
                sr = a
        row = {
            "task": task,
            "name": name,
            "stratum": strata.get(name, "unknown"),
            "threads": threads,
            "rounds": len(rounds),
            "sparklesMs": s_ms,
            "koncludeMs": k_ms,
            "sparklesProcessMs": sp_ms,
            "koncludeProcessMs": kp_ms,
        }
        if s_ms and k_ms and all(x is not None for x in s_ms + k_ms):
            ms = statistics.median(s_ms)
            mk = statistics.median(k_ms)
            row["sparklesMedianMs"] = ms
            row["koncludeMedianMs"] = mk
            row["ratio"] = (ms / mk) if mk > 0 else None
            row["slowerEveryRound"] = all(a > b for a, b in zip(s_ms, k_ms))
            row["fasterEveryRound"] = all(a < b for a, b in zip(s_ms, k_ms))
        if len(sp_ms) == len(rounds) and len(kp_ms) == len(rounds) and rounds:
            row["sparklesProcessMedianMs"] = statistics.median(sp_ms)
            row["koncludeProcessMedianMs"] = statistics.median(kp_ms)
            row["processRatio"] = (
                row["sparklesProcessMedianMs"] / row["koncludeProcessMedianMs"]
                if row["koncludeProcessMedianMs"] > 0
                else None
            )
        if sr:
            for key in (
                "classes", "individuals", "classAssertions", "axioms", "complete",
                "consistency", "outside", "outsideHorn", "hornOverBudget",
                "dlAttemptOver", "conclusions", "peakRssKib", "readMs", "tier",
            ):
                if key in sr:
                    row[key] = sr[key]
        j = judge.get((name, threads), {})
        row["sparklesOutcome"] = j.get("sparkles", {}).get("outcome")
        row["koncludeOutcome"] = j.get("konclude", {}).get("outcome")
        row["reference"] = j.get("reference")
        rows.append(row)

    target = rows_path or os.path.join(out_dir, "rows.jsonl")
    with open(target, "w", encoding="utf-8") as f:
        for row in rows:
            f.write(json.dumps(row) + "\n")
    return rows


def fmt_num(x):
    if x is None:
        return "–"
    if x >= 1000:
        return f"{x:,.0f}"
    if x >= 100:
        return f"{x:.0f}"
    if x >= 10:
        return f"{x:.1f}"
    return f"{x:.2f}"


def geomean(xs):
    pos = [x for x in xs if x is not None and x > 0]
    if not pos:
        return None
    return math.exp(sum(math.log(x) for x in pos) / len(pos))


def format_markdown(rows, task):
    lines = []
    threads_list = sorted({r["threads"] for r in rows})
    strata_list = sorted({r.get("stratum", "unknown") for r in rows})

    lines.append(f"### ORE 2015 DL {task} summary")
    lines.append("")
    lines.append(
        "| Stratum | Threads | Files | Timed | Equal | Sound | Unsound | Differs | "
        "Reason geomean | Reason median | Process geomean | Slower every round | Faster every round |"
    )
    lines.append("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
    for t in threads_list:
        for st in strata_list + ["all"]:
            sub = [
                r for r in rows
                if r["threads"] == t and (st == "all" or r.get("stratum", "unknown") == st)
            ]
            if not sub:
                continue
            timed = [r for r in sub if r.get("ratio") is not None]
            g = geomean([r["ratio"] for r in timed])
            med = statistics.median(r["ratio"] for r in timed) if timed else None
            gp = geomean([r.get("processRatio") for r in timed])
            eq = sum(1 for r in sub if r.get("sparklesOutcome") == "equal")
            snd = sum(1 for r in sub if r.get("sparklesOutcome") == "sound")
            uns = sum(1 for r in sub if r.get("sparklesOutcome") == "unsound")
            dif = sum(1 for r in sub if r.get("sparklesOutcome") == "differs")
            slow = sum(1 for r in timed if r.get("slowerEveryRound"))
            fast = sum(1 for r in timed if r.get("fasterEveryRound"))
            label = "**all**" if st == "all" else f"`{st}`"
            lines.append(
                f"| {label} | {t} | {len(sub)} | {len(timed)} | {eq} | {snd} | {uns} | {dif} | "
                f"{fmt_num(g)} | {fmt_num(med)} | {fmt_num(gp)} | {slow} | {fast} |"
            )

    lines.append("")
    lines.append(
        "| Ontology | Stratum | Threads | Sparkles ms | Konclude ms | Ratio | "
        "Slower every round | Sparkles process ms | Konclude process ms | Sparkles | Konclude |"
    )
    lines.append("|---|---|---:|---:|---:|---:|---|---:|---:|---|---|")
    for r in sorted(rows, key=lambda x: (x["name"], x["threads"])):
        slower = "–" if r.get("ratio") is None else ("yes" if r.get("slowerEveryRound") else "no")
        lines.append(
            f"| `{r['name']}` | `{r.get('stratum', 'unknown')}` | {r['threads']} | "
            f"{fmt_num(r.get('sparklesMedianMs'))} | {fmt_num(r.get('koncludeMedianMs'))} | "
            f"{fmt_num(r.get('ratio'))} | {slower} | "
            f"{fmt_num(r.get('sparklesProcessMedianMs'))} | {fmt_num(r.get('koncludeProcessMedianMs'))} | "
            f"{r.get('sparklesOutcome') or '–'} | {r.get('koncludeOutcome') or '–'} |"
        )
    return "\n".join(lines) + "\n"


def build_parser():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)

    r = sub.add_parser("run")
    r.add_argument("--task", choices=TASKS, required=True)
    r.add_argument("--sparkles", required=True)
    r.add_argument("--konclude", required=True)
    r.add_argument("--files-dir", required=True)
    r.add_argument("--out", required=True)
    r.add_argument("--list")
    r.add_argument("--set", choices=("dev", "heldout", "final"))
    r.add_argument("--hermit")
    r.add_argument("--hermit-dir")
    r.add_argument("--hermit-heap", default="4g")
    r.add_argument("--threads", type=parse_threads, default=[1, 4])
    r.add_argument("--rounds", type=int, default=3)
    r.add_argument("--repeat", type=int, default=3)
    r.add_argument("--timeout", type=int, default=900)
    r.add_argument("--mem-max", default="13G")
    r.add_argument("--no-scope", action="store_true")
    r.add_argument("--el-only", action="store_true")
    r.add_argument("--limit", type=int)
    r.add_argument("names", nargs="*")

    j = sub.add_parser("judge")
    j.add_argument("--task", choices=TASKS, required=True)
    j.add_argument("--out", required=True)
    j.add_argument("--hermit-dir")
    j.add_argument("--strict", action="store_true")
    j.add_argument("--judge-out")

    a = sub.add_parser("analyze")
    a.add_argument("--task", choices=TASKS, required=True)
    a.add_argument("--out", required=True)
    a.add_argument("--judge")
    a.add_argument("--strata")
    a.add_argument("--rows")

    f = sub.add_parser("format")
    f.add_argument("--task", choices=TASKS, required=True)
    f.add_argument("rows_path")
    return ap


def main(argv=None):
    ap = build_parser()
    args = ap.parse_args(argv)
    if args.cmd == "run":
        if args.rounds < 1 or args.repeat < 1:
            ap.error("--rounds and --repeat must be positive")
        return cmd_run(args)
    if args.cmd == "judge":
        judge_run(args.out, args.task, hermit_dir=args.hermit_dir, strict=args.strict, out_path=args.judge_out)
        return 0
    if args.cmd == "analyze":
        rows = analyze_run(args.out, args.task, judge_path=args.judge, strata_path=args.strata, rows_path=args.rows)
        sys.stdout.write(format_markdown(rows, args.task))
        return 0
    with open(args.rows_path, encoding="utf-8") as rf:
        rows = [json.loads(ln) for ln in rf if ln.strip()]
    sys.stdout.write(format_markdown(rows, args.task))
    return 0


if __name__ == "__main__":
    sys.exit(main())
