#!/usr/bin/env python3
"""Judge one run of the classifier against a reference reasoner (roadmap items 603 and 792).

Supports `--task classification` (default), `--task consistency` and `--task realization`.
The classifier's run is `el_classify` with its exit status, its JSON report, its standard
error and its task output (`--taxonomy OURS.txt` or `--realization OURS.real`). The
reference is HermiT's answer, or Konclude's where HermiT wrote none, in the canonical
forms of `scripts/elk-compare`. The answer is one JSON line with the outcome:

* `refused`: the reader refused the file, which is not a reasoning answer
* `timeout` and `failed`: the run did not end with an answer
* `no-reference`: neither reasoner wrote a reference answer
* `equal`: the run left nothing out and its answer matches the reference (including
  exact named-individual signature agreement for realization)
* `equal-common`: permissive realization agreement on a non-empty common individual
  signature when the named-individual signatures differ
* `differs`: the run left nothing out and its answer misses entailments or disagrees
* `sound`: the run left axioms out or used some in part, and every entailment it answers
  is sound (or consistency is reported as `unknown`)
* `unsound`: some entailment the run answers is not entailed, or it reports a false
  inconsistency or false consistency

    ours-compare.py [--task classification|consistency|realization] [--strict] --status S --name N \
        --hermit H --konclude K --report R --stderr E [--taxonomy T] [--realization F]
"""

import argparse
import importlib.util
import json
import os
import re
import sys

THING = "http://www.w3.org/2002/07/owl#Thing"
NOTHING = "http://www.w3.org/2002/07/owl#Nothing"
IRI = re.compile(r"<([^>]*)>")


def _load_dl_oracle():
    here = os.path.dirname(os.path.abspath(__file__))
    spec = importlib.util.spec_from_file_location("dl_oracle", os.path.join(here, "dl-oracle.py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def nonempty(path):
    return bool(path) and os.path.isfile(path) and os.path.getsize(path) > 0


def is_blank_file(path):
    """Return True iff `path` contains zero non-whitespace characters."""
    with open(path, encoding="utf-8", errors="replace") as f:
        for chunk in iter(lambda: f.read(65536), ""):
            if chunk.strip():
                return False
    return True


def _load_last_json(path):
    if not path or not os.path.isfile(path):
        return None
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            lines = [ln.strip() for ln in f if ln.strip()]
        return json.loads(lines[-1]) if lines else None
    except (OSError, ValueError):
        return None


def valid_ref(path, task, report_path=None):
    if not path or not os.path.isfile(path):
        return False
    if task == "realization":
        try:
            blank = is_blank_file(path)
        except OSError:
            return False
        if not blank:
            return True
        # Empty / whitespace-only realization references require explicit producer evidence
        # (`consistent is True` and exact integer `individuals == 0`).
        if not report_path:
            return False
        return report_confirms_empty_realization(_load_last_json(report_path))
    return os.path.getsize(path) > 0


def reference(path):
    """The told edges of a reference taxonomy, as a map from a class to its parents."""
    up = {}
    with open(path, encoding="utf-8", errors="replace") as f:
        for line in f:
            ns = IRI.findall(line)
            if line.startswith("SubClassOf(") and len(ns) == 2:
                up.setdefault(ns[0], set()).add(ns[1])
            elif line.startswith("EquivalentClasses("):
                for a in ns:
                    up.setdefault(a, set()).update(x for x in ns if x != a)
            elif line.startswith("Declaration(Class(") and ns:
                up.setdefault(ns[0], set())
    return up


def ours(path):
    up = {}
    with open(path, encoding="utf-8", errors="replace") as f:
        for line in f:
            p = line.split()
            if not p:
                continue
            if p[0] == "SUB" and len(p) == 3:
                up.setdefault(p[1], set()).add(p[2])
                up.setdefault(p[2], set())
            elif p[0] == "EQ":
                for a in p[1:]:
                    up.setdefault(a, set()).update(x for x in p[1:] if x != a)
    return up


class Closure:
    def __init__(self, up):
        self.up = up
        self.memo = {}
        self.inconsistent = NOTHING in self.above(THING)

    def above(self, c):
        if c in self.memo:
            return self.memo[c]
        # owl:Thing's superclasses and equivalents hold of every class
        seen = {c, THING}
        stack = [c, THING]
        while stack:
            x = stack.pop()
            for y in self.up.get(x, ()):
                if y not in seen:
                    seen.add(y)
                    stack.append(y)
        self.memo[c] = seen
        return seen

    def entails(self, a, b):
        if self.inconsistent or b == THING or a == NOTHING:
            return True
        s = self.above(a)
        return b in s or NOTHING in s


def unentailed(have, want):
    """The told edges of `have` that `want` does not entail; the closure of the told
    edges is entailed when each is."""
    out = []
    for a, bs in have.up.items():
        for b in bs:
            if not want.entails(a, b):
                out.append((a, b))
    return out


def is_partial_or_incomplete(report):
    return bool(
        report.get("outside", 0)
        or report.get("rules", 0)
        or report.get("partial")
        or report.get("dlRootedDeclined")
        or report.get("complete") is False
    )


def sparkles_consistency(report):
    v = report.get("consistency")
    if v in ("consistent", "inconsistent", "unknown"):
        return v
    if "consistent" in report and isinstance(report["consistent"], bool):
        return "consistent" if report["consistent"] else "inconsistent"
    return "unknown"


def report_confirms_empty_realization(report):
    """Return True iff `report` explicitly confirms `consistent is True` (without an
    inconsistent/unknown consistency status) and `individuals == 0` as an integer."""
    if not isinstance(report, dict):
        return False
    if report.get("consistent") is not True:
        return False
    if "consistency" in report and report.get("consistency") != "consistent":
        return False
    inds = report.get("individuals")
    return type(inds) is int and inds == 0


def judge_consistency(out, report, ref):
    dl = _load_dl_oracle()
    try:
        want = dl.read_consistency(ref)
    except (OSError, ValueError) as exc:
        out["outcome"] = "no-reference"
        out["why"] = f"invalid reference consistency: {exc}"
        return
    have = sparkles_consistency(report)
    out["referenceConsistency"] = want
    out["consistency"] = have
    incomplete = is_partial_or_incomplete(report)
    if want not in ("consistent", "inconsistent"):
        out["outcome"] = "no-reference"
    elif have == "inconsistent" and want == "consistent":
        out["outcome"] = "unsound"
    elif have == "consistent" and want == "inconsistent":
        out["outcome"] = "differs" if not incomplete else "unsound"
    elif have == "unknown":
        out["outcome"] = "differs" if not incomplete else "sound"
    else:
        out["outcome"] = "sound" if incomplete else "equal"


def judge_realization(out, report, ref, real_path, strict=False, ref_report=None):
    dl = _load_dl_oracle()
    try:
        want_c, want_inds, want_types = dl.read_realization(ref, report=ref_report)
    except (OSError, ValueError) as exc:
        out["outcome"] = "no-reference"
        out["why"] = f"invalid reference realization: {exc}"
        return
    try:
        have_c, have_inds, have_types = dl.read_realization(real_path, report=report)
    except (OSError, ValueError) as exc:
        out["outcome"] = "failed"
        out["why"] = f"invalid realization output: {exc}"
        return
    incomplete = is_partial_or_incomplete(report)
    consistency = sparkles_consistency(report)
    common = sorted(want_inds & have_inds)
    only_ref = sorted(want_inds - have_inds)
    only_ours = sorted(have_inds - want_inds)
    exact_signature = not only_ref and not only_ours
    has_overlap = bool(common) or (not want_inds and not have_inds)
    out["referenceConsistent"] = want_c
    out["otherConsistent"] = have_c
    out["consistency"] = consistency
    out["individuals"] = len(common)
    out["referenceIndividuals"] = len(want_inds)
    out["otherIndividuals"] = len(have_inds)
    out["onlyReference"] = len(only_ref)
    out["onlyOurs"] = len(only_ours)
    out["onlyReferenceFirst"] = only_ref[:5]
    out["onlyOursFirst"] = only_ours[:5]
    out["exactSignature"] = exact_signature
    out["strict"] = bool(strict)
    if not have_c and want_c:
        out["unentailed"] = 1
        out["unentailedFirst"] = [["INCONSISTENT", "consistent"]]
        out["outcome"] = "unsound"
        return
    if have_c and not want_c:
        if not incomplete:
            out["missing"] = 1
            out["missingFirst"] = [["INCONSISTENT", "consistent"]]
            out["outcome"] = "differs"
        elif consistency == "unknown":
            out["outcome"] = "sound"
        else:
            out["unentailed"] = 1
            out["unentailedFirst"] = [["consistent", "INCONSISTENT"]]
            out["outcome"] = "unsound"
        return
    if not have_c and not want_c:
        out["unentailed"] = 0
        out["unentailedFirst"] = []
        if incomplete:
            out["outcome"] = "sound"
        elif exact_signature:
            out["signatureAgreement"] = "exact"
            out["outcome"] = "equal"
        elif strict or not has_overlap:
            out["signatureAgreement"] = "disjoint" if not has_overlap else "mismatch"
            out["outcome"] = "differs"
        else:
            out["signatureAgreement"] = "common"
            out["outcome"] = "equal-common"
        return
    extra = []
    missing = []
    for ind in common:
        wset = want_types.get(ind, {THING})
        hset = have_types.get(ind, {THING})
        for cls in sorted(hset - wset):
            extra.append((ind, cls))
        for cls in sorted(wset - hset):
            missing.append((ind, cls))
    out["unentailed"] = len(extra)
    out["unentailedFirst"] = extra[:5]
    out["missing"] = len(missing)
    out["missingFirst"] = missing[:5]
    if extra:
        out["outcome"] = "unsound"
    elif incomplete:
        out["outcome"] = "sound"
    elif missing:
        out["outcome"] = "differs"
    elif exact_signature:
        out["signatureAgreement"] = "exact"
        out["outcome"] = "equal"
    elif strict:
        out["signatureAgreement"] = "disjoint" if not has_overlap else "mismatch"
        out["outcome"] = "differs"
    elif not has_overlap:
        out["signatureAgreement"] = "disjoint"
        out["outcome"] = "differs"
    else:
        out["signatureAgreement"] = "common"
        out["outcome"] = "equal-common"


def main(argv=None):
    p = argparse.ArgumentParser()
    p.add_argument("--task", choices=("classification", "consistency", "realization"), default="classification")
    p.add_argument("--strict", action="store_true")
    for a in [
        "name",
        "hermit",
        "hermit-report",
        "konclude",
        "konclude-report",
        "report",
        "stderr",
        "taxonomy",
        "realization",
        "output",
    ]:
        p.add_argument("--" + a)
    p.add_argument("--status", type=int)
    a = p.parse_args(argv)
    out = {"name": a.name, "status": a.status}
    if a.task != "classification":
        out["task"] = a.task
    if a.status != 0:
        if nonempty(a.stderr):
            with open(a.stderr, encoding="utf-8", errors="replace") as ef:
                err = ef.read()
        else:
            err = ""
        if a.status == 124:
            out["outcome"] = "timeout"
        elif re.search(r"line \d+, column \d+: ", err):
            out["outcome"] = "refused"
            out["why"] = err.strip().splitlines()[-1][-300:] if err.strip() else ""
        else:
            out["outcome"] = "failed"
            out["why"] = err.strip()[-300:]
        print(json.dumps(out))
        return 0
    with open(a.report, encoding="utf-8") as rf:
        report = json.load(rf)
    for k in [
        "outside", "rules", "partial", "tier", "outsideTaken", "conjunctions",
        "classifyMedianMs", "realizeMedianMs", "totalReasonMedianMs",
        "classes", "individuals", "classAssertions",
    ]:
        if k in report:
            out[k] = report[k]
    ref = (
        a.hermit
        if valid_ref(a.hermit, a.task, a.hermit_report)
        else a.konclude
        if valid_ref(a.konclude, a.task, a.konclude_report)
        else None
    )
    if ref is None:
        out["outcome"] = "no-reference"
        print(json.dumps(out))
        return 0
    out["reference"] = "hermit" if ref == a.hermit else "konclude"
    ref_report = a.hermit_report if ref == a.hermit else a.konclude_report
    if a.task == "consistency":
        judge_consistency(out, report, ref)
    elif a.task == "realization":
        real_path = a.realization or a.output
        if not real_path or not os.path.isfile(real_path):
            out["outcome"] = "failed"
            out["why"] = "missing realization output file"
        elif is_blank_file(real_path) and not report_confirms_empty_realization(report):
            out["outcome"] = "failed"
            out["why"] = "empty realization output requires explicit consistent=true and individuals=0 in report"
        else:
            judge_realization(out, report, ref, real_path, strict=a.strict, ref_report=ref_report)
    else:
        tax_path = a.taxonomy or a.output
        want = Closure(reference(ref))
        have = Closure(ours(tax_path))
        extra = unentailed(have, want)
        out["unentailed"] = len(extra)
        out["unentailedFirst"] = extra[:5]
        if extra:
            out["outcome"] = "unsound"
        elif is_partial_or_incomplete(report):
            out["outcome"] = "sound"
        else:
            missing = unentailed(want, have)
            out["missing"] = len(missing)
            out["missingFirst"] = missing[:5]
            out["outcome"] = "differs" if missing else "equal"
    print(json.dumps(out))
    return 0


if __name__ == "__main__":
    sys.exit(main())
