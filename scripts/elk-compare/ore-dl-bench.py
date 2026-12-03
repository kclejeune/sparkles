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
- Both arms run their native executable directly under the same scope wrapper and write
  their native task output in every round (`--taxonomy`/`--realization`/`--output` for
  Sparkles; `-o` raw output for Konclude). Canonical conversion of Konclude's round-one
  raw output runs after the timed command finishes, and temporary outputs are removed
  after each round.
- Paired cross-engine speedup ratios (`wallRatio`) compare aligned outer process wall
  times (`wallMs` from `log.txt`) when `--repeat 1` and `wallAligned` is true. Per-engine
  internal metrics (`sparklesMedianMs`, `koncludeMedianMs`, `sparklesProcessMedianMs`,
  `koncludeProcessMedianMs`) have different output-writing boundaries across engines and
  are reported strictly as diagnostics without cross-engine ratios.
- Published parity and speedup summaries include only accepted, complete, judged-equal
  pairs whose rounds all exited cleanly with valid, complete reports and a current
  `runId`-matched judge verdict; coverage and rejected rows are reported separately.
"""

import argparse
import csv
import importlib.util
import json
import math
import os
import platform
import re
import shutil
import statistics
import subprocess
import sys
import time
import uuid
import xml.etree.ElementTree as ET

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
        else:
            cmd += ["--output", out_file]
    cmd.append(input_path)
    return cmd


def konclude_raw_command(binary, task, threads, input_path, raw_file):
    """Direct native Konclude invocation with no Python wrapper or canonical conversion."""
    return [binary, task, "-w", str(threads), "-v", "-i", input_path, "-o", raw_file]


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


def run_one_process(cmd, out_json_path, err_path, env=None, combine_output_to_err=False):
    t0 = time.monotonic()
    if combine_output_to_err:
        with open(err_path, "wb") as err_f:
            proc = subprocess.run(cmd, stdout=err_f, stderr=subprocess.STDOUT, env=env)
    else:
        with open(out_json_path, "wb") as out_f, open(err_path, "wb") as err_f:
            proc = subprocess.run(cmd, stdout=out_f, stderr=err_f, env=env)
    wall_ms = round((time.monotonic() - t0) * 1000.0, 1)
    return proc.returncode, wall_ms


def _finalize_konclude_round(
    konclude_mod, task, input_path, threads, raw_file, out_file, json_path, err_path,
    rc, wall_ms, convert_canonical,
):
    """Validate Konclude's log and fresh raw output after the timed command stops,
    run canonical conversion on round 1 only, write the JSON report, and clean up raw."""
    def _fail(msg):
        try:
            with open(err_path, "a", encoding="utf-8") as ef:
                ef.write(f"\n{msg}\n")
        except OSError:
            pass
        _remove_if_exists(raw_file)
        if convert_canonical:
            _remove_if_exists(out_file)
        _remove_if_exists(json_path)
        return 1

    if rc != 0:
        _remove_if_exists(raw_file)
        if convert_canonical:
            _remove_if_exists(out_file)
        return rc
    try:
        with open(err_path, encoding="utf-8", errors="replace") as ef:
            log_text = ef.read()
    except OSError as exc:
        return _fail(f"could not read Konclude log: {exc}")
    try:
        konclude_mod.check_konclude_log(log_text)
    except ValueError as exc:
        return _fail(f"Konclude failed to load ontology: {exc}")
    if not konclude_mod.is_non_blank_file(raw_file):
        return _fail(f"Konclude did not write a fresh non-blank raw output file: {raw_file}")

    parse_ms = konclude_mod.log_ms(log_text, r"[Oo]ntology parsed in (\d+(?:\.\d+)?) ms")
    total_ms = konclude_mod.log_ms(log_text, r"Total processing time: (\d+(?:\.\d+)?) ms")
    reason_ms = (total_ms - parse_ms) if (total_ms is not None and parse_ms is not None) else None

    if task == "classification":
        try:
            consistent, classes, unsat = (
                konclude_mod.convert(raw_file, out_file, input_path)
                if convert_canonical and out_file
                else (None, None, None)
            )
        except (OSError, ValueError, ET.ParseError) as exc:
            return _fail(f"Konclude classification output invalid: {exc}")
        rep = {
            "input": input_path,
            "reasoner": "Konclude",
            "threads": threads,
            "classes": classes,
            "consistent": consistent,
            "unsatisfiable": unsat,
            "wallMs": [wall_ms],
            "parseMs": [parse_ms],
            "totalMs": [total_ms],
            "classifyMs": [reason_ms],
            "medianWallMs": wall_ms,
            "medianParseMs": parse_ms,
            "medianClassifyMs": reason_ms,
            "raw": raw_file,
        }
    elif task == "consistency":
        try:
            consistent = konclude_mod.parse_consistency(raw_file, log_text)
        except (OSError, ValueError) as exc:
            return _fail(f"Konclude consistency output invalid: {exc}")
        if convert_canonical and out_file:
            with open(out_file, "w", encoding="utf-8") as cf:
                cf.write("consistent\n" if consistent else "inconsistent\n")
        rep = {
            "task": "consistency",
            "input": input_path,
            "reasoner": "Konclude",
            "threads": threads,
            "consistent": consistent,
            "wallMs": [wall_ms],
            "parseMs": [parse_ms],
            "totalMs": [total_ms],
            "consistencyMs": [reason_ms],
            "medianWallMs": wall_ms,
            "medianParseMs": parse_ms,
            "medianConsistencyMs": reason_ms,
            "raw": raw_file,
        }
    else:
        log_inc = bool(re.search(r"\bis inconsistent\.", log_text))
        try:
            if convert_canonical and out_file:
                consistent, ind_count, assertion_count = konclude_mod.convert_realization(
                    raw_file, out_file, input_path, log_inconsistent=log_inc
                )
            else:
                consistent, ind_count, assertion_count = (not log_inc, None, None)
        except (OSError, ValueError, ET.ParseError) as exc:
            return _fail(f"Konclude realization output invalid: {exc}")
        rep = {
            "task": "realization",
            "input": input_path,
            "reasoner": "Konclude",
            "threads": threads,
            "consistent": consistent,
            "individuals": ind_count,
            "classAssertions": assertion_count,
            "wallMs": [wall_ms],
            "parseMs": [parse_ms],
            "totalMs": [total_ms],
            "realizeMs": [reason_ms],
            "medianWallMs": wall_ms,
            "medianParseMs": parse_ms,
            "medianRealizeMs": reason_ms,
            "raw": raw_file,
        }
    with open(json_path, "w", encoding="utf-8") as jf:
        json.dump(rep, jf)
        jf.write("\n")
    _remove_if_exists(raw_file)
    return 0


def load_last_json(path):
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            lines = [ln.strip() for ln in f if ln.strip()]
        return json.loads(lines[-1]) if lines else None
    except (OSError, ValueError):
        return None


def _remove_if_exists(path):
    if not path:
        return
    try:
        os.unlink(path)
    except FileNotFoundError:
        pass


def _load_run_meta(out_dir):
    meta_path = os.path.join(out_dir, "run-meta.json")
    if not os.path.exists(meta_path):
        return None
    try:
        with open(meta_path, encoding="utf-8") as mf:
            return json.load(mf)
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
    run_id = uuid.uuid4().hex[:16]
    meta = {
        "runId": run_id,
        "task": args.task,
        "host": platform.node(),
        "rounds": args.rounds,
        "repeat": args.repeat,
        "wallAligned": True,
        "outputPolicy": "native-every-round",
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

    konclude_mod = _load_script("konclude_bench", os.path.join(HERE, "konclude.py"))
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
                h_json = os.path.join(h_dir, f"{base}.json")
                h_err = os.path.join(h_dir, f"{base}.err")
                for stale in (out_file, h_json, h_err):
                    _remove_if_exists(stale)
                cmd = wrap_scoped(
                    hermit_command(args.hermit, args.task, inp, out_file=out_file),
                    args.timeout,
                    args.mem_max,
                    use_scope,
                )
                rc, wall_ms = run_one_process(cmd, h_json, h_err, env=h_env)
                log_f.write(f"r1 hermit {base} t1 status={rc} wallMs={wall_ms} runId={run_id}\n")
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
                        json_path = os.path.join(tool_dir, f"{base}.t{t}.json")
                        err_path = os.path.join(tool_dir, f"{base}.t{t}.err")
                        out_file = os.path.join(tool_dir, f"{base}.t{t}{ext}")
                        if tool == "sparkles":
                            # Write native task output inside el_classify in every round for
                            # all three tasks; remove round 2+ temp files after timing stops.
                            temp_sparkles_out = out_file if rnd > 1 else None
                            for stale in (out_file, json_path, err_path):
                                _remove_if_exists(stale)
                            cmd = sparkles_command(
                                args.sparkles,
                                args.task,
                                t,
                                args.repeat,
                                inp,
                                out_file=out_file,
                                el_only=args.el_only,
                            )
                            wrapped = wrap_scoped(cmd, args.timeout, args.mem_max, use_scope)
                            rc, wall_ms = run_one_process(wrapped, json_path, err_path)
                            _remove_if_exists(temp_sparkles_out)
                        else:
                            # Run native Konclude directly in every round with -o raw_file so
                            # outer wallMs includes parse+reason+native-write with zero Python
                            # wrapper or canonical-conversion overhead; convert round 1 after.
                            raw_suffix = ".konclude.txt" if args.task == "consistency" else ".konclude.owx"
                            raw_file = os.path.join(tool_dir, f"{base}.t{t}{raw_suffix}")
                            implicit_raw = f"{out_file}{raw_suffix}"
                            for stale in (out_file, raw_file, implicit_raw, json_path, err_path):
                                _remove_if_exists(stale)
                            cmd = konclude_raw_command(args.konclude, args.task, t, inp, raw_file)
                            wrapped = wrap_scoped(cmd, args.timeout, args.mem_max, use_scope)
                            rc, wall_ms = run_one_process(
                                wrapped, json_path, err_path, combine_output_to_err=True
                            )
                            rc = _finalize_konclude_round(
                                konclude_mod,
                                args.task,
                                inp,
                                t,
                                raw_file,
                                out_file,
                                json_path,
                                err_path,
                                rc,
                                wall_ms,
                                convert_canonical=(rnd == 1),
                            )
                        log_f.write(f"r{rnd} {tool} {base} t{t} status={rc} wallMs={wall_ms} runId={run_id}\n")
                        log_f.flush()
        log_f.write("TIME-DONE\n")
    return 0


def parse_log_entries(log_path, run_id=None):
    """Parse `(statuses, wall_ms_map, has_hermit_entries)` from `log.txt`.

    When `run_id` is given (from `run-meta.json`), only entries tagged with that `runId`
    are returned so stale artifacts from an earlier run in the same directory are ignored.
    """
    statuses = {}
    wall_ms = {}
    has_hermit = False
    if not os.path.exists(log_path):
        return statuses, wall_ms, has_hermit
    with open(log_path, encoding="utf-8", errors="replace") as f:
        for line in f:
            parts = line.strip().split()
            if len(parts) < 5 or not parts[0].startswith("r"):
                continue
            rnd, tool, name, tpart = parts[0], parts[1], parts[2], parts[3]
            if not tpart.startswith("t") or not tpart[1:].isdigit():
                continue
            entry_run_id = None
            entry_status = None
            entry_wall = None
            for p in parts[4:]:
                if p.startswith("status="):
                    try:
                        entry_status = int(p.split("=", 1)[1])
                    except ValueError:
                        pass
                elif p.startswith("wallMs="):
                    try:
                        entry_wall = float(p.split("=", 1)[1])
                    except ValueError:
                        pass
                elif p.startswith("runId="):
                    entry_run_id = p.split("=", 1)[1]
            if run_id is not None and entry_run_id != run_id:
                continue
            key = (rnd, tool, name, int(tpart[1:]))
            if tool == "hermit":
                has_hermit = True
            if entry_status is not None:
                statuses[key] = entry_status
            if entry_wall is not None:
                wall_ms[key] = entry_wall
    return statuses, wall_ms, has_hermit


def parse_log_statuses(log_path, run_id=None):
    return parse_log_entries(log_path, run_id=run_id)[0]


def _report_confirms_empty_realization(report):
    """Return True iff `report` explicitly confirms `consistent is True` (without an
    inconsistent/unknown consistency status) and integer `individuals == 0`."""
    if not isinstance(report, dict):
        return False
    if report.get("consistent") is not True:
        return False
    if "consistency" in report and report.get("consistency") != "consistent":
        return False
    inds = report.get("individuals")
    return type(inds) is int and inds == 0


def _is_blank_file(path):
    """Return True iff `path` contains zero non-whitespace characters."""
    with open(path, encoding="utf-8", errors="replace") as f:
        for chunk in iter(lambda: f.read(65536), ""):
            if chunk.strip():
                return False
    return True


def _valid_realization_file(path, report=None, require_report_for_empty=True):
    """Admit a realization file with substantive (non-whitespace) content, or a blank/0-byte
    realization file backed by a clean report explicitly confirming `consistent is True` and
    integer `individuals == 0`."""
    if not path or not os.path.isfile(path):
        return False
    try:
        blank = _is_blank_file(path)
    except OSError:
        return False
    if not blank:
        return True
    if report is None:
        return not require_report_for_empty
    return _report_confirms_empty_realization(report)


def find_hermit_ref(hermit_dir, name, task, live_status=None, is_live=False, require_live_status=False):
    if not hermit_dir:
        return None
    if is_live:
        if live_status is not None and live_status != 0:
            return None
        if require_live_status and live_status != 0:
            return None
        # Bind live HermiT strictly to the exact artifact extension written for this task so
        # a stale alternate file (e.g. `.txt` alongside live `.ofn`) can never be selected.
        exts = (task_output_ext("hermit", task),)
    else:
        exts = (".txt", ".ofn", ".owl") if task == "classification" else (
            (".cons", ".json", ".txt", ".ofn") if task == "consistency" else (".ofn", ".real", ".txt")
        )
    h_rep = load_last_json(os.path.join(hermit_dir, f"{name}.json"))
    for ext in exts:
        p = os.path.join(hermit_dir, f"{name}{ext}")
        if not os.path.isfile(p):
            continue
        if task == "realization":
            if _valid_realization_file(p, h_rep, require_report_for_empty=True):
                return p
        elif os.path.getsize(p) > 0:
            return p
    return None


def judge_run(out_dir, task, hermit_dir=None, strict=False, out_path=None):
    meta = _load_run_meta(out_dir)
    if meta and meta.get("task") and meta["task"] != task:
        raise ValueError(f"run-meta.json task {meta['task']!r} does not match requested task {task!r}")
    run_id = meta.get("runId") if meta else None
    log_path = os.path.join(out_dir, "log.txt")
    has_log = os.path.exists(log_path)
    statuses, _, has_hermit_log = parse_log_entries(log_path, run_id=run_id)
    s_dir = os.path.join(out_dir, "r1", "sparkles")
    k_dir = os.path.join(out_dir, "r1", "konclude")

    is_live_hermit = False
    require_live_hermit_status = False
    if hermit_dir is not None:
        is_live_hermit = False
    elif meta is not None:
        if meta.get("hermit"):
            hermit_dir = os.path.join(out_dir, "hermit")
            is_live_hermit = True
            require_live_hermit_status = True
        elif meta.get("hermitDir"):
            hermit_dir = meta["hermitDir"]
            is_live_hermit = False
    elif os.path.isdir(os.path.join(out_dir, "hermit")):
        hermit_dir = os.path.join(out_dir, "hermit")
        is_live_hermit = True
        require_live_hermit_status = has_hermit_log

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
        default_status = -1 if (has_log or run_id is not None) else 0
        s_status = statuses.get(("r1", "sparkles", name, threads), default_status)
        k_status = statuses.get(("r1", "konclude", name, threads), default_status)
        s_json = os.path.join(s_dir, f"{name}.t{threads}.json")
        s_err = os.path.join(s_dir, f"{name}.t{threads}.err")
        s_ext = task_output_ext("sparkles", task)
        k_ext = task_output_ext("konclude", task)
        s_out = os.path.join(s_dir, f"{name}.t{threads}{s_ext}")
        k_out = os.path.join(k_dir, f"{name}.t{threads}{k_ext}")
        k_json_path = os.path.join(k_dir, f"{name}.t{threads}.json")
        k_rep = load_last_json(k_json_path)

        if task == "consistency":
            if not (os.path.isfile(k_out) and os.path.getsize(k_out) > 0):
                if k_status == 0 and os.path.isfile(k_json_path) and os.path.getsize(k_json_path) > 0:
                    k_out = k_json_path
            k_ref = k_out if (k_status == 0 and os.path.isfile(k_out) and os.path.getsize(k_out) > 0) else ""
        elif task == "realization":
            k_ref = (
                k_out
                if (k_status == 0 and _valid_realization_file(k_out, k_rep, require_report_for_empty=True))
                else ""
            )
        else:
            k_ref = k_out if (k_status == 0 and os.path.isfile(k_out) and os.path.getsize(k_out) > 0) else ""

        h_status = statuses.get(("r1", "hermit", name, 1))
        h_ref = (
            find_hermit_ref(
                hermit_dir,
                name,
                task,
                live_status=h_status,
                is_live=is_live_hermit,
                require_live_status=require_live_hermit_status,
            )
            or ""
        )
        h_json_path = os.path.join(hermit_dir, f"{name}.json") if hermit_dir else ""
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
            "--hermit-report",
            h_json_path if h_ref else "",
            "--konclude",
            k_ref,
            "--konclude-report",
            k_json_path if k_ref else "",
            "--report",
            s_json,
            "--stderr",
            s_err,
        ]
        if strict:
            oc_cmd.append("--strict")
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
            try:
                kj = dl_oracle.compare_consistency(h_ref, k_ref)
                kj["outcome"] = "equal" if kj["agree"] else "differs"
            except (OSError, ValueError) as exc:
                kj = {"outcome": "failed", "why": str(exc)}
        else:
            try:
                kj = dl_oracle.compare_realization(
                    h_ref,
                    k_ref,
                    strict=strict,
                    ref_report=h_json_path if (h_json_path and os.path.isfile(h_json_path)) else None,
                    other_report=k_json_path if os.path.isfile(k_json_path) else None,
                )
                if kj["agree"]:
                    if kj.get("exactSignature"):
                        kj["signatureAgreement"] = "exact"
                        kj["outcome"] = "equal"
                    else:
                        kj["signatureAgreement"] = "common"
                        kj["outcome"] = "equal-common"
                else:
                    if kj.get("exactSignature"):
                        kj["signatureAgreement"] = "exact"
                    elif kj.get("individuals", 0) == 0 and (
                        kj.get("onlyReference", 0) or kj.get("onlyOurs", 0)
                    ):
                        kj["signatureAgreement"] = "disjoint"
                    else:
                        kj["signatureAgreement"] = "mismatch"
                    kj["outcome"] = "differs"
            except (OSError, ValueError) as exc:
                kj = {"outcome": "failed", "why": str(exc)}

        j_row = {
            "task": task,
            "name": name,
            "threads": threads,
            "reference": "hermit" if h_ref else ("konclude" if k_ref else "none"),
            "sparkles": sj,
            "konclude": kj,
        }
        if run_id is not None:
            j_row["runId"] = run_id
        rows.append(j_row)
    target = out_path or os.path.join(out_dir, "judge.jsonl")
    with open(target, "w", encoding="utf-8") as f:
        for r in rows:
            f.write(json.dumps(r) + "\n")
    return rows


def sparkles_round_times(report, task):
    """Return `(reason_ms, inner_process_ms)` diagnostic timings from one Sparkles `el_classify` JSON report.

    These internal timings stop before rendering/writing output (unlike Konclude's internal
    `totalMs`) and are reported strictly as per-engine diagnostics without cross-engine ratios.
    """
    if not isinstance(report, dict):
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
    """Return `(reason_ms, inner_process_ms)` diagnostic timings from one Konclude JSON report.

    Konclude's internal `totalMs` (and `totalMs - parseMs`) includes writing its raw output,
    so these metrics are reported strictly as per-engine diagnostics without cross-engine ratios.
    Aligned cross-engine ratios use outer process `wallMs` from `log.txt`.
    """
    if not isinstance(report, dict):
        return None, None
    key = {"classification": "classifyMs", "consistency": "consistencyMs", "realization": "realizeMs"}[task]
    xs = report.get(key)
    reason = xs[0] if xs and xs[0] is not None else None
    ts = report.get("totalMs")
    total = ts[0] if ts and ts[0] is not None else None
    if total is None and reason is not None:
        ps = report.get("parseMs")
        parse = ps[0] if ps and ps[0] is not None else None
        if parse is not None:
            total = parse + reason
    return reason, total


def _is_sparkles_complete(report):
    if not isinstance(report, dict):
        return False
    if report.get("complete") is not True:
        return False
    return not bool(
        report.get("outside", 0)
        or report.get("rules", 0)
        or report.get("partial")
        or report.get("dlRootedDeclined")
    )


def analyze_run(out_dir, task, judge_path=None, strata_path=None, rows_path=None):
    meta = _load_run_meta(out_dir)
    if meta and meta.get("task") and meta["task"] != task:
        raise ValueError(f"run-meta.json task {meta['task']!r} does not match requested task {task!r}")
    run_id = meta.get("runId") if meta else None
    repeat = meta.get("repeat", 1) if meta else 1
    wall_aligned = bool(meta and meta.get("wallAligned") is True)
    outer_wall_comparable = (repeat == 1) and wall_aligned

    judge_file = judge_path or os.path.join(out_dir, "judge.jsonl")
    judge = {}
    stale_judge = set()
    if os.path.exists(judge_file):
        with open(judge_file, encoding="utf-8") as f:
            for line in f:
                if line.strip():
                    j = json.loads(line)
                    key = (j["name"], j["threads"])
                    j_task = j.get("task")
                    j_run_id = j.get("runId")
                    if meta is not None:
                        if j_task != task:
                            stale_judge.add(key)
                            continue
                    elif j_task is not None and j_task != task:
                        stale_judge.add(key)
                        continue
                    if run_id is not None:
                        if j_run_id != run_id:
                            stale_judge.add(key)
                            continue
                    elif j_run_id is not None:
                        stale_judge.add(key)
                        continue
                    judge[key] = j
                    stale_judge.discard(key)

    strata = {}
    if meta:
        for k, v in meta.get("strata", {}).items():
            strata[stem(k)] = v
    if strata_path:
        _, loaded = load_file_list(strata_path)
        for k, v in loaded.items():
            strata[stem(k)] = v

    log_path = os.path.join(out_dir, "log.txt")
    has_log = os.path.exists(log_path)
    statuses, wall_map, _ = parse_log_entries(log_path, run_id=run_id)

    discovered_rounds = sorted(
        (d for d in os.listdir(out_dir) if d.startswith("r") and d[1:].isdigit()),
        key=lambda d: int(d[1:]),
    )
    if meta and isinstance(meta.get("rounds"), int) and meta["rounds"] > 0:
        rounds = [f"r{i}" for i in range(1, meta["rounds"] + 1)]
    else:
        rounds = discovered_rounds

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
        s_ms, k_ms, sp_ms, kp_ms, sw_ms, kw_ms = [], [], [], [], [], []
        s_statuses, k_statuses = [], []
        s_reports, k_reports = [], []
        sr = None
        for r in rounds:
            default_st = -1 if (has_log or run_id is not None) else 0
            st_s = statuses.get((r, "sparkles", name, threads), default_st)
            st_k = statuses.get((r, "konclude", name, threads), default_st)
            s_statuses.append(st_s)
            k_statuses.append(st_k)
            a = load_last_json(os.path.join(out_dir, r, "sparkles", f"{name}.t{threads}.json")) if st_s == 0 else None
            b = load_last_json(os.path.join(out_dir, r, "konclude", f"{name}.t{threads}.json")) if st_k == 0 else None
            s_reports.append(a)
            k_reports.append(b)
            sm, sp = sparkles_round_times(a, task)
            km, kp = konclude_round_times(b, task)
            s_ms.append(sm)
            k_ms.append(km)
            if sp is not None:
                sp_ms.append(sp)
            if kp is not None:
                kp_ms.append(kp)
            sw = wall_map.get((r, "sparkles", name, threads)) if st_s == 0 else None
            kw = wall_map.get((r, "konclude", name, threads)) if st_k == 0 else None
            if sw is not None:
                sw_ms.append(sw)
            if kw is not None:
                kw_ms.append(kw)
            if isinstance(a, dict) and sr is None:
                sr = a
        all_rounds_ok = bool(rounds) and all(st == 0 for st in s_statuses) and all(st == 0 for st in k_statuses)
        all_reports_valid = (
            bool(rounds)
            and all(isinstance(a, dict) for a in s_reports)
            and all(isinstance(b, dict) for b in k_reports)
        )
        sparkles_complete = bool(rounds) and all(_is_sparkles_complete(a) for a in s_reports)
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
            "sparklesWallMs": sw_ms,
            "koncludeWallMs": kw_ms,
            "outerWallComparable": outer_wall_comparable,
            "allRoundsOk": all_rounds_ok,
            "allReportsValid": all_reports_valid,
            "sparklesComplete": sparkles_complete,
        }
        if all_rounds_ok and all_reports_valid and s_ms and all(x is not None for x in s_ms):
            row["sparklesMedianMs"] = statistics.median(s_ms)
        if all_rounds_ok and all_reports_valid and k_ms and all(x is not None for x in k_ms):
            row["koncludeMedianMs"] = statistics.median(k_ms)
        if all_rounds_ok and all_reports_valid and len(sp_ms) == len(rounds) and rounds:
            row["sparklesProcessMedianMs"] = statistics.median(sp_ms)
        if all_rounds_ok and all_reports_valid and len(kp_ms) == len(rounds) and rounds:
            row["koncludeProcessMedianMs"] = statistics.median(kp_ms)
        if (
            all_rounds_ok
            and all_reports_valid
            and len(sw_ms) == len(rounds)
            and len(kw_ms) == len(rounds)
            and rounds
        ):
            row["sparklesWallMedianMs"] = statistics.median(sw_ms)
            row["koncludeWallMedianMs"] = statistics.median(kw_ms)
            if outer_wall_comparable and row["koncludeWallMedianMs"] > 0:
                row["wallRatio"] = row["sparklesWallMedianMs"] / row["koncludeWallMedianMs"]
                row["slowerEveryRound"] = all(a > b for a, b in zip(sw_ms, kw_ms))
                row["fasterEveryRound"] = all(a < b for a, b in zip(sw_ms, kw_ms))
        if sr:
            for key in (
                "classes", "individuals", "classAssertions", "axioms", "complete",
                "consistency", "outside", "outsideHorn", "hornOverBudget",
                "dlAttemptOver", "conclusions", "peakRssKib", "readMs", "tier",
            ):
                if key in sr:
                    row[key] = sr[key]
            row["complete"] = sparkles_complete
        j = judge.get((name, threads), {})
        s_out_lbl = j.get("sparkles", {}).get("outcome")
        k_out_lbl = j.get("konclude", {}).get("outcome")
        ref_lbl = j.get("reference")
        row["sparklesOutcome"] = s_out_lbl
        row["koncludeOutcome"] = k_out_lbl
        row["reference"] = ref_lbl

        reject_reason = None
        if not all_rounds_ok:
            reject_reason = "failed-round"
        elif not all_reports_valid:
            reject_reason = "invalid-report"
        elif not sparkles_complete:
            reject_reason = "incomplete"
        elif not j:
            reject_reason = "stale-judge" if (name, threads) in stale_judge else "unjudged"
        elif ref_lbl not in ("hermit", "konclude"):
            reject_reason = "no-reference"
        elif s_out_lbl != "equal":
            reject_reason = f"sparkles-{s_out_lbl or 'unknown'}"
        elif ref_lbl == "hermit" and k_out_lbl != "equal":
            reject_reason = f"konclude-{k_out_lbl or 'unknown'}"
        elif not outer_wall_comparable:
            reject_reason = "unaligned-timing"
        elif row.get("wallRatio") is None:
            reject_reason = "missing-timing"
        row["accepted"] = reject_reason is None
        row["rejectReason"] = reject_reason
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
        "| Stratum | Threads | Files | Accepted | Equal | Sound | Unsound | Differs | Rejected | "
        "Wall geomean | Wall median | Slower every round | Faster every round |"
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
            accepted = [r for r in sub if r.get("accepted")]
            rejected = len(sub) - len(accepted)
            gw = geomean([r.get("wallRatio") for r in accepted])
            med_w = (
                statistics.median(r["wallRatio"] for r in accepted if r.get("wallRatio") is not None)
                if any(r.get("wallRatio") is not None for r in accepted)
                else None
            )
            eq = sum(1 for r in sub if r.get("sparklesOutcome") == "equal")
            snd = sum(1 for r in sub if r.get("sparklesOutcome") == "sound")
            uns = sum(1 for r in sub if r.get("sparklesOutcome") == "unsound")
            dif = sum(1 for r in sub if r.get("sparklesOutcome") == "differs")
            slow = sum(1 for r in accepted if r.get("slowerEveryRound"))
            fast = sum(1 for r in accepted if r.get("fasterEveryRound"))
            label = "**all**" if st == "all" else f"`{st}`"
            lines.append(
                f"| {label} | {t} | {len(sub)} | {len(accepted)} | {eq} | {snd} | {uns} | {dif} | {rejected} | "
                f"{fmt_num(gw)} | {fmt_num(med_w)} | {slow} | {fast} |"
            )

    lines.append("")
    lines.append(
        "| Ontology | Stratum | Threads | Accepted | Sparkles wall ms | Konclude wall ms | Wall ratio | "
        "Slower every round | Sparkles inner ms (diag) | Konclude inner ms (diag) | "
        "Sparkles process ms (diag) | Konclude process ms (diag) | Sparkles | Konclude |"
    )
    lines.append("|---|---|---:|---|---:|---:|---:|---|---:|---:|---:|---:|---|---|")
    for r in sorted(rows, key=lambda x: (x["name"], x["threads"])):
        slower = "–" if r.get("wallRatio") is None else ("yes" if r.get("slowerEveryRound") else "no")
        acc = "yes" if r.get("accepted") else f"no ({r.get('rejectReason') or 'excluded'})"
        lines.append(
            f"| `{r['name']}` | `{r.get('stratum', 'unknown')}` | {r['threads']} | {acc} | "
            f"{fmt_num(r.get('sparklesWallMedianMs'))} | {fmt_num(r.get('koncludeWallMedianMs'))} | "
            f"{fmt_num(r.get('wallRatio'))} | {slower} | "
            f"{fmt_num(r.get('sparklesMedianMs'))} | {fmt_num(r.get('koncludeMedianMs'))} | "
            f"{fmt_num(r.get('sparklesProcessMedianMs'))} | {fmt_num(r.get('koncludeProcessMedianMs'))} | "
            f"{r.get('sparklesOutcome') or '–'} | {r.get('koncludeOutcome') or '–'} |"
        )

    excluded = [r for r in sorted(rows, key=lambda x: (x["name"], x["threads"])) if not r.get("accepted")]
    if excluded:
        lines.append("")
        lines.append("#### Excluded and diagnostic rows")
        lines.append("")
        lines.append("| Ontology | Stratum | Threads | Reason | Sparkles | Konclude | Complete | Rounds ok |")
        lines.append("|---|---|---:|---|---|---|---|---|")
        for r in excluded:
            lines.append(
                f"| `{r['name']}` | `{r.get('stratum', 'unknown')}` | {r['threads']} | "
                f"`{r.get('rejectReason') or 'excluded'}` | {r.get('sparklesOutcome') or '–'} | "
                f"{r.get('koncludeOutcome') or '–'} | "
                f"{'yes' if r.get('sparklesComplete') else 'no'} | "
                f"{'yes' if r.get('allRoundsOk') else 'no'} |"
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
    r.add_argument("--repeat", type=int, default=1)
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
