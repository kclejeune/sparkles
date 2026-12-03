#!/usr/bin/env python3
"""Compare OWL 2 DL consistency and realization answers between two reasoners (item 792).

    dl-oracle.py consistency REFERENCE OTHER
    dl-oracle.py realization [--strict] [--ref-report FILE] [--other-report FILE] REFERENCE OTHER

For `consistency`, each input may be a JSON report carrying `"consistency"` or
`"consistent"`, a plain text file containing `consistent`/`inconsistent`/`true`/`false`,
a functional-style taxonomy or realization file, or an `el_classify` output file.

For `realization`, each input may be a canonical functional-style reference file
(`Declaration(NamedIndividual(<I>))`, `ClassAssertion(<C> <I>)`, or
`SubClassOf(<owl:Thing> <owl:Nothing>)` when inconsistent) or an `el_classify --realization`
file (`INCONSISTENT`, `IND <I>`, `TYPE <I> <C>`). Both are reduced to their consistency
verdict, named individual set, and `(individual, class)` type closure (with `owl:Thing`
always implied for every named individual in a consistent ontology). Comparisons check
common named individuals, and `--strict` requires identical named individual sets. Blank or
0-byte realization inputs require matching `--ref-report` / `--other-report` producer JSON
reports confirming `"consistent": true` and integer `"individuals": 0`.

The answer is one JSON object on standard output, and the exit status is 0 when the two
answers agree and 1 when they differ.
"""

import argparse
import ipaddress
import json
import os
import re
import sys

THING = "http://www.w3.org/2002/07/owl#Thing"
NOTHING = "http://www.w3.org/2002/07/owl#Nothing"
OWL_NS = "http://www.w3.org/2002/07/owl#"
BUILTIN_PREFIXES = {
    "owl": OWL_NS,
    "rdf": "http://www.w3.org/1999/02/22-rdf-syntax-ns#",
    "rdfs": "http://www.w3.org/2000/01/rdf-schema#",
    "xsd": "http://www.w3.org/2001/XMLSchema#",
}
DECL_KINDS = (
    "Class",
    "NamedIndividual",
    "ObjectProperty",
    "DataProperty",
    "AnnotationProperty",
    "Datatype",
)
ASCII_WS = " \t\r\n"
ASCII_WS_RE = re.compile(r"[ \t\r\n]+")
FULL_IRI_RE = re.compile(r"^<([^<>\x00-\x20]+)>$")
TERM_RE = re.compile(r"^(?:<([^<>\x00-\x20]+)>|([A-Za-z][\w.-]*)?:([\w.-]*))$")
PREFIX_BODY_RE = re.compile(r"^([\w.-]*):=<([^<>\x00-\x20]+)>$")
SCHEME_RE = re.compile(r"^[A-Za-z][A-Za-z0-9+.-]*:")
IPV_FUTURE_RE = re.compile(r"^[vV][0-9A-Fa-f]+\.[A-Za-z0-9._~!$&'()*+,;=:-]+$")
HEX_DIGITS = set("0123456789abcdefABCDEF")
FORBIDDEN_IRI_ASCII = set('<>"{}|\\^`')


def _is_ascii_digits(text):
    return all("0" <= ch <= "9" for ch in text)


def _is_valid_ip_literal(literal):
    """Validate the body inside `[...]` against RFC 3987 §2.2 (IPv6address / IPvFuture)."""
    if not literal or not literal.isascii():
        return False
    if IPV_FUTURE_RE.fullmatch(literal):
        return True
    if "%" in literal:
        return False
    try:
        ipaddress.IPv6Address(literal)
        return True
    except ValueError:
        return False


def _split_ascii_ws(text):
    return [tok for tok in ASCII_WS_RE.split(text) if tok]


def _scan_terms(body):
    """Split functional-syntax terms on ASCII whitespace outside `<...>` IRIs."""
    tokens = []
    i = 0
    n = len(body)
    while i < n:
        while i < n and body[i] in ASCII_WS:
            i += 1
        if i >= n:
            break
        if body[i] == "<":
            start = i
            i += 1
            while i < n and body[i] != ">":
                if body[i] == "<":
                    raise ValueError(f"nested '<' in IRI term in {body!r}")
                i += 1
            if i >= n:
                raise ValueError(f"unterminated '<' in IRI term in {body!r}")
            i += 1
            if i < n and body[i] not in ASCII_WS:
                raise ValueError(f"unexpected characters after '>' in {body!r}")
            tokens.append(body[start:i])
        else:
            start = i
            while i < n and body[i] not in ASCII_WS:
                if body[i] in "<>":
                    raise ValueError(f"unexpected {body[i]!r} in term in {body!r}")
                i += 1
            tokens.append(body[start:i])
    return tokens


def _is_ucschar(cp):
    return (
        (0xA0 <= cp <= 0xD7FF)
        or (0xF900 <= cp <= 0xFDCF)
        or (0xFDF0 <= cp <= 0xFFEF)
        or (0x10000 <= cp <= 0x1FFFD)
        or (0x20000 <= cp <= 0x2FFFD)
        or (0x30000 <= cp <= 0x3FFFD)
        or (0x40000 <= cp <= 0x4FFFD)
        or (0x50000 <= cp <= 0x5FFFD)
        or (0x60000 <= cp <= 0x6FFFD)
        or (0x70000 <= cp <= 0x7FFFD)
        or (0x80000 <= cp <= 0x8FFFD)
        or (0x90000 <= cp <= 0x9FFFD)
        or (0xA0000 <= cp <= 0xAFFFD)
        or (0xB0000 <= cp <= 0xBFFFD)
        or (0xC0000 <= cp <= 0xCFFFD)
        or (0xD0000 <= cp <= 0xDFFFD)
        or (0xE1000 <= cp <= 0xEFFFD)
    )


def _is_iprivate(cp):
    return (
        (0xE000 <= cp <= 0xF8FF)
        or (0xF0000 <= cp <= 0xFFFFD)
        or (0x100000 <= cp <= 0x10FFFD)
    )


def _check_iri_part(part, *, allow_iprivate=False, iri=""):
    i = 0
    n = len(part)
    while i < n:
        ch = part[i]
        cp = ord(ch)
        if ch == "%":
            if i + 2 >= n or part[i + 1] not in HEX_DIGITS or part[i + 2] not in HEX_DIGITS:
                raise ValueError(f"invalid percent-encoding in IRI {iri!r}")
            i += 3
            continue
        if cp <= 0x20 or cp == 0x7F or (0x80 <= cp <= 0x9F):
            raise ValueError(f"illegal control or whitespace character in IRI {iri!r}")
        if ch in FORBIDDEN_IRI_ASCII or ch in "[]":
            raise ValueError(f"illegal character {ch!r} in IRI {iri!r}")
        if cp >= 0xA0:
            if not (_is_ucschar(cp) or (allow_iprivate and _is_iprivate(cp))):
                raise ValueError(f"illegal Unicode character U+{cp:04X} in IRI {iri!r}")
        i += 1


def validate_iri(iri):
    """Validate an absolute IRI against RFC 3987 §2.2."""
    if not iri or not SCHEME_RE.match(iri):
        raise ValueError(f"invalid IRI (missing or invalid scheme): {iri!r}")
    if "#" in iri:
        head, frag = iri.split("#", 1)
        if "#" in frag:
            raise ValueError(f"invalid IRI (multiple '#' characters): {iri!r}")
        _check_iri_part(frag, allow_iprivate=False, iri=iri)
    else:
        head = iri
    if "?" in head:
        before_q, query = head.split("?", 1)
        _check_iri_part(query, allow_iprivate=True, iri=iri)
    else:
        before_q = head
    hier = before_q[before_q.index(":") + 1 :]
    if hier.startswith("//"):
        rest = hier[2:]
        if "/" in rest:
            authority, path = rest.split("/", 1)
            _check_iri_part(path, allow_iprivate=False, iri=iri)
        else:
            authority = rest
        if "@" in authority:
            userinfo, hostport = authority.split("@", 1)
            if "@" in hostport:
                raise ValueError(f"invalid IRI authority: {iri!r}")
            _check_iri_part(userinfo, allow_iprivate=False, iri=iri)
        else:
            hostport = authority
        if hostport.startswith("["):
            close = hostport.find("]")
            if close < 0:
                raise ValueError(f"invalid IP-literal host in IRI {iri!r}")
            ip_literal = hostport[1:close]
            tail = hostport[close + 1 :]
            if tail:
                if not tail.startswith(":"):
                    raise ValueError(f"invalid IP-literal host/port in IRI {iri!r}")
                port = tail[1:]
                if not _is_ascii_digits(port):
                    raise ValueError(f"invalid port in IRI {iri!r}")
            if not _is_valid_ip_literal(ip_literal):
                raise ValueError(f"invalid IP-literal host in IRI {iri!r}")
        else:
            if ":" in hostport:
                host, port = hostport.rsplit(":", 1)
                if ":" in host or not _is_ascii_digits(port):
                    raise ValueError(f"invalid host/port in IRI {iri!r}")
            else:
                host = hostport
            _check_iri_part(host, allow_iprivate=False, iri=iri)
    else:
        _check_iri_part(hier, allow_iprivate=False, iri=iri)
    return iri


def _parse_wrapped(line, keyword):
    prefix = f"{keyword}("
    if line.startswith(prefix) and line.endswith(")"):
        return line[len(prefix) : -1]
    return None


def _parse_prefix(line):
    inner = _parse_wrapped(line, "Prefix")
    if inner is None:
        return None
    m = PREFIX_BODY_RE.fullmatch(inner.strip(ASCII_WS))
    if not m:
        return None
    return m.group(1), m.group(2)


def _bind_prefix(prefixes, name, iri, path):
    validate_iri(iri)
    if name in BUILTIN_PREFIXES and iri != BUILTIN_PREFIXES[name]:
        raise ValueError(f"cannot rebind built-in prefix {name!r} to {iri!r} in {path}")
    prefixes[name] = iri


def _parse_ontology_open(line):
    if not line.startswith("Ontology("):
        return None
    rest = line[len("Ontology(") :].strip(ASCII_WS)
    if not rest:
        return []
    try:
        tokens = _scan_terms(rest)
    except ValueError:
        return None
    if len(tokens) > 2:
        return None
    iris = []
    for tok in tokens:
        m = FULL_IRI_RE.fullmatch(tok)
        if not m:
            return None
        iris.append(validate_iri(m.group(1)))
    return iris


def _parse_declaration(line):
    inner = _parse_wrapped(line, "Declaration")
    if inner is None:
        return None
    inner = inner.strip(ASCII_WS)
    for kind in DECL_KINDS:
        body = _parse_wrapped(inner, kind)
        if body is not None:
            return kind, body
    return None


def expand_terms(body, prefixes):
    tokens = _scan_terms(body)
    if not tokens:
        raise ValueError(f"empty IRI term list in {body!r}")
    out = []
    for tok in tokens:
        m = TERM_RE.fullmatch(tok)
        if not m:
            raise ValueError(f"malformed IRI term {tok!r} in {body!r}")
        if m.group(1) is not None:
            out.append(validate_iri(m.group(1)))
        else:
            pfx = m.group(2) or ""
            if pfx not in prefixes:
                raise ValueError(f"undeclared prefix {pfx!r} in {tok!r}")
            out.append(validate_iri(prefixes[pfx] + m.group(3)))
    return out


def read_consistency(path):
    """Read a consistency verdict ('consistent', 'inconsistent', or 'unknown') from path."""
    with open(path, encoding="utf-8", errors="replace") as f:
        raw_lines = [ln.strip(ASCII_WS) for ln in f]
    nonempty_lines = [ln for ln in raw_lines if ln]
    if not nonempty_lines:
        raise ValueError(f"empty consistency file: {path}")
    text = "\n".join(nonempty_lines)
    low = text.lower()
    if low in ("true", "consistent"):
        return "consistent"
    if low in ("false", "inconsistent"):
        return "inconsistent"
    if low == "unknown":
        return "unknown"
    if nonempty_lines[0].startswith("{"):
        # Support JSON or JSONL (taking the last JSON line, like el_classify/konclude logs)
        last = nonempty_lines[-1]
        obj = json.loads(last)
        if "consistency" in obj and obj["consistency"] in ("consistent", "inconsistent", "unknown"):
            return obj["consistency"]
        if "consistent" in obj and isinstance(obj["consistent"], bool):
            return "consistent" if obj["consistent"] else "inconsistent"
        raise ValueError(f"JSON object in {path} has no consistency verdict")
    # Functional-style or el_classify taxonomy/realization file
    prefixes = dict(BUILTIN_PREFIXES)
    recognized = 0
    inconsistent = False
    open_ontology = False
    for line in nonempty_lines:
        if line == "INCONSISTENT":
            inconsistent = True
            recognized += 1
            continue
        if _parse_ontology_open(line) is not None:
            if open_ontology:
                raise ValueError(f"nested Ontology( in {path}: {line!r}")
            open_ontology = True
            recognized += 1
            continue
        if line == ")":
            if not open_ontology:
                raise ValueError(f"unexpected ')' outside Ontology( in {path}")
            open_ontology = False
            recognized += 1
            continue
        pfx_binding = _parse_prefix(line)
        if pfx_binding is not None:
            _bind_prefix(prefixes, pfx_binding[0], pfx_binding[1], path)
            recognized += 1
            continue
        sub_body = _parse_wrapped(line, "SubClassOf")
        if sub_body is not None:
            ts = expand_terms(sub_body, prefixes)
            if len(ts) != 2:
                raise ValueError(f"malformed SubClassOf in {path}: {line!r}")
            if ts[0] == THING and ts[1] == NOTHING:
                inconsistent = True
            recognized += 1
            continue
        eq_body = _parse_wrapped(line, "EquivalentClasses")
        if eq_body is not None:
            ts = expand_terms(eq_body, prefixes)
            if len(ts) < 2:
                raise ValueError(f"malformed EquivalentClasses in {path}: {line!r}")
            tset = set(ts)
            if THING in tset and NOTHING in tset:
                inconsistent = True
            recognized += 1
            continue
        decl = _parse_declaration(line)
        if decl is not None:
            ts = expand_terms(decl[1], prefixes)
            if len(ts) != 1:
                raise ValueError(f"malformed Declaration in {path}: {line!r}")
            recognized += 1
            continue
        ca_body = _parse_wrapped(line, "ClassAssertion")
        if ca_body is not None:
            ts = expand_terms(ca_body, prefixes)
            if len(ts) != 2:
                raise ValueError(f"malformed ClassAssertion in {path}: {line!r}")
            if ts[0] == NOTHING:
                inconsistent = True
            recognized += 1
            continue
        if line.startswith("EQ "):
            ts = set(_split_ascii_ws(line)[1:])
            if not ts:
                raise ValueError(f"malformed EQ line in {path}: {line!r}")
            if THING in ts and NOTHING in ts:
                inconsistent = True
            recognized += 1
        elif line.startswith("SUB "):
            parts = _split_ascii_ws(line)
            if len(parts) != 3:
                raise ValueError(f"malformed SUB line in {path}: {line!r}")
            if parts[1] == THING and parts[2] == NOTHING:
                inconsistent = True
            recognized += 1
        elif line.startswith("IND "):
            parts = _split_ascii_ws(line)
            if len(parts) != 2:
                raise ValueError(f"malformed IND line in {path}: {line!r}")
            recognized += 1
        elif line.startswith("TYPE "):
            parts = _split_ascii_ws(line)
            if len(parts) != 3:
                raise ValueError(f"malformed TYPE line in {path}: {line!r}")
            if parts[2] == NOTHING:
                inconsistent = True
            recognized += 1
        else:
            raise ValueError(f"unrecognized consistency content in {path}: {line!r}")
    if open_ontology:
        raise ValueError(f"unclosed Ontology( in {path}")
    if recognized == 0:
        raise ValueError(f"unrecognized consistency content in {path}")
    return "inconsistent" if inconsistent else "consistent"


def report_confirms_empty_realization(report):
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


def _load_report(report):
    if report is None:
        return None
    if isinstance(report, dict):
        return report
    if isinstance(report, (str, os.PathLike)):
        path = os.fspath(report)
        if not path:
            return None
        with open(path, encoding="utf-8", errors="replace") as f:
            lines = [ln.strip() for ln in f if ln.strip()]
        if not lines:
            return None
        return json.loads(lines[-1])
    return None


def _require_empty_realization_evidence(path, report):
    if report is None or (isinstance(report, (str, os.PathLike)) and not os.fspath(report)):
        raise ValueError(
            f"blank realization file {path} requires explicit producer report "
            "confirming consistent=true and individuals=0"
        )
    rep_obj = _load_report(report)
    if not report_confirms_empty_realization(rep_obj):
        raise ValueError(
            f"producer report does not confirm consistent=true and integer individuals=0 "
            f"for blank realization file {path}"
        )


def read_realization(path, report=None):
    """Read a realization file (reference OFN or el_classify format).

    Returns `(consistent: bool, individuals: set[str], types: dict[str, set[str]])`.
    Blank or 0-byte realization files require an explicit producer `report` (dict or
    JSON/JSONL path) confirming `consistent is True` and exact integer `individuals == 0`.
    """
    with open(path, encoding="utf-8", errors="replace") as f:
        lines = [ln.strip(ASCII_WS) for ln in f if ln.strip(ASCII_WS)]
    if not lines:
        _require_empty_realization_evidence(path, report)
        return True, set(), {}
    if lines[0] == "INCONSISTENT" or lines[0].startswith(("IND ", "TYPE ")):
        return _read_ours_realization(lines, path)
    return _read_ref_realization(lines, path)


def _read_ours_realization(lines, path="<realization>"):
    consistent = True
    inds = set()
    types = {}
    for line in lines:
        if line == "INCONSISTENT":
            consistent = False
            continue
        parts = _split_ascii_ws(line)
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
        else:
            raise ValueError(f"unrecognized realization line in {path}: {line!r}")
    if not consistent:
        return False, inds, {i: set() for i in inds}
    for i in inds:
        types.setdefault(i, set()).add(THING)
    return True, inds, types


def _read_ref_realization(lines, path="<realization>"):
    prefixes = dict(BUILTIN_PREFIXES)
    consistent = True
    open_ontology = False
    inds = set()
    types = {}
    for line in lines:
        if _parse_ontology_open(line) is not None:
            if open_ontology:
                raise ValueError(f"nested Ontology( in {path}: {line!r}")
            open_ontology = True
            continue
        if line == ")":
            if not open_ontology:
                raise ValueError(f"unexpected ')' outside Ontology( in {path}")
            open_ontology = False
            continue
        pfx_binding = _parse_prefix(line)
        if pfx_binding is not None:
            _bind_prefix(prefixes, pfx_binding[0], pfx_binding[1], path)
            continue
        sub_body = _parse_wrapped(line, "SubClassOf")
        if sub_body is not None:
            ts = expand_terms(sub_body, prefixes)
            if len(ts) != 2:
                raise ValueError(f"malformed SubClassOf in {path}: {line!r}")
            if ts[0] == THING and ts[1] == NOTHING:
                consistent = False
            continue
        eq_body = _parse_wrapped(line, "EquivalentClasses")
        if eq_body is not None:
            ts = expand_terms(eq_body, prefixes)
            if len(ts) < 2:
                raise ValueError(f"malformed EquivalentClasses in {path}: {line!r}")
            tset = set(ts)
            if THING in tset and NOTHING in tset:
                consistent = False
            continue
        decl = _parse_declaration(line)
        if decl is not None and decl[0] in ("NamedIndividual", "Class"):
            ts = expand_terms(decl[1], prefixes)
            if len(ts) != 1:
                raise ValueError(f"malformed Declaration({decl[0]}) in {path}: {line!r}")
            if decl[0] == "NamedIndividual":
                inds.add(ts[0])
                types.setdefault(ts[0], set())
            continue
        ca_body = _parse_wrapped(line, "ClassAssertion")
        if ca_body is not None:
            ts = expand_terms(ca_body, prefixes)
            if len(ts) != 2:
                raise ValueError(f"malformed ClassAssertion in {path}: {line!r}")
            cls, ind = ts[0], ts[1]
            inds.add(ind)
            if cls == NOTHING:
                consistent = False
            else:
                types.setdefault(ind, set()).add(cls)
            continue
        raise ValueError(f"unrecognized realization line in {path}: {line!r}")
    if open_ontology:
        raise ValueError(f"unclosed Ontology( in {path}")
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


def compare_realization(ref_path, other_path, strict=False, ref_report=None, other_report=None):
    ref_c, ref_inds, ref_types = read_realization(ref_path, report=ref_report)
    our_c, our_inds, our_types = read_realization(other_path, report=other_report)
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
    exact_signature = not only_ref and not only_ours
    has_overlap = bool(common) or (not ref_inds and not our_inds)
    agree = (
        ref_c == our_c
        and not missing
        and not extra
        and (exact_signature if strict else has_overlap)
    )
    return {
        "task": "realization",
        "referenceConsistent": ref_c,
        "otherConsistent": our_c,
        "individuals": len(common),
        "onlyReference": len(only_ref),
        "onlyOurs": len(only_ours),
        "exactSignature": exact_signature,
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
    r.add_argument(
        "--ref-report",
        help="Producer JSON/JSONL report corroborating a blank reference realization",
    )
    r.add_argument(
        "--other-report",
        help="Producer JSON/JSONL report corroborating a blank other realization",
    )
    r.add_argument("reference")
    r.add_argument("other")
    return ap


def main(argv=None):
    ap = build_parser()
    args = ap.parse_args(argv)
    try:
        if args.task == "consistency":
            report = compare_consistency(args.reference, args.other)
        else:
            report = compare_realization(
                args.reference,
                args.other,
                strict=args.strict,
                ref_report=args.ref_report,
                other_report=args.other_report,
            )
    except (OSError, ValueError) as exc:
        print(f"dl-oracle error: {exc}", file=sys.stderr)
        return 2
    print(json.dumps(report))
    return 0 if report["agree"] else 1


if __name__ == "__main__":
    sys.exit(main())
