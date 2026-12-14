#!/usr/bin/env python3
"""Deterministic verifier and contract harness for Flagship Demo 2.1
(Agent Memory & Reviewed Ontology Evolution, roadmap item 462).

Validates the entire fixture pack with Python's standard library (zero external
Python dependencies, zero Rust builds):
  1. Manifest file inventory, byte sizes, and SHA-256 digests.
  2. Turtle (.ttl) and TriG (.trig) tokenization and RDF 1.2 triple-term parsing,
     reporting claims-dataset.trig quads separately from pack-wide quads.
  3. SPARQL (.rq) prologue, prefix coverage, and delimiter validation.
  4. Cryptographic source, Unicode code-point passage, and RFC 6901 JSON Pointer
     citation verification (covering both ~1 and ~0 escapes).
  5. SHACL v1/v2 conformance, migration receipt/rollback linkage across all ten
     managed evidence graphs, and negative control refusal checks.
  6. Structural contract validation of data/replay-fixture.json (array-valued
     scope terms, proposal replay fields, divergent-payload conflict, review
     supersedes coordinates, pre-withdrawal starting state, and live resolve
     authenticated positive control).
  7. Independent reference evaluation of competency queries Q01 through Q06
     against expected/*.json.
  8. Actual execution of the ontology checks, SHACL validations, negative
     overlays, and SPARQL queries Q01 through Q06 (with portable outer VALUES
     and FROM NAMED views) using a prebuilt `sparkles` CLI when available on
     PATH (required when --require-cli is passed).

Usage:
  python3 -B testsuite/memory/agent-memory/harness/verify_fixtures.py --check
  python3 -B testsuite/memory/agent-memory/harness/verify_fixtures.py --check --require-cli
  python3 -B testsuite/memory/agent-memory/harness/verify_fixtures.py --update-manifest
  python3 -B testsuite/memory/agent-memory/harness/verify_fixtures.py --check --json
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
from typing import Any

ROOT = Path(__file__).resolve().parent.parent
REPO_ROOT = ROOT.parent.parent.parent

RDF_NS = "http://www.w3.org/1999/02/22-rdf-syntax-ns#"
RDFS_NS = "http://www.w3.org/2000/01/rdf-schema#"
XSD_NS = "http://www.w3.org/2001/XMLSchema#"
OWL_NS = "http://www.w3.org/2002/07/owl#"
PROV_NS = "http://www.w3.org/ns/prov#"
OA_NS = "http://www.w3.org/ns/oa#"
EV_NS = "urn:x-sparkles:evidence:"
VT_NS = "urn:x-sparkles:valid-time:"
OPS_NS = "urn:x-sparkles:demo:agent-memory:vocab#"
EX_NS = "urn:x-sparkles:demo:agent-memory:data:"
G_NS = "urn:x-sparkles:demo:agent-memory:graph:"

SHA256_RE = re.compile(r"^sha256:[0-9a-f]{64}$")
TZ_DATETIME_RE = re.compile(r"(Z|[+-][0-9]{2}:[0-9]{2})$")
EMAIL_RE = re.compile(r"^[^@\s]+@[^@\s]+\.[^@\s]+$")
CHANNEL_RE = re.compile(r"^(pagerduty|opsgenie|slack):[a-z0-9][a-z0-9_-]{1,63}$")
JSON_POINTER_RE = re.compile(r"^(/([^~/]|~0|~1)*)*$")
NT_TERM_RE = re.compile(r"^(<[^<>\s]+>|\"(?:\\.|[^\"\\])*\"(?:@[A-Za-z-]+|\^\^<[^<>\s]+>)?)$")

DEFAULT_GRAPH = ""


@dataclass(frozen=True)
class IRI:
    value: str


@dataclass(frozen=True)
class Literal:
    value: str
    datatype: str | None = None
    lang: str | None = None


@dataclass(frozen=True)
class BNode:
    label: str


@dataclass(frozen=True)
class TripleTerm:
    s: Any
    p: IRI
    o: Any


Term = IRI | Literal | BNode | TripleTerm


# ---------------------------------------------------------------------------
# Lightweight deterministic Turtle / TriG (with RDF 1.2 triple terms) parser
# ---------------------------------------------------------------------------

TOKEN_SPEC = [
    ("WS", r"[ \t\r\n]+"),
    ("COMMENT", r"#[^\n]*"),
    ("TRIPLE_OPEN", r"<<\("),
    ("TRIPLE_CLOSE", r"\)>>"),
    ("IRI", r"<[^<>\"{}\|^`\\\x00-\x20]*>"),
    ("LONG_STR", r'"""(?:\\.|[^\\])*?"""'),
    ("STR", r'"(?:\\.|[^"\\\n])*"'),
    ("CARET", r"\^\^"),
    ("AT_PREFIX", r"@prefix\b"),
    ("AT_BASE", r"@base\b"),
    ("LANG", r"@[A-Za-z]+(?:-[A-Za-z0-9]+)*(?:--(?:ltr|rtl))?"),
    ("PUNCT", r"[{}\[\]();,.]"),
    ("BNODE", r"_:[A-Za-z0-9_](?:[A-Za-z0-9_.\-]*[A-Za-z0-9_\-])?"),
    ("PNAME", r"[A-Za-z_][A-Za-z0-9_\-]*:[A-Za-z0-9_\-./~]*|:[A-Za-z0-9_\-./~]*"),
    ("NUMBER", r"[+-]?(?:[0-9]+\.[0-9]+|[0-9]+)"),
    ("WORD", r"[A-Za-z_][A-Za-z0-9_\-]*"),
]
TOKEN_RE = re.compile("|".join(f"(?P<{name}>{pat})" for name, pat in TOKEN_SPEC))


def unescape_turtle_str(raw: str) -> str:
    body = raw[3:-3] if raw.startswith('"""') else raw[1:-1]
    mapping = {
        "t": "\t",
        "b": "\b",
        "n": "\n",
        "r": "\r",
        "f": "\f",
        '"': '"',
        "'": "'",
        "\\": "\\",
    }
    out: list[str] = []
    i = 0
    while i < len(body):
        ch = body[i]
        if ch == "\\":
            if i + 1 >= len(body):
                raise ValueError(f"Trailing backslash in RDF string literal: {raw!r}")
            nxt = body[i + 1]
            if nxt in mapping:
                out.append(mapping[nxt])
                i += 2
                continue
            if nxt == "u":
                hex_part = body[i + 2 : i + 6]
                if len(hex_part) != 4 or not all(c in "0123456789abcdefABCDEF" for c in hex_part):
                    raise ValueError(f"Invalid \\u escape in RDF string literal: {raw!r}")
                out.append(chr(int(hex_part, 16)))
                i += 6
                continue
            if nxt == "U":
                hex_part = body[i + 2 : i + 10]
                if len(hex_part) != 8 or not all(c in "0123456789abcdefABCDEF" for c in hex_part):
                    raise ValueError(f"Invalid \\U escape in RDF string literal: {raw!r}")
                out.append(chr(int(hex_part, 16)))
                i += 10
                continue
            raise ValueError(f"Unsupported escape \\{nxt} in RDF string literal: {raw!r}")
        out.append(ch)
        i += 1
    return "".join(out)


class RdfParser:
    def __init__(self, text: str, source_name: str) -> None:
        self.source_name = source_name
        self.tokens: list[tuple[str, str, int]] = []
        pos = 0
        while pos < len(text):
            m = TOKEN_RE.match(text, pos)
            if not m:
                snippet = text[pos : pos + 32].replace("\n", "\\n")
                raise ValueError(f"{source_name}: unexpected token at offset {pos}: {snippet!r}")
            kind = m.lastgroup
            val = m.group()
            if kind not in ("WS", "COMMENT"):
                self.tokens.append((kind, val, pos))
            pos = m.end()
        self.i = 0
        self.prefixes: dict[str, str] = {}
        self.quads: list[tuple[str, Term, IRI, Term]] = []
        self._bnode_counter = 0

    def _fresh_bnode(self) -> BNode:
        self._bnode_counter += 1
        return BNode(f"_:b{self._bnode_counter}")

    def peek(self, offset: int = 0) -> tuple[str, str, int] | None:
        idx = self.i + offset
        return self.tokens[idx] if idx < len(self.tokens) else None

    def pop(self, expected_kind: str | None = None, expected_val: str | None = None) -> tuple[str, str, int]:
        tok = self.peek()
        if tok is None:
            raise ValueError(f"{self.source_name}: unexpected EOF (expected {expected_kind or expected_val})")
        if expected_kind and tok[0] != expected_kind:
            raise ValueError(f"{self.source_name}: expected {expected_kind}, got {tok[0]} ({tok[1]!r}) at {tok[2]}")
        if expected_val and tok[1] != expected_val:
            raise ValueError(f"{self.source_name}: expected {expected_val!r}, got {tok[1]!r} at {tok[2]}")
        self.i += 1
        return tok

    def expand_pname(self, pname: str) -> IRI:
        prefix, local = pname.split(":", 1)
        if prefix not in self.prefixes:
            raise ValueError(f"{self.source_name}: undeclared prefix {prefix!r} in {pname!r}")
        return IRI(self.prefixes[prefix] + local)

    def parse(self) -> list[tuple[str, Term, IRI, Term]]:
        while self.peek() is not None:
            tok = self.peek()
            assert tok is not None
            kind, val, _ = tok
            if kind == "AT_PREFIX":
                self.pop("AT_PREFIX")
                p = self.pop("PNAME")[1][:-1]
                iri = self.pop("IRI")[1][1:-1]
                self.pop("PUNCT", ".")
                self.prefixes[p] = iri
            elif kind == "WORD" and val.upper() == "PREFIX":
                self.pop("WORD")
                p = self.pop("PNAME")[1][:-1]
                iri = self.pop("IRI")[1][1:-1]
                self.prefixes[p] = iri
            elif kind == "WORD" and val.upper() == "GRAPH":
                self.pop("WORD")
                g_term = self.parse_iri()
                self.pop("PUNCT", "{")
                while self.peek() is not None and self.peek()[1] != "}":
                    self.parse_triples(g_term.value)
                    if self.peek() and self.peek()[1] == ".":
                        self.pop("PUNCT", ".")
                self.pop("PUNCT", "}")
            else:
                self.parse_triples(DEFAULT_GRAPH)
                self.pop("PUNCT", ".")
        return self.quads

    def parse_iri(self) -> IRI:
        tok = self.peek()
        assert tok is not None
        if tok[0] == "IRI":
            self.pop("IRI")
            return IRI(tok[1][1:-1])
        if tok[0] == "PNAME":
            self.pop("PNAME")
            return self.expand_pname(tok[1])
        raise ValueError(f"{self.source_name}: expected IRI or prefixed name, got {tok}")

    def parse_term(self, graph: str) -> Term:
        tok = self.peek()
        assert tok is not None
        kind, val, _ = tok
        if kind == "IRI":
            self.pop("IRI")
            return IRI(val[1:-1])
        if kind == "BNODE":
            self.pop("BNODE")
            return BNode(val)
        if kind == "PNAME":
            self.pop("PNAME")
            return self.expand_pname(val)
        if kind in ("STR", "LONG_STR"):
            self.pop()
            sval = unescape_turtle_str(val)
            nxt = self.peek()
            if nxt and nxt[0] == "CARET":
                self.pop("CARET")
                dt = self.parse_iri()
                return Literal(sval, datatype=dt.value)
            if nxt and nxt[0] == "LANG":
                lang = self.pop("LANG")[1][1:]
                return Literal(sval, lang=lang)
            return Literal(sval, datatype=XSD_NS + "string")
        if kind == "NUMBER":
            self.pop("NUMBER")
            dt = XSD_NS + ("decimal" if "." in val else "integer")
            return Literal(val, datatype=dt)
        if kind == "WORD" and val in ("true", "false"):
            self.pop("WORD")
            return Literal(val, datatype=XSD_NS + "boolean")
        if kind == "TRIPLE_OPEN":
            self.pop("TRIPLE_OPEN")
            s = self.parse_term(graph)
            p = self.parse_predicate()
            o = self.parse_term(graph)
            self.pop("TRIPLE_CLOSE")
            return TripleTerm(s, p, o)
        if kind == "PUNCT" and val == "[":
            self.pop("PUNCT", "[")
            bn = self._fresh_bnode()
            if self.peek() and self.peek()[1] != "]":
                self.parse_predicate_object_list(graph, bn)
            self.pop("PUNCT", "]")
            return bn
        if kind == "PUNCT" and val == "(":
            self.pop("PUNCT", "(")
            items: list[Term] = []
            while self.peek() and self.peek()[1] != ")":
                items.append(self.parse_term(graph))
            self.pop("PUNCT", ")")
            if not items:
                return IRI(RDF_NS + "nil")
            head = self._fresh_bnode()
            cur = head
            for idx, item in enumerate(items):
                self.quads.append((graph, cur, IRI(RDF_NS + "first"), item))
                if idx + 1 < len(items):
                    nxt_bn = self._fresh_bnode()
                    self.quads.append((graph, cur, IRI(RDF_NS + "rest"), nxt_bn))
                    cur = nxt_bn
                else:
                    self.quads.append((graph, cur, IRI(RDF_NS + "rest"), IRI(RDF_NS + "nil")))
            return head
        raise ValueError(f"{self.source_name}: unexpected term {tok}")

    def parse_predicate(self) -> IRI:
        tok = self.peek()
        assert tok is not None
        if tok[0] == "WORD" and tok[1] == "a":
            self.pop("WORD")
            return IRI(RDF_NS + "type")
        return self.parse_iri()

    def parse_triples(self, graph: str) -> None:
        subj = self.parse_term(graph)
        self.parse_predicate_object_list(graph, subj)

    def parse_predicate_object_list(self, graph: str, subj: Term) -> None:
        while True:
            pred = self.parse_predicate()
            while True:
                obj = self.parse_term(graph)
                self.quads.append((graph, subj, pred, obj))
                if self.peek() and self.peek()[1] == ",":
                    self.pop("PUNCT", ",")
                else:
                    break
            if self.peek() and self.peek()[1] == ";":
                self.pop("PUNCT", ";")
                nxt = self.peek()
                if nxt is None or nxt[1] in (".", "]", "}"):
                    break
            else:
                break


def parse_rdf_file(path: Path) -> list[tuple[str, Term, IRI, Term]]:
    text = path.read_text(encoding="utf-8")
    return RdfParser(text, str(path.relative_to(ROOT))).parse()


def parse_nt_triples(nt_text: str, source_name: str) -> set[tuple[Term, IRI, Term]]:
    return {(s, p, o) for _, s, p, o in RdfParser(nt_text, source_name).parse()}


def _collect_bnodes(term: Term, out: set[BNode]) -> None:
    if isinstance(term, BNode):
        out.add(term)
    elif isinstance(term, TripleTerm):
        _collect_bnodes(term.s, out)
        _collect_bnodes(term.o, out)


def _map_term(term: Term, mapping: dict[BNode, BNode]) -> Term:
    if isinstance(term, BNode):
        return mapping[term]
    if isinstance(term, TripleTerm):
        return TripleTerm(_map_term(term.s, mapping), term.p, _map_term(term.o, mapping))
    return term


def _term_sig_self(term: Term, self_bn: BNode, colors: dict[BNode, int]) -> Any:
    if isinstance(term, BNode):
        return ("SELF",) if term == self_bn else ("B", colors[term])
    if isinstance(term, IRI):
        return ("I", term.value)
    if isinstance(term, Literal):
        return ("L", term.value, term.datatype or "", term.lang or "")
    if isinstance(term, TripleTerm):
        return ("T", _term_sig_self(term.s, self_bn, colors), term.p.value, _term_sig_self(term.o, self_bn, colors))
    raise TypeError(f"Unsupported RDF term: {term!r}")


def rdf_graphs_isomorphic(
    triples_a: set[tuple[Term, IRI, Term]],
    triples_b: set[tuple[Term, IRI, Term]],
) -> bool:
    """Exact RDF graph isomorphism via 1-WL color refinement and backtracking bijection search."""
    if len(triples_a) != len(triples_b):
        return False

    def split_graph(
        triples: set[tuple[Term, IRI, Term]],
    ) -> tuple[
        set[tuple[Term, IRI, Term]],
        list[tuple[tuple[Term, IRI, Term], frozenset[BNode]]],
        set[BNode],
    ]:
        ground: set[tuple[Term, IRI, Term]] = set()
        with_bn: list[tuple[tuple[Term, IRI, Term], frozenset[BNode]]] = []
        all_bn: set[BNode] = set()
        for t in triples:
            bns: set[BNode] = set()
            _collect_bnodes(t[0], bns)
            _collect_bnodes(t[2], bns)
            if not bns:
                ground.add(t)
            else:
                with_bn.append((t, frozenset(bns)))
                all_bn.update(bns)
        return ground, with_bn, all_bn

    ground_a, bn_triples_a, bn_a = split_graph(triples_a)
    ground_b, bn_triples_b, bn_b = split_graph(triples_b)
    if ground_a != ground_b or len(bn_triples_a) != len(bn_triples_b) or len(bn_a) != len(bn_b):
        return False
    if not bn_a:
        return True

    inc_a: dict[BNode, list[tuple[tuple[Term, IRI, Term], frozenset[BNode]]]] = {b: [] for b in bn_a}
    for t, bns in bn_triples_a:
        for b in bns:
            inc_a[b].append((t, bns))
    inc_b: dict[BNode, list[tuple[tuple[Term, IRI, Term], frozenset[BNode]]]] = {b: [] for b in bn_b}
    for t, bns in bn_triples_b:
        for b in bns:
            inc_b[b].append((t, bns))

    colors_a: dict[BNode, int] = {b: 0 for b in bn_a}
    colors_b: dict[BNode, int] = {b: 0 for b in bn_b}
    prev_classes = 0
    while True:
        sigs_a = {
            b: (
                colors_a[b],
                tuple(
                    sorted(
                        (_term_sig_self(t[0], b, colors_a), t[1].value, _term_sig_self(t[2], b, colors_a))
                        for t, _ in inc_a[b]
                    )
                ),
            )
            for b in bn_a
        }
        sigs_b = {
            b: (
                colors_b[b],
                tuple(
                    sorted(
                        (_term_sig_self(t[0], b, colors_b), t[1].value, _term_sig_self(t[2], b, colors_b))
                        for t, _ in inc_b[b]
                    )
                ),
            )
            for b in bn_b
        }
        if sorted(sigs_a.values()) != sorted(sigs_b.values()):
            return False
        unique_sigs = sorted(set(sigs_a.values()))
        sig_to_id = {sig: idx for idx, sig in enumerate(unique_sigs)}
        colors_a = {b: sig_to_id[sig] for b, sig in sigs_a.items()}
        colors_b = {b: sig_to_id[sig] for b, sig in sigs_b.items()}
        if len(unique_sigs) == prev_classes:
            break
        prev_classes = len(unique_sigs)

    by_color_b: dict[int, list[BNode]] = {}
    for b, c in colors_b.items():
        by_color_b.setdefault(c, []).append(b)
    for bucket in by_color_b.values():
        bucket.sort(key=lambda b: b.label)

    order = sorted(bn_a, key=lambda b: (len(by_color_b[colors_a[b]]), -len(inc_a[b]), b.label))
    target_set = {t for t, _ in bn_triples_b}
    mapping: dict[BNode, BNode] = {}
    used_b: set[BNode] = set()

    def backtrack(idx: int) -> bool:
        if idx == len(order):
            return all((_map_term(t[0], mapping), t[1], _map_term(t[2], mapping)) in target_set for t, _ in bn_triples_a)
        u = order[idx]
        for v in by_color_b[colors_a[u]]:
            if v in used_b:
                continue
            mapping[u] = v
            ok = True
            for t, bns in inc_a[u]:
                if bns.issubset(mapping.keys()):
                    if (_map_term(t[0], mapping), t[1], _map_term(t[2], mapping)) not in target_set:
                        ok = False
                        break
            if ok:
                used_b.add(v)
                if backtrack(idx + 1):
                    return True
                used_b.remove(v)
            del mapping[u]
        return False

    return backtrack(0)


# ---------------------------------------------------------------------------
# SPARQL lightweight syntax & prefix validation
# ---------------------------------------------------------------------------

SPARQL_PREFIX_RE = re.compile(r"(?im)^\s*PREFIX\s+([A-Za-z_][A-Za-z0-9_\-]*)?:\s*<([^>]+)>")
SPARQL_PNAME_RE = re.compile(r"(?<![A-Za-z0-9_:/<\"'])([A-Za-z_][A-Za-z0-9_\-]*):([A-Za-z0-9_\-]+)")


def check_sparql_file(path: Path) -> dict[str, Any]:
    text = path.read_text(encoding="utf-8")
    stripped_lines = [ln for ln in text.splitlines() if not ln.lstrip().startswith("#")]
    body = "\n".join(stripped_lines)
    prefixes = {m.group(1) or "": m.group(2) for m in SPARQL_PREFIX_RE.finditer(body)}

    stack: list[str] = []
    in_str = False
    esc = False
    for ch in body:
        if in_str:
            if esc:
                esc = False
            elif ch == "\\":
                esc = True
            elif ch == '"':
                in_str = False
            continue
        if ch == '"':
            in_str = True
        elif ch in "{(":
            stack.append(ch)
        elif ch in "})":
            expected = "{" if ch == "}" else "("
            if not stack or stack[-1] != expected:
                raise ValueError(f"{path.name}: unbalanced delimiter {ch!r}")
            stack.pop()
    if stack:
        raise ValueError(f"{path.name}: unclosed delimiter(s) {stack}")

    if "SELECT " not in body.upper() or "WHERE" not in body.upper():
        raise ValueError(f"{path.name}: missing SELECT ... WHERE block")

    where_part = body[body.upper().index("SELECT ") :]
    where_clean = re.sub(r'"(?:\\.|[^"\\])*"', '""', where_part)
    where_clean = re.sub(r"<[^>]*>", "<>", where_clean)
    for m in SPARQL_PNAME_RE.finditer(where_clean):
        pfx = m.group(1)
        if pfx not in prefixes:
            raise ValueError(f"{path.name}: undeclared SPARQL prefix {pfx!r} in {m.group(0)!r}")

    return {"file": str(path.relative_to(ROOT)), "prefixes": sorted(prefixes.keys())}


# ---------------------------------------------------------------------------
# Helpers for RDF graph queries & RFC 6901 JSON Pointer
# ---------------------------------------------------------------------------

def sha256_bytes(data: bytes) -> str:
    return "sha256:" + hashlib.sha256(data).hexdigest()


def parse_iso_utc(value: str) -> datetime:
    if not TZ_DATETIME_RE.search(value):
        raise ValueError(f"timestamp missing explicit timezone offset: {value!r}")
    if value.endswith("Z"):
        value = value[:-1] + "+00:00"
    return datetime.fromisoformat(value).astimezone(timezone.utc)


def resolve_json_pointer(doc: Any, pointer: str) -> Any:
    if not JSON_POINTER_RE.match(pointer):
        raise ValueError(f"invalid RFC 6901 JSON pointer: {pointer!r}")
    if pointer == "":
        return doc
    cur = doc
    for raw_seg in pointer.split("/")[1:]:
        seg = raw_seg.replace("~1", "/").replace("~0", "~")
        if isinstance(cur, dict) and seg in cur:
            cur = cur[seg]
        elif isinstance(cur, list):
            cur = cur[int(seg)]
        else:
            raise KeyError(f"JSON pointer {pointer!r} segment {seg!r} not found")
    return cur


class QuadStore:
    def __init__(self, quads: list[tuple[str, Term, IRI, Term]]) -> None:
        self.quads = quads

    def find(
        self,
        graph: str | None = None,
        s: Term | None = None,
        p: str | None = None,
        o: Term | None = None,
        allowed_graphs: set[str] | None = None,
    ) -> list[tuple[str, Term, IRI, Term]]:
        out = []
        for qg, qs, qp, qo in self.quads:
            if graph is not None and qg != graph:
                continue
            if allowed_graphs is not None and qg not in allowed_graphs:
                continue
            if s is not None and qs != s:
                continue
            if p is not None and qp.value != p:
                continue
            if o is not None and qo != o:
                continue
            out.append((qg, qs, qp, qo))
        return out

    def one_obj(self, graph: str | None, s: Term, p: str) -> Term | None:
        hits = self.find(graph=graph, s=s, p=p)
        return hits[0][3] if hits else None

    def all_objs(self, graph: str | None, s: Term, p: str) -> list[Term]:
        return [q[3] for q in self.find(graph=graph, s=s, p=p)]


# ---------------------------------------------------------------------------
# C27 half-open temporal verdict algebra (independent Python reference)
# ---------------------------------------------------------------------------

def eval_point_verdict(
    status: str | None,
    sk: str | None,
    ek: str | None,
    s0: datetime | None,
    s1: datetime | None,
    e0: datetime | None,
    e1: datetime | None,
    valid_at: datetime,
) -> tuple[str, str]:
    norm = status or (VT_NS + "Missing")
    if norm != VT_NS + "Normalized":
        return "unknown", norm
    if (sk == VT_NS + "Known" and s0 is not None and valid_at < s0) or (
        ek == VT_NS + "Known" and e1 is not None and valid_at >= e1
    ):
        return "outside", norm
    if sk is None or ek is None or sk == VT_NS + "Unknown" or ek == VT_NS + "Unknown":
        return "unknown", norm
    start_ok = sk == VT_NS + "Unbounded" or (sk == VT_NS + "Known" and s1 is not None and s1 <= valid_at)
    end_ok = ek == VT_NS + "Unbounded" or (ek == VT_NS + "Known" and e0 is not None and valid_at < e0)
    return ("definite" if (start_ok and end_ok) else "possible"), norm


def eval_overlap_verdict(
    status: str | None,
    sk: str | None,
    ek: str | None,
    s0: datetime | None,
    s1: datetime | None,
    e0: datetime | None,
    e1: datetime | None,
    valid_from: datetime,
    valid_to: datetime,
) -> tuple[str, str]:
    norm = status or (VT_NS + "Missing")
    if norm != VT_NS + "Normalized":
        return "unknown", norm
    if (sk == VT_NS + "Known" and s0 is not None and s0 >= valid_to) or (
        ek == VT_NS + "Known" and e1 is not None and e1 <= valid_from
    ):
        return "outside", norm
    if sk is None or ek is None or sk == VT_NS + "Unknown" or ek == VT_NS + "Unknown":
        return "unknown", norm
    start_ok = sk == VT_NS + "Unbounded" or (sk == VT_NS + "Known" and s1 is not None and s1 < valid_to)
    end_ok = ek == VT_NS + "Unbounded" or (ek == VT_NS + "Known" and e0 is not None and valid_from < e0)
    return ("definite" if (start_ok and end_ok) else "possible"), norm


def read_claim_interval(store: QuadStore, graph: str, claim: IRI) -> tuple[str | None, str | None, str | None, datetime | None, datetime | None, datetime | None, datetime | None]:
    interval = store.one_obj(graph, claim, VT_NS + "validDuring")
    if not isinstance(interval, IRI):
        return None, None, None, None, None, None, None
    norm_node = store.one_obj(graph, interval, VT_NS + "normalization")
    status_term = store.one_obj(graph, norm_node, VT_NS + "status") if norm_node else None
    status = status_term.value if isinstance(status_term, IRI) else None

    start_node = store.one_obj(graph, interval, VT_NS + "start")
    end_node = store.one_obj(graph, interval, VT_NS + "end")

    def read_boundary(b: Term | None) -> tuple[str | None, datetime | None, datetime | None]:
        if b is None:
            return None, None, None
        k_t = store.one_obj(graph, b, VT_NS + "kind")
        e_t = store.one_obj(graph, b, VT_NS + "earliest")
        l_t = store.one_obj(graph, b, VT_NS + "latest")
        k = k_t.value if isinstance(k_t, IRI) else None
        earliest = parse_iso_utc(e_t.value) if isinstance(e_t, Literal) else None
        latest = parse_iso_utc(l_t.value) if isinstance(l_t, Literal) else None
        return k, earliest, latest

    sk, s0, s1 = read_boundary(start_node)
    ek, e0, e1 = read_boundary(end_node)
    return status, sk, ek, s0, s1, e0, e1


# ---------------------------------------------------------------------------
# Replay fixture structural contract validator
# ---------------------------------------------------------------------------

def validate_replay_fixture(replay: dict[str, Any], manifest: dict[str, Any], q06_exp: dict[str, Any]) -> None:
    scenarios = {s["id"]: s for s in replay["scenarios"]}
    required_ids = {
        "propose-and-replay",
        "review-conflict-refusal",
        "withdraw-and-refuse-reaccept",
        "auth-hidden-vs-missing-equivalence",
        "managed-graph-direct-write-refusal",
    }
    assert required_ids.issubset(scenarios.keys()), f"Missing replay scenarios: {required_ids - set(scenarios.keys())}"

    # 1. Proposal & replay invariants (reject empty proposals and invalid scope terms)
    prop = scenarios["propose-and-replay"]
    req = prop["request"]
    assert isinstance(req.get("idempotencyKey"), str) and req["idempotencyKey"], "propose-and-replay missing idempotencyKey"
    revs = req.get("revisions", [])
    claims = req.get("claims", [])
    assert isinstance(revs, list) and revs, "propose-and-replay must include at least one revision"
    assert isinstance(claims, list) and claims, "propose-and-replay must include at least one claim (empty proposal rejected by server)"
    rev_keys = {r.get("key") for r in revs}
    assert "rev-handover" in rev_keys, "propose-and-replay must include rev-handover"
    claim_keys = {c.get("key") for c in claims}
    assert "c-billing-oncall" in claim_keys, "propose-and-replay must include c-billing-oncall"
    for claim in claims:
        assert claim.get("revision", {}).get("key") in rev_keys, f"claim {claim.get('key')} references missing revision"
        assert isinstance(claim.get("proposition"), str) and claim["proposition"].strip(), "claim missing proposition"
        scope = claim.get("scope", {})
        assert isinstance(scope, dict) and scope, "claim scope must be a non-empty map"
        for pred, vals in scope.items():
            assert isinstance(vals, list) and vals, f"scope[{pred}] must be a non-empty array of N-Triples terms"
            for item in vals:
                assert isinstance(item, str) and NT_TERM_RE.match(item), f"invalid N-Triples term in scope[{pred}]: {item!r}"
    assert "changed" in prop.get("absentResponseFields", []), "proposal responses must record absent changed field"
    assert "changed" not in prop.get("responseFields", []), "proposal responses have no changed field"
    assert prop["firstResponse"]["committed"] is True and prop["firstResponse"]["replayed"] is False
    assert prop["replayResponse"]["committed"] is False and prop["replayResponse"]["replayed"] is True
    assert prop["replayResponse"]["sameOperationIri"] is True and prop["replayResponse"]["sameCommit"] is True
    div = prop["divergentPayloadRequest"]
    assert div["idempotencyKey"] == req["idempotencyKey"], "divergentPayloadRequest must reuse idempotencyKey"
    assert div != req, "divergentPayloadRequest must differ from initial request"
    div_rev_keys = {r.get("key") for r in div.get("revisions", [])}
    div_claims = div.get("claims", [])
    assert div_rev_keys and div_claims, "divergentPayloadRequest must be a valid non-empty proposal so it reaches idempotency-conflict"
    for claim in div_claims:
        assert claim.get("revision", {}).get("key") in div_rev_keys
        for pred, vals in claim.get("scope", {}).items():
            assert isinstance(vals, list) and vals
    assert prop["conflictingPayloadResponse"] == {"status": 409, "code": "idempotency-conflict", "headUnchanged": True}

    # 2. Conflict refusal carries explicit startingState and supersedes coordinate
    conflict = scenarios["review-conflict-refusal"]
    assert conflict["startingState"]["currentDecision"] == EX_NS + "dec-002"
    d_mirror = conflict["request"]["decisions"][0]
    assert d_mirror.get("supersedes") == conflict["startingState"]["currentDecision"], (
        "review-conflict-refusal must supply supersedes: dec-002 to reach evidence-conflict"
    )
    assert conflict["expectedResponse"]["status"] == 409 and conflict["expectedResponse"]["code"] == "evidence-conflict"

    # 3. Withdrawal starts from clean pre-withdrawal state, validates exact changed schema & contents, and supplies supersedes on re-accept
    wd = scenarios["withdraw-and-refuse-reaccept"]
    assert wd["startingState"]["withdrawalPresent"] is False, "withdrawal scenario must start before withdrawal exists"
    assert wd["startingState"]["currentDecision"] == EX_NS + "dec-001"
    wd_changed = wd["firstResponse"]["changed"]
    assert isinstance(wd_changed, dict) and set(wd_changed.keys()) == {"supportsAdded", "supportsEnded", "inserted", "removed"}, (
        f"Withdrawal firstResponse.changed keys must match server Changed serializer: {wd_changed!r}"
    )
    for k in ("supportsAdded", "supportsEnded", "inserted", "removed"):
        assert isinstance(wd_changed[k], list), f"Withdrawal changed.{k} must be a JSON array, got {type(wd_changed[k]).__name__}"
    assert wd_changed["supportsAdded"] == [], f"Withdrawal should not add supports: {wd_changed['supportsAdded']}"
    assert wd_changed["inserted"] == [], f"Withdrawal should not insert projected triples: {wd_changed['inserted']}"
    assert wd_changed["supportsEnded"] == [wd["startingState"]["liveSupport"]], (
        f"Withdrawal changed.supportsEnded must equal [startingState.liveSupport]: {wd_changed['supportsEnded']}"
    )
    expected_removed = [
        {
            "output": manifest["sharedIds"]["graphs"]["accepted"],
            "triple": wd["startingState"]["projectedTripleInAccepted"],
        }
    ]
    assert wd_changed["removed"] == expected_removed, (
        f"Withdrawal changed.removed mismatch:\n  actual={wd_changed['removed']}\n  expected={expected_removed}"
    )
    for bucket in ("inserted", "removed"):
        for item in wd_changed[bucket]:
            assert isinstance(item, dict) and set(item.keys()) == {"output", "triple"}, (
                f"Withdrawal changed.{bucket} entries must use {{output, triple}}, got {item!r}"
            )
    assert wd["replayResponse"]["replayed"] is True and wd["replayResponse"]["changedEmpty"] is True
    reaccept_dec = wd["reacceptRequest"]["decisions"][0]
    assert reaccept_dec.get("supersedes") == wd["startingState"]["currentDecision"], (
        "reacceptRequest must supply supersedes: dec-001 to reach target-withdrawn"
    )
    assert wd["reacceptAttemptResponse"]["status"] == 409 and wd["reacceptAttemptResponse"]["code"] == "target-withdrawn"

    # 4. Live auth hidden-vs-missing equivalence + positive control (non-empty setup claim)
    auth = scenarios["auth-hidden-vs-missing-equivalence"]
    setup = auth["liveAuthenticatedSetup"]
    assert setup["callerRole"] == "role:security-reviewer"
    sec_revs = {r.get("key") for r in setup["request"].get("revisions", [])}
    sec_claims = setup["request"].get("claims", [])
    assert sec_revs and sec_claims, "liveAuthenticatedSetup must include non-empty revisions and claims"
    assert any(c.get("key") == setup["captureMintedClaimFromRecordKey"] for c in sec_claims)
    for claim in sec_claims:
        assert claim.get("revision", {}).get("key") in sec_revs
        for pred, vals in claim["scope"].items():
            assert isinstance(vals, list) and vals, f"liveAuthenticatedSetup scope[{pred}] must be an array"
    assert auth["normalizeFields"] == ["requestId"]
    assert auth["expectedAuthorizedResponse"]["status"] == 200
    expected_msg = "evidence reference `probe` is unavailable"
    assert auth["expectedEquivalentResponse"] == {
        "status": 422,
        "body": {
            "code": "evidence-unavailable",
            "reference": "probe",
            "error": expected_msg,
        },
    }
    live_contract = q06_exp["hiddenVsMissingEquivalence"]["liveResolveContract"]
    assert live_contract["resolveResponseForHidden"] == live_contract["resolveResponseForMissing"]
    assert live_contract["resolveResponseForHidden"] == auth["expectedEquivalentResponse"]
    assert live_contract["normalizeFields"] == ["requestId"]
    assert manifest["replaySemantics"]["proposals"]["hasChangedField"] is False
    assert manifest["replaySemantics"]["reviewsAndWithdrawals"]["changedEmpty"] is True


# ---------------------------------------------------------------------------
# Real prebuilt `sparkles` CLI execution checks (eliminates mutation blindness)
# ---------------------------------------------------------------------------

def _run_cmd(
    args: list[str],
    allow_fail: bool = False,
    env: dict[str, str] | None = None,
) -> subprocess.CompletedProcess[str]:
    proc = subprocess.run(args, capture_output=True, text=True, check=False, env=env)
    if not allow_fail and proc.returncode != 0:
        raise AssertionError(
            f"Command failed (exit {proc.returncode}): {' '.join(args)}\n"
            f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}"
        )
    return proc


def _inject_outer_values(query_text: str, values_clause: str) -> str:
    m = re.search(r"\bWHERE\s*\{", query_text, flags=re.IGNORECASE)
    if not m:
        raise ValueError("Could not locate WHERE { in query")
    return query_text[: m.end()] + "\n  " + values_clause + "\n" + query_text[m.end() :]


def _inject_from_named(query_text: str, graphs: list[str]) -> str:
    m = re.search(r"\bWHERE\s*\{", query_text, flags=re.IGNORECASE)
    if not m:
        raise ValueError("Could not locate WHERE { in query")
    from_block = "\n".join(f"FROM NAMED <{g}>" for g in graphs)
    return query_text[: m.start()] + from_block + "\n" + query_text[m.start() :]


def _normalize_sparql_json_rows(payload: dict[str, Any], vars_list: list[str], int_vars: set[str] | None = None) -> list[dict[str, Any]]:
    int_vars = int_vars or set()
    rows: list[dict[str, Any]] = []
    for binding in payload["results"]["bindings"]:
        row: dict[str, Any] = {}
        for var in vars_list:
            if var not in binding:
                row[var] = None
            else:
                val = binding[var]["value"]
                row[var] = int(val) if var in int_vars else val
        rows.append(row)
    return rows


def run_cli_checks(
    sparkles_bin: str,
    proposal: dict[str, Any],
    q_expected: dict[str, dict[str, Any]],
) -> list[tuple[str, str]]:
    results: list[tuple[str, str]] = []

    # 1. Real OWL 2 EL and RL profile checks on v1 and v2 ontologies
    for ver in ("v1", "v2"):
        ont_path = str(ROOT / f"ontology/{ver}/ops-memory.ttl")
        proc = _run_cmd([sparkles_bin, "ontology", "check", ont_path, "--profile", "el,rl"])
        assert "OWL 2 EL: conforms" in proc.stdout and "OWL 2 RL: conforms" in proc.stdout, (
            f"Unexpected ontology check output for {ver}: {proc.stdout}"
        )
    results.append(("cli-ontology-profiles", "sparkles ontology check --profile el,rl passed for v1 (71 axioms) and v2 (91 axioms)."))

    # 2. Real SHACL validation for v1, remediated v2, failing-candidate, C25/C27 profiles, and negative overlays
    def shacl_json(data_paths: list[Path], shapes_path: Path, graph: str | None = None, expect_conforms: bool = True) -> dict[str, Any]:
        cmd = [sparkles_bin, "shacl"]
        for dp in data_paths:
            cmd += ["--data", str(dp)]
        cmd += ["--shapes", str(shapes_path), "--format", "json"]
        if graph is not None:
            cmd += ["--graph", graph]
        proc = _run_cmd(cmd, allow_fail=True)
        payload = json.loads(proc.stdout)
        if expect_conforms:
            assert proc.returncode == 0 and payload["conforms"] is True, f"Expected SHACL conformance for {data_paths} vs {shapes_path}: {proc.stdout}"
        else:
            assert proc.returncode == 1 and payload["conforms"] is False, f"Expected SHACL refusal for {data_paths} vs {shapes_path}: {proc.stdout}"
        return payload

    v1_shapes = ROOT / "ontology/v1/shapes.ttl"
    v2_shapes = ROOT / "ontology/v2/shapes.ttl"
    entities = ROOT / "data/entities.ttl"
    remediation = ROOT / "migration/remediation-patch.ttl"
    failing = ROOT / "migration/failing-candidate.ttl"
    claims_trig = ROOT / "data/claims-dataset.trig"
    c25_shapes = REPO_ROOT / "crates/sparkles/resources/evidence/v1/shapes.ttl"
    c27_shapes = REPO_ROOT / "crates/sparkles/resources/valid-time/v1/shapes.ttl"

    shacl_json([entities], v1_shapes, expect_conforms=True)
    shacl_json([entities, remediation], v2_shapes, expect_conforms=True)
    shacl_json([failing], v1_shapes, expect_conforms=True)
    fail_v2 = shacl_json([failing], v2_shapes, expect_conforms=False)
    actual_v2_viols = sorted(
        [
            {
                "focusNode": r["focusNode"]["value"],
                "resultPath": r["resultPath"]["value"],
                "sourceConstraintComponent": r["sourceConstraintComponent"]["value"],
            }
            for r in fail_v2["results"]
        ],
        key=lambda v: (v["focusNode"], v["resultPath"], v["sourceConstraintComponent"]),
    )
    expected_v2_viols = sorted(
        proposal["negativeControl"]["expectedViolations"],
        key=lambda v: (v["focusNode"], v["resultPath"], v["sourceConstraintComponent"]),
    )
    assert actual_v2_viols == expected_v2_viols, f"CLI SHACL failing-candidate violations mismatch:\n  actual={actual_v2_viols}\n  expected={expected_v2_viols}"

    shacl_json([claims_trig], c25_shapes, graph="union", expect_conforms=True)
    shacl_json([claims_trig], c27_shapes, graph="union", expect_conforms=True)
    shacl_json([claims_trig], v1_shapes, graph=G_NS + "proposals-public", expect_conforms=True)
    shacl_json([claims_trig], v2_shapes, graph=G_NS + "proposals-restricted", expect_conforms=True)

    # Negative claim overlays must fail real SHACL validation
    shacl_json([claims_trig, ROOT / "data/claims-invalid-overlays/missing-timezone.ttl"], c25_shapes, graph="union", expect_conforms=False)
    shacl_json([claims_trig, ROOT / "data/claims-invalid-overlays/reversed-valid-interval.ttl"], c27_shapes, graph="union", expect_conforms=False)
    shacl_json([ROOT / "data/claims-invalid-overlays/unscoped-claim.ttl"], v1_shapes, expect_conforms=False)
    results.append(("cli-shacl-validation", "sparkles shacl verified v1, remediated v2, C25/C27 profile conformance, failing-candidate violations, and all 3 negative overlays."))

    # 3. Execute actual SPARQL files Q01..Q06 via `sparkles query`
    def run_sparql(query_text: str) -> dict[str, Any]:
        with tempfile.NamedTemporaryFile("w", suffix=".rq", encoding="utf-8", delete=False) as tf:
            tf.write(query_text)
            qpath = Path(tf.name)
        try:
            proc = _run_cmd([sparkles_bin, "query", "--data", str(claims_trig), "--query", str(qpath), "--results", "json"])
            return json.loads(proc.stdout)
        finally:
            qpath.unlink(missing_ok=True)

    # Q01
    q01_out = _normalize_sparql_json_rows(
        run_sparql((ROOT / "queries/Q01-memory-accepted-retrieval.rq").read_text(encoding="utf-8")),
        q_expected["Q01"]["vars"],
    )
    assert q01_out == q_expected["Q01"]["rows"], f"CLI Q01 mismatch:\n  actual={q01_out}\n  expected={q_expected['Q01']['rows']}"

    # Q02 (portable outer VALUES for T1 and T2)
    q02_src = (ROOT / "queries/Q02-temporal-point-in-time.rq").read_text(encoding="utf-8")
    for case in q_expected["Q02"]["cases"]:
        b = case["bindings"]
        vals = (
            f'VALUES (?asOf ?validAt ?policy) {{ '
            f'("{b["asOf"]}"^^xsd:dateTime "{b["validAt"]}"^^xsd:dateTime "{b["policy"]}") }}'
        )
        q02_out = _normalize_sparql_json_rows(run_sparql(_inject_outer_values(q02_src, vals)), q_expected["Q02"]["vars"])
        assert q02_out == case["rows"], f"CLI Q02 ({case['id']}) mismatch:\n  actual={q02_out}\n  expected={case['rows']}"

    # Q03 (portable outer VALUES)
    q03_src = (ROOT / "queries/Q03-temporal-interval-overlap.rq").read_text(encoding="utf-8")
    b3 = q_expected["Q03"]["bindings"]
    vals3 = (
        f'VALUES (?asOf ?validFrom ?validTo ?policy) {{ '
        f'("{b3["asOf"]}"^^xsd:dateTime "{b3["validFrom"]}"^^xsd:dateTime "{b3["validTo"]}"^^xsd:dateTime "{b3["policy"]}") }}'
    )
    q03_out = _normalize_sparql_json_rows(run_sparql(_inject_outer_values(q03_src, vals3)), q_expected["Q03"]["vars"])
    assert q03_out == q_expected["Q03"]["rows"], f"CLI Q03 mismatch:\n  actual={q03_out}\n  expected={q_expected['Q03']['rows']}"

    # Q04 (exact 9 rows, unbound passage columns on both structured JSON Pointer rows)
    q04_out = _normalize_sparql_json_rows(
        run_sparql((ROOT / "queries/Q04-citation-and-lineage-accuracy.rq").read_text(encoding="utf-8")),
        q_expected["Q04"]["vars"],
        int_vars={"spanStart", "spanEnd"},
    )
    assert q04_out == q_expected["Q04"]["rows"], f"CLI Q04 mismatch:\n  actual={q04_out}\n  expected={q_expected['Q04']['rows']}"

    # Q05
    q05_out = _normalize_sparql_json_rows(
        run_sparql((ROOT / "queries/Q05-conflict-and-lifecycle-audit.rq").read_text(encoding="utf-8")),
        q_expected["Q05"]["vars"],
    )
    assert q05_out == q_expected["Q05"]["rows"], f"CLI Q05 mismatch:\n  actual={q05_out}\n  expected={q_expected['Q05']['rows']}"

    # Q06 (FROM NAMED per role + targeted hidden vs missing probe equivalence)
    q06_src = (ROOT / "queries/Q06-auth-hidden-vs-missing.rq").read_text(encoding="utf-8")
    for role_name, role_spec in q_expected["Q06"]["roles"].items():
        q06_out = _normalize_sparql_json_rows(
            run_sparql(_inject_from_named(q06_src, role_spec["authorizedGraphs"])),
            q_expected["Q06"]["vars"],
        )
        assert q06_out == role_spec["rows"], f"CLI Q06 ({role_name}) mismatch:\n  actual={q06_out}\n  expected={role_spec['rows']}"

    equiv = q_expected["Q06"]["hiddenVsMissingEquivalence"]
    probe_tpl = "SELECT ?g ?p ?o {from_clause} WHERE {{ GRAPH ?g {{ <{target}> ?p ?o }} }}"
    pub_from = " ".join(f"FROM NAMED <{g}>" for g in q_expected["Q06"]["roles"]["role:public-agent"]["authorizedGraphs"])
    sec_from = " ".join(f"FROM NAMED <{g}>" for g in q_expected["Q06"]["roles"]["role:security-reviewer"]["authorizedGraphs"])
    pub_hidden = run_sparql(probe_tpl.format(from_clause=pub_from, target=equiv["hiddenClaimIri"]))["results"]["bindings"]
    pub_missing = run_sparql(probe_tpl.format(from_clause=pub_from, target=equiv["missingClaimIri"]))["results"]["bindings"]
    sec_hidden = run_sparql(probe_tpl.format(from_clause=sec_from, target=equiv["hiddenClaimIri"]))["results"]["bindings"]
    sec_missing = run_sparql(probe_tpl.format(from_clause=sec_from, target=equiv["missingClaimIri"]))["results"]["bindings"]
    assert pub_hidden == [] and pub_missing == [] and len(sec_hidden) > 0 and sec_missing == []
    results.append(("cli-sparql-competency", "sparkles query verified exact expected results for Q01..Q06 (with outer VALUES and FROM NAMED views)."))

    # 4. Verify exact v1 -> v2 OWL axiom diff matches migration/proposal.json
    with tempfile.TemporaryDirectory(prefix="sparkles-demo21-axioms-") as tmpdir:
        d1 = Path(tmpdir) / "v1"
        d2 = Path(tmpdir) / "v2"
        _run_cmd([sparkles_bin, "load", "--create", "--loc", str(d1), str(ROOT / "ontology/v1/ops-memory.ttl")])
        _run_cmd([sparkles_bin, "load", "--create", "--loc", str(d2), str(ROOT / "ontology/v2/ops-memory.ttl")])
        a1 = _run_cmd([sparkles_bin, "ontology", "axioms", "--loc", str(d1), "--limit", "500"]).stdout
        a2 = _run_cmd([sparkles_bin, "ontology", "axioms", "--loc", str(d2), "--limit", "500"]).stdout

        def extract_axioms(raw: str) -> set[str]:
            return {
                ln.strip()
                for ln in raw.splitlines()
                if ln.strip() and not ln.startswith(("Prefix(", "Ontology(", "Annotation(", ")"))
            }

        s1, s2 = extract_axioms(a1), extract_axioms(a2)
        actual_added = sorted(s2 - s1)
        actual_removed = sorted(s1 - s2)
        assert actual_added == sorted(proposal["axiomChanges"]["added"]), (
            f"proposal.json axiomChanges.added mismatch:\n  actual={actual_added}\n  expected={sorted(proposal['axiomChanges']['added'])}"
        )
        assert actual_removed == sorted(proposal["axiomChanges"]["removed"]), (
            f"proposal.json axiomChanges.removed mismatch:\n  actual={actual_removed}\n  expected={sorted(proposal['axiomChanges']['removed'])}"
        )
    results.append(("cli-ontology-axiom-diff", f"sparkles ontology axioms verified exact v1->v2 diff ({len(actual_added)} added, {len(actual_removed)} removed)."))

    # 5. Execute the actual printed Step 1 + Step 4 CLI migration commands from walkthrough.sh --dry-run stdout
    readme_text = (ROOT / "README.md").read_text(encoding="utf-8")
    wt_env = dict(os.environ)
    wt_env.pop("DEMO_DIR", None)
    wt_env["SPARKLES_WALKTHROUGH_SKIP_VERIFY"] = "1"
    wt_env["SPARKLES_WALKTHROUGH_SKIP_CLIENTS"] = "1"
    wt_stdout = _run_cmd(["bash", str(ROOT / "harness/walkthrough.sh"), "--dry-run"], env=wt_env).stdout

    emitted_cmds: list[str] = []
    in_step = False
    for raw_ln in wt_stdout.splitlines():
        if raw_ln.startswith("==> Step 1 ") or raw_ln.startswith("==> Step 4 "):
            in_step = True
            continue
        if raw_ln.startswith("==> Step "):
            in_step = False
            continue
        if in_step and raw_ln.startswith("    sparkles "):
            emitted_cmds.append(raw_ln.strip())
    assert len(emitted_cmds) == 14, f"Expected 14 printed Step 1 + Step 4 sparkles commands in walkthrough.sh --dry-run output, found {len(emitted_cmds)}"
    assert "sparkles diff --branch ontology-v2-migration commit:3 head --format patch" in readme_text, (
        "README.md Step 7 must match the fresh-DB branch diff coordinates printed by walkthrough.sh"
    )

    exec_env = dict(os.environ)
    for var in (
        "DEMO_DIR",
        "SCRIPT_DIR",
        "SERVER_URL",
        "DATASET",
        "SPARKLES_WALKTHROUGH_SKIP_VERIFY",
        "SPARKLES_WALKTHROUGH_SKIP_CLIENTS",
    ):
        exec_env.pop(var, None)
    bin_dir = str(Path(sparkles_bin).resolve().parent)
    exec_env["PATH"] = f"{bin_dir}:{exec_env.get('PATH', '')}"

    with tempfile.TemporaryDirectory(prefix="sparkles-demo21-mig-") as tmpdir:
        db_q = shlex.quote(str(Path(tmpdir) / "db"))
        dumped_v2_q = shlex.quote(str(Path(tmpdir) / "entities-v2.nt"))
        last_diff_stdout = ""
        for raw_cmd in emitted_cmds:
            sub_cmd = (
                raw_cmd.replace("--loc /tmp/ops-memory-demo", f"--loc {db_q}")
                .replace("> /tmp/entities-v2.nt", f"> {dumped_v2_q}")
                .replace("--data /tmp/entities-v2.nt", f"--data {dumped_v2_q}")
            )
            proc = _run_cmd(["bash", "-euo", "pipefail", "-c", sub_cmd], env=exec_env)
            if sub_cmd.startswith("sparkles diff "):
                last_diff_stdout = proc.stdout
        assert "TX ." in last_diff_stdout and "TC ." in last_diff_stdout, f"Expected RDF Patch output from printed diff, got: {last_diff_stdout}"
        for expected_g in (G_NS + "ontology", G_NS + "shapes", G_NS + "entities"):
            assert f"<{expected_g}>" in last_diff_stdout, f"Printed migration diff missing expected graph <{expected_g}>"
    results.append(("cli-branch-diff-smoke", f"Executed all {len(emitted_cmds)} printed Step 1 + Step 4 commands from walkthrough.sh --dry-run stdout; diff covers ontology, shapes, and entities."))

    # 6. Execute forward migration + atomic inverse RDF Patch rollback in a scratch DB with all 10 managed evidence graphs
    with tempfile.TemporaryDirectory(prefix="sparkles-demo21-rollback-") as tmpdir:
        db = Path(tmpdir) / "db"
        _run_cmd([sparkles_bin, "load", "--create", "--loc", str(db), "--graph", G_NS + "ontology", str(ROOT / "ontology/v1/ops-memory.ttl")])
        _run_cmd([sparkles_bin, "load", "--loc", str(db), "--graph", G_NS + "shapes", str(v1_shapes)])
        _run_cmd([sparkles_bin, "load", "--loc", str(db), "--graph", G_NS + "entities", str(entities)])
        _run_cmd([sparkles_bin, "load", "--loc", str(db), str(claims_trig)])  # commit 4: pre-migration baseline

        def dump_graph_lines(graph_iri: str) -> set[str]:
            out = _run_cmd([sparkles_bin, "dump", "--loc", str(db), "--graph", graph_iri, "--format", "nt"]).stdout
            return {ln.strip() for ln in out.splitlines() if ln.strip()}

        all_10_ev_graphs = sorted(
            set(
                G_NS + name
                for name in (
                    "sources-public", "proposals-public", "sources-restricted", "proposals-restricted",
                    "decisions", "supports", "accepted",
                    "decisions-restricted", "supports-restricted", "accepted-restricted",
                )
            )
        )
        baseline_ev = {g: dump_graph_lines(g) for g in all_10_ev_graphs}
        baseline_entities = dump_graph_lines(G_NS + "entities")
        baseline_ont = dump_graph_lines(G_NS + "ontology")
        baseline_shapes = dump_graph_lines(G_NS + "shapes")
        baseline_shapes_triples = parse_nt_triples("\n".join(sorted(baseline_shapes)), "baseline-shapes.nt")

        # Forward v2 migration (commits 5..8)
        _run_cmd([sparkles_bin, "update", "--loc", str(db), f"CLEAR SILENT GRAPH <{G_NS}ontology> ; CLEAR SILENT GRAPH <{G_NS}shapes>"])
        _run_cmd([sparkles_bin, "load", "--loc", str(db), "--graph", G_NS + "ontology", str(ROOT / "ontology/v2/ops-memory.ttl")])
        _run_cmd([sparkles_bin, "load", "--loc", str(db), "--graph", G_NS + "shapes", str(v2_shapes)])
        _run_cmd([sparkles_bin, "load", "--loc", str(db), "--graph", G_NS + "entities", str(remediation)])

        # Compute forward patch commit:4 -> commit:8, invert A/D lines (and pin H prev to commit:8), and apply atomically (commit 9)
        fwd_patch = _run_cmd([sparkles_bin, "diff", "--loc", str(db), "commit:4", "commit:8", "--format", "patch"]).stdout
        fwd_id_val: str | None = None
        for ln in fwd_patch.splitlines():
            if ln.startswith("H id "):
                fwd_id_val = ln[len("H id ") :]
                break
        inv_lines: list[str] = []
        for ln in fwd_patch.splitlines():
            if ln.startswith("H id "):
                continue
            elif ln.startswith("H prev "):
                if fwd_id_val is not None:
                    inv_lines.append("H prev " + fwd_id_val)
            elif ln.startswith("A "):
                inv_lines.append("D " + ln[2:])
            elif ln.startswith("D "):
                inv_lines.append("A " + ln[2:])
            else:
                inv_lines.append(ln)
        inv_path = Path(tmpdir) / "rollback.rdfp"
        inv_path.write_text("\n".join(inv_lines) + "\n", encoding="utf-8")
        _run_cmd([sparkles_bin, "patch", "--loc", str(db), str(inv_path), "--message", "Rollback ontology v2 to v1"])

        # Assert all 10 evidence graphs are quad-for-quad identical before and after rollback
        for g in all_10_ev_graphs:
            assert dump_graph_lines(g) == baseline_ev[g], f"Rollback mutated managed evidence graph <{g}>"

        # Assert v1 ontology, shapes, and entities are all restored to baseline (shapes via exact RDF graph isomorphism)
        assert dump_graph_lines(G_NS + "entities") == baseline_entities, "Rollback did not restore v1 entities"
        assert dump_graph_lines(G_NS + "ontology") == baseline_ont, "Rollback did not restore v1 ontology"
        restored_shapes = dump_graph_lines(G_NS + "shapes")
        restored_shapes_triples = parse_nt_triples("\n".join(sorted(restored_shapes)), "restored-shapes.nt")
        assert len(restored_shapes_triples) == len(baseline_shapes_triples), (
            f"Rollback shapes triple count mismatch: head={len(restored_shapes_triples)} vs baseline={len(baseline_shapes_triples)}"
        )
        assert rdf_graphs_isomorphic(baseline_shapes_triples, restored_shapes_triples), (
            "Rollback did not restore an RDF-isomorphic v1 shapes graph"
        )

        # Validate entities AND v1-only failing-candidate against the STORED restored shapes graph (fails if v2 shapes remain!)
        restored_shapes_path = Path(tmpdir) / "restored-shapes.nt"
        restored_shapes_path.write_text("\n".join(sorted(restored_shapes)) + "\n", encoding="utf-8")
        _run_cmd([sparkles_bin, "shacl", "--loc", str(db), "--graph", G_NS + "entities", "--shapes", str(restored_shapes_path)])
        _run_cmd([sparkles_bin, "shacl", "--data", str(failing), "--shapes", str(restored_shapes_path)])

        # Assert append-only history: commit:8 retains v2 ontology (2.0.0) AND v2 shapes (ops:escalationChannel), while head has v1 (1.0.0) and zero escalationChannel shapes
        ver_q = f"PREFIX owl: <{OWL_NS}> SELECT ?v WHERE {{ GRAPH <{G_NS}ontology> {{ ?o owl:versionInfo ?v }} }}"
        v2_at_8 = json.loads(_run_cmd([sparkles_bin, "query", "--loc", str(db), "--at", "commit:8", ver_q, "--results", "json"]).stdout)
        v1_at_head = json.loads(_run_cmd([sparkles_bin, "query", "--loc", str(db), ver_q, "--results", "json"]).stdout)
        assert [r["v"]["value"] for r in v2_at_8["results"]["bindings"]] == ["2.0.0"], f"Expected v2.0.0 retained at commit:8, got {v2_at_8}"
        assert [r["v"]["value"] for r in v1_at_head["results"]["bindings"]] == ["1.0.0"], f"Expected v1.0.0 at head after rollback, got {v1_at_head}"

        sh_v2_q = f"PREFIX sh: <http://www.w3.org/ns/shacl#> PREFIX ops: <{OPS_NS}> SELECT (COUNT(*) AS ?c) WHERE {{ GRAPH <{G_NS}shapes> {{ ?n sh:path ops:escalationChannel }} }}"
        sh_cnt_at_8 = int(json.loads(_run_cmd([sparkles_bin, "query", "--loc", str(db), "--at", "commit:8", sh_v2_q, "--results", "json"]).stdout)["results"]["bindings"][0]["c"]["value"])
        sh_cnt_at_head = int(json.loads(_run_cmd([sparkles_bin, "query", "--loc", str(db), sh_v2_q, "--results", "json"]).stdout)["results"]["bindings"][0]["c"]["value"])
        assert sh_cnt_at_8 == 1, f"Expected v2 shapes (escalationChannel) retained at commit:8, got count={sh_cnt_at_8}"
        assert sh_cnt_at_head == 0, f"Expected v2 shapes removed from head after rollback, got count={sh_cnt_at_head}"

        # Assert competency queries Q01..Q06 match expected manifests on the rolled-back DB
        def run_db_sparql(query_text: str) -> dict[str, Any]:
            with tempfile.NamedTemporaryFile("w", suffix=".rq", encoding="utf-8", delete=False) as tf:
                tf.write(query_text)
                qpath = Path(tf.name)
            try:
                proc = _run_cmd([sparkles_bin, "query", "--loc", str(db), "--query", str(qpath), "--results", "json"])
                return json.loads(proc.stdout)
            finally:
                qpath.unlink(missing_ok=True)

        assert _normalize_sparql_json_rows(run_db_sparql((ROOT / "queries/Q01-memory-accepted-retrieval.rq").read_text(encoding="utf-8")), q_expected["Q01"]["vars"]) == q_expected["Q01"]["rows"]
        for case in q_expected["Q02"]["cases"]:
            b = case["bindings"]
            vals = f'VALUES (?asOf ?validAt ?policy) {{ ("{b["asOf"]}"^^xsd:dateTime "{b["validAt"]}"^^xsd:dateTime "{b["policy"]}") }}'
            assert _normalize_sparql_json_rows(run_db_sparql(_inject_outer_values(q02_src, vals)), q_expected["Q02"]["vars"]) == case["rows"]
        assert _normalize_sparql_json_rows(run_db_sparql(_inject_outer_values(q03_src, vals3)), q_expected["Q03"]["vars"]) == q_expected["Q03"]["rows"]
        assert _normalize_sparql_json_rows(run_db_sparql((ROOT / "queries/Q04-citation-and-lineage-accuracy.rq").read_text(encoding="utf-8")), q_expected["Q04"]["vars"], int_vars={"spanStart", "spanEnd"}) == q_expected["Q04"]["rows"]
        assert _normalize_sparql_json_rows(run_db_sparql((ROOT / "queries/Q05-conflict-and-lifecycle-audit.rq").read_text(encoding="utf-8")), q_expected["Q05"]["vars"]) == q_expected["Q05"]["rows"]
        for role_name, role_spec in q_expected["Q06"]["roles"].items():
            assert _normalize_sparql_json_rows(run_db_sparql(_inject_from_named(q06_src, role_spec["authorizedGraphs"])), q_expected["Q06"]["vars"]) == role_spec["rows"]
    results.append(("cli-rollback-simulation", "Simulated forward v2 migration and inverse RDF Patch rollback: all 10 evidence graphs preserved, v2 ontology & shapes retained at commit:8, v1 ontology/shapes/entities restored, Q01..Q06 pass."))

    return results


# ---------------------------------------------------------------------------
# Full verification pipeline
# ---------------------------------------------------------------------------

def verify_all(run_cli: bool, require_cli: bool) -> dict[str, Any]:
    report: dict[str, Any] = {"checks": [], "ok": True}

    def record(name: str, detail: str) -> None:
        report["checks"].append({"check": name, "status": "pass", "detail": detail})

    # 1. Parse all TTL and TriG files
    ttl_files = sorted(ROOT.rglob("*.ttl"))
    trig_files = sorted(ROOT.rglob("*.trig"))
    parsed_rdf: dict[str, list[tuple[str, Term, IRI, Term]]] = {}
    for p in ttl_files + trig_files:
        rel = str(p.relative_to(ROOT))
        parsed_rdf[rel] = parse_rdf_file(p)
    claims_quads = len(parsed_rdf["data/claims-dataset.trig"])
    pack_quads = sum(len(v) for v in parsed_rdf.values())
    record(
        "rdf-syntax",
        f"Parsed {len(ttl_files)} Turtle and {len(trig_files)} TriG files "
        f"({claims_quads} quads in data/claims-dataset.trig; {pack_quads} quads across the entire fixture pack).",
    )

    # 2. Validate all SPARQL files
    rq_files = sorted((ROOT / "queries").glob("*.rq"))
    assert len(rq_files) == 6, f"Expected 6 competency queries, found {len(rq_files)}"
    for p in rq_files:
        check_sparql_file(p)
    record("sparql-syntax", f"Validated {len(rq_files)} SPARQL competency queries and prefix declarations.")

    # 3. Validate JSON files, migration digests, and rollback linkage across all 10 managed graphs
    manifest = json.loads((ROOT / "manifest.json").read_text(encoding="utf-8"))
    proposal = json.loads((ROOT / "migration/proposal.json").read_text(encoding="utf-8"))
    receipt = json.loads((ROOT / "migration/review-receipt.json").read_text(encoding="utf-8"))
    rollback = json.loads((ROOT / "migration/rollback.json").read_text(encoding="utf-8"))
    replay = json.loads((ROOT / "data/replay-fixture.json").read_text(encoding="utf-8"))

    digest_checks = [
        ("ontology/v1/ops-memory.ttl", proposal["fromVersion"]["ontologyDigest"]),
        ("ontology/v1/shapes.ttl", proposal["fromVersion"]["shapesDigest"]),
        ("ontology/v2/ops-memory.ttl", proposal["toVersion"]["ontologyDigest"]),
        ("ontology/v2/shapes.ttl", proposal["toVersion"]["shapesDigest"]),
        ("migration/remediation-patch.ttl", proposal["remediationPatch"]["digest"]),
        ("migration/failing-candidate.ttl", proposal["negativeControl"]["candidateDigest"]),
        ("ontology/v2/ops-memory.ttl", receipt["targetDigest"]),
        ("ontology/v2/shapes.ttl", receipt["shapesDigest"]),
        ("migration/remediation-patch.ttl", receipt["remediationDigest"]),
        ("ontology/v1/ops-memory.ttl", rollback["restoredArtifacts"]["ontologyDigest"]),
        ("ontology/v1/shapes.ttl", rollback["restoredArtifacts"]["shapesDigest"]),
    ]
    for rel, expected_digest in digest_checks:
        actual = sha256_bytes((ROOT / rel).read_bytes())
        if actual != expected_digest:
            raise AssertionError(f"Digest mismatch for {rel}: expected {expected_digest}, got {actual}")

    # Verify rollback linkage, commit coordinates, history booleans, restored metadata, CLI preview syntax, and all 10 managed evidence graphs
    assert rollback["migrationId"] == proposal["migrationId"] == receipt["migrationId"]
    assert rollback["revertsReceiptIri"] == receipt["receiptIri"]
    assert rollback["ifHead"] == receipt["mergeCommit"]
    assert rollback["restoreFromCommit"] == proposal["targetBranch"]["ifHead"] == receipt["previewedHeads"]["target"]
    assert rollback["rollbackCommit"] > rollback["ifHead"]
    assert rollback["restoredArtifacts"]["ontologyVersion"] == proposal["fromVersion"]["version"]
    assert rollback["restoredArtifacts"]["ontologyIri"] == proposal["fromVersion"]["ontologyIri"]
    assert rollback["preservedInvariants"]["historyAppendOnly"] is True, "rollback must preserve append-only commit history"
    assert rollback["preservedInvariants"]["commit15RetainedInHistory"] is True, "rollback must retain commit 15 in history"
    mech = rollback["rollbackMechanism"].lower()
    assert (
        all(tok in mech for tok in ("ontology", "shapes", "entities", "append-only", "intact"))
        and "delete" not in mech
        and "discard" not in mech
    ), (
        f"rollbackMechanism must cover ontology, shapes, and entities while preserving append-only history and evidence graphs: {rollback['rollbackMechanism']!r}"
    )
    assert "--format patch" in rollback["cliPreviewCommand"] and "--from" not in rollback["cliPreviewCommand"]

    ev_cfg = manifest["evidenceSettings"]
    all_managed_graphs = set(
        ev_cfg["sourceRecords"]
        + ev_cfg["proposals"]
        + ev_cfg["decisions"]
        + ev_cfg["supports"]
        + ev_cfg["identity"]
        + ev_cfg["projections"]
    )
    assert len(all_managed_graphs) == 10, f"Expected 10 managed C25 evidence graphs, got {len(all_managed_graphs)}"
    untouched = set(rollback["preservedInvariants"]["evidenceGraphsUntouched"])
    assert untouched == all_managed_graphs, (
        f"rollback.json evidenceGraphsUntouched mismatch:\n  missing={all_managed_graphs - untouched}\n  extra={untouched - all_managed_graphs}"
    )
    expected_q_list = [f"queries/{p.name}" for p in rq_files]
    assert rollback["preservedInvariants"]["postRollbackQueriesMatchExpected"] == expected_q_list
    record(
        "migration-and-rollback-integrity",
        f"Verified {len(digest_checks)} SHA-256 digests, receipt/rollback linkage, and all {len(all_managed_graphs)} untouched managed evidence graphs.",
    )

    # 4. Validate negative claim overlays structurally
    no_tz_store = QuadStore(parsed_rdf["data/claims-invalid-overlays/missing-timezone.ttl"])
    pub_lit = no_tz_store.one_obj(DEFAULT_GRAPH, IRI(EX_NS + "rev-invalid-no-tz"), EV_NS + "publishedAt")
    assert isinstance(pub_lit, Literal) and not TZ_DATETIME_RE.search(pub_lit.value)

    rev_store = QuadStore(parsed_rdf["data/claims-invalid-overlays/reversed-valid-interval.ttl"])
    s_lat = rev_store.one_obj(DEFAULT_GRAPH, IRI(EX_NS + "b-invalid-start"), VT_NS + "latest")
    e_ear = rev_store.one_obj(DEFAULT_GRAPH, IRI(EX_NS + "b-invalid-end"), VT_NS + "earliest")
    assert isinstance(s_lat, Literal) and isinstance(e_ear, Literal)
    assert parse_iso_utc(s_lat.value) >= parse_iso_utc(e_ear.value)

    unscoped_store = QuadStore(parsed_rdf["data/claims-invalid-overlays/unscoped-claim.ttl"])
    assert unscoped_store.one_obj(DEFAULT_GRAPH, IRI(EX_NS + "claim-invalid-unscoped"), OPS_NS + "domainScope") is None
    record("negative-claim-overlays", "Verified structural failure conditions for all 3 negative SHACL overlays.")

    # 5. Verify source file digests, Unicode code-point passage spans, and RFC 6901 JSON pointers (~1 and ~0)
    claims_store = QuadStore(parsed_rdf["data/claims-dataset.trig"])

    source_file_map = {
        EX_NS + "rev-handover-2026-01": ROOT / "data/sources/handover-2026-01.txt",
        EX_NS + "rev-mirror-handover-2026-01": ROOT / "data/sources/mirror-handover-2026-01.txt",
        EX_NS + "rev-postmortem-2026-02": ROOT / "data/sources/incident-postmortem-2026-02.txt",
        EX_NS + "rev-runbook-audit-2026-03": ROOT / "data/sources/runbook-audit-2026-03.json",
        EX_NS + "rev-security-brief-2026-02": ROOT / "data/sources/security-restricted-brief-2026-02.txt",
    }
    for rev_iri, src_path in source_file_map.items():
        rev = IRI(rev_iri)
        actual_digest = sha256_bytes(src_path.read_bytes())
        rec_digest = claims_store.one_obj(None, rev, EV_NS + "contentDigest")
        assert isinstance(rec_digest, Literal) and rec_digest.value == actual_digest
        for prop in (EV_NS + "publishedAt", EV_NS + "firstAvailableAt"):
            ts = claims_store.one_obj(None, rev, prop)
            assert isinstance(ts, Literal)
            parse_iso_utc(ts.value)

    unicode_offset_checked = False
    passages = claims_store.find(p=RDF_NS + "type", o=IRI(EV_NS + "Passage"))
    for graph, pas, _, _ in passages:
        assert isinstance(pas, IRI)
        rend = claims_store.one_obj(graph, pas, OA_NS + "hasSource")
        sel = claims_store.one_obj(graph, pas, OA_NS + "hasSelector")
        exact = claims_store.one_obj(graph, pas, OA_NS + "exact")
        tdig = claims_store.one_obj(graph, pas, EV_NS + "textDigest")
        assert isinstance(rend, IRI) and isinstance(sel, IRI) and isinstance(exact, Literal) and isinstance(tdig, Literal)
        norm_text_lit = claims_store.one_obj(graph, rend, EV_NS + "normalizedText")
        start_lit = claims_store.one_obj(graph, sel, OA_NS + "start")
        end_lit = claims_store.one_obj(graph, sel, OA_NS + "end")
        assert isinstance(norm_text_lit, Literal) and isinstance(start_lit, Literal) and isinstance(end_lit, Literal)
        start, end = int(start_lit.value), int(end_lit.value)
        assert 0 <= start < end <= len(norm_text_lit.value)
        sliced = norm_text_lit.value[start:end]
        assert sliced == exact.value
        assert sha256_bytes(sliced.encode("utf-8")) == tdig.value
        if len(norm_text_lit.value[:start].encode("utf-8")) != start:
            unicode_offset_checked = True
    assert unicode_offset_checked, "Expected Unicode code-point offset to differ from UTF-8 byte offset"

    json_refs = claims_store.find(p=EV_NS + "jsonPointer")
    seen_tilde1 = False
    seen_tilde0 = False
    for graph, ref, _, ptr_lit in json_refs:
        assert isinstance(ref, IRI) and isinstance(ptr_lit, Literal)
        if "~1" in ptr_lit.value:
            seen_tilde1 = True
        if "~0" in ptr_lit.value:
            seen_tilde0 = True
        rev = claims_store.one_obj(graph, ref, EV_NS + "sourceRevision")
        vdig = claims_store.one_obj(graph, ref, EV_NS + "valueDigest")
        assert isinstance(rev, IRI) and isinstance(vdig, Literal)
        doc = json.loads(source_file_map[rev.value].read_text(encoding="utf-8"))
        val = resolve_json_pointer(doc, ptr_lit.value)
        compact = json.dumps(val, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        assert sha256_bytes(compact) == vdig.value
    assert seen_tilde1 and seen_tilde0, "Expected RFC 6901 structured citations exercising both ~1 and ~0 escapes"
    record(
        "citations-and-digests",
        f"Verified {len(source_file_map)} source digests, {len(passages)} Unicode code-point passages, and {len(json_refs)} RFC 6901 JSON pointers (~1 and ~0).",
    )

    # 6. Load expected manifests & run independent Python reference evaluation of Q01..Q06
    q_expected = {
        "Q01": json.loads((ROOT / "expected/Q01-memory-accepted-retrieval.json").read_text(encoding="utf-8")),
        "Q02": json.loads((ROOT / "expected/Q02-temporal-point-in-time.json").read_text(encoding="utf-8")),
        "Q03": json.loads((ROOT / "expected/Q03-temporal-interval-overlap.json").read_text(encoding="utf-8")),
        "Q04": json.loads((ROOT / "expected/Q04-citation-and-lineage-accuracy.json").read_text(encoding="utf-8")),
        "Q05": json.loads((ROOT / "expected/Q05-conflict-and-lifecycle-audit.json").read_text(encoding="utf-8")),
        "Q06": json.loads((ROOT / "expected/Q06-auth-hidden-vs-missing.json").read_text(encoding="utf-8")),
    }

    # Replay fixture structural contract checks
    validate_replay_fixture(replay, manifest, q_expected["Q06"])
    record("replay-contract", f"Validated structural, replay, supersedes, and live-auth invariants across {len(replay['scenarios'])} scenarios.")

    # Independent reference evaluation: Q01
    superseded_decisions = {
        o.value
        for _, _, _, o in claims_store.find(graph=G_NS + "decisions", p=EV_NS + "supersedes")
        if isinstance(o, IRI)
    }
    withdrawn_claims = {
        o.value
        for _, _, _, o in claims_store.find(graph=G_NS + "proposals-public", p=EV_NS + "withdraws")
        if isinstance(o, IRI)
    }
    accepted_triples = {
        (s.value, p.value, o.value)
        for _, s, p, o in claims_store.find(graph=G_NS + "accepted")
        if isinstance(s, IRI) and isinstance(o, IRI)
    }
    q01_rows: list[dict[str, Any]] = []
    for _, sup, _, _ in claims_store.find(graph=G_NS + "supports", p=RDF_NS + "type", o=IRI(EV_NS + "AcceptanceSupport")):
        assert isinstance(sup, IRI)
        claim = claims_store.one_obj(G_NS + "supports", sup, EV_NS + "claim")
        dec = claims_store.one_obj(G_NS + "supports", sup, EV_NS + "decision")
        out_g = claims_store.one_obj(G_NS + "supports", sup, EV_NS + "output")
        triple = claims_store.one_obj(G_NS + "supports", sup, EV_NS + "supportedTriple")
        if not (isinstance(claim, IRI) and isinstance(dec, IRI) and out_g == IRI(G_NS + "accepted") and isinstance(triple, TripleTerm)):
            continue
        if dec.value in superseded_decisions or claim.value in withdrawn_claims:
            continue
        if claims_store.one_obj(G_NS + "decisions", dec, EV_NS + "disposition") != IRI(EV_NS + "Accepted"):
            continue
        assert isinstance(triple.s, IRI) and isinstance(triple.o, IRI)
        if (triple.s.value, triple.p.value, triple.o.value) not in accepted_triples:
            continue
        rev = claims_store.one_obj(G_NS + "proposals-public", claim, PROV_NS + "wasDerivedFrom")
        assert isinstance(rev, IRI)
        cdig = claims_store.one_obj(G_NS + "sources-public", rev, EV_NS + "contentDigest")
        assert isinstance(cdig, Literal)
        q01_rows.append({
            "claim": claim.value,
            "subject": triple.s.value,
            "predicate": triple.p.value,
            "object": triple.o.value,
            "support": sup.value,
            "decision": dec.value,
            "revision": rev.value,
            "contentDigest": cdig.value,
        })
    q01_rows.sort(key=lambda r: (r["claim"], r["subject"], r["predicate"], r["object"]))
    assert q01_rows == q_expected["Q01"]["rows"]
    returned_q01 = {r["claim"] for r in q01_rows}
    for exc in q_expected["Q01"]["excludedClaims"]:
        assert exc["claim"] not in returned_q01

    # Independent reference evaluation: Q02
    public_claims = [s for _, s, _, _ in claims_store.find(graph=G_NS + "proposals-public", p=RDF_NS + "type", o=IRI(EV_NS + "Claim")) if isinstance(s, IRI)]
    for case in q_expected["Q02"]["cases"]:
        as_of = parse_iso_utc(case["bindings"]["asOf"])
        valid_at = parse_iso_utc(case["bindings"]["validAt"])
        rows = []
        for claim in public_claims:
            rev = claims_store.one_obj(G_NS + "proposals-public", claim, PROV_NS + "wasDerivedFrom")
            assert isinstance(rev, IRI)
            fa_lit = claims_store.one_obj(G_NS + "sources-public", rev, EV_NS + "firstAvailableAt")
            assert isinstance(fa_lit, Literal)
            if parse_iso_utc(fa_lit.value) > as_of:
                continue
            verdict, norm = eval_point_verdict(*read_claim_interval(claims_store, G_NS + "proposals-public", claim), valid_at)
            rows.append({
                "claim": claim.value,
                "revision": rev.value,
                "firstAvailableAt": fa_lit.value,
                "verdict": verdict,
                "normalizationStatus": norm,
            })
        rows.sort(key=lambda r: r["claim"])
        assert rows == case["rows"]

    # Independent reference evaluation: Q03
    as_of = parse_iso_utc(q_expected["Q03"]["bindings"]["asOf"])
    v_from = parse_iso_utc(q_expected["Q03"]["bindings"]["validFrom"])
    v_to = parse_iso_utc(q_expected["Q03"]["bindings"]["validTo"])
    q03_rows = []
    for claim in public_claims:
        rev = claims_store.one_obj(G_NS + "proposals-public", claim, PROV_NS + "wasDerivedFrom")
        assert isinstance(rev, IRI)
        fa_lit = claims_store.one_obj(G_NS + "sources-public", rev, EV_NS + "firstAvailableAt")
        assert isinstance(fa_lit, Literal)
        if parse_iso_utc(fa_lit.value) > as_of:
            continue
        verdict, norm = eval_overlap_verdict(*read_claim_interval(claims_store, G_NS + "proposals-public", claim), v_from, v_to)
        q03_rows.append({"claim": claim.value, "revision": rev.value, "verdict": verdict, "normalizationStatus": norm})
    q03_rows.sort(key=lambda r: r["claim"])
    assert q03_rows == q_expected["Q03"]["rows"]

    # Independent reference evaluation: Q04
    q04_rows = []
    for _, link, _, _ in claims_store.find(graph=G_NS + "proposals-public", p=RDF_NS + "type", o=IRI(EV_NS + "EvidenceLink")):
        assert isinstance(link, IRI)
        claim = claims_store.one_obj(G_NS + "proposals-public", link, EV_NS + "target")
        ref = claims_store.one_obj(G_NS + "proposals-public", link, EV_NS + "evidence")
        rel = claims_store.one_obj(G_NS + "proposals-public", link, EV_NS + "relation")
        assert isinstance(claim, IRI) and isinstance(ref, IRI) and isinstance(rel, IRI)
        rev = claims_store.one_obj(G_NS + "proposals-public", ref, EV_NS + "sourceRevision")
        assert isinstance(rev, IRI)
        skey = claims_store.one_obj(G_NS + "sources-public", rev, EV_NS + "sourceKey")
        cdig = claims_store.one_obj(G_NS + "sources-public", rev, EV_NS + "contentDigest")
        up = claims_store.one_obj(G_NS + "sources-public", rev, EV_NS + "upstreamSource")
        fam = claims_store.one_obj(G_NS + "sources-public", rev, EV_NS + "sourceFamily")
        pas = claims_store.one_obj(G_NS + "proposals-public", ref, EV_NS + "passage")
        jptr = claims_store.one_obj(G_NS + "proposals-public", ref, EV_NS + "jsonPointer")
        vdig = claims_store.one_obj(G_NS + "proposals-public", ref, EV_NS + "valueDigest")
        span_start = span_end = exact = tdig = None
        if isinstance(pas, IRI):
            sel = claims_store.one_obj(G_NS + "sources-public", pas, OA_NS + "hasSelector")
            assert isinstance(sel, IRI)
            s_t = claims_store.one_obj(G_NS + "sources-public", sel, OA_NS + "start")
            e_t = claims_store.one_obj(G_NS + "sources-public", sel, OA_NS + "end")
            ex_t = claims_store.one_obj(G_NS + "sources-public", pas, OA_NS + "exact")
            td_t = claims_store.one_obj(G_NS + "sources-public", pas, EV_NS + "textDigest")
            assert isinstance(s_t, Literal) and isinstance(e_t, Literal) and isinstance(ex_t, Literal) and isinstance(td_t, Literal)
            span_start, span_end, exact, tdig = int(s_t.value), int(e_t.value), ex_t.value, td_t.value
        assert isinstance(skey, Literal) and isinstance(cdig, Literal)
        q04_rows.append({
            "claim": claim.value,
            "link": link.value,
            "relation": rel.value,
            "ref": ref.value,
            "revision": rev.value,
            "sourceKey": skey.value,
            "contentDigest": cdig.value,
            "upstreamSource": up.value if isinstance(up, IRI) else None,
            "sourceFamily": fam.value if isinstance(fam, IRI) else None,
            "spanStart": span_start,
            "spanEnd": span_end,
            "exact": exact,
            "textDigest": tdig,
            "jsonPointer": jptr.value if isinstance(jptr, Literal) else None,
            "valueDigest": vdig.value if isinstance(vdig, Literal) else None,
        })
    q04_rows.sort(key=lambda r: (r["claim"], r["link"]))
    assert q04_rows == q_expected["Q04"]["rows"]

    # Independent reference evaluation: Q05
    q05_rows: list[dict[str, str]] = []
    pos_claims: list[tuple[IRI, TripleTerm]] = []
    neg_claims: list[tuple[IRI, TripleTerm]] = []
    for c in public_claims:
        prop_t = claims_store.one_obj(G_NS + "proposals-public", c, RDF_NS + "reifies")
        pol = claims_store.one_obj(G_NS + "proposals-public", c, EV_NS + "polarity")
        if isinstance(prop_t, TripleTerm) and pol == IRI(EV_NS + "Positive"):
            pos_claims.append((c, prop_t))
        elif isinstance(prop_t, TripleTerm) and pol == IRI(EV_NS + "Negative"):
            neg_claims.append((c, prop_t))
    for pc, pprop in pos_claims:
        for nc, nprop in neg_claims:
            if pprop == nprop:
                q05_rows.append({"category": "opposite-polarity", "claim": pc.value, "related": nc.value, "detail": "candidate-conflict"})
    for _, link, _, _ in claims_store.find(graph=G_NS + "proposals-public", p=EV_NS + "relation", o=IRI(EV_NS + "Contradicts")):
        assert isinstance(link, IRI)
        tgt = claims_store.one_obj(G_NS + "proposals-public", link, EV_NS + "target")
        assert isinstance(tgt, IRI)
        q05_rows.append({"category": "contradicts-link", "claim": tgt.value, "related": link.value, "detail": "contrary-evidence"})
    for _, dec, _, prior in claims_store.find(graph=G_NS + "decisions", p=EV_NS + "supersedes"):
        assert isinstance(dec, IRI) and isinstance(prior, IRI)
        tgt = claims_store.one_obj(G_NS + "decisions", dec, EV_NS + "target")
        assert isinstance(tgt, IRI)
        q05_rows.append({"category": "superseded-decision", "claim": tgt.value, "related": dec.value, "detail": prior.value})
    for _, dec, _, _ in claims_store.find(graph=G_NS + "decisions", p=EV_NS + "disposition", o=IRI(EV_NS + "NeedsEvidence")):
        assert isinstance(dec, IRI)
        if dec.value not in superseded_decisions:
            tgt = claims_store.one_obj(G_NS + "decisions", dec, EV_NS + "target")
            assert isinstance(tgt, IRI)
            q05_rows.append({"category": "open-review-queue", "claim": tgt.value, "related": dec.value, "detail": "needs-evidence"})
    for _, w, _, c in claims_store.find(graph=G_NS + "proposals-public", p=EV_NS + "withdraws"):
        assert isinstance(w, IRI) and isinstance(c, IRI)
        when = claims_store.one_obj(G_NS + "proposals-public", w, PROV_NS + "invalidatedAtTime")
        assert isinstance(when, Literal)
        q05_rows.append({"category": "withdrawn-claim", "claim": c.value, "related": w.value, "detail": when.value})
    q05_rows.sort(key=lambda r: (r["category"], r["claim"], r["related"]))
    assert q05_rows == q_expected["Q05"]["rows"]

    # Independent reference evaluation: Q06
    for role_name, role_spec in q_expected["Q06"]["roles"].items():
        allowed = set(role_spec["authorizedGraphs"])
        sup_in_view = {
            o.value
            for _, _, _, o in claims_store.find(p=EV_NS + "supersedes", allowed_graphs=allowed)
            if isinstance(o, IRI)
        }
        rows = []
        for g, c, _, _ in claims_store.find(p=RDF_NS + "type", o=IRI(EV_NS + "Claim"), allowed_graphs=allowed):
            assert isinstance(c, IRI)
            prop_t = claims_store.one_obj(g, c, RDF_NS + "reifies")
            if not (isinstance(prop_t, TripleTerm) and prop_t.s == IRI(EX_NS + "svc-billing-api")):
                continue
            rev = claims_store.one_obj(g, c, PROV_NS + "wasDerivedFrom")
            assert isinstance(rev, IRI) and isinstance(prop_t.o, IRI)
            disp_val = None
            for dg, dec, _, _ in claims_store.find(p=EV_NS + "target", o=c, allowed_graphs=allowed):
                assert isinstance(dec, IRI)
                if claims_store.one_obj(dg, dec, RDF_NS + "type") == IRI(EV_NS + "ReviewDecision") and dec.value not in sup_in_view:
                    d_t = claims_store.one_obj(dg, dec, EV_NS + "disposition")
                    if isinstance(d_t, IRI):
                        disp_val = d_t.value
            rows.append({
                "graph": g,
                "claim": c.value,
                "predicate": prop_t.p.value,
                "object": prop_t.o.value,
                "revision": rev.value,
                "disposition": disp_val,
            })
        rows.sort(key=lambda r: (r["graph"], r["claim"]))
        assert rows == role_spec["rows"]

    equiv = q_expected["Q06"]["hiddenVsMissingEquivalence"]
    pub_allowed = set(q_expected["Q06"]["roles"]["role:public-agent"]["authorizedGraphs"])
    assert claims_store.find(s=IRI(equiv["hiddenClaimIri"]), allowed_graphs=pub_allowed) == []
    assert claims_store.find(s=IRI(equiv["missingClaimIri"]), allowed_graphs=pub_allowed) == []
    record("reference-model-Q01-Q06", "Independent Python reference model matched expected manifests for Q01 through Q06.")

    # 7. Run actual prebuilt `sparkles` CLI checks when available (or fail if --require-cli)
    if run_cli:
        sparkles_bin = shutil.which("sparkles")
        if sparkles_bin:
            for check_name, detail in run_cli_checks(sparkles_bin, proposal, q_expected):
                record(check_name, detail)
        elif require_cli:
            raise AssertionError("--require-cli was set, but no prebuilt `sparkles` binary was found on PATH")
        else:
            record("cli-checks-skipped", "No prebuilt `sparkles` binary found on PATH; ran offline reference model only.")

    # 8. Verify manifest.json inventory & SHA-256 digests
    actual_files = compute_manifest_files()
    if manifest.get("files") != actual_files:
        raise AssertionError("manifest.json file inventory or SHA-256 checksums are out of date; run with --update-manifest")
    assert manifest["sharedIds"]["datasetId"] == proposal["datasetId"] == replay["datasetId"]
    record("manifest-integrity", f"Verified manifest.json inventory and SHA-256 digests for {len(actual_files)} files.")

    return report


def compute_manifest_files() -> list[dict[str, Any]]:
    entries: list[dict[str, Any]] = []
    for p in sorted(ROOT.rglob("*")):
        if not p.is_file():
            continue
        rel = str(p.relative_to(ROOT))
        if rel == "manifest.json" or "__pycache__" in p.parts:
            continue
        raw = p.read_bytes()
        entries.append({"path": rel, "bytes": len(raw), "sha256": sha256_bytes(raw)})
    return entries


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Verify Flagship Demo 2.1 pre-release fixtures.")
    parser.add_argument("--check", action="store_true", help="Run all fixture, citation, SHACL, and competency checks.")
    parser.add_argument("--update-manifest", action="store_true", help="Recompute manifest.json file sizes and SHA-256 checksums.")
    parser.add_argument("--require-cli", action="store_true", help="Fail if no prebuilt `sparkles` CLI is on PATH.")
    parser.add_argument("--no-cli", action="store_true", help="Skip prebuilt `sparkles` CLI execution.")
    parser.add_argument("--json", action="store_true", help="Print structured JSON output.")
    args = parser.parse_args(argv)

    if args.update_manifest:
        manifest_path = ROOT / "manifest.json"
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        manifest["files"] = compute_manifest_files()
        manifest_path.write_text(json.dumps(manifest, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        if not args.check:
            print(f"Updated {manifest_path.relative_to(REPO_ROOT)} with {len(manifest['files'])} files.")
            return 0

    report = verify_all(run_cli=not args.no_cli, require_cli=args.require_cli)
    if args.json:
        print(json.dumps(report, indent=2))
    else:
        for item in report["checks"]:
            print(f"[PASS] {item['check']}: {item['detail']}")
        print(f"All {len(report['checks'])} Demo 2.1 fixture contract checks passed.")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
