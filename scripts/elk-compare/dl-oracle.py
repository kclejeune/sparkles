#!/usr/bin/env python3
"""Compare OWL 2 DL consistency and realization answers between two reasoners (item 792).

    dl-oracle.py consistency REFERENCE OTHER
    dl-oracle.py realization [--strict] REFERENCE OTHER

For `consistency`, each input may be a JSON report carrying `"consistency"` or
`"consistent"`, a plain text file containing `consistent`/`inconsistent`/`true`/`false`,
a functional-style taxonomy or realization file, or an `el_classify` output file.

For `realization`, each input may be a canonical functional-style reference file
(`Declaration(NamedIndividual(<I>))`, `ClassAssertion(<C> <I>)`, or
`SubClassOf(<owl:Thing> <owl:Nothing>)` when inconsistent) or an `el_classify --realization`
file (`INCONSISTENT`, `IND <I>`, `TYPE <I> <C>`). Both are reduced to their consistency
verdict, named individual set, and `(individual, class)` type closure (with `owl:Thing`
always implied for every named individual in a consistent ontology). Comparisons check
common named individuals, and `--strict` requires identical named individual sets.

The answer is one JSON object on standard output, and the exit status is 0 when the two
answers agree and 1 when they differ.
"""

import argparse
import json
import re
import sys

THING = "http://www.w3.org/2002/07/owl#Thing"
NOTHING = "http://www.w3.org/2002/07/owl#Nothing"
OWL_NS = "http://www.w3.org/2002/07/owl#"
TOKEN = re.compile(r"<([^>]*)>|([A-Za-z][\w.-]*)?:([\w.-]*)")


def expand_terms(body, prefixes):
    out = []
    for m in TOKEN.finditer(body):
        if m.group(1) is not None:
            out.append(m.group(1))
        else:
            out.append(prefixes.get(m.group(2) or "", "") + m.group(3))
    return out


def read_consistency(path):
    """Read a consistency verdict ('consistent', 'inconsistent', or 'unknown') from path."""
    with open(path, encoding="utf-8", errors="replace") as f:
        text = f.read().strip()
    if not text:
        raise ValueError(f"empty consistency file: {path}")
    low = text.lower()
    if low in ("true", "consistent"):
        return "consistent"
    if low in ("false", "inconsistent"):
        return "inconsistent"
    if low == "unknown":
        return "unknown"
    if text.startswith("{"):
        # Support JSON or JSONL (taking the last JSON line, like el_classify/konclude logs)
        last = [ln.strip() for ln in text.splitlines() if ln.strip()][-1]
        obj = json.loads(last)
        if "consistency" in obj and obj["consistency"] in ("consistent", "inconsistent", "unknown"):
            return obj["consistency"]
        if "consistent" in obj and isinstance(obj["consistent"], bool):
            return "consistent" if obj["consistent"] else "inconsistent"
        raise ValueError(f"JSON object in {path} has no consistency verdict")
    # Functional-style or el_classify taxonomy/realization file
    prefixes = {"owl": OWL_NS}
    for raw in text.splitlines():
        line = raw.strip()
        if not line:
            continue
        if line == "INCONSISTENT":
            return "inconsistent"
        m = re.match(r"Prefix\(([\w.-]*):=<([^>]*)>\)", line)
        if m:
            prefixes[m.group(1)] = m.group(2)
            continue
        if line.startswith("SubClassOf(") and line.endswith(")"):
            ts = expand_terms(line[len("SubClassOf(") : -1], prefixes)
            if len(ts) == 2 and ts[0] == THING and ts[1] == NOTHING:
                return "inconsistent"
        elif line.startswith("EquivalentClasses(") and line.endswith(")"):
            ts = set(expand_terms(line[len("EquivalentClasses(") : -1], prefixes))
            if THING in ts and NOTHING in ts:
                return "inconsistent"
        elif line.startswith("ClassAssertion(") and line.endswith(")"):
            ts = expand_terms(line[len("ClassAssertion(") : -1], prefixes)
            if len(ts) == 2 and ts[0] == NOTHING:
                return "inconsistent"
        elif line.startswith("EQ "):
            ts = set(line.split()[1:])
            if THING in ts and NOTHING in ts:
                return "inconsistent"
        elif line.startswith("SUB "):
            parts = line.split()
            if len(parts) == 3 and parts[1] == THING and parts[2] == NOTHING:
                return "inconsistent"
        elif line.startswith("TYPE "):
            parts = line.split()
            if len(parts) == 3 and parts[2] == NOTHING:
                return "inconsistent"
    return "consistent"


def read_realization(path):
    """Read a realization file (reference OFN or el_classify format).

    Returns `(consistent: bool, individuals: set[str], types: dict[str, set[str]])`.
    """
    with open(path, encoding="utf-8", errors="replace") as f:
        lines = [ln.strip() for ln in f if ln.strip()]
    if not lines:
        return True, set(), {}
    if lines[0] == "INCONSISTENT" or lines[0].startswith(("IND ", "TYPE ")):
        return _read_ours_realization(lines)
    return _read_ref_realization(lines)


def _read_ours_realization(lines):
    consistent = True
    inds = set()
    types = {}
    for line in lines:
        if line == "INCONSISTENT":
            consistent = False
            continue
        parts = line.split()
        if not parts:
            continue
        if parts[0] == "IND" and len(parts) == 2:
            inds.add(parts[1])
            types.setdefault(parts[1], set())
        elif parts[0] == "TYPE" and len(parts) == 3:
            ind, cls = parts[1], parts[2]
            inds.add(ind)
            if cls == NOTHING:
                consistent = False
            else:
                types.setdefault(ind, set()).add(cls)
    if not consistent:
        return False, inds, {i: set() for i in inds}
    for i in inds:
        types.setdefault(i, set()).add(THING)
    return True, inds, types


def _read_ref_realization(lines):
    prefixes = {"owl": OWL_NS}
    consistent = True
    inds = set()
    types = {}
    for line in lines:
        m = re.match(r"Prefix\(([\w.-]*):=<([^>]*)>\)", line)
        if m:
            prefixes[m.group(1)] = m.group(2)
            continue
        if line.startswith("SubClassOf(") and line.endswith(")"):
            ts = expand_terms(line[len("SubClassOf(") : -1], prefixes)
            if len(ts) == 2 and ts[0] == THING and ts[1] == NOTHING:
                consistent = False
        elif line.startswith("EquivalentClasses(") and line.endswith(")"):
            ts = set(expand_terms(line[len("EquivalentClasses(") : -1], prefixes))
            if THING in ts and NOTHING in ts:
                consistent = False
        elif line.startswith("Declaration(NamedIndividual(") and line.endswith("))"):
            ts = expand_terms(line[len("Declaration(NamedIndividual(") : -2], prefixes)
            if len(ts) == 1:
                inds.add(ts[0])
                types.setdefault(ts[0], set())
        elif line.startswith("ClassAssertion(") and line.endswith(")"):
            ts = expand_terms(line[len("ClassAssertion(") : -1], prefixes)
            if len(ts) == 2:
                cls, ind = ts[0], ts[1]
                inds.add(ind)
                if cls == NOTHING:
                    consistent = False
                else:
                    types.setdefault(ind, set()).add(cls)
    if not consistent:
        return False, inds, {i: set() for i in inds}
    for i in inds:
        types.setdefault(i, set()).add(THING)
    return True, inds, types


def compare_consistency(ref_path, other_path):
    ref_v = read_consistency(ref_path)
    other_v = read_consistency(other_path)
    agree = ref_v == other_v and ref_v in ("consistent", "inconsistent")
    return {
        "task": "consistency",
        "reference": ref_v,
        "other": other_v,
        "agree": agree,
    }


def compare_realization(ref_path, other_path, strict=False):
    ref_c, ref_inds, ref_types = read_realization(ref_path)
    our_c, our_inds, our_types = read_realization(other_path)
    common = sorted(ref_inds & our_inds)
    only_ref = sorted(ref_inds - our_inds)
    only_ours = sorted(our_inds - ref_inds)
    missing = []
    extra = []
    ref_count = 0
    our_count = 0
    if ref_c and our_c:
        for ind in common:
            rset = ref_types.get(ind, {THING})
            oset = our_types.get(ind, {THING})
            ref_count += len(rset)
            our_count += len(oset)
            for cls in sorted(rset - oset):
                missing.append([ind, cls])
            for cls in sorted(oset - rset):
                extra.append([ind, cls])
    else:
        for ind in common:
            ref_count += len(ref_types.get(ind, set())) if ref_c else 0
            our_count += len(our_types.get(ind, set())) if our_c else 0
    agree = (
        ref_c == our_c
        and not missing
        and not extra
        and (not strict or (not only_ref and not only_ours))
    )
    return {
        "task": "realization",
        "referenceConsistent": ref_c,
        "otherConsistent": our_c,
        "individuals": len(common),
        "onlyReference": len(only_ref),
        "onlyOurs": len(only_ours),
        "referenceAssertions": ref_count,
        "otherAssertions": our_count,
        "missingAssertions": len(missing),
        "extraAssertions": len(extra),
        "examples": {
            "onlyReference": only_ref[:5],
            "onlyOurs": only_ours[:5],
            "missing": missing[:5],
            "extra": extra[:5],
        },
        "agree": agree,
    }


def build_parser():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="task", required=True)
    c = sub.add_parser("consistency")
    c.add_argument("reference")
    c.add_argument("other")
    r = sub.add_parser("realization")
    r.add_argument("--strict", action="store_true")
    r.add_argument("reference")
    r.add_argument("other")
    return ap


def main(argv=None):
    ap = build_parser()
    args = ap.parse_args(argv)
    if args.task == "consistency":
        report = compare_consistency(args.reference, args.other)
    else:
        report = compare_realization(args.reference, args.other, strict=args.strict)
    print(json.dumps(report))
    return 0 if report["agree"] else 1


if __name__ == "__main__":
    sys.exit(main())
