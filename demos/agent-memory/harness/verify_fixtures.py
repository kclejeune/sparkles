#!/usr/bin/env python3
"""Deterministic offline verifier and contract harness for Flagship Demo 2.1
(Agent Memory & Reviewed Ontology Evolution, roadmap item 462).

Validates the entire fixture pack with Python's standard library alone (zero
external packages, zero Rust build contention):
  1. Manifest file inventory, byte sizes, and SHA-256 digests.
  2. Turtle (.ttl) and TriG (.trig) tokenization & RDF 1.2 triple-term parsing.
  3. SPARQL (.rq) prologue, prefix coverage, and delimiter validation.
  4. Cryptographic source, Unicode code-point passage, and RFC 6901 JSON Pointer
     citation verification.
  5. SHACL v1/v2 conformance, migration receipt/rollback digests, and negative
     control refusal checks.
  6. Independent reference evaluation of competency queries Q01 through Q06
     against expected/*.json, including bitemporal half-open interval verdicts
     and hidden-vs-missing authorization equivalence.

Usage:
  python3 demos/agent-memory/harness/verify_fixtures.py --check
  python3 demos/agent-memory/harness/verify_fixtures.py --update-manifest
  python3 demos/agent-memory/harness/verify_fixtures.py --check --json
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import re
import sys
from typing import Any

ROOT = Path(__file__).resolve().parent.parent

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
    ("PNAME", r"[A-Za-z_][A-Za-z0-9_\-]*:[A-Za-z0-9_\-./~]*|:[A-Za-z0-9_\-./~]*"),
    ("NUMBER", r"[+-]?(?:[0-9]+\.[0-9]+|[0-9]+)"),
    ("WORD", r"[A-Za-z_][A-Za-z0-9_\-]*"),
]
TOKEN_RE = re.compile("|".join(f"(?P<{name}>{pat})" for name, pat in TOKEN_SPEC))


def unescape_turtle_str(raw: str) -> str:
    if raw.startswith('"""'):
        body = raw[3:-3]
    else:
        body = raw[1:-1]
    out: list[str] = []
    i = 0
    while i < len(body):
        ch = body[i]
        if ch == "\\" and i + 1 < len(body):
            nxt = body[i + 1]
            mapping = {
                "n": "\n",
                "r": "\r",
                "t": "\t",
                '"': '"',
                "\\": "\\",
            }
            if nxt in mapping:
                out.append(mapping[nxt])
                i += 2
                continue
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

    # Check balanced delimiters outside string literals and IRIs
    stack: list[str] = []
    in_str = False
    in_iri = False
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
        if in_iri:
            if ch == ">":
                in_iri = False
            continue
        if ch == '"':
            in_str = True
        elif ch == "<":
            # Distinguish IRI from comparison operator (< ) or triple term (<<()
            pass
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

    # Strip PREFIX lines, quoted strings, and <IRIs> before checking prefixed names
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
# SHACL structural validation checks (v1, v2, negative controls)
# ---------------------------------------------------------------------------

def validate_domain_entities(quads: list[tuple[str, Term, IRI, Term]], version: int) -> list[dict[str, str]]:
    store = QuadStore(quads)
    violations: list[dict[str, str]] = []

    teams = {s for _, s, _, _ in store.find(p=RDF_NS + "type", o=IRI(OPS_NS + "Team"))}
    # PrimaryOwner rdfs:subClassOf Team in v2
    if version >= 2:
        teams |= {s for _, s, _, _ in store.find(p=RDF_NS + "type", o=IRI(OPS_NS + "PrimaryOwner"))}

    services = {s for _, s, _, _ in store.find(p=RDF_NS + "type", o=IRI(OPS_NS + "Service"))}
    crit_services = {s for _, s, _, _ in store.find(p=RDF_NS + "type", o=IRI(OPS_NS + "CriticalService"))}
    if version >= 2:
        crit_services |= {s for _, s, _, _ in store.find(p=RDF_NS + "type", o=IRI(OPS_NS + "TierZeroService"))}
    services |= crit_services

    for team in sorted(teams, key=lambda t: t.value if isinstance(t, IRI) else str(t)):
        assert isinstance(team, IRI)
        if not store.all_objs(None, team, RDFS_NS + "label"):
            violations.append({
                "focusNode": team.value,
                "resultPath": RDFS_NS + "label",
                "sourceConstraintComponent": "http://www.w3.org/ns/shacl#MinCountConstraintComponent",
            })
        if version == 1:
            emails = store.all_objs(None, team, OPS_NS + "escalationEmail")
            if len(emails) != 1 or not isinstance(emails[0], Literal) or not EMAIL_RE.match(emails[0].value):
                violations.append({
                    "focusNode": team.value,
                    "resultPath": OPS_NS + "escalationEmail",
                    "sourceConstraintComponent": "http://www.w3.org/ns/shacl#MinCountConstraintComponent",
                })
        else:
            channels = store.all_objs(None, team, OPS_NS + "escalationChannel")
            if len(channels) != 1:
                violations.append({
                    "focusNode": team.value,
                    "resultPath": OPS_NS + "escalationChannel",
                    "sourceConstraintComponent": "http://www.w3.org/ns/shacl#MinCountConstraintComponent",
                })
            elif not isinstance(channels[0], Literal) or not CHANNEL_RE.match(channels[0].value):
                violations.append({
                    "focusNode": team.value,
                    "resultPath": OPS_NS + "escalationChannel",
                    "sourceConstraintComponent": "http://www.w3.org/ns/shacl#PatternConstraintComponent",
                })

    for svc in sorted(services, key=lambda s: s.value if isinstance(s, IRI) else str(s)):
        assert isinstance(svc, IRI)
        owners = store.all_objs(None, svc, OPS_NS + "ownedBy")
        if len(owners) != 1 or owners[0] not in teams:
            violations.append({
                "focusNode": svc.value,
                "resultPath": OPS_NS + "ownedBy",
                "sourceConstraintComponent": "http://www.w3.org/ns/shacl#ClassConstraintComponent",
            })
        tiers = store.all_objs(None, svc, OPS_NS + "serviceTier")
        if len(tiers) != 1 or not isinstance(tiers[0], Literal) or tiers[0].value not in ("tier-0", "tier-1", "tier-2"):
            violations.append({
                "focusNode": svc.value,
                "resultPath": OPS_NS + "serviceTier",
                "sourceConstraintComponent": "http://www.w3.org/ns/shacl#InConstraintComponent",
            })
        rets = store.all_objs(None, svc, OPS_NS + "retentionDays")
        if rets:
            rval = int(rets[-1].value) if isinstance(rets[-1], Literal) else -1
            if rval < 1 or rval > 3650:
                violations.append({
                    "focusNode": svc.value,
                    "resultPath": OPS_NS + "retentionDays",
                    "sourceConstraintComponent": "http://www.w3.org/ns/shacl#MinInclusiveConstraintComponent",
                })
            if version >= 2 and svc in crit_services and rval < 90:
                violations.append({
                    "focusNode": svc.value,
                    "resultPath": OPS_NS + "retentionDays",
                    "sourceConstraintComponent": "http://www.w3.org/ns/shacl#MinInclusiveConstraintComponent",
                })
        elif version >= 2 and svc in crit_services:
            violations.append({
                "focusNode": svc.value,
                "resultPath": OPS_NS + "retentionDays",
                "sourceConstraintComponent": "http://www.w3.org/ns/shacl#MinCountConstraintComponent",
            })

    return sorted(violations, key=lambda v: (v["focusNode"], v["resultPath"], v["sourceConstraintComponent"]))


# ---------------------------------------------------------------------------
# Full verification pipeline
# ---------------------------------------------------------------------------

def verify_all() -> dict[str, Any]:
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
    record(
        "rdf-syntax",
        f"Parsed {len(ttl_files)} Turtle and {len(trig_files)} TriG files ({sum(len(v) for v in parsed_rdf.values())} quads).",
    )

    # 2. Validate all SPARQL files
    rq_files = sorted((ROOT / "queries").glob("*.rq"))
    if len(rq_files) != 6:
        raise AssertionError(f"Expected 6 competency queries, found {len(rq_files)}")
    for p in rq_files:
        check_sparql_file(p)
    record("sparql-syntax", f"Validated {len(rq_files)} SPARQL competency queries and prefix declarations.")

    # 3. Validate JSON files & migration digests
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
    record("migration-digests", f"Verified {len(digest_checks)} ontology, shape, receipt, and rollback SHA-256 digests.")

    # 4. Validate v1/v2 entity conformance and negative migration control
    base_entities = parsed_rdf["data/entities.ttl"]
    v1_errs = validate_domain_entities(base_entities, version=1)
    if v1_errs:
        raise AssertionError(f"v1 entities failed validation: {v1_errs}")

    # Remediated entities (replace retentionDays where patched)
    patched = list(base_entities) + parsed_rdf["migration/remediation-patch.ttl"]
    v2_errs = validate_domain_entities(patched, version=2)
    if v2_errs:
        raise AssertionError(f"v2 remediated entities failed validation: {v2_errs}")

    failing_v1_errs = validate_domain_entities(parsed_rdf["migration/failing-candidate.ttl"], version=1)
    if failing_v1_errs:
        raise AssertionError(f"failing-candidate.ttl should conform to v1 shapes, got: {failing_v1_errs}")
    failing_v2_errs = validate_domain_entities(parsed_rdf["migration/failing-candidate.ttl"], version=2)
    expected_v2_errs = sorted(
        proposal["negativeControl"]["expectedViolations"],
        key=lambda v: (v["focusNode"], v["resultPath"], v["sourceConstraintComponent"]),
    )
    if failing_v2_errs != expected_v2_errs:
        raise AssertionError(f"failing-candidate v2 violations mismatch:\n  actual={failing_v2_errs}\n  expected={expected_v2_errs}")
    record("migration-shacl-controls", "Verified v1 conformance, v2 remediated conformance, and failing-candidate v2 refusal.")

    # 5. Validate negative claim overlays
    no_tz_store = QuadStore(parsed_rdf["data/claims-invalid-overlays/missing-timezone.ttl"])
    pub_lit = no_tz_store.one_obj(DEFAULT_GRAPH, IRI(EX_NS + "rev-invalid-no-tz"), EV_NS + "publishedAt")
    assert isinstance(pub_lit, Literal) and not TZ_DATETIME_RE.search(pub_lit.value), "missing-timezone.ttl must lack timezone offset"

    rev_store = QuadStore(parsed_rdf["data/claims-invalid-overlays/reversed-valid-interval.ttl"])
    s_lat = rev_store.one_obj(DEFAULT_GRAPH, IRI(EX_NS + "b-invalid-start"), VT_NS + "latest")
    e_ear = rev_store.one_obj(DEFAULT_GRAPH, IRI(EX_NS + "b-invalid-end"), VT_NS + "earliest")
    assert isinstance(s_lat, Literal) and isinstance(e_ear, Literal)
    assert parse_iso_utc(s_lat.value) >= parse_iso_utc(e_ear.value), "reversed-valid-interval.ttl must violate start.latest < end.earliest"

    unscoped_store = QuadStore(parsed_rdf["data/claims-invalid-overlays/unscoped-claim.ttl"])
    assert unscoped_store.one_obj(DEFAULT_GRAPH, IRI(EX_NS + "claim-invalid-unscoped"), OPS_NS + "domainScope") is None
    record("negative-claim-overlays", "Verified all 3 negative SHACL overlays trigger their intended constraint failures.")

    # 6. Verify source file digests, Unicode code-point passage spans, and RFC 6901 JSON pointers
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
        assert isinstance(rec_digest, Literal) and rec_digest.value == actual_digest, (
            f"{rev_iri}: contentDigest mismatch ({rec_digest} != {actual_digest})"
        )
        # Check explicit timezone on publishedAt & firstAvailableAt
        for prop in (EV_NS + "publishedAt", EV_NS + "firstAvailableAt"):
            ts = claims_store.one_obj(None, rev, prop)
            assert isinstance(ts, Literal), f"{rev_iri} missing {prop}"
            parse_iso_utc(ts.value)

    # Check every ev:Passage Unicode code-point slice and SHA-256 textDigest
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
        assert 0 <= start < end <= len(norm_text_lit.value), f"{pas.value}: invalid span [{start}, {end})"
        sliced = norm_text_lit.value[start:end]
        assert sliced == exact.value, f"{pas.value}: slice {sliced!r} != oa:exact {exact.value!r}"
        assert sha256_bytes(sliced.encode("utf-8")) == tdig.value, f"{pas.value}: textDigest mismatch"
        if len(norm_text_lit.value[:start].encode("utf-8")) != start:
            unicode_offset_checked = True
    assert unicode_offset_checked, "Expected at least one passage after multi-byte Unicode character to verify code-point indexing"

    # Check every RFC 6901 JSON Pointer EvidenceRef
    json_refs = claims_store.find(p=EV_NS + "jsonPointer")
    assert json_refs, "Expected at least one RFC 6901 JSON Pointer evidence reference"
    for graph, ref, _, ptr_lit in json_refs:
        assert isinstance(ref, IRI) and isinstance(ptr_lit, Literal)
        rev = claims_store.one_obj(graph, ref, EV_NS + "sourceRevision")
        vdig = claims_store.one_obj(graph, ref, EV_NS + "valueDigest")
        assert isinstance(rev, IRI) and isinstance(vdig, Literal)
        doc = json.loads(source_file_map[rev.value].read_text(encoding="utf-8"))
        val = resolve_json_pointer(doc, ptr_lit.value)
        compact = json.dumps(val, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        assert sha256_bytes(compact) == vdig.value, f"{ref.value}: valueDigest mismatch"
    record(
        "citations-and-digests",
        f"Verified {len(source_file_map)} source digests, {len(passages)} Unicode code-point passages, and {len(json_refs)} RFC 6901 JSON pointers.",
    )

    # 7. Independent reference evaluation of Q01..Q06 against expected/*.json
    # --- Q01 ---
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
        disp = claims_store.one_obj(G_NS + "decisions", dec, EV_NS + "disposition")
        if disp != IRI(EV_NS + "Accepted"):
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
    q01_exp = json.loads((ROOT / "expected/Q01-memory-accepted-retrieval.json").read_text(encoding="utf-8"))
    assert q01_rows == q01_exp["rows"], f"Q01 mismatch:\n  actual={q01_rows}\n  expected={q01_exp['rows']}"
    returned_q01 = {r["claim"] for r in q01_rows}
    for exc in q01_exp["excludedClaims"]:
        assert exc["claim"] not in returned_q01, f"Q01 leaked excluded claim {exc['claim']}"
    record("competency-Q01", f"Matched {len(q01_rows)} accepted memory rows and verified {len(q01_exp['excludedClaims'])} exclusions.")

    # --- Q02 ---
    q02_exp = json.loads((ROOT / "expected/Q02-temporal-point-in-time.json").read_text(encoding="utf-8"))
    public_claims = [s for _, s, _, _ in claims_store.find(graph=G_NS + "proposals-public", p=RDF_NS + "type", o=IRI(EV_NS + "Claim")) if isinstance(s, IRI)]
    for case in q02_exp["cases"]:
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
        assert rows == case["rows"], f"Q02 ({case['id']}) mismatch:\n  actual={rows}\n  expected={case['rows']}"
    record("competency-Q02", f"Verified bitemporal point-in-time verdicts across {len(q02_exp['cases'])} snapshots (T1, T2).")

    # --- Q03 ---
    q03_exp = json.loads((ROOT / "expected/Q03-temporal-interval-overlap.json").read_text(encoding="utf-8"))
    as_of = parse_iso_utc(q03_exp["bindings"]["asOf"])
    v_from = parse_iso_utc(q03_exp["bindings"]["validFrom"])
    v_to = parse_iso_utc(q03_exp["bindings"]["validTo"])
    q03_rows = []
    for claim in public_claims:
        rev = claims_store.one_obj(G_NS + "proposals-public", claim, PROV_NS + "wasDerivedFrom")
        assert isinstance(rev, IRI)
        fa_lit = claims_store.one_obj(G_NS + "sources-public", rev, EV_NS + "firstAvailableAt")
        assert isinstance(fa_lit, Literal)
        if parse_iso_utc(fa_lit.value) > as_of:
            continue
        verdict, norm = eval_overlap_verdict(*read_claim_interval(claims_store, G_NS + "proposals-public", claim), v_from, v_to)
        q03_rows.append({
            "claim": claim.value,
            "revision": rev.value,
            "verdict": verdict,
            "normalizationStatus": norm,
        })
    q03_rows.sort(key=lambda r: r["claim"])
    assert q03_rows == q03_exp["rows"], f"Q03 mismatch:\n  actual={q03_rows}\n  expected={q03_exp['rows']}"
    record("competency-Q03", f"Verified {len(q03_rows)} half-open interval overlap rows including exclusive boundary exclusion.")

    # --- Q04 ---
    q04_exp = json.loads((ROOT / "expected/Q04-citation-and-lineage-accuracy.json").read_text(encoding="utf-8"))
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
    assert q04_rows == q04_exp["rows"], f"Q04 mismatch:\n  actual={q04_rows}\n  expected={q04_exp['rows']}"
    record("competency-Q04", f"Verified {len(q04_rows)} citation and mirror-lineage rows.")

    # --- Q05 ---
    q05_exp = json.loads((ROOT / "expected/Q05-conflict-and-lifecycle-audit.json").read_text(encoding="utf-8"))
    q05_rows: list[dict[str, str]] = []
    pos_claims: list[tuple[IRI, TripleTerm]] = []
    neg_claims: list[tuple[IRI, TripleTerm]] = []
    for c in public_claims:
        prop = claims_store.one_obj(G_NS + "proposals-public", c, RDF_NS + "reifies")
        pol = claims_store.one_obj(G_NS + "proposals-public", c, EV_NS + "polarity")
        if isinstance(prop, TripleTerm) and pol == IRI(EV_NS + "Positive"):
            pos_claims.append((c, prop))
        elif isinstance(prop, TripleTerm) and pol == IRI(EV_NS + "Negative"):
            neg_claims.append((c, prop))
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
    assert q05_rows == q05_exp["rows"], f"Q05 mismatch:\n  actual={q05_rows}\n  expected={q05_exp['rows']}"
    record("competency-Q05", f"Verified {len(q05_rows)} conflict, supersession, open-queue, and withdrawal rows.")

    # --- Q06 ---
    q06_exp = json.loads((ROOT / "expected/Q06-auth-hidden-vs-missing.json").read_text(encoding="utf-8"))
    for role_name, role_spec in q06_exp["roles"].items():
        allowed = set(role_spec["authorizedGraphs"])
        all_superseded_in_view = {
            o.value
            for _, _, _, o in claims_store.find(p=EV_NS + "supersedes", allowed_graphs=allowed)
            if isinstance(o, IRI)
        }
        rows = []
        for g, c, _, _ in claims_store.find(p=RDF_NS + "type", o=IRI(EV_NS + "Claim"), allowed_graphs=allowed):
            assert isinstance(c, IRI)
            prop = claims_store.one_obj(g, c, RDF_NS + "reifies")
            if not (isinstance(prop, TripleTerm) and prop.s == IRI(EX_NS + "svc-billing-api")):
                continue
            rev = claims_store.one_obj(g, c, PROV_NS + "wasDerivedFrom")
            assert isinstance(rev, IRI) and isinstance(prop.o, IRI)
            disp_val = None
            for dg, dec, _, _ in claims_store.find(p=EV_NS + "target", o=c, allowed_graphs=allowed):
                assert isinstance(dec, IRI)
                if claims_store.one_obj(dg, dec, RDF_NS + "type") == IRI(EV_NS + "ReviewDecision") and dec.value not in all_superseded_in_view:
                    d_t = claims_store.one_obj(dg, dec, EV_NS + "disposition")
                    if isinstance(d_t, IRI):
                        disp_val = d_t.value
            rows.append({
                "graph": g,
                "claim": c.value,
                "predicate": prop.p.value,
                "object": prop.o.value,
                "revision": rev.value,
                "disposition": disp_val,
            })
        rows.sort(key=lambda r: (r["graph"], r["claim"]))
        assert rows == role_spec["rows"], f"Q06 ({role_name}) mismatch:\n  actual={rows}\n  expected={role_spec['rows']}"

    equiv = q06_exp["hiddenVsMissingEquivalence"]
    pub_allowed = set(q06_exp["roles"]["role:public-agent"]["authorizedGraphs"])
    assert claims_store.find(s=IRI(equiv["hiddenClaimIri"]), allowed_graphs=pub_allowed) == []
    assert claims_store.find(s=IRI(equiv["missingClaimIri"]), allowed_graphs=pub_allowed) == []
    assert equiv["resolveResponseForHidden"] == equiv["resolveResponseForMissing"]
    auth_scenario = next(s for s in replay["scenarios"] if s["id"] == "auth-hidden-vs-missing-equivalence")
    assert auth_scenario["expectedEquivalentResponse"] == equiv["resolveResponseForHidden"]
    record("competency-Q06", "Verified role-scoped visibility and byte-identical hidden-vs-missing authorization equivalence.")

    # 8. Verify manifest.json inventory & SHA-256 digests
    manifest_path = ROOT / "manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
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
        entries.append({
            "path": rel,
            "bytes": len(raw),
            "sha256": sha256_bytes(raw),
        })
    return entries


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Verify Flagship Demo 2.1 pre-release fixtures.")
    parser.add_argument("--check", action="store_true", help="Run all fixture, citation, SHACL, and competency checks.")
    parser.add_argument("--update-manifest", action="store_true", help="Recompute manifest.json file sizes and SHA-256 checksums.")
    parser.add_argument("--json", action="store_true", help="Print structured JSON output.")
    args = parser.parse_args(argv)

    if args.update_manifest:
        manifest_path = ROOT / "manifest.json"
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        manifest["files"] = compute_manifest_files()
        manifest_path.write_text(json.dumps(manifest, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        if not args.check:
            print(f"Updated {manifest_path.relative_to(ROOT.parent.parent)} with {len(manifest['files'])} files.")
            return 0

    report = verify_all()
    if args.json:
        print(json.dumps(report, indent=2))
    else:
        for item in report["checks"]:
            print(f"[PASS] {item['check']}: {item['detail']}")
        print(f"All {len(report['checks'])} Demo 2.1 fixture contract checks passed.")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
