#!/usr/bin/env python3
"""Run Konclude for classification, consistency or realization and convert its outputs
into the canonical reference forms that el-oracle.py, dl-oracle.py and ours-compare.py read.

    konclude.py run --konclude BIN [--task classification|consistency|realization]
        [--threads N] [--repeat N] [--taxonomy FILE] [--realization FILE] [--output FILE]
        [--raw FILE] INPUT
    konclude.py convert [--task classification|realization] [--input ONTOLOGY] [--reduce]
        RAW OUT

`run` starts `BIN <task> -w N -v -i INPUT -o RAW` N times, one process each, and prints
one JSON line in the manner of ElkClassify's. wallMs is each process's wall time, from
the start of the process to its exit, and so covers the parse, reasoning and written
output. parseMs and totalMs are the parse time and total processing time that Konclude's
own log reports, and classifyMs / consistencyMs / realizeMs is their difference, the time
from the parsed ontology to the written result. peakRssKib is each process's peak resident
set. For classification, RAW defaults to TAXONOMY with suffix .konclude.owx and `run`
converts it into TAXONOMY. For consistency, RAW defaults to OUTPUT with suffix
.konclude.txt and holds `true` or `false`. For realization, RAW defaults to REALIZATION
with suffix .konclude.owx and `run` converts it into canonical functional-style
Declaration(NamedIndividual) and ClassAssertion lines (or SubClassOf(owl:Thing owl:Nothing)
plus Declaration(NamedIndividual) for an inconsistent ontology).

`convert` reads Konclude's class hierarchy, in OWL/XML or functional-style syntax, and
writes the form that scripts/el-oracle.py reads and ElkClassify writes:
EquivalentClasses for each node of several classes, with the unsatisfiable classes in
the node of owl:Nothing, Declaration(Class) for each class of a node of its own and
SubClassOf from each node's first class to the first class of each of its direct
superclass nodes. Konclude may write an equivalence as subclass axioms both ways,
SubClassOf(owl:Thing A) for a class equivalent to the top class, SubClassOf(A
owl:Nothing) for an unsatisfiable class and SubClassOf(owl:Thing owl:Nothing) alone for an
inconsistent ontology, so the classes are grouped by the cycles of the subclass graph. A
class without a named superclass gets owl:Thing as its direct superclass. An inconsistent
ontology gets one node of every class, owl:Thing and owl:Nothing, with the classes that
INPUT declares when it is given, as the classifier of sparkles-owl writes it. A class that
INPUT uses without declaring it is missing from that node, which changes the counts of
classes and unsatisfiable classes but not the oracle's comparison over common classes.
Relative IRIs in OWL/XML resolve against the document's xml:base. --reduce
removes edges that other edges imply, for an output that is not the direct hierarchy.
"""

import argparse
import json
import os
import re
import statistics
import subprocess
import sys
import time
import xml.etree.ElementTree as ET
from urllib.parse import urljoin

THING = "http://www.w3.org/2002/07/owl#Thing"
NOTHING = "http://www.w3.org/2002/07/owl#Nothing"
OWL_NS = "http://www.w3.org/2002/07/owl#"
RDF_NS = "http://www.w3.org/1999/02/22-rdf-syntax-ns#"
RDFS_NS = "http://www.w3.org/2000/01/rdf-schema#"
XSD_NS = "http://www.w3.org/2001/XMLSchema#"
DEFAULT_PREFIXES = {
    "owl": OWL_NS,
    "rdf": RDF_NS,
    "rdfs": RDFS_NS,
    "xsd": XSD_NS,
}
XML_BASE = "{http://www.w3.org/XML/1998/namespace}base"
TOKEN = re.compile(r"<([^>]*)>|([A-Za-z][\w.-]*)?:([\w.-]*)")


def expand(term, prefixes):
    m = TOKEN.fullmatch(term)
    if not m:
        return term
    if m.group(1) is not None:
        return m.group(1)
    p = m.group(2) or ""
    if p not in prefixes:
        raise ValueError(f"unresolved prefix {p!r} in {term!r}")
    return prefixes[p] + m.group(3)


def _join_owx_iri(base, raw):
    if not base:
        return raw
    joined = urljoin(base, raw)
    # Python <= 3.12 urljoin drops an explicit empty fragment ('#'), which is
    # significant in RDF/OWL namespace IRIs such as http://example.org/ore#.
    if raw.endswith("#") and not joined.endswith("#"):
        joined += "#"
    return joined


def _resolve_owx_iri(el, prefixes, el_bases, fallback_base):
    eff_base = el_bases.get(id(el), fallback_base)
    if "IRI" in el.attrib:
        return _join_owx_iri(eff_base, el.attrib["IRI"])
    if "abbreviatedIRI" in el.attrib:
        abbr = el.attrib["abbreviatedIRI"]
        if ":" not in abbr:
            raise ValueError(f"malformed OWL/XML abbreviatedIRI: {abbr!r}")
        p, _, n = abbr.partition(":")
        if p not in prefixes:
            raise ValueError(f"unresolved OWL/XML prefix {p!r} in {abbr!r}")
        return prefixes[p] + n
    return None


def _clear_owx_el(el, el_bases):
    for node in el.iter():
        el_bases.pop(id(node), None)
    el.clear()


def read_owx(path):
    """Declared classes, subclass pairs and equivalence groups of an OWL/XML file."""
    declared, subs, eqs = set(), [], []
    prefixes = dict(DEFAULT_PREFIXES)

    def local(tag):
        return tag.rsplit("}", 1)[-1]

    base_stack = [""]
    el_bases = {}

    def iri(el):
        return _resolve_owx_iri(el, prefixes, el_bases, base_stack[-1])

    def classes(el):
        out = []
        for c in el:
            if local(c.tag) != "Class":
                return None
            i = iri(c)
            if i is None:
                return None
            out.append(i)
        return out

    for event, el in ET.iterparse(path, events=("start", "end")):
        if event == "start":
            parent_base = base_stack[-1]
            raw_base = el.attrib.get(XML_BASE)
            eff_base = (
                _join_owx_iri(parent_base, raw_base)
                if raw_base is not None
                else parent_base
            )
            base_stack.append(eff_base)
            el_bases[id(el)] = eff_base
            continue
        tag = local(el.tag)
        if tag == "Prefix":
            raw_iri = el.attrib.get("IRI")
            if raw_iri is None:
                raise ValueError(f"OWL/XML Prefix element missing IRI attribute: {el.attrib!r}")
            eff_base = el_bases.get(id(el), base_stack[-1])
            prefixes[el.attrib.get("name", "")] = _join_owx_iri(eff_base, raw_iri)
            _clear_owx_el(el, el_bases)
        elif tag == "Declaration":
            for c in el:
                if local(c.tag) == "Class":
                    i = iri(c)
                    if i is not None:
                        declared.add(i)
            _clear_owx_el(el, el_bases)
        elif tag == "SubClassOf":
            cs = classes(el)
            if cs and len(cs) == 2:
                subs.append((cs[0], cs[1]))
            _clear_owx_el(el, el_bases)
        elif tag == "EquivalentClasses":
            cs = classes(el)
            if cs:
                eqs.append(cs)
            _clear_owx_el(el, el_bases)
        base_stack.pop()
    return declared, subs, eqs


def read_ofn(path):
    """Declared classes, subclass pairs and equivalence groups of a functional-style file."""
    declared, subs, eqs = set(), [], []
    prefixes = dict(DEFAULT_PREFIXES)
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            m = re.match(r"Prefix\(([\w.-]*):=<([^>]*)>\)", line)
            if m:
                prefixes[m.group(1)] = m.group(2)
                continue
            m = re.match(r"(Declaration\(Class|SubClassOf|EquivalentClasses)\((.*)\)$", line)
            if not m:
                continue
            body = m.group(2)
            if m.group(1) == "Declaration(Class":
                body = body[:-1] if body.endswith(")") else body
            if "(" in body:
                continue
            ts = [expand(t.group(0), prefixes) for t in TOKEN.finditer(body)]
            if m.group(1) == "Declaration(Class" and len(ts) == 1:
                declared.add(ts[0])
            elif m.group(1) == "SubClassOf" and len(ts) == 2:
                subs.append((ts[0], ts[1]))
            elif m.group(1) == "EquivalentClasses" and ts:
                eqs.append(ts)
    return declared, subs, eqs


def is_non_blank_file(path):
    """Return True iff `path` is a regular file containing at least one non-whitespace character."""
    if not path or not os.path.isfile(path):
        return False
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            for chunk in iter(lambda: f.read(65536), ""):
                if chunk.strip():
                    return True
    except OSError:
        return False
    return False


def read_hierarchy(path):
    if not is_non_blank_file(path):
        raise ValueError(f"Konclude raw hierarchy file is blank or missing: {path}")
    with open(path, "rb") as f:
        head = f.read(512).lstrip()
    return read_owx(path) if head.startswith(b"<") else read_ofn(path)


def declared_classes(path):
    """The classes an ontology file declares, by the reader of its syntax."""
    return read_hierarchy(path)[0]


def read_realization_owx(path):
    """Declared individuals, declared classes, ClassAssertion (class, individual) pairs,
    and whether SubClassOf(owl:Thing owl:Nothing) is present in an OWL/XML file."""
    declared_inds, declared_classes, assertions = set(), set(), set()
    sub_inconsistent = False
    prefixes = dict(DEFAULT_PREFIXES)
    base_stack = [""]
    el_bases = {}

    def local(tag):
        return tag.rsplit("}", 1)[-1]

    def iri(el):
        return _resolve_owx_iri(el, prefixes, el_bases, base_stack[-1])

    for event, el in ET.iterparse(path, events=("start", "end")):
        if event == "start":
            parent_base = base_stack[-1]
            raw_base = el.attrib.get(XML_BASE)
            eff_base = (
                _join_owx_iri(parent_base, raw_base)
                if raw_base is not None
                else parent_base
            )
            base_stack.append(eff_base)
            el_bases[id(el)] = eff_base
            continue
        tag = local(el.tag)
        if tag == "Prefix":
            raw_iri = el.attrib.get("IRI")
            if raw_iri is None:
                raise ValueError(f"OWL/XML Prefix element missing IRI attribute: {el.attrib!r}")
            eff_base = el_bases.get(id(el), base_stack[-1])
            prefixes[el.attrib.get("name", "")] = _join_owx_iri(eff_base, raw_iri)
            _clear_owx_el(el, el_bases)
        elif tag == "Declaration":
            for c in el:
                ct = local(c.tag)
                i = iri(c)
                if i is None:
                    continue
                if ct == "NamedIndividual":
                    declared_inds.add(i)
                elif ct == "Class":
                    declared_classes.add(i)
            _clear_owx_el(el, el_bases)
        elif tag == "ClassAssertion":
            children = [c for c in el if local(c.tag) != "Annotation"]
            if (
                len(children) == 2
                and local(children[0].tag) == "Class"
                and local(children[1].tag) == "NamedIndividual"
            ):
                cls = iri(children[0])
                ind = iri(children[1])
                if cls is not None and ind is not None:
                    assertions.add((cls, ind))
                    declared_inds.add(ind)
            _clear_owx_el(el, el_bases)
        elif tag == "SubClassOf":
            children = [c for c in el if local(c.tag) != "Annotation"]
            if (
                len(children) == 2
                and local(children[0].tag) == "Class"
                and local(children[1].tag) == "Class"
            ):
                if iri(children[0]) == THING and iri(children[1]) == NOTHING:
                    sub_inconsistent = True
            _clear_owx_el(el, el_bases)
        elif tag == "NamedIndividual":
            # Also catch NamedIndividual occurrences in other axioms when reading input files
            i = iri(el)
            if i is not None:
                declared_inds.add(i)
        base_stack.pop()
    return declared_inds, declared_classes, assertions, sub_inconsistent


def read_realization_ofn(path):
    """Declared individuals, declared classes, ClassAssertion (class, individual) pairs,
    and whether SubClassOf(owl:Thing owl:Nothing) is present in a functional-style file."""
    declared_inds, declared_classes, assertions = set(), set(), set()
    sub_inconsistent = False
    prefixes = dict(DEFAULT_PREFIXES)
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            m = re.match(r"Prefix\(([\w.-]*):=<([^>]*)>\)", line)
            if m:
                prefixes[m.group(1)] = m.group(2)
                continue
            m = re.match(r"Declaration\(NamedIndividual\((.*)\)\)$", line)
            if m and "(" not in m.group(1):
                ts = [expand(t.group(0), prefixes) for t in TOKEN.finditer(m.group(1))]
                if len(ts) == 1:
                    declared_inds.add(ts[0])
                continue
            m = re.match(r"Declaration\(Class\((.*)\)\)$", line)
            if m and "(" not in m.group(1):
                ts = [expand(t.group(0), prefixes) for t in TOKEN.finditer(m.group(1))]
                if len(ts) == 1:
                    declared_classes.add(ts[0])
                continue
            m = re.match(r"ClassAssertion\((.*)\)$", line)
            if m and "(" not in m.group(1):
                ts = [expand(t.group(0), prefixes) for t in TOKEN.finditer(m.group(1))]
                if len(ts) == 2 and not ts[1].startswith("_:"):
                    assertions.add((ts[0], ts[1]))
                    declared_inds.add(ts[1])
                continue
            m = re.match(r"SubClassOf\((.*)\)$", line)
            if m and "(" not in m.group(1):
                ts = [expand(t.group(0), prefixes) for t in TOKEN.finditer(m.group(1))]
                if len(ts) == 2 and ts[0] == THING and ts[1] == NOTHING:
                    sub_inconsistent = True
    return declared_inds, declared_classes, assertions, sub_inconsistent


def read_realization(path):
    if not is_non_blank_file(path):
        raise ValueError(f"Konclude raw realization file is blank or missing: {path}")
    with open(path, "rb") as f:
        head = f.read(512).lstrip()
    return read_realization_owx(path) if head.startswith(b"<") else read_realization_ofn(path)


def input_individuals(path):
    """Named individuals declared or referenced in an input ontology (OFN or OWX)."""
    with open(path, "rb") as f:
        head = f.read(512).lstrip()
    if head.startswith(b"<"):
        return read_realization_owx(path)[0]
    inds = set()
    prefixes = dict(DEFAULT_PREFIXES)
    with open(path, encoding="utf-8", errors="replace") as f:
        for line in f:
            line = line.strip()
            m = re.match(r"Prefix\(([\w.-]*):=<([^>]*)>\)", line)
            if m:
                prefixes[m.group(1)] = m.group(2)
                continue
            m = re.match(r"Declaration\(NamedIndividual\((.*)\)\)$", line)
            if m and "(" not in m.group(1):
                ts = [expand(t.group(0), prefixes) for t in TOKEN.finditer(m.group(1))]
                if len(ts) == 1 and not ts[0].startswith("_:"):
                    inds.add(ts[0])
                continue
            if line.startswith(("SameIndividual(", "DifferentIndividuals(")) and line.endswith(")"):
                body = line[line.index("(") + 1 : -1]
                if "(" not in body:
                    for t in TOKEN.finditer(body):
                        v = expand(t.group(0), prefixes)
                        if not v.startswith("_:"):
                            inds.add(v)
                continue
            if line.startswith(("ObjectPropertyAssertion(", "NegativeObjectPropertyAssertion(")) and line.endswith(")"):
                body = line[line.index("(") + 1 : -1]
                if "(" not in body:
                    ts = [expand(t.group(0), prefixes) for t in TOKEN.finditer(body)]
                    if len(ts) == 3:
                        for v in ts[1:]:
                            if not v.startswith("_:"):
                                inds.add(v)
                continue
            if line.startswith(("DataPropertyAssertion(", "NegativeDataPropertyAssertion(")) and line.endswith(")"):
                body = line[line.index("(") + 1 : -1]
                q = body.find('"')
                prefix_part = body[:q] if q >= 0 else body
                if "(" not in prefix_part:
                    ts = [expand(t.group(0), prefixes) for t in TOKEN.finditer(prefix_part)]
                    if len(ts) == 2 and not ts[1].startswith("_:"):
                        inds.add(ts[1])
                continue
            if line.startswith("ClassAssertion(") and line.endswith(")"):
                body = line[len("ClassAssertion(") : -1]
                # Individual is the final argument (after the class expression)
                last = body.rsplit(" ", 1)[-1]
                if last and "(" not in last and ")" not in last and not last.startswith("_:"):
                    m_tok = TOKEN.fullmatch(last)
                    if m_tok:
                        inds.add(expand(last, prefixes))
    return inds


def realization_lines(declared_inds, declared_classes, assertions, sub_inconsistent=False,
                      extra_inds=(), log_inconsistent=False):
    """(consistent, lines, individuals_count, assertions_count) in canonical reference form."""
    all_inds = set(declared_inds) | set(extra_inds) | {ind for _, ind in assertions}
    has_nothing_assertion = any(cls == NOTHING for cls, _ in assertions)
    has_non_nothing_assertion = any(cls != NOTHING for cls, _ in assertions)
    inconsistent = (
        log_inconsistent
        or sub_inconsistent
        or has_nothing_assertion
        or (NOTHING in declared_classes and not has_non_nothing_assertion)
    )
    if inconsistent:
        lines = [f"SubClassOf(<{THING}> <{NOTHING}>)"]
        for ind in sorted(all_inds):
            lines.append(f"Declaration(NamedIndividual(<{ind}>))")
        return False, sorted(set(lines)), len(all_inds), 0
    kept = {(cls, ind) for cls, ind in assertions if cls != NOTHING}
    for ind in all_inds:
        kept.add((THING, ind))
    lines = [f"Declaration(NamedIndividual(<{ind}>))" for ind in all_inds]
    for cls, ind in kept:
        lines.append(f"ClassAssertion(<{cls}> <{ind}>)")
    return True, sorted(set(lines)), len(all_inds), len(kept)


def convert_realization(raw, out=None, input_path=None, log_inconsistent=False):
    declared_inds, declared_classes, assertions, sub_inconsistent = read_realization(raw)
    extra = input_individuals(input_path) if input_path else ()
    consistent, lines, ind_count, assertion_count = realization_lines(
        declared_inds,
        declared_classes,
        assertions,
        sub_inconsistent=sub_inconsistent,
        extra_inds=extra,
        log_inconsistent=log_inconsistent,
    )
    if out is not None:
        with open(out, "w", encoding="utf-8") as f:
            for line in lines:
                f.write(line + "\n")
    return consistent, ind_count, assertion_count


TERMINAL_LOAD_ERRORS = (
    re.compile(r"All parsers failed\b", re.IGNORECASE),
    re.compile(r"File ['\"].*?['\"] not found", re.IGNORECASE),
    re.compile(r"(?:Could not|Cannot|Failed to) (?:open|load)\b", re.IGNORECASE),
)


def check_konclude_log(log_text):
    """Verify Konclude loaded and processed the input without a terminal parser/load failure.

    Konclude tries multiple format parsers in sequence, so an individual parser error
    followed by a successful fallback (`Ontology parsed in ... ms.` without `All parsers
    failed`) is accepted. Terminal failures (`All parsers failed`, missing file, or absence
    of `Ontology parsed in ... ms.` / `Total processing time: ... ms.`) raise ValueError.
    """
    for pat in TERMINAL_LOAD_ERRORS:
        m = pat.search(log_text)
        if m:
            raise ValueError(f"Konclude terminal load failure: {m.group(0)}")
    if log_ms(log_text, r"[Oo]ntology parsed in (\d+(?:\.\d+)?) ms") is None:
        raise ValueError("Konclude log missing 'Ontology parsed in ... ms' confirmation")
    if log_ms(log_text, r"Total processing time: (\d+(?:\.\d+)?) ms") is None:
        raise ValueError("Konclude log missing 'Total processing time: ... ms' confirmation")


def parse_consistency(raw_path=None, log_text=""):
    """Parse Konclude's consistency verdict from its output file and/or verbose log."""
    if raw_path and os.path.exists(raw_path):
        with open(raw_path, encoding="utf-8", errors="replace") as f:
            body = f.read().strip().lower()
        if body:
            if body in ("true", "consistent"):
                return True
            if body in ("false", "inconsistent"):
                return False
            raise ValueError(f"unrecognized Konclude consistency verdict: {body!r}")
    if re.search(r"\bis inconsistent\.", log_text):
        return False
    if re.search(r"\bis consistent\.", log_text):
        return True
    raise ValueError("could not determine consistency verdict from Konclude output")


def sccs(graph):
    """The strongly connected components of a graph of adjacency sets, iteratively."""
    index, low, on, stack, out = {}, {}, set(), [], []
    counter = 0
    for root in graph:
        if root in index:
            continue
        work = [(root, iter(graph[root]))]
        index[root] = low[root] = counter
        counter += 1
        stack.append(root)
        on.add(root)
        while work:
            v, it = work[-1]
            advanced = False
            for w in it:
                if w not in index:
                    index[w] = low[w] = counter
                    counter += 1
                    stack.append(w)
                    on.add(w)
                    work.append((w, iter(graph[w])))
                    advanced = True
                    break
                if w in on:
                    low[v] = min(low[v], index[w])
            if advanced:
                continue
            work.pop()
            if work:
                low[work[-1][0]] = min(low[work[-1][0]], low[v])
            if low[v] == index[v]:
                comp = []
                while True:
                    w = stack.pop()
                    on.discard(w)
                    comp.append(w)
                    if w == v:
                        break
                out.append(comp)
    return out


def taxonomy(declared, subs, eqs, reduce=False, extra_classes=()):
    """(consistent, lines) of the taxonomy in el-oracle's reference form."""
    graph = {THING: set(), NOTHING: set()}

    def node(c):
        graph.setdefault(c, set())

    for c in declared:
        node(c)
    for a, b in subs:
        node(a)
        node(b)
        graph[a].add(b)
    for e in eqs:
        for c in e:
            node(c)
        for x, y in zip(e, e[1:] + e[:1]):
            graph[x].add(y)
    # Every class is a subclass of owl:Thing and a superclass of owl:Nothing, so a class
    # that owl:Thing reaches joins its node, and so does one that reaches owl:Nothing.
    # The edges into owl:Thing give a class without another superclass its direct one.
    for c in graph:
        if c != THING:
            graph[c].add(THING)
        if c != NOTHING:
            graph[NOTHING].add(c)
    comps = sccs(graph)
    of = {}
    for i, comp in enumerate(comps):
        for c in comp:
            of[c] = i
    if of[THING] == of[NOTHING]:
        every = set(graph) | set(extra_classes) | {THING, NOTHING}
        return False, [equivalent(sorted(every))]
    parents = {}
    for v, ws in graph.items():
        for w in ws:
            a, b = of[v], of[w]
            if a != b:
                parents.setdefault(a, set()).add(b)
    first = [min(comp) for comp in comps]
    bottom, top = of[NOTHING], of[THING]
    # owl:Nothing's node takes no edges, and its implicit ones would make --reduce quadratic.
    parents.pop(bottom, None)
    if reduce:
        parents = reduced(parents)
    lines = []
    for i, comp in enumerate(comps):
        members = sorted(comp)
        lines.append(equivalent(members) if len(members) > 1 else f"Declaration(Class(<{members[0]}>))")
        if i in (bottom, top):
            continue
        ps = parents.get(i, set()) - {bottom}
        if len(ps) > 1:
            ps.discard(top)
        if not ps:
            ps = {top}
        for p in ps:
            lines.append(f"SubClassOf(<{first[i]}> <{first[p]}>)")
    return True, sorted(set(lines))


def reduced(parents):
    """The parents of each node without those that another parent's ancestors hold."""
    memo = {}

    def ancestors(n):
        if n in memo:
            return memo[n]
        out, stack = set(), list(parents.get(n, ()))
        while stack:
            x = stack.pop()
            if x not in out:
                out.add(x)
                stack.extend(parents.get(x, ()))
        memo[n] = out
        return out

    return {
        n: {p for p in ps if not any(p in ancestors(q) for q in ps if q != p)}
        for n, ps in parents.items()
    }


def equivalent(members):
    return "EquivalentClasses(" + " ".join(f"<{m}>" for m in members) + ")"


def convert(raw, out, input_path=None, reduce=False):
    declared, subs, eqs = read_hierarchy(raw)
    extra = declared_classes(input_path) if input_path else ()
    consistent, lines = taxonomy(declared, subs, eqs, reduce=reduce, extra_classes=extra)
    with open(out, "w", encoding="utf-8") as f:
        for line in lines:
            f.write(line + "\n")
    unsat = 0
    classes = set()
    for line in lines:
        names = re.findall(r"<([^>]*)>", line)
        if line.startswith(("EquivalentClasses", "Declaration")):
            classes.update(names)
            if line.startswith("EquivalentClasses") and NOTHING in names:
                unsat = len(names) - 1
    classes -= {THING, NOTHING}
    if not consistent:
        unsat = len(classes) + 1
    return consistent, len(classes), unsat


def log_ms(text, pattern):
    m = re.findall(pattern, text)
    return float(m[-1]) if m else None


def _remove_if_exists(path):
    if not path:
        return
    try:
        os.unlink(path)
    except FileNotFoundError:
        pass


def run(args):
    task = args.task
    if task == "classification":
        out_path = args.taxonomy or args.output
        raw = args.raw or ((out_path or "konclude") + ".konclude.owx")
    elif task == "realization":
        out_path = args.realization or args.output
        raw = args.raw or ((out_path or "konclude") + ".konclude.owx")
    else:
        out_path = args.output
        raw = args.raw or ((out_path or "konclude") + ".konclude.txt")
    _remove_if_exists(out_path)
    wall, parse, total, rss = [], [], [], []
    last_log = ""
    for _ in range(args.repeat):
        _remove_if_exists(raw)
        cmd = [args.konclude, task, "-w", str(args.threads), "-v", "-i", args.input, "-o", raw]
        t0 = time.monotonic()
        p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        log = p.stdout.read().decode("utf-8", "replace")
        _, status, usage = os.wait4(p.pid, 0)
        wall.append((time.monotonic() - t0) * 1000)
        p.returncode = os.waitstatus_to_exitcode(status)
        sys.stderr.write(log)
        if p.returncode != 0:
            _remove_if_exists(raw)
            print(f"Konclude exited with status {p.returncode}", file=sys.stderr)
            sys.exit(p.returncode if p.returncode > 0 else 1)
        try:
            check_konclude_log(log)
        except ValueError as exc:
            _remove_if_exists(raw)
            print(f"Konclude failed to load ontology: {exc}", file=sys.stderr)
            sys.exit(1)
        if not is_non_blank_file(raw):
            _remove_if_exists(raw)
            print(f"Konclude did not write a fresh non-blank raw output file: {raw}", file=sys.stderr)
            sys.exit(1)
        last_log = log
        rss.append(usage.ru_maxrss)
        parse.append(log_ms(log, r"[Oo]ntology parsed in (\d+(?:\.\d+)?) ms"))
        total.append(log_ms(log, r"Total processing time: (\d+(?:\.\d+)?) ms"))
    reason = [t - p if t is not None and p is not None else None for t, p in zip(total, parse)]

    def med(xs):
        xs = [x for x in xs if x is not None]
        return round(statistics.median(xs), 1) if xs else None

    if task == "classification":
        try:
            consistent, classes, unsat = convert(raw, out_path, args.input) if out_path else (None, None, None)
        except (OSError, ValueError, ET.ParseError) as exc:
            print(f"Konclude classification output invalid: {exc}", file=sys.stderr)
            sys.exit(1)
        print(
            json.dumps(
                {
                    "input": args.input,
                    "reasoner": args.label,
                    "threads": args.threads,
                    "classes": classes,
                    "consistent": consistent,
                    "unsatisfiable": unsat,
                    "wallMs": [round(x, 1) for x in wall],
                    "parseMs": parse,
                    "totalMs": total,
                    "classifyMs": reason,
                    "medianWallMs": med(wall),
                    "medianParseMs": med(parse),
                    "medianClassifyMs": med(reason),
                    "peakRssKib": rss,
                    "raw": raw,
                }
            )
        )
    elif task == "consistency":
        try:
            consistent = parse_consistency(raw, last_log)
        except (OSError, ValueError) as exc:
            print(f"Konclude consistency output invalid: {exc}", file=sys.stderr)
            sys.exit(1)
        if out_path:
            with open(out_path, "w", encoding="utf-8") as f:
                f.write("consistent\n" if consistent else "inconsistent\n")
        print(
            json.dumps(
                {
                    "task": "consistency",
                    "input": args.input,
                    "reasoner": args.label,
                    "threads": args.threads,
                    "consistent": consistent,
                    "wallMs": [round(x, 1) for x in wall],
                    "parseMs": parse,
                    "totalMs": total,
                    "consistencyMs": reason,
                    "medianWallMs": med(wall),
                    "medianParseMs": med(parse),
                    "medianConsistencyMs": med(reason),
                    "peakRssKib": rss,
                    "raw": raw,
                }
            )
        )
    else:
        log_inc = bool(re.search(r"\bis inconsistent\.", last_log))
        try:
            if out_path:
                consistent, ind_count, assertion_count = convert_realization(
                    raw, out_path, args.input, log_inconsistent=log_inc
                )
            else:
                consistent, ind_count, assertion_count = (not log_inc, None, None)
        except (OSError, ValueError, ET.ParseError) as exc:
            print(f"Konclude realization output invalid: {exc}", file=sys.stderr)
            sys.exit(1)
        print(
            json.dumps(
                {
                    "task": "realization",
                    "input": args.input,
                    "reasoner": args.label,
                    "threads": args.threads,
                    "consistent": consistent,
                    "individuals": ind_count,
                    "classAssertions": assertion_count,
                    "wallMs": [round(x, 1) for x in wall],
                    "parseMs": parse,
                    "totalMs": total,
                    "realizeMs": reason,
                    "medianWallMs": med(wall),
                    "medianParseMs": med(parse),
                    "medianRealizeMs": med(reason),
                    "peakRssKib": rss,
                    "raw": raw,
                }
            )
        )


def build_parser():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run")
    r.add_argument("--konclude", required=True)
    r.add_argument("--task", choices=("classification", "consistency", "realization"), default="classification")
    r.add_argument("--label", default="Konclude")
    r.add_argument("--threads", type=int, default=os.cpu_count() or 1)
    r.add_argument("--repeat", type=int, default=1)
    r.add_argument("--taxonomy")
    r.add_argument("--realization")
    r.add_argument("--output")
    r.add_argument("--raw")
    r.add_argument("input")
    c = sub.add_parser("convert")
    c.add_argument("--task", choices=("classification", "realization"), default="classification")
    c.add_argument("--input")
    c.add_argument("--reduce", action="store_true")
    c.add_argument("raw")
    c.add_argument("taxonomy")
    return ap


def main(argv=None):
    ap = build_parser()
    args = ap.parse_args(argv)
    if args.cmd == "run":
        if args.threads < 1 or args.repeat < 1:
            ap.error("--threads and --repeat take a positive integer")
        run(args)
    elif args.task == "realization":
        consistent, ind_count, assertion_count = convert_realization(args.raw, args.taxonomy, args.input)
        print(json.dumps({"consistent": consistent, "individuals": ind_count, "classAssertions": assertion_count}))
    else:
        consistent, classes, unsat = convert(args.raw, args.taxonomy, args.input, args.reduce)
        print(json.dumps({"consistent": consistent, "classes": classes, "unsatisfiable": unsat}))


if __name__ == "__main__":
    main()
