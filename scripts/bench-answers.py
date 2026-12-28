#!/usr/bin/env python3
"""Fingerprint an engine's answer to a benchmark query, for cross-engine comparison.

    bench-answers.py <endpoint> <query-file> <answers.json> <query-name> <engine> [--count-only] [--no-check] [--stream-tsv]

Fetches SPARQL JSON results (`application/sparql-results+json`) and records three
things for <engine> under <query-name> in <answers.json>:

* `rows`: the number of solutions;
* `exact`: a digest of the solution multiset by RDF term identity. The lexical form,
  datatype and language tag are kept; only differences that RDF itself treats as
  identical are normalized: a missing datatype means `xsd:string`, and language tags
  compare case-insensitively. Blank nodes compare by position, not label, which is a
  weaker policy than graph isomorphism but enough for these queries.
* `value`: the same digest with numeric literals compared by value, so for example
  `"34.50"^^xsd:decimal` equals `"34.5"^^xsd:decimal`, rounded to 12 significant digits
  (engines print non-terminating decimals such as averages to different precisions).
  Geometry literals (`geo:wktLiteral`, `geo:geoJSONLiteral`) compare by their
  coordinates rounded to `GEO_DECIMALS` decimal places (default 6, about 0.1 m in
  degrees), whatever the spelling, the ring starts and directions, the direction of
  lines, vertices in the middle of straight runs and the order of collection members;
  Z and M values are ignored, and the default CRS84 prefix is dropped.

Solutions are compared as multisets over variables sorted by name, since ORDER BY ties
may be broken differently and engines list the result variables in different orders.
With `ANSWERS_RAW_DIR` set, the response body is also kept as `<query-name>.<engine>.json`
(or `.nt` for a graph) in that directory, so that a disagreement can be examined value by
value. The fingerprints do not depend on it.

`--count-only` records just the row count, for LIMIT-without-ORDER probes whose
solutions are legitimately engine-dependent. A failed request records `error`.

`--stream-tsv` fingerprints a SELECT result in bounded memory (without triple terms). It
normalizes RDF terms from TSV and sorts SHA-256 hashes of the complete multiset on disk,
retaining duplicates. When a response contains blank nodes, it runs four rounds of
external-sort structural color refinement on the rows that contain blank nodes (matching
`canon()`) before hashing those rows, so blank node labels never decide equality. Its
`row-sha256-v1:` digests must be compared only with the same algorithm. A 64 MiB sort
buffer trades temporary disk space and extra fingerprinting time for bounded client memory.
Timed requests do not fingerprint results.

Blank nodes compare by structure. Each response is canonicalized on its own, so a blank
node label (which only has meaning inside one response) never decides equality, and two
different arrangements of blank nodes do not compare equal. This includes blank nodes inside
SELECT triple terms. Triple terms in N-Triples output (`<< ... >>`) are compared as text,
labels included. This is a limitation, and no suite returns them.

ASK queries record a digest of the boolean. CONSTRUCT and DESCRIBE queries are fetched as
N-Triples, parsed, and compared as a set of triples by RDF term identity (a graph has no
duplicates). The value digest normalizes the terms of that set without merging triples, so
`"1"^^xsd:integer` and `"1.0"^^xsd:decimal` stay two triples. Spacing, escapes in literals
and an explicit `xsd:string` do not matter. `--no-check` records the
row count with a fixed digest, for DESCRIBE queries whose result the specification leaves
to the engine.

A query whose own ORDER BY uses only variables that the result projects also records
`order`, a digest of the sequence of those key values in the returned order. Rows that tie
on the keys have the same key values, so a correct engine gives the same sequence whatever
it does with ties. The digest is recorded only for key columns whose order SPARQL defines.
These hold IRIs, unbound values and one class of literal (strings, numbers, booleans,
`xsd:dateTime` or `xsd:date`). A column with language-tagged strings, blank nodes, other
datatypes or a mix of literal classes gets no digest. A mix of `xsd:dateTime` values with and
without a time zone is not detected, although its order is partly undefined. ORDER BY with
expressions, and ORDER BY inside subqueries, are not checked.

With a LIMIT or a nonzero OFFSET, the rows that tie on the keys at the cut may be any of the tied
rows. For such a query, when the order digest applies, the script sends one more request, which
is not timed, with the cut widened by one row on each side. It leaves rows out of `exact` and
`value` only when that request shows that the row past the cut has the same keys as the boundary
row, which is the first row for an OFFSET and the last row when the result reaches the LIMIT.
`boundary_rows` says how many rows were left out, and it is 0 when no tie crosses the cut. Keys
that are unique, such as a final IRI key, never leave a row out. `OFFSET 0` is no cut. A failed
or inconsistent probe leaves every row in, and a failed one records `boundary_probe` as
`failed`, so it can cause a false rejection but never hides a wrong answer. The `order` digest
still covers every row, so the key values and the number of rows in each boundary group are
checked. A query with other keys, such as an expression, can still be rejected when rows tie at
the cut.

The whole request, not each wait, is limited to MAX_TIME seconds (default 300). A slower
answer is recorded as `error`. The boundary probe has its own MAX_TIME deadline, so the worst
case for one query is twice MAX_TIME.
"""

import hashlib
import functools
import json
import os
import re
import signal
import sqlite3
import subprocess
import sys
import tempfile
import urllib.error
import urllib.parse
import urllib.request
from decimal import Decimal, InvalidOperation, localcontext

XSD = "http://www.w3.org/2001/XMLSchema#"
NUMERIC = {XSD + t for t in (
    "integer", "decimal", "double", "float", "int", "long", "short", "byte",
    "nonNegativeInteger", "positiveInteger", "negativeInteger", "nonPositiveInteger",
    "unsignedLong", "unsignedInt", "unsignedShort", "unsignedByte")}


GEO = "http://www.opengis.net/ont/geosparql#"
WKT, GEOJSON = GEO + "wktLiteral", GEO + "geoJSONLiteral"
CRS84 = "<http://www.opengis.net/def/crs/OGC/1.3/CRS84>"
GEO_DECIMALS = int(os.environ.get("GEO_DECIMALS", "6"))


TOKEN = re.compile(r"\s*(?:([A-Za-z]+)|(\()|(\))|(,)|([-+]?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?))")


def _wkt_tokens(text):
    pos, out = 0, []
    while pos < len(text):
        m = TOKEN.match(text, pos)
        if not m or m.end() == pos:
            if text[pos:].strip() == "":
                break
            raise ValueError(f"unexpected {text[pos:pos + 10]!r}")
        pos = m.end()
        word, op, cl, comma, num = m.groups()
        out.append(("w", word.upper()) if word else ("(",) if op else (")",) if cl else (",",) if comma else ("n", float(num)))
    return out


def _parse_wkt(text):
    """WKT as (TYPE, body): body is a coordinate tuple, a list of bodies, or None (EMPTY)."""
    toks = _wkt_tokens(text)
    i = 0

    def peek():
        return toks[i] if i < len(toks) else (None,)

    def take(kind):
        nonlocal i
        t = peek()
        if t[0] != kind:
            raise ValueError(f"expected {kind}, got {t}")
        i += 1
        return t

    def items():
        # "(" item ("," item)* ")" where an item is a coordinate, a nested list or a tagged geometry
        take("(")
        out = []
        while True:
            t = peek()
            if t[0] == "n":
                nums = []
                while peek()[0] == "n":
                    nums.append(take("n")[1])
                out.append(tuple(round(x, GEO_DECIMALS) + 0.0 for x in nums[:2]))
            elif t[0] == "(":
                out.append(items())
            elif t[0] == "w":
                out.append(geom())
            else:
                raise ValueError(f"unexpected {t}")
            if peek()[0] == ",":
                take(",")
                continue
            take(")")
            return out

    def geom():
        typ = take("w")[1]
        while peek()[0] == "w" and peek()[1] in ("Z", "M", "ZM"):
            take("w")
        if peek()[0] == "w" and peek()[1] == "EMPTY":
            take("w")
            return (typ, None)
        return (typ, items())

    g = geom()
    if i != len(toks):
        raise ValueError("trailing input")
    return g


def _straight(a, b, c):
    """Whether b lies on the segment from a to c (a vertex that adds nothing)."""
    cross = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    scale = max(abs(c[0] - a[0]), abs(c[1] - a[1]), 1e-300)
    if abs(cross) > 10 ** -GEO_DECIMALS * scale:
        return False
    return min(a[0], c[0]) <= b[0] <= max(a[0], c[0]) and min(a[1], c[1]) <= b[1] <= max(a[1], c[1])


def _simplify(pts, closed):
    """Drop repeated vertices and vertices in the middle of a straight run."""
    out = []
    for p in pts:
        if not out or out[-1] != p:
            out.append(p)
    changed = True
    while changed and len(out) > (3 if closed else 2):
        changed = False
        n = len(out)
        for i in range(n) if closed else range(1, n - 1):
            if _straight(out[i - 1], out[i], out[(i + 1) % n]):
                del out[i]
                changed = True
                break
    return out


def _ring(coords):
    """A closed ring without its closing vertex or vertices on straight runs, from its
    smallest vertex, in the direction that gives the smaller sequence (equal rings
    compare equal)."""
    pts = [tuple(c) for c in coords]
    if len(pts) > 1 and pts[0] == pts[-1]:
        pts = pts[:-1]
    pts = _simplify(pts, True)
    if not pts:
        return ()
    k = pts.index(min(pts))
    fwd = pts[k:] + pts[:k]
    back = list(reversed(pts))
    k = back.index(min(back))
    back = back[k:] + back[:k]
    return tuple(min(fwd, back))


def _line(coords):
    pts = tuple(_simplify([tuple(c) for c in coords], False))
    return min(pts, tuple(reversed(pts)))


def _poly(rings):
    if not rings:
        return ()
    return (_ring(rings[0]),) + tuple(sorted(_ring(r) for r in rings[1:]))


def _norm(g):
    """A canonical, comparable form of a parsed geometry."""
    typ, body = g
    if body is None:
        return (typ, "EMPTY")
    if typ == "POINT":
        return ("POINT", tuple(body[0]))
    if typ in ("LINESTRING", "LINEARRING"):
        return ("LINESTRING", _line(body))
    if typ in ("POLYGON", "TRIANGLE"):
        return ("POLYGON", _poly(body))
    if typ == "MULTIPOINT":
        return ("MULTIPOINT", tuple(sorted(tuple(p[0]) if isinstance(p, list) else tuple(p) for p in body)))
    if typ == "MULTILINESTRING":
        return ("MULTILINESTRING", tuple(sorted(_line(l) for l in body)))
    if typ in ("MULTIPOLYGON", "TIN", "POLYHEDRALSURFACE"):
        return ("MULTIPOLYGON", tuple(sorted(_poly(p) for p in body)))
    if typ == "GEOMETRYCOLLECTION":
        return ("GEOMETRYCOLLECTION", tuple(sorted((_norm(m) for m in body), key=repr)))
    raise ValueError(f"unknown type {typ}")


def _from_geojson(v):
    t = v["type"].upper()
    if t == "GEOMETRYCOLLECTION":
        return (t, [_from_geojson(m) for m in v["geometries"]] or None)
    c = v["coordinates"]

    def r(x):
        if isinstance(x, list) and x and not isinstance(x[0], list):
            return tuple(round(float(n), GEO_DECIMALS) + 0.0 for n in x[:2])
        return [r(y) for y in x]

    if not c:
        return (t, None)
    if t == "POINT":
        return (t, [r(c)])
    return (t, r(c))


def geometry(value, dt):
    """A geometry literal's canonical form, or None when it does not parse: coordinates
    rounded, rings from their smallest vertex in a fixed direction, lines in a fixed
    direction, members of collections sorted. The CRS IRI is kept (CRS84's dropped)."""
    try:
        if dt == GEOJSON:
            return repr(_norm(_from_geojson(json.loads(value))))
        text = value.strip()
        crs = ""
        if text.startswith("<"):
            crs, _, text = text.partition(">")
            crs = "" if crs + ">" == CRS84 else crs + ">"
        if not text:
            return crs + "EMPTY"
        return crs + repr(_norm(_parse_wkt(text)))
    except (ValueError, KeyError, TypeError, IndexError, AttributeError):
        return None


def term(t, by_value):
    if t is None:
        return ("undef",)
    kind = t.get("type")
    if kind == "uri":
        return ("uri", t["value"])
    if kind == "bnode":
        return ("bnode", t.get("value", ""))
    if kind in ("literal", "typed-literal"):
        lang = t.get("xml:lang")
        if lang:
            return ("lang", t["value"], lang.lower(), t.get("its:dir", ""))
        dt = t.get("datatype", XSD + "string")
        if by_value and dt in (WKT, GEOJSON):
            g = geometry(t["value"], dt)
            if g is not None:
                return ("geom", g, dt)
        if by_value and dt in NUMERIC:
            try:
                # 12 significant digits: the precision of a non-terminating decimal
                # (an AVG) is implementation-defined
                with localcontext() as c:
                    c.prec = 12
                    v = +Decimal(t["value"])
                return ("num", str(v.normalize()) if v == v else "NaN")
            except InvalidOperation:
                pass
        return ("lit", t["value"], dt)
    if kind == "triple":
        v = t["value"]
        return ("triple",) + tuple(term(v[k], by_value) for k in ("subject", "predicate", "object"))
    return ("other", json.dumps(t, sort_keys=True))


def digest(rows):
    h = hashlib.sha256()
    for r in sorted(rows):
        h.update(repr(r).encode())
    return h.hexdigest()[:16]


def _bnodes(t):
    """The blank node labels of a term, including those inside a triple term."""
    if t and t[0] == "bnode":
        yield t[1]
    elif t and t[0] == "triple":
        for x in t[1:]:
            yield from _bnodes(x)


def canon(rows):
    """The digest of a solution multiset or a set of triples that does not depend on blank node
    labels. Each blank node gets a colour from the rows it occurs in (the other blank nodes shown
    by their own colour), refined four times, and the rows are digested with colours for labels.
    It tells apart the graphs that matter here, though it is not a full isomorphism test."""
    rows = list(rows)
    labels = {l for r in rows for t in r for l in _bnodes(t)}
    if not labels:
        return digest(rows)
    color = {l: "" for l in labels}

    def show(t, own=None):
        if t and t[0] == "bnode":
            return ("bnode", "*" if t[1] == own else color[t[1]])
        if t and t[0] == "triple":
            return ("triple",) + tuple(show(x, own) for x in t[1:])
        return t

    for _ in range(4):
        sig = {l: [] for l in labels}
        for r in rows:
            for l in {l for t in r for l in _bnodes(t)}:
                sig[l].append(tuple(show(t, l) for t in r))
        color = {l: hashlib.sha256(repr(sorted(sig[l])).encode()).hexdigest()[:12] for l in labels}
    return digest(tuple(show(t) for t in r) for r in rows)


UNESCAPE = re.compile(r"\\(u[0-9A-Fa-f]{4}|U[0-9A-Fa-f]{8}|[tbnrf\"'\\])")
ESCAPES = {"t": "\t", "b": "\b", "n": "\n", "r": "\r", "f": "\f", '"': '"', "'": "'", "\\": "\\"}
NT_LINE = re.compile(r"^(<[^>]*>|_:\S+)\s+(<[^>]*>)\s+(.+?)\s*\.\s*$")
NT_LITERAL = re.compile(r'^"((?:[^"\\]|\\.)*)"(?:@([A-Za-z0-9-]+)|\^\^<([^>]*)>)?$')


def _unescape(text):
    return UNESCAPE.sub(lambda m: chr(int(m.group(1)[1:], 16)) if m.group(1)[0] in "uU" else ESCAPES[m.group(1)], text)


def nt_term(tok):
    """An N-Triples term as the JSON form of a SPARQL result, so that `term` normalizes it. The
    lexical form is unescaped, so `\\u00e9` and `é` are the same literal."""
    if tok.startswith("<<"):
        return {"type": "other", "value": tok}
    if tok.startswith("<"):
        return {"type": "uri", "value": tok[1:-1]}
    if tok.startswith("_:"):
        return {"type": "bnode", "value": tok[2:]}
    m = NT_LITERAL.match(tok)
    if not m:
        return {"type": "other", "value": tok}
    t = {"type": "literal", "value": _unescape(m.group(1))}
    if m.group(2):
        t["xml:lang"] = m.group(2)
    elif m.group(3):
        t["datatype"] = m.group(3)
    return t


def nt_triples(text, by_value):
    """The set of triples of an N-Triples document: a graph has no duplicate triples, and the
    spacing and escapes of a line are not part of it."""
    out = set()
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        m = NT_LINE.match(line)
        if not m:
            out.add((("line", line),))
            continue
        out.add(tuple(term(nt_term(tok), by_value) for tok in m.groups()))
    return out


def nt_rows(text):
    """The triples of an N-Triples document as lists of JSON-form terms, each triple once by RDF
    term identity (the first occurrence is kept). A line that is not a triple is one `other` item."""
    out, seen = [], set()
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        m = NT_LINE.match(line)
        triple = tuple(nt_term(tok) for tok in m.groups()) if m else ({"type": "other", "value": line},)
        key = tuple(term(d, False) for d in triple)
        if key not in seen:
            seen.add(key)
            out.append(triple)
    return out


def graph_record(text, count_only, no_check):
    """The answer record of a CONSTRUCT or DESCRIBE result. The graph is a set of triples by term
    identity. The value digest normalizes the terms of that set without merging triples."""
    triples = nt_rows(text)
    rec = {"rows": len(triples)}
    if count_only:
        return rec
    if no_check:
        rec["exact"] = rec["value"] = "unchecked"
        return rec
    rec["exact"] = canon([tuple(term(d, False) for d in r) for r in triples])
    rec["value"] = canon([tuple(term(d, True) for d in r) for r in triples])
    if not triples:
        rec["first_row"] = None
        rec["last_row"] = None
    else:
        first_key = last_key = first_row = last_row = None
        for r in triples:
            if len(r) == 3:
                preview = {"s": format_term_preview(r[0]), "p": format_term_preview(r[1]), "o": format_term_preview(r[2])}
                key_t = ("" if preview["o"] is None else preview["o"],
                         "" if preview["p"] is None else preview["p"],
                         "" if preview["s"] is None else preview["s"])
            else:
                raw_val = _clip(r[0].get("value", ""), 240)
                preview = {"raw": raw_val}
                key_t = ("" if raw_val is None else raw_val,)
            if first_key is None or key_t < first_key:
                first_key, first_row = key_t, preview
            if last_key is None or key_t > last_key:
                last_key, last_row = key_t, preview
        rec["first_row"] = first_row
        rec["last_row"] = last_row
    return rec


def _blank(m):
    """The same-length blanking of one matched IRI, string or comment, so that positions in the
    blanked text are positions in the query."""
    t = m.group()
    if t[0] == "<":
        return "<" + " " * (len(t) - 2) + ">"
    if t[0] in "\"'":
        return t[0] + " " * (len(t) - 2) + t[0]
    return " " * len(t)


# an IRI reference, with the \\u and \\U escapes SPARQL allows in it
_IRIREF = re.compile(r"<(?:[^<>\"{}|^`\\\s]|\\u[0-9A-Fa-f]{4}|\\U[0-9A-Fa-f]{8})*>")


def blank_tokens(query):
    """The query with every comment, IRI and string literal, long or short, blanked to the
    same length as `_blank` blanks one, so that words inside them are not read as syntax and
    positions in the blanked text are positions in the query. A backslash escape outside a
    string, such as a prefixed name's `\\#`, is kept, so its hash opens no comment."""
    out, i, n = [], 0, len(query)
    while i < n:
        c = query[i]
        if c == "\\":
            out.append(query[i:i + 2])
            i += 2
            continue
        if c == "#":
            j = query.find("\n", i)
            j = n if j < 0 else j
            out.append(" " * (j - i))
        elif c == "<" and (m := _IRIREF.match(query, i)):
            j = m.end()
            out.append("<" + " " * (j - i - 2) + ">")
        elif query.startswith(c * 3, i) and c in "\"'":
            j = i + 3
            while j < n and not query.startswith(c * 3, j):
                j += 2 if query[j] == "\\" else 1
            j = min(n, j + 3)
            out.append(c + " " * max(0, j - i - 2) + c if j - i >= 2 else " " * (j - i))
        elif c in "\"'":
            j = i + 1
            while j < n and query[j] != c and query[j] != "\n":
                j += 2 if query[j] == "\\" else 1
            j = min(n, j + 1)
            out.append(c + " " * max(0, j - i - 2) + c if j - i >= 2 else " " * (j - i))
        else:
            out.append(c)
            j = i + 1
        i = j
    return "".join(out)[:n]


def _order_by_tail(query):
    """(start, tail) of the query's last top-level ORDER BY, where start is the index in `query`
    after the ORDER BY keywords and tail is the text from there with IRIs, strings and comments
    blanked to the same length, or None. Only an ORDER BY outside every group counts."""
    q = blank_tokens(query)
    depth, start = 0, None
    for m in re.finditer(r"[{}]|\border\s+by\b", q, re.I):
        if m.group() == "{":
            depth += 1
        elif m.group() == "}":
            depth -= 1
        elif depth == 0:
            start = m.end()
    return None if start is None else (start, q[start:])


def _after_order_by(query):
    """The text after the query's last top-level ORDER BY with strings, comments and IRIs blanked,
    or None."""
    t = _order_by_tail(query)
    return None if t is None else t[1]


_PN_CHARS_U_OR_DIGIT = (
    r"A-Za-z0-9_"
    r"\u00C0-\u00D6\u00D8-\u00F6\u00F8-\u02FF"
    r"\u0370-\u037D\u037F-\u1FFF"
    r"\u200C-\u200D\u2070-\u218F"
    r"\u2C00-\u2FEF\u3001-\uD7FF"
    r"\uF900-\uFDCF\uFDF0-\uFFFD"
    r"\U00010000-\U000EFFFF"
)
_SPARQL_VARNAME = rf"[{_PN_CHARS_U_OR_DIGIT}][{_PN_CHARS_U_OR_DIGIT}\u00B7\u0300-\u036F\u203F-\u2040]*"
_EXPR_TOKEN_RE = re.compile(
    r'\s*(?:'
    r'(<(?:[^<>"{}|^`\\\s]|\\u[0-9A-Fa-f]{4}|\\U[0-9A-Fa-f]{8})*>)'
    r'|("(?:[^"\\]|\\.)*"(?:@[A-Za-z0-9-]+|\^\^<[^>]*>)?|\'(?:[^\'\\]|\\.)*\'(?:@[A-Za-z0-9-]+|\^\^<[^>]*>)?)'
    r'|(#[^\n]*)'
    rf'|([?$]{_SPARQL_VARNAME})'
    r'|([A-Za-z_][A-Za-z_0-9-]*:[A-Za-z_0-9.-]*)'
    r'|([0-9]+(?:\.[0-9]*)?(?:[eE][+-]?[0-9]+)?|\.[0-9]+(?:[eE][+-]?[0-9]+)?)'
    r'|([A-Za-z_][A-Za-z_0-9]*)'
    r'|(<=|>=|!=|\|\||&&|[()/*+\-,=<>!])'
    r')'
)


def _expr_tokens(raw_expr):
    """Tokenize a SPARQL expression while skipping comments outside IRIs/literals and preserving
    variable case, IRI contents, prefixed names and literals."""
    pos, n, out = 0, len(raw_expr), []
    while pos < n:
        if raw_expr[pos].isspace():
            pos += 1
            continue
        m = _EXPR_TOKEN_RE.match(raw_expr, pos)
        if not m or m.end() == pos:
            return None
        pos = m.end()
        iri, lit, comment, var, pfx, num, word, op = m.groups()
        if comment is not None:
            continue
        if word is not None:
            # Bare SPARQL keywords/built-ins outside IRIs, prefixed names and variables are case-insensitive.
            out.append(("kw", word.lower()))
        elif var is not None:
            out.append(("var", "?" + var[1:]))
        else:
            out.append(("tok", iri or lit or pfx or num or op))
    return tuple(out) if out else None


def _select_aliases(query):
    """Map tokenized outer SELECT projection expressions `(expr AS ?var)` to `var`,
    slicing the original query text so IRIs, literals and variable case are preserved."""
    q = blank_tokens(query)
    m = re.search(r"\bselect\b", q, re.I)
    if not m:
        return {}
    end = q.find("{", m.end())
    if end < 0:
        return {}
    aliases = {}
    i = m.end()
    while i < end:
        if q[i] != "(":
            i += 1
            continue
        depth, start = 1, i + 1
        i += 1
        while i < end and depth > 0:
            if q[i] == "(":
                depth += 1
            elif q[i] == ")":
                depth -= 1
            i += 1
        if depth == 0:
            inner_blanked = q[start:i - 1]
            am = re.search(rf"\bas\s+[?$]({_SPARQL_VARNAME})\s*$", inner_blanked, re.I)
            if am:
                raw_expr = query[start:start + am.start()].strip()
                toks = _expr_tokens(raw_expr)
                if toks:
                    aliases[toks] = am.group(1)
    return aliases


def order_keys(query, head_vars):
    """The variables of the query's own ORDER BY when every key is a plain variable,
    `ASC(?v)`, `DESC(?v)`, or a projected `(expr AS ?v)` alias from the outer SELECT, else None."""
    tail_info = _order_by_tail(query)
    if tail_info is None:
        return None
    tail_start, tail = tail_info
    cut = re.search(r"\b(?:limit|offset)\b", tail, re.I)
    clause_len = cut.start() if cut else len(tail)
    clause = tail[:clause_len]
    raw_clause = query[tail_start:tail_start + clause_len]
    if not clause.strip():
        return None
    aliases = _select_aliases(query)
    keys = []
    i, n = 0, len(clause)
    while i < n:
        while i < n and clause[i].isspace():
            i += 1
        if i >= n:
            break
        m = re.match(rf"[?$]({_SPARQL_VARNAME})", clause[i:])
        if m:
            keys.append(m.group(1))
            i += m.end()
            continue
        m = re.match(r"(?:asc|desc)\s*\(", clause[i:], re.I)
        if m or clause[i] == "(":
            i += m.end() if m else 1
            depth, start = 1, i
            while i < n and depth > 0:
                if clause[i] == "(":
                    depth += 1
                elif clause[i] == ")":
                    depth -= 1
                i += 1
            if depth != 0:
                return None
            inner_raw = raw_clause[start:i - 1]
            toks = _expr_tokens(inner_raw)
            if toks is None:
                return None
            if len(toks) == 1 and toks[0][0] == "var":
                keys.append(toks[0][1][1:])
                continue
            if toks in aliases:
                keys.append(aliases[toks])
                continue
            return None
        return None
    if not keys or any(k not in head_vars for k in keys):
        return None
    return keys


def slice_of(query):
    """(limit, offset) of the query's own top-level ORDER BY ... LIMIT ... OFFSET ..., where limit
    is an integer or None and offset is an integer, 0 when there is none. A query without a
    top-level ORDER BY gives (None, 0)."""
    tail = _after_order_by(query)
    if tail is None:
        return None, 0
    lim = re.search(r"\blimit\s+(\d+)", tail, re.I)
    off = re.search(r"\boffset\s+(\d+)", tail, re.I)
    return (int(lim.group(1)) if lim else None), (int(off.group(1)) if off else 0)


def probe_query(query, offset, count):
    """The query with its top-level LIMIT and OFFSET clauses replaced by `LIMIT count OFFSET offset`,
    put where the earlier of the two clauses was so that a trailing VALUES block stays valid. Only
    called for a query with at least one of the clauses."""
    start, tail = _order_by_tail(query)
    spans = [(start + m.start(), start + m.end())
             for m in re.finditer(r"\b(?:limit|offset)\s+\d+", tail, re.I)]
    chars = list(query)
    for a, b in spans:
        chars[a:b] = " " * (b - a)
    at = min(a for a, _ in spans)
    text = "".join(chars)
    return text[:at] + f" LIMIT {count} OFFSET {offset} " + text[at:]


# literal classes whose order SPARQL defines. xsd:date is outside the SPARQL 1.1 operator table, but
# every compared engine orders it and BSBM query 8 sorts on it.
LITERAL_CLASS = {XSD + "string": "str", XSD + "boolean": "bool", XSD + "dateTime": "dateTime",
                 XSD + "date": "date"}


def orderable(seq):
    """Whether SPARQL defines the order of every key column of `seq`, a list of key tuples of
    value-normalized terms. IRIs, unbound values and one class of literal are ordered, and a mix of
    literal classes, language-tagged strings, blank nodes and other datatypes are not."""
    for col in zip(*seq):
        classes = set()
        for t in col:
            if t[0] in ("undef", "uri"):
                continue
            if t[0] == "num":
                classes.add("num")
            elif t[0] == "lit" and t[2] in LITERAL_CLASS:
                classes.add(LITERAL_CLASS[t[2]])
            else:
                return False
        if len(classes) > 1:
            return False
    return True


def boundary_edge(query, bindings, keys, seq, run):
    """(edge, probed) for a query with a LIMIT or an offset. `edge` holds the key tuples of the
    boundary rows that the probe request `run` shows tied with the row past the cut, and `probed`
    is "failed" when the probe raised, else None. Nothing is an edge without a shown tie, or when
    the probe disagrees with the answer."""
    n, o = slice_of(query)
    k = len(bindings)
    low = o > 0 and k > 0
    high = n is not None and k > 0 and k == n
    if run is None or not (low or high):
        return set(), None
    lo = 1 if low else 0
    count = 2 if n is None else k + lo + (1 if high else 0)
    try:
        res = run(probe_query(query, o - 1 if low else o, count))
        probe = [tuple(term(b.get(v), True) for v in keys) for b in res["results"]["bindings"]]
    except Exception:  # noqa: BLE001 - a failed probe masks nothing
        return set(), "failed"
    need = min(k, count - lo)
    if probe[lo:lo + need] != seq[:need]:
        return set(), None
    edge = set()
    if low and probe[0] == seq[0]:
        edge.add(seq[0])
    if high and len(probe) > lo + k and probe[lo + k] == seq[-1]:
        edge.add(seq[-1])
    return edge, None


def _clip(text, limit=120):
    if text is None:
        return None
    if len(text) <= limit:
        return text
    return text[:limit - 3] + "..."


def format_term_preview(b):
    if b is None:
        return None
    t = b.get("type")
    if t == "uri":
        return _clip(f"<{b['value']}>")
    if t == "bnode":
        return _clip(f"_:{b['value']}")
    if t == "triple":
        v = b["value"]
        return _clip(f"<< {format_term_preview(v.get('subject'))} {format_term_preview(v.get('predicate'))} {format_term_preview(v.get('object'))} >>")
    val = b.get("value", "")
    lang = b.get("xml:lang")
    dt = b.get("datatype")
    quoted = json.dumps(val, ensure_ascii=False)
    if lang:
        return _clip(f"{quoted}@{lang.lower()}")
    if dt and dt != XSD + "string":
        return _clip(f"{quoted}^^<{dt}>")
    return _clip(quoted)


def preview_select_row(binding, vars_):
    return {v: format_term_preview(binding.get(v)) for v in vars_}


def preview_row_sort_key(preview, vars_):
    return tuple("" if preview.get(v) is None else preview[v] for v in vars_)


def select_record(query, res, count_only, run=None):
    """The answer record of a SELECT result in SPARQL JSON form. `run` takes a query text and
    returns its parsed SPARQL JSON result or raises, and serves the boundary probe."""
    # variable order in the head is not part of a solution (engines differ)
    vars_ = sorted(res["head"].get("vars", []))
    bindings = res["results"]["bindings"]
    rec = {"rows": len(bindings)}
    if count_only:
        return rec
    keys = order_keys(query, vars_)
    seq = [tuple(term(b.get(v), True) for v in keys) for b in bindings] if keys else None
    ordered = seq is not None and orderable(seq)
    kept = bindings
    if ordered:
        # the sequence of ORDER BY keys, which ties in the keys cannot change
        rec["order"] = hashlib.sha256(repr(seq).encode()).hexdigest()[:16]
        limit, offset = slice_of(query)
        if limit is not None or offset:
            # rows that tie on the key across the cut may be any of the tied rows, so only their
            # keys count, and a second request shows whether a tie crosses the cut
            edge, probed = boundary_edge(query, bindings, keys, seq, run)
            if probed:
                rec["boundary_probe"] = probed
            kept = [b for b, kt in zip(bindings, seq) if kt not in edge]
            rec["boundary_rows"] = len(bindings) - len(kept)
    for key, by_value in (("exact", False), ("value", True)):
        rec[key] = canon(tuple(term(b.get(v), by_value) for v in vars_) for b in kept)
    if not bindings:
        rec["first_row"] = None
        rec["last_row"] = None
    elif ordered:
        rec["first_row"] = preview_select_row(bindings[0], vars_)
        rec["last_row"] = preview_select_row(bindings[-1], vars_)
    else:
        first_key = last_key = first_row = last_row = None
        for b in bindings:
            preview = preview_select_row(b, vars_)
            key_t = preview_row_sort_key(preview, vars_)
            if first_key is None or key_t < first_key:
                first_key, first_row = key_t, preview
            if last_key is None or key_t > last_key:
                last_key, last_row = key_t, preview
        rec["first_row"] = first_row
        rec["last_row"] = last_row
    return rec


def form(query):
    """select, ask, construct or describe: the first of these words outside IRIs and comments."""
    q = re.sub(r"#[^\n]*", "", re.sub(r"<[^<>\s]*>", "", query))
    m = re.search(r"\b(select|construct|describe|ask)\b", q, re.I)
    return m.group(1).lower() if m else "select"


class Deadline(Exception):
    pass


class HTTPFailure(Exception):
    """An HTTP error whose bounded diagnostic excerpt was read while the request deadline was active."""

    def __init__(self, code, message, content_type=None, snippet="", body_timed_out=False):
        super().__init__(message)
        self.code = code
        self.content_type = content_type
        self.snippet = snippet
        self.body_timed_out = body_timed_out


def fetch(req, seconds, consume=None):
    """The whole response body, or Deadline when it takes longer than `seconds` altogether.

    A streaming consumer receives a callback to end the request deadline once it has
    validated the complete HTTP body. Its later disk sorting is outside that deadline.
    HTTP error excerpts are read while the deadline is still armed, and the error
    response is always closed before returning.
    """
    def expire(*_):
        raise Deadline(f"no complete answer in {seconds:g} s")

    old = signal.signal(signal.SIGALRM, expire)
    signal.setitimer(signal.ITIMER_REAL, seconds)
    try:
        try:
            with urllib.request.urlopen(req, timeout=seconds) as r:
                return consume(r, lambda: signal.setitimer(signal.ITIMER_REAL, 0)) if consume else r.read()
        except urllib.error.HTTPError as err:
            code = err.code
            ctype = err.headers.get("Content-Type") if err.headers else None
            msg = str(err)
            snippet = ""
            body_timed_out = False
            try:
                snippet = err.read(512).decode("utf-8", errors="replace").strip()
            except Deadline:
                body_timed_out = True
            except Exception:  # noqa: BLE001
                snippet = ""
            finally:
                try:
                    err.close()
                except Exception:  # noqa: BLE001
                    pass
            raise HTTPFailure(code, msg, ctype, snippet, body_timed_out) from None
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, old)


_PN_CHARS = rf"{_PN_CHARS_U_OR_DIGIT}\-\u00B7\u0300-\u036F\u203F-\u2040"
_BLANK_NODE_LABEL = re.compile(rf"_:[{_PN_CHARS_U_OR_DIGIT}](?:[{_PN_CHARS}.]*[{_PN_CHARS}])?")


def tsv_term(text, allow_bnodes=False):
    """A SPARQL TSV field as a SPARQL JSON term. Reject syntax we cannot compare safely."""
    if not text:
        return None
    if text.startswith("<<"):
        raise ValueError("streamed TSV fingerprints do not support triple terms")
    if text.startswith("_:"):
        if not allow_bnodes:
            raise ValueError("streamed TSV fingerprints do not support blank nodes or triple terms")
        if not _BLANK_NODE_LABEL.fullmatch(text):
            raise ValueError(f"invalid SPARQL TSV field {text[:80]!r}")
        return {"type": "bnode", "value": text[2:]}
    if text.startswith("<") and text.endswith(">"):
        return {"type": "uri", "value": _unescape(text[1:-1])}
    if NT_LITERAL.fullmatch(text):
        return nt_term(text)
    if text in ("true", "false"):
        datatype = "boolean"
    elif re.fullmatch(r"[+-]?[0-9]+", text):
        datatype = "integer"
    elif re.fullmatch(r"[+-]?(?:[0-9]+\.[0-9]*|\.[0-9]+)", text):
        datatype = "decimal"
    elif re.fullmatch(r"[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)[eE][+-]?[0-9]+", text):
        datatype = "double"
    else:
        raise ValueError(f"invalid SPARQL TSV field {text[:80]!r}")
    return {"type": "literal", "value": text, "datatype": XSD + datatype}


def _encode_row_sort_key(row):
    """Order-preserving binary key matching Python's lexicographic tuple-of-string-tuples sort."""
    parts = []
    for t in row:
        for field in t:
            parts.append(b"\x01")
            parts.append(field.encode("utf-8").replace(b"\x00", b"\x00\x01"))
            parts.append(b"\x00\x00")
        parts.append(b"\x00")
    return b"".join(parts)


def _refine_bnode_rows(bnode_path, out_hash_path, directory):
    """Canonicalize blank node rows with 4-round structural color refinement on disk.

    Matches `canon()`'s exact per-round `sha256(repr(sorted(sig[l])))[:12]` coloring using
    a disposable disk-backed SQLite database with a 16 MiB page cache so neither the color
    map nor per-label signature lists grow unboundedly in RAM. Appends one SHA-256 hash per
    colored row to `out_hash_path` (for the outer `row-sha256-v1:` digest).
    """
    db_path = os.path.join(directory, "bnode-refine.sqlite")
    batch_size = 4096
    conn = sqlite3.connect(db_path)
    try:
        conn.execute("PRAGMA cache_size = -16384")
        conn.execute("PRAGMA temp_store = FILE")
        conn.execute("PRAGMA journal_mode = OFF")
        conn.execute("PRAGMA synchronous = OFF")
        conn.execute("CREATE TABLE colors (label TEXT PRIMARY KEY, color TEXT NOT NULL)")

        for _ in range(4):
            conn.execute("DROP TABLE IF EXISTS sigs")
            conn.execute("CREATE TABLE sigs (label TEXT NOT NULL, sort_key BLOB NOT NULL, row_repr BLOB NOT NULL)")

            @functools.lru_cache(maxsize=4096)
            def lookup_color(lbl):
                row = conn.execute("SELECT color FROM colors WHERE label = ?", (lbl,)).fetchone()
                return row[0] if row is not None else ""

            sig_batch = []
            with open(bnode_path, "r", encoding="utf-8") as stream:
                for line in stream:
                    row = tuple(tuple(t) for t in json.loads(line))
                    labels = {t[1] for t in row if t[0] == "bnode"}
                    for own in labels:
                        shown = tuple(
                            ("bnode", "*" if t[1] == own else lookup_color(t[1]))
                            if t[0] == "bnode" else t
                            for t in row
                        )
                        sig_batch.append((own, _encode_row_sort_key(shown), repr(shown).encode("utf-8")))
                        if len(sig_batch) >= batch_size:
                            conn.executemany("INSERT INTO sigs (label, sort_key, row_repr) VALUES (?, ?, ?)", sig_batch)
                            sig_batch.clear()
            if sig_batch:
                conn.executemany("INSERT INTO sigs (label, sort_key, row_repr) VALUES (?, ?, ?)", sig_batch)
                sig_batch.clear()
            lookup_color.cache_clear()
            conn.commit()

            conn.execute("DROP TABLE IF EXISTS colors_next")
            conn.execute("CREATE TABLE colors_next (label TEXT PRIMARY KEY, color TEXT NOT NULL)")
            color_batch = []
            read_cur = conn.execute("SELECT label, row_repr FROM sigs ORDER BY label, sort_key")
            cur_label = None
            hasher = None
            for lbl, row_repr in read_cur:
                if lbl != cur_label:
                    if cur_label is not None:
                        hasher.update(b"]")
                        color_batch.append((cur_label, hasher.hexdigest()[:12]))
                        if len(color_batch) >= batch_size:
                            conn.executemany("INSERT INTO colors_next (label, color) VALUES (?, ?)", color_batch)
                            color_batch.clear()
                    cur_label = lbl
                    hasher = hashlib.sha256(b"[")
                else:
                    hasher.update(b", ")
                hasher.update(row_repr)
            if cur_label is not None:
                hasher.update(b"]")
                color_batch.append((cur_label, hasher.hexdigest()[:12]))
            if color_batch:
                conn.executemany("INSERT INTO colors_next (label, color) VALUES (?, ?)", color_batch)
                color_batch.clear()
            conn.execute("DROP TABLE sigs")
            conn.execute("DROP TABLE colors")
            conn.execute("ALTER TABLE colors_next RENAME TO colors")
            conn.commit()

        @functools.lru_cache(maxsize=4096)
        def final_color(lbl):
            row = conn.execute("SELECT color FROM colors WHERE label = ?", (lbl,)).fetchone()
            return row[0] if row is not None else ""

        with open(bnode_path, "r", encoding="utf-8") as stream, open(out_hash_path, "ab") as out:
            for line in stream:
                row = tuple(tuple(t) for t in json.loads(line))
                colored = tuple(
                    ("bnode", final_color(t[1])) if t[0] == "bnode" else t
                    for t in row
                )
                out.write(hashlib.sha256(repr(colored).encode("utf-8")).hexdigest().encode("ascii") + b"\n")
        final_color.cache_clear()
    finally:
        conn.close()
        if os.path.exists(db_path):
            os.remove(db_path)


def _append_file(src_path, dst_path):
    with open(src_path, "rb") as src, open(dst_path, "ab") as dst:
        for chunk in iter(lambda: src.read(1 << 20), b""):
            dst.write(chunk)


def sorted_row_digest(path, directory):
    """Hash the sorted SHA-256 row hashes, retaining duplicate solutions and bounding RAM.

    This deliberately has a distinct algorithm tag from the legacy in-memory digest.
    All engines in a query comparison must use the same fingerprint path.
    """
    h = hashlib.sha256()
    with tempfile.TemporaryFile() as errors:
        with subprocess.Popen(["sort", "--parallel=1", "-S", "64M", "-T", directory, path],
                              stdout=subprocess.PIPE, stderr=errors,
                              env=dict(os.environ, LC_ALL="C")) as proc:
            for chunk in iter(lambda: proc.stdout.read(1 << 20), b""):
                h.update(chunk)
            proc.stdout.close()
            if proc.wait():
                errors.seek(0)
                raise ValueError("sorting answer hashes failed: " + errors.read(200).decode(errors="replace"))
    return "row-sha256-v1:" + h.hexdigest()


@functools.lru_cache(maxsize=8192)
def canonical_tsv_field(text, allow_bnodes=False):
    """Cache a bounded number of repeated RDF terms, never solution rows."""
    parsed = tsv_term(text, allow_bnodes=allow_bnodes)
    ex = term(parsed, False)
    va = term(parsed, True)
    return repr(ex), repr(va), ex, va


def response_lines(response):
    """Split a strict HTTP body reader into lines without hiding chunk framing failures."""
    read = getattr(response, "read1", response.read)
    pending = b""
    while chunk := read(1 << 16):
        pieces = (pending + chunk).split(b"\n")
        pending = pieces.pop()
        for piece in pieces:
            yield piece + b"\n"
    if pending:
        yield pending


def streamed_tsv_record(response, query, count_only, raw_path=None, finish_response=None, allow_bnodes=False):
    """Consume a complete SELECT response with bounded client memory.

    Disk holds one SHA-256 per solution, and a second copy only when value normalization
    changes a term. Ordered SELECT queries without LIMIT/OFFSET stream the ORDER BY key
    sequence digest in O(1) memory, matching select_record's `order` digest. When
    `allow_bnodes` is True, rows containing blank nodes are spilled separately and
    canonicalized with 4-round structural color refinement before hashing. Direct callers
    default to `allow_bnodes=False`, rejecting blank nodes and triple terms; sliced
    ORDER BY queries (LIMIT/OFFSET) always require the legacy checker.
    """
    if form(query) != "select":
        raise ValueError("streamed TSV fingerprints require a SELECT query")
    limit, offset = slice_of(query)
    if limit is not None or offset:
        raise ValueError("streamed TSV fingerprints do not support ORDER BY with LIMIT or OFFSET")
    raw = open(raw_path + ".tmp", "wb") if raw_path else None
    try:
        lines = iter(response_lines(response))

        def line():
            data = next(lines, b"")
            if raw:
                raw.write(data)
            if data and not data.endswith(b"\n"):
                raise ValueError("incomplete SPARQL TSV line")
            return data.decode().removesuffix("\n").removesuffix("\r") if data else None

        header = line()
        names = header.split("\t") if header is not None else []
        if not names or any(not re.fullmatch(r"\?[A-Za-z_][A-Za-z_0-9]*", n) for n in names) or len(set(names)) != len(names):
            raise ValueError("invalid SPARQL TSV header")
        order = sorted(range(len(names)), key=lambda i: names[i])
        var_names = [names[i].lstrip("?") for i in order]
        keys = None if count_only else order_keys(query, var_names)
        key_indices = [var_names.index(k) for k in keys] if keys is not None else None
        order_hasher = hashlib.sha256(b"[") if keys is not None else None
        col_classes = [set() for _ in keys] if keys is not None else None
        is_orderable = keys is not None
        with tempfile.TemporaryDirectory(prefix="bench-answer-") as directory:
            exact_path = os.path.join(directory, "exact")
            value_path = os.path.join(directory, "value")
            bnode_exact_path = os.path.join(directory, "bnode-exact")
            bnode_value_path = os.path.join(directory, "bnode-value")
            value = None
            bnode_exact = None
            bnode_value = None
            rows = 0
            first_key = last_key = first_row = last_row = None
            seq_first_vals = seq_last_vals = None
            try:
                with open(exact_path, "wb") as exact:
                    while (text := line()) is not None:
                        fields = text.split("\t")
                        if len(fields) != len(names):
                            raise ValueError("SPARQL TSV row has the wrong number of fields")
                        terms = [canonical_tsv_field(fields[i], allow_bnodes) for i in order]
                        rows += 1
                        if count_only:
                            continue
                        row_vals = tuple(_clip(fields[i]) if fields[i] else None for i in order)
                        if seq_first_vals is None:
                            seq_first_vals = row_vals
                        seq_last_vals = row_vals
                        row_key = tuple("" if v is None else v for v in row_vals)
                        if first_key is None or row_key < first_key:
                            first_key = row_key
                            first_row = dict(zip(var_names, row_vals))
                        if last_key is None or row_key > last_key:
                            last_key = row_key
                            last_row = dict(zip(var_names, row_vals))
                        if is_orderable and key_indices is not None and order_hasher is not None and col_classes is not None:
                            key_tuple = tuple(terms[idx][3] for idx in key_indices)
                            for j, t in enumerate(key_tuple):
                                if t[0] in ("undef", "uri"):
                                    continue
                                if t[0] == "num":
                                    col_classes[j].add("num")
                                elif t[0] == "lit" and t[2] in LITERAL_CLASS:
                                    col_classes[j].add(LITERAL_CLASS[t[2]])
                                else:
                                    is_orderable = False
                                    break
                                if len(col_classes[j]) > 1:
                                    is_orderable = False
                                    break
                            if is_orderable:
                                if rows > 1:
                                    order_hasher.update(b", ")
                                order_hasher.update(repr(key_tuple).encode())
                        end = ",)" if len(terms) == 1 else ")"
                        ex = ("(" + ", ".join(t[0] for t in terms) + end).encode()
                        va = ("(" + ", ".join(t[1] for t in terms) + end).encode()
                        if any(t[2][0] == "bnode" for t in terms):
                            if bnode_exact is None:
                                bnode_exact = open(bnode_exact_path, "wb")
                            if bnode_value is None and ex != va:
                                bnode_exact.flush()
                                bnode_value = open(bnode_value_path, "wb")
                                with open(bnode_exact_path, "rb") as prior:
                                    for chunk in iter(lambda: prior.read(1 << 20), b""):
                                        bnode_value.write(chunk)
                            bnode_exact.write(json.dumps([t[2] for t in terms], ensure_ascii=False).encode("utf-8") + b"\n")
                            if bnode_value is not None:
                                bnode_value.write(json.dumps([t[3] for t in terms], ensure_ascii=False).encode("utf-8") + b"\n")
                            continue
                        eh = hashlib.sha256(ex).hexdigest().encode() + b"\n"
                        if value is None and ex != va:
                            exact.flush()
                            value = open(value_path, "wb")
                            with open(exact_path, "rb") as prior:
                                for chunk in iter(lambda: prior.read(1 << 20), b""):
                                    value.write(chunk)
                        exact.write(eh)
                        if value is not None:
                            value.write(eh if ex == va else hashlib.sha256(va).hexdigest().encode() + b"\n")
                    if getattr(response, "length", 0):
                        raise ValueError("incomplete HTTP response body")
                    if finish_response:
                        finish_response()
            finally:
                if value is not None:
                    value.close()
                if bnode_exact is not None:
                    bnode_exact.close()
                if bnode_value is not None:
                    bnode_value.close()
            has_value_diff = value is not None or bnode_value is not None
            if not count_only and bnode_exact is not None:
                if bnode_value is not None:
                    if value is None:
                        with open(exact_path, "rb") as prior, open(value_path, "wb") as dst:
                            for chunk in iter(lambda: prior.read(1 << 20), b""):
                                dst.write(chunk)
                    _refine_bnode_rows(bnode_exact_path, exact_path, directory)
                    _refine_bnode_rows(bnode_value_path, value_path, directory)
                elif value is not None:
                    bnode_hashes = os.path.join(directory, "bnode-hashes")
                    _refine_bnode_rows(bnode_exact_path, bnode_hashes, directory)
                    _append_file(bnode_hashes, exact_path)
                    _append_file(bnode_hashes, value_path)
                else:
                    _refine_bnode_rows(bnode_exact_path, exact_path, directory)
            rec = {"rows": rows}
            if not count_only:
                ordered = keys is not None and is_orderable and order_hasher is not None
                if ordered:
                    order_hasher.update(b"]")
                    rec["order"] = order_hasher.hexdigest()[:16]
                rec["exact"] = sorted_row_digest(exact_path, directory)
                rec["value"] = sorted_row_digest(value_path, directory) if has_value_diff else rec["exact"]
                if ordered:
                    rec["first_row"] = dict(zip(var_names, seq_first_vals)) if seq_first_vals is not None else None
                    rec["last_row"] = dict(zip(var_names, seq_last_vals)) if seq_last_vals is not None else None
                else:
                    rec["first_row"] = first_row
                    rec["last_row"] = last_row
            if raw:
                raw.close()
                os.replace(raw_path + ".tmp", raw_path)
            return rec
    finally:
        if raw and not raw.closed:
            raw.close()
        if raw_path and os.path.exists(raw_path + ".tmp"):
            os.remove(raw_path + ".tmp")


def classify_answer_error(exc):
    """Build a structured error record distinguishing timeouts, HTTP budgets/unsupported formats and TSV dialects."""
    rec = {"rows": "error", "error": str(exc)[:200]}
    if isinstance(exc, (Deadline, TimeoutError)):
        rec["failure_class"] = "timeout"
        return rec
    if isinstance(exc, (HTTPFailure, urllib.error.HTTPError)):
        code = exc.code
        rec["http_status"] = code
        if isinstance(exc, HTTPFailure):
            ctype = exc.content_type
            snippet = exc.snippet
        else:
            ctype = exc.headers.get("Content-Type") if exc.headers else None
            snippet = ""
            try:
                exc.close()
            except Exception:  # noqa: BLE001
                pass
        if ctype:
            rec["content_type"] = ctype
        if snippet:
            rec["response_snippet"] = " ".join(snippet.split())[:240]
        low = snippet.lower()
        if code == 507:
            rec["failure_class"] = "http-507-budget"
        elif code == 503:
            rec["failure_class"] = "http-503-overloaded"
        elif code in (406, 415):
            rec["failure_class"] = "http-406-unsupported-format"
        elif code in (408, 504):
            rec["failure_class"] = "timeout"
        elif code == 400:
            rec["failure_class"] = "unsupported-query" if "unsupported" in low else "http-400-bad-request"
        elif code == 500:
            rec["failure_class"] = "http-500-server-error"
        else:
            rec["failure_class"] = f"http-{code}"
        return rec
    if isinstance(exc, urllib.error.URLError):
        if isinstance(getattr(exc, "reason", None), TimeoutError):
            rec["failure_class"] = "timeout"
        else:
            rec["failure_class"] = "connection-error"
        return rec
    if isinstance(exc, ValueError):
        msg = str(exc)
        if "invalid SPARQL TSV field" in msg or "invalid SPARQL TSV header" in msg:
            rec["failure_class"] = "unsupported-tsv-dialect"
        elif "streamed TSV fingerprints" in msg:
            rec["failure_class"] = "unsupported-stream-tsv"
        elif "incomplete HTTP" in msg or "incomplete SPARQL TSV" in msg:
            rec["failure_class"] = "incomplete-body"
        elif isinstance(exc, json.JSONDecodeError) or "invalid SPARQL JSON" in msg:
            rec["failure_class"] = "invalid-response"
        else:
            rec["failure_class"] = "parse-error"
        return rec
    rec["failure_class"] = "client-error"
    return rec


def main():
    endpoint, qfile, out, name, engine = sys.argv[1:6]
    count_only = "--count-only" in sys.argv[6:]
    no_check = "--no-check" in sys.argv[6:]
    stream_tsv = "--stream-tsv" in sys.argv[6:]
    with open(qfile) as f:
        query = f.read()
    kind = form(query)
    graph = kind in ("construct", "describe")
    url = endpoint if endpoint.startswith("http") else "http://" + endpoint

    def request(text):
        return urllib.request.Request(
            url, data=urllib.parse.urlencode({"query": text}).encode(),
            headers={"Accept": "text/tab-separated-values" if stream_tsv else "application/n-triples" if graph else "application/sparql-results+json",
                     "Content-Type": "application/x-www-form-urlencoded"})

    max_time = float(os.environ.get("MAX_TIME", "300"))
    raw_dir = os.environ.get("ANSWERS_RAW_DIR")
    raw_path = None
    if raw_dir:
        # the whole response, for a later look at a disagreement the digests only detect. A
        # capture of an earlier run goes first, so a failed request leaves no answer behind.
        os.makedirs(raw_dir, exist_ok=True)
        raw_path = os.path.join(raw_dir, f"{name}.{engine}.{'tsv' if stream_tsv else 'nt' if graph else 'json'}")
        if os.path.exists(raw_path):
            os.remove(raw_path)
    try:
        if stream_tsv:
            rec = fetch(request(query), max_time,
                        lambda response, done: streamed_tsv_record(response, query, count_only, raw_path, done, allow_bnodes=True))
        else:
            rec = None
            body = fetch(request(query), max_time)
        if raw_path and not stream_tsv:
            with open(raw_path + ".tmp", "wb") as f:
                f.write(body)
            os.replace(raw_path + ".tmp", raw_path)
        if stream_tsv:
            pass
        elif graph:
            rec = graph_record(body.decode(), count_only, no_check)
        else:
            res = json.loads(body)
            if kind == "ask":
                raw_bool = res.get("boolean") if isinstance(res, dict) else None
                if not isinstance(raw_bool, bool):
                    raise ValueError("invalid SPARQL JSON ASK boolean")
                rec = {"rows": 1, "first_row": {"boolean": raw_bool}, "last_row": {"boolean": raw_bool}}
                rec["exact"] = rec["value"] = digest([(raw_bool,)])
            else:
                rec = select_record(query, res, count_only,
                                    lambda text: json.loads(fetch(request(text), max_time)))
    except Exception as e:  # noqa: BLE001 - any failure is recorded, not raised
        rec = classify_answer_error(e)
    rec["query_sha256"] = hashlib.sha256(query.encode()).hexdigest()
    d = {}
    if os.path.exists(out):
        with open(out) as f:
            d = json.load(f)
    d.setdefault(name, {})[engine] = rec
    with open(out, "w") as f:
        json.dump(d, f, indent=1)
    print(rec["rows"])


if __name__ == "__main__":
    main()
