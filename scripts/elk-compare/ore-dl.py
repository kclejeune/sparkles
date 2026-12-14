#!/usr/bin/env python3
"""The ORE 2015 DL sample of roadmap items 603 and 792: what each ontology needs of a DL
reasoner, its stratum, and a development, a held-out and a final set across the
classification, consistency and realization (instantiation) tasks.

The sample is the union of the `dl` and `pure_dl` tracks of `ore2015_sample.zip`
(ORE 2015 Reasoner Competition Corpus, Zenodo record 18578) for the chosen task
(591 classification, 587 consistency and 534 realization/instantiation functional-style
files). `scan` reads each file from the zip without extracting it and writes one JSON
line per ontology with its axiom counts, the constructors it uses, the number of non-Horn
axioms, a fingerprint of its logical axioms and the stratum that follows. `select` deals
the ontologies of each stratum and size band to the three sets in turn, in the order of a
hash of the file name, so the split is the same on every host and shared ontologies stay
in the same split across tasks, and keeps the copies of one ontology that the corpus holds
under several names, which have the same fingerprint, in one set. `extract` writes the
files of a list to a directory, for the reasoners. By default, `extract` deterministically
percent-encodes RFC 3987-invalid IRI characters (`[`, `]`, and U+FFFD) inside `<...>` IRI
tokens (leaving quoted string literals and syntax untouched) so upstream ORE 2015 files
with malformed IRIs are repaired identically for every reasoner, and records original and
repaired SHA-256 digests plus replacement counts in `DIR/iri-repairs.json`. Pass
`--no-repair-iris` for raw archive bytes.

    ore-dl.py scan ZIP OUT.jsonl [--task classification|consistency|realization] [--jobs N]
    ore-dl.py select SCAN.jsonl OUT.tsv [--inventory SHARED.jsonl ...]
    ore-dl.py extract ZIP LIST DIR [--no-repair-iris]

An axiom is Horn when the clause it stands for has at most one disjunct, which the
polarity counts of Krötzsch, Rudolph and Hitzler (*Complexities of Horn Description
Logics*, ACM TOCL 2013) give: a disjunction or an enumeration of several individuals in
a positive position, a complement or a universal restriction in a negative position, a
maximum cardinality above one in a positive position and a minimum above one in a
negative position each add one. The data ranges count the same way, but a finite
datatype's implicit disjunction is not counted. The scan reads a file line by line, as
the OWL API writes one axiom per line. It counts the continuation lines of multi-line
literals it skips, and an axiom it cannot read leaves the file without a stratum.
"""

import argparse
import csv
import hashlib
import io
import json
import os
import re
import sys
import zipfile
from collections import Counter
from concurrent.futures import ProcessPoolExecutor

TRACKS = ("dl", "pure_dl", "el")
TASK_DIRS = {
    "classification": "classification",
    "consistency": "consistency",
    "realization": "instantiation",
    "instantiation": "instantiation",
}
CANONICAL_TASK = {
    "classification": "classification",
    "consistency": "consistency",
    "realization": "realization",
    "instantiation": "realization",
}
# a constructor's name is written against its parenthesis, which tells it from an
# argument followed by a list, as the class of a key is
TOKEN = re.compile(
    r'[A-Za-z][\w]*\(|\(|\)|<[^>]*>|"(?:[^"\\]|\\.)*"(?:\^\^(?:<[^>]*>|[^\s()]+)|@[A-Za-z0-9-]+)?|[^\s()]+'
)
# axioms that carry no logical content or only assertions of named facts
SKIP = (
    "Declaration(",
    "AnnotationAssertion(",
    "SubAnnotationPropertyOf(",
    "AnnotationPropertyDomain(",
    "AnnotationPropertyRange(",
    "Prefix(",
    "Ontology(",
    "Import(",
)
FACTS = (
    "ObjectPropertyAssertion(",
    "DataPropertyAssertion(",
    "NegativeObjectPropertyAssertion(",
    "NegativeDataPropertyAssertion(",
    "SameIndividual(",
    "DifferentIndividuals(",
)
THING = {"owl:Thing", "<http://www.w3.org/2002/07/owl#Thing>"}
NOTHING = {"owl:Nothing", "<http://www.w3.org/2002/07/owl#Nothing>"}
# the datatypes of OWL 2 EL (Profiles §2.2.1)
EL_TYPES = {
    "rdf:PlainLiteral", "rdf:XMLLiteral", "rdfs:Literal", "owl:real", "owl:rational",
    "xsd:decimal", "xsd:integer", "xsd:nonNegativeInteger", "xsd:string",
    "xsd:normalizedString", "xsd:token", "xsd:Name", "xsd:NCName", "xsd:NMTOKEN",
    "xsd:hexBinary", "xsd:base64Binary", "xsd:anyURI", "xsd:dateTime", "xsd:dateTimeStamp",
}
NS = {
    "http://www.w3.org/2001/XMLSchema#": "xsd:",
    "http://www.w3.org/1999/02/22-rdf-syntax-ns#": "rdf:",
    "http://www.w3.org/2000/01/rdf-schema#": "rdfs:",
    "http://www.w3.org/2002/07/owl#": "owl:",
}


def short(t):
    if t.startswith("<"):
        for ns, p in NS.items():
            if t.startswith("<" + ns):
                return p + t[len(ns) + 1:-1]
    return t


def parse(line):
    """The tree of one axiom: a list whose head is the constructor's name."""
    toks = TOKEN.findall(line)
    at = 0

    def node():
        nonlocal at
        t = toks[at]
        at += 1
        if t == "(":
            # a list without a head, such as the properties of a key
            out = [""]
            while toks[at] != ")":
                out.append(node())
            at += 1
            return out
        if t.endswith("("):
            out = [t[:-1]]
            while toks[at] != ")":
                out.append(node())
            at += 1
            return out
        return t

    tree = node()
    if at != len(toks) or not isinstance(tree, list):
        raise ValueError("incomplete")
    return strip(tree)


def strip(node):
    """Drops the annotations of an axiom and of its parts."""
    if not isinstance(node, list):
        return node
    return [strip(x) for x in node if not (isinstance(x, list) and x and x[0] == "Annotation")]


class Unknown(ValueError):
    """A constructor or axiom the scan does not know, which it does not guess at."""


THING_ALL = THING | NOTHING
TOP_ROLE = ("owl:topObjectProperty", "<http://www.w3.org/2002/07/owl#topObjectProperty>")


def cap(n):
    return min(n, 2)


def at_most_pos(k, n):
    """The positive count of at most k fillers whose negative count is n: at most k is the
    negation of at least k+1, whose filler keeps its position, so zero is a universal
    restriction on the filler's complement, one adds an equality and more add several."""
    return n if k == 0 else (cap(1 + n) if k == 1 else 2)


def pairs(ns):
    """The most that two of the counts add up to, from the two largest, which is the
    largest clause of a set of pairwise disjointness conditions."""
    a = b = 0
    for n in ns:
        if n > a:
            a, b = n, a
        elif n > b:
            b = n
    return a + b


def cross(ps):
    """The largest clause of an equivalence: the negative count of one operand and the
    positive count of another."""
    best = [(-1, None), (-1, None)]
    for i, (p, _) in enumerate(ps):
        if p > best[0][0]:
            best = [(p, i), best[0]]
        elif p > best[1][0]:
            best[1] = (p, i)
    return max(n + (best[0][0] if best[0][1] != i else best[1][0]) for i, (_, n) in enumerate(ps))


def anonymous(tree):
    """Whether an axiom names an anonymous individual, which OWL 2 EL does not allow."""
    if isinstance(tree, list):
        return any(anonymous(x) for x in tree)
    return tree.startswith("_:")


# a literal's datatype, after the closing quote of its text
TYPED = re.compile(r'^"(?:[^"\\]|\\.)*"\^\^(.+)$')


def literal(t, out):
    """Records the datatype of a literal outside OWL 2 EL."""
    m = TYPED.match(t)
    if m and short(m.group(1)) not in EL_TYPES:
        out["f"].add("datatype_outside_el")


class Scan:
    """What one ontology's axioms use, and which of them are Horn.

    `pl` gives the polarity counts of Krötzsch, Rudolph and Hitzler: the number of
    disjuncts an expression adds to its axiom as a clause in a positive position and in a
    negative one, capped at 2. An axiom is Horn when its clause has at most one."""

    def __init__(self):
        self.f = Counter()  # feature counts
        self.nonhorn = 0
        self.nonel = 0
        self.nonel_classes = set()
        self.classes = set()

    def pl(self, e, out):
        """(positive, negative) counts of a class expression, with its features."""
        if not isinstance(e, list):
            if e in THING_ALL:
                return 0, 0
            self.classes.add(e)
            out["classes"].add(e)
            return 1, 0
        op, args = e[0], e[1:]
        if op == "ObjectIntersectionOf":
            ps = [self.pl(a, out) for a in args]
            return max(p for p, _ in ps), cap(sum(n for _, n in ps))
        if op == "ObjectUnionOf":
            out["f"].add("union")
            ps = [self.pl(a, out) for a in args]
            return cap(sum(p for p, _ in ps)), max(n for _, n in ps)
        if op == "ObjectComplementOf":
            out["f"].add("complement")
            p, n = self.pl(args[0], out)
            return n, p
        if op == "ObjectOneOf":
            out["f"].add("nominal")
            if len(args) > 1:
                out["f"].add("oneof_many")
            return cap(len(args)), 0
        if op == "ObjectSomeValuesFrom":
            self.role(args[0], out)
            p, n = self.pl(args[1], out)
            return max(1, p), n
        if op == "ObjectAllValuesFrom":
            self.role(args[0], out)
            out["f"].add("forall")
            p, n = self.pl(args[1], out)
            return p, max(1, n)
        if op == "ObjectHasValue":
            self.role(args[0], out)
            out["f"].add("hasvalue")
            return 1, 0
        if op == "ObjectHasSelf":
            self.role(args[0], out)
            out["f"].add("self")
            return 1, 0
        if op in ("ObjectMinCardinality", "ObjectMaxCardinality", "ObjectExactCardinality"):
            k = int(args[0])
            self.role(args[1], out)
            filler = args[2] if len(args) > 2 else "owl:Thing"
            out["f"].add("number" if isinstance(filler, str) and filler in THING else "qualified")
            p, n = self.pl(filler, out)
            return self.count(op, k, p, n, out, "")
        if op in ("DataSomeValuesFrom", "DataAllValuesFrom", "DataHasValue",
                  "DataMinCardinality", "DataMaxCardinality", "DataExactCardinality"):
            out["f"].add("data")
            if op == "DataHasValue":
                literal(args[1], out)
                return 1, 0
            card = op.startswith(("DataMin", "DataMax", "DataExact"))
            rest = args[2:] if card else args[1:]
            p, n = self.data(rest[-1], out) if rest else (1, 0)
            if op == "DataSomeValuesFrom":
                return max(1, p), n
            if op == "DataAllValuesFrom":
                out["f"].add("data_forall")
                return p, max(1, n)
            return self.count(op, int(args[0]), p, n, out, "data_")
        raise Unknown(op)

    def count(self, op, k, p, n, out, prefix):
        """The counts of a number restriction with at least or at most k fillers whose
        counts are p and n."""
        lo = op.endswith(("MinCardinality", "ExactCardinality"))
        hi = op.endswith(("MaxCardinality", "ExactCardinality"))
        pos, neg = 0, 0
        if lo:
            if prefix or k > 1:
                out["f"].add(prefix + ("card" if prefix else "min_many"))
            pos = max(pos, max(1, p) if k > 0 else 0)
            # at least k in a negative position is at most k-1 in a positive one
            neg += at_most_pos(k - 1, n) if k > 0 else 0
        if hi:
            out["f"].add(prefix + ("card" if prefix else "max"))
            pos = max(pos, at_most_pos(k, n))
            neg += max(1, p)
        return pos, cap(neg)

    def data(self, e, out):
        """(positive, negative) counts of a data range."""
        if not isinstance(e, list):
            if e.startswith('"'):
                literal(e, out)
                return 1, 0
            if short(e) not in EL_TYPES:
                out["f"].add("datatype_outside_el")
            return 1, 0
        op, args = e[0], e[1:]
        if op == "DataUnionOf":
            out["f"].add("data_union")
            ps = [self.data(a, out) for a in args]
            return cap(sum(p for p, _ in ps)), max(n for _, n in ps)
        if op == "DataIntersectionOf":
            ps = [self.data(a, out) for a in args]
            return max(p for p, _ in ps), cap(sum(n for _, n in ps))
        if op == "DataComplementOf":
            out["f"].add("data_complement")
            p, n = self.data(args[0], out)
            return n, p
        if op == "DataOneOf":
            for a in args:
                literal(a, out)
            if len(args) > 1:
                out["f"].add("data_oneof_many")
            return cap(len(args)), 0
        if op == "DatatypeRestriction":
            out["f"].add("facets")
            self.data(args[0], out)
            for a in args[1:]:
                if isinstance(a, str) and a.startswith('"'):
                    literal(a, out)
            return 1, 0
        raise Unknown(op)

    def role(self, r, out):
        if isinstance(r, list) and r and r[0] == "ObjectInverseOf":
            out["f"].add("inverse")
        elif isinstance(r, list):
            raise Unknown(str(r[0]))
        elif r in TOP_ROLE:
            out["f"].add("top_role")

    def fact(self, ax):
        """The features of an assertion between individuals, which is Horn."""
        f = set()
        if "ObjectInverseOf" in repr(ax):
            f.add("inverse")
        if anonymous(ax[1:]):
            f.add("anonymous")
        if ax[0] in ("DataPropertyAssertion", "NegativeDataPropertyAssertion"):
            literal(ax[-1], {"f": f})
        for x in f:
            self.f[x] += 1
        if f & NON_EL:
            self.nonel += 1

    def axiom(self, ax):
        out = {"f": set(), "classes": set()}
        op, args = ax[0], ax[1:]
        # each clause the axiom stands for, as the counts it adds
        clauses = []
        if op == "SubClassOf":
            _, n = self.pl(args[0], out)
            p, _ = self.pl(args[1], out)
            clauses.append(n + p)
        elif op in ("EquivalentClasses", "DisjointUnion"):
            parts = [self.pl(a, out) for a in args]
            if op == "DisjointUnion":
                out["f"].add("disjoint_union")
                out["f"].add("union")
                rest = parts[1:]
                union = (cap(sum(p for p, _ in rest)), max(n for _, n in rest))
                parts = [parts[0], union]
                clauses.append(pairs(n for _, n in rest))
            clauses.append(cross(parts))
        elif op == "DisjointClasses":
            out["f"].add("disjoint")
            parts = [self.pl(a, out) for a in args]
            clauses.append(pairs(n for _, n in parts))
        elif op == "ClassAssertion":
            out["f"].add("abox")
            clauses.append(self.pl(args[0], out)[0])
        elif op in ("ObjectPropertyDomain", "ObjectPropertyRange"):
            self.role(args[0], out)
            clauses.append(self.pl(args[1], out)[0])
        elif op == "DataPropertyDomain":
            clauses.append(self.pl(args[1], out)[0])
        elif op == "DataPropertyRange":
            out["f"].add("data")
            clauses.append(self.data(args[1], out)[0])
        elif op == "DatatypeDefinition":
            out["f"].add("data")
            p, n = self.data(args[1], out)
            clauses += [p, n + 1]
        elif op == "InverseObjectProperties":
            out["f"].add("inverse")
        elif op == "SymmetricObjectProperty":
            out["f"].add("inverse")
            out["f"].add("symmetric")
        elif op == "FunctionalObjectProperty":
            out["f"].add("functional")
            self.role(args[0], out)
        elif op == "InverseFunctionalObjectProperty":
            out["f"].add("functional")
            out["f"].add("inverse")
        elif op in ("AsymmetricObjectProperty", "IrreflexiveObjectProperty",
                    "DisjointObjectProperties"):
            out["f"].add("role_disjoint")
            for a in args:
                self.role(a, out)
        elif op == "TransitiveObjectProperty":
            out["f"].add("transitive")
            self.role(args[0], out)
        elif op == "ReflexiveObjectProperty":
            out["f"].add("reflexive")
            self.role(args[0], out)
        elif op in ("SubObjectPropertyOf", "EquivalentObjectProperties"):
            for a in args:
                if isinstance(a, list) and a[0] == "ObjectPropertyChain":
                    out["f"].add("chain")
                    for b in a[1:]:
                        self.role(b, out)
                else:
                    self.role(a, out)
            out["f"].add("role_hierarchy")
        elif op in ("FunctionalDataProperty", "SubDataPropertyOf", "EquivalentDataProperties"):
            out["f"].add("data")
        elif op == "DisjointDataProperties":
            out["f"].add("data")
            out["f"].add("role_disjoint")
        elif op == "HasKey":
            out["f"].add("key")
            # C(x) and C(y) with the key's values shared give x = y
            clauses.append(1 + 2 * self.pl(args[0], out)[1])
            if len(args) > 1 and isinstance(args[1], list):
                for r in args[1][1:]:
                    self.role(r, out)
        elif op == "DLSafeRule":
            out["f"].add("rule")
        else:
            raise Unknown(op)
        if anonymous(ax):
            out["f"].add("anonymous")
        for x in out["f"]:
            self.f[x] += 1
        if any(c > 1 for c in clauses):
            self.nonhorn += 1
        if out["f"] & NON_EL:
            self.nonel += 1
            self.nonel_classes |= out["classes"]


# the features that put an axiom outside OWL 2 EL
NON_EL = {
    "union", "complement", "oneof_many", "forall", "qualified", "number", "max",
    "min_many", "inverse", "symmetric", "functional", "role_disjoint", "disjoint_union",
    "data_forall", "data_card", "data_union", "data_complement", "data_oneof_many",
    "facets", "datatype_outside_el", "rule", "anonymous",
}
# the heads of the axioms of functional-style syntax, for telling an axiom the scan
# cannot read from the continuation line of a multi-line literal
AXIOMS = (
    "SubClassOf(", "EquivalentClasses(", "DisjointClasses(", "DisjointUnion(",
    "ClassAssertion(", "ObjectPropertyDomain(", "ObjectPropertyRange(",
    "DataPropertyDomain(", "DataPropertyRange(", "DatatypeDefinition(",
    "InverseObjectProperties(", "SymmetricObjectProperty(", "FunctionalObjectProperty(",
    "InverseFunctionalObjectProperty(", "AsymmetricObjectProperty(",
    "IrreflexiveObjectProperty(", "DisjointObjectProperties(", "TransitiveObjectProperty(",
    "ReflexiveObjectProperty(", "SubObjectPropertyOf(", "EquivalentObjectProperties(",
    "FunctionalDataProperty(", "SubDataPropertyOf(", "EquivalentDataProperties(",
    "DisjointDataProperties(", "HasKey(", "DLSafeRule(",
)


def stratum(f, nonhorn, unparsed):
    """The calculus an ontology needs, from the cheapest: OWL 2 EL, Horn, and then the
    non-Horn strata by the constructors whose interaction with case analysis needs rules
    of its own: inverses (I), counting (Q, with functionality) and nominals (O). An
    ontology with an axiom the scan could not read gets no stratum."""
    if unparsed:
        return "unread"
    if not (set(f) & NON_EL):
        return "el"
    if not nonhorn:
        return "horn"
    has = lambda *ks: any(f.get(k) for k in ks)
    i = has("inverse")
    q = has("qualified", "number", "max", "min_many", "functional", "data_card")
    o = has("nominal", "hasvalue")
    if o and i and q:
        return "dl-oiq"
    if o:
        return "dl-o"
    if q:
        return "dl-q"
    if i:
        return "dl-i"
    return "dl"


def size_band(n):
    for lim, band in ((1000, "s"), (10000, "m"), (100000, "l")):
        if n < lim:
            return band
    return "xl"


def line_hash(text):
    return int.from_bytes(hashlib.blake2b(text.encode(), digest_size=8).digest(), "little")


def scan_one(job):
    path, name = job
    z = zipfile.ZipFile(path)
    s = Scan()
    logical = facts = skipped = unparsed = 0
    first_skipped = first_unparsed = None
    # the logical content as a multiset of axioms, for finding copies of one ontology
    fingerprint = 0
    with z.open(name) as raw:
        for line in io.TextIOWrapper(raw, encoding="utf-8", errors="replace"):
            line = line.strip()
            if not line or line == ")" or line.startswith(SKIP):
                continue
            if line.startswith(FACTS):
                logical += 1
                facts += 1
                # the fingerprint of a fact is that of its tree without annotations, as
                # for the other axioms, and that of its first line when a literal goes on
                # over several lines
                try:
                    ax = parse(line)
                except (ValueError, IndexError):
                    fingerprint = (fingerprint + line_hash(line)) % (1 << 64)
                    continue
                fingerprint = (fingerprint + line_hash(repr(ax))) % (1 << 64)
                s.fact(ax)
                continue
            try:
                ax = parse(line)
                s.axiom(ax)
            except (ValueError, IndexError, TypeError):
                if line.startswith(AXIOMS):
                    unparsed += 1
                    first_unparsed = first_unparsed or line[:200]
                else:
                    skipped += 1
                    first_skipped = first_skipped or line[:200]
                continue
            logical += 1
            fingerprint = (fingerprint + line_hash(repr(ax))) % (1 << 64)
    f = dict(s.f)
    return {
        "file": name.split("/")[-1],
        "logical": logical,
        "facts": facts,
        "classes": len(s.classes),
        "nonel_axioms": s.nonel,
        "nonel_classes": len(s.nonel_classes),
        "nonhorn_axioms": s.nonhorn,
        "features": dict(sorted(f.items())),
        "stratum": stratum(f, s.nonhorn > 0, unparsed),
        "band": size_band(logical),
        "fingerprint": f"{fingerprint:016x}",
        "skipped_lines": skipped,
        "first_skipped": first_skipped,
        "unparsed_axioms": unparsed,
        "first_unparsed": first_unparsed,
    }


CANONICAL_TASKS = ("classification", "consistency", "realization")


def tracks(z, task="classification"):
    if task not in TASK_DIRS:
        raise ValueError(f"unknown ORE 2015 task: {task}")
    ore_dir = TASK_DIRS[task]
    out = {}
    for t in TRACKS:
        meta = z.read(f"pool_sample/{t}/{ore_dir}/metadata.csv").decode()
        for r in csv.DictReader(io.StringIO(meta)):
            e = out.setdefault(r["ore2015_filename"], {"tracks": [], "meta": {}})
            e["tracks"].append(t)
            e["meta"] = {
                k: r[k] for k in ("expressivity", "owl2_el", "owl2_ql", "owl2_rl", "logical_axiom_count", "filesize")
            }
    return out


def all_task_tracks(z, required_task="classification"):
    """Load track metadata for all tasks present in `z`, requiring `required_task`."""
    req = CANONICAL_TASK[required_task]
    present = set(z.namelist())
    out = {}
    for task in CANONICAL_TASKS:
        ore_dir = TASK_DIRS[task]
        expected = [f"pool_sample/{t}/{ore_dir}/metadata.csv" for t in TRACKS]
        if task == req or all(p in present for p in expected):
            out[task] = tracks(z, task=task)
    return out


def _group_digest(rep_file):
    return hashlib.sha256(("603:" + rep_file).encode()).hexdigest()


def assign_shared_splits(inventory_rows, canonical_task="classification"):
    """Derive one deterministic split assignment over a shared inventory of scanned rows.

    Twin groups are keyed by `(fingerprint, logical)`. Any group with at least one member
    present in `canonical_task` keeps its lexicographically first `canonical_task` file as
    its canonical representative and ranks ahead of non-canonical groups in its `(stratum,
    band)` bucket, preserving the established classification split verbatim. Extra groups
    present only in other tasks are ranked deterministically after the canonical groups in
    the same bucket so task membership differences never shift any split boundary.
    """
    groups = {}
    for r in inventory_rows:
        gkey = (r["fingerprint"], r["logical"])
        entry = groups.setdefault(gkey, {"canonical": {}, "all": {}})
        fname = r["file"]
        entry["all"].setdefault(fname, r)
        row_tasks = r.get("tasks")
        if row_tasks is not None:
            in_canonical = canonical_task in row_tasks
        else:
            in_canonical = r.get("task", canonical_task) == canonical_task
        if in_canonical:
            entry["canonical"].setdefault(fname, r)

    buckets = {}
    for gkey, entry in groups.items():
        if entry["canonical"]:
            rep_name = min(entry["canonical"])
            rep = entry["canonical"][rep_name]
            is_canonical = True
        else:
            rep_name = min(entry["all"])
            rep = entry["all"][rep_name]
            is_canonical = False
        bkey = (rep["stratum"], rep["band"])
        buckets.setdefault(bkey, []).append((is_canonical, _group_digest(rep_name), rep_name, gkey, rep))

    assignments = {}
    for bkey in sorted(buckets):
        # Canonical groups first (sorted by digest, matching the original classification
        # split), followed by groups that only exist in non-classification tasks.
        ordered = sorted(buckets[bkey], key=lambda item: (0 if item[0] else 1, item[1]))
        for rank, (_, digest, rep_name, gkey, rep) in enumerate(ordered):
            assignments[gkey] = {
                "set": SETS[rank % 3],
                "split_rep": rep_name,
                "split_stratum": rep["stratum"],
                "split_band": rep["band"],
                "split_rank": rank,
                "split_digest": digest,
            }
    return assignments


def cmd_scan(path, out, jobs=6, task="classification"):
    canonical = CANONICAL_TASK[task]
    z = zipfile.ZipFile(path)
    by_task = all_task_tracks(z, required_task=task)
    meta = by_task[canonical]
    names = {i.filename.split("/")[-1]: i.filename for i in z.infolist() if "/files/" in i.filename}

    # Build the shared DL/pure_dl inventory across all tasks in the zip so every unique
    # ontology is scanned once and every task projects onto one canonical split assignment.
    file_tasks = {}
    for tname, tmeta in by_task.items():
        for n, m in tmeta.items():
            if set(m["tracks"]) & {"dl", "pure_dl"}:
                file_tasks.setdefault(n, set()).add(tname)

    todo_all = sorted(
        file_tasks,
        key=lambda n: -z.getinfo(names[n]).file_size,
    )
    work = [(path, names[n]) for n in todo_all]
    scanned = {}
    if jobs == 1:
        results = map(scan_one, work)
        for r in results:
            scanned[r["file"]] = r
    else:
        ex = ProcessPoolExecutor(jobs)
        try:
            for r in ex.map(scan_one, work):
                scanned[r["file"]] = r
        finally:
            ex.shutdown(wait=True)

    inventory = []
    for n, r in scanned.items():
        inv_row = dict(r)
        inv_row["tasks"] = sorted(file_tasks[n])
        inventory.append(inv_row)
    assignments = assign_shared_splits(inventory)

    todo = sorted(
        (n for n, m in meta.items() if set(m["tracks"]) & {"dl", "pure_dl"}),
        key=lambda n: -z.getinfo(names[n]).file_size,
    )
    with open(out, "w") as w:
        for n in todo:
            r = dict(scanned[n])
            r.update(meta[n])
            r["task"] = canonical
            r["bytes"] = z.getinfo(names[n]).file_size
            assign = assignments[(r["fingerprint"], r["logical"])]
            r["set"] = assign["set"]
            r["split_rep"] = assign["split_rep"]
            r["split_stratum"] = assign["split_stratum"]
            r["split_band"] = assign["split_band"]
            r["split_rank"] = assign["split_rank"]
            w.write(json.dumps(r, sort_keys=True) + "\n")
            w.flush()
            print(r["file"], r["stratum"], r["band"], file=sys.stderr)


SETS = ("dev", "heldout", "final")


def cmd_select(scan, out, inventory_paths=None):
    with open(scan) as f:
        rows = [json.loads(line) for line in f if line.strip()]

    if inventory_paths:
        inv_rows = list(rows)
        for inv_path in inventory_paths:
            with open(inv_path) as inf:
                inv_rows.extend(json.loads(line) for line in inf if line.strip())
        assignments = assign_shared_splits(inv_rows)
    elif rows and all(
        r.get("set") in SETS and "split_rep" in r and "split_stratum" in r and "split_band" in r
        for r in rows
    ):
        assignments = {}
        for r in rows:
            gkey = (r["fingerprint"], r["logical"])
            assignments.setdefault(
                gkey,
                {
                    "set": r["set"],
                    "split_rep": r["split_rep"],
                    "split_stratum": r["split_stratum"],
                    "split_band": r["split_band"],
                    "split_rank": r.get("split_rank"),
                    "split_digest": _group_digest(r["split_rep"]),
                },
            )
    else:
        assignments = assign_shared_splits(rows)

    # Project the task's rows onto the shared split assignment, preserving twins together.
    twins = {}
    for r in sorted(rows, key=lambda r: r["file"]):
        twins.setdefault((r["fingerprint"], r["logical"]), []).append(r)

    strata = {}
    for gkey, group in twins.items():
        assign = assignments[gkey]
        bkey = (assign["split_stratum"], assign["split_band"])
        strata.setdefault(bkey, []).append((assign, group))

    with open(out, "w") as w:
        w.write("file\tset\tstratum\tband\ttracks\tlogical\tclasses\tnonel_axioms\tnonel_classes\tnonhorn_axioms\texpressivity\tbytes\ttwin_of\n")
        for key in sorted(strata):
            entries = sorted(
                strata[key],
                key=lambda item: (
                    item[0]["split_rank"] if item[0].get("split_rank") is not None else -1,
                    item[0]["split_digest"],
                ),
            )
            for assign, group in entries:
                split_set = assign["set"]
                for r in group:
                    w.write("\t".join(str(x) for x in (
                        r["file"], split_set, r["stratum"], r["band"],
                        ",".join(r["tracks"]), r["logical"], r["classes"], r["nonel_axioms"],
                        r["nonel_classes"], r["nonhorn_axioms"], r["meta"]["expressivity"], r["bytes"],
                        group[0]["file"] if r is not group[0] else "",
                    )) + "\n")


IRI_REPAIR_MAP = {
    "[": "%5B",
    "]": "%5D",
    "\ufffd": "%EF%BF%BD",
}
IRI_REPAIR_TOKENS = re.compile(r'"(?:[^"\\]+|\\.)*"|#[^\n]*|(<[^<>"\s]*>)', re.DOTALL)


def repair_invalid_iris(text: str) -> tuple[str, dict[str, int]]:
    """Percent-encode RFC 3987-invalid IRI characters inside `<...>` tokens.

    Scans OWL Functional-Style Syntax tokens while leaving quoted string literals
    (including `\\"` and `\\\\` escapes and multi-line strings) and `#` comments
    untouched. Only `[`, `]`, and U+FFFD inside `<...>` IRI tokens are replaced.
    Returns `(repaired_text, replacement_counts)`.
    """
    if "[" not in text and "]" not in text and "\ufffd" not in text:
        return text, {}

    counts: dict[str, int] = {}

    def _replace_token(match: re.Match[str]) -> str:
        iri = match.group(1)
        if iri is None:
            return match.group(0)
        if "[" not in iri and "]" not in iri and "\ufffd" not in iri:
            return iri
        out = []
        for ch in iri:
            repl = IRI_REPAIR_MAP.get(ch)
            if repl is not None:
                counts[ch] = counts.get(ch, 0) + 1
                out.append(repl)
            else:
                out.append(ch)
        return "".join(out)

    repaired = IRI_REPAIR_TOKENS.sub(_replace_token, text)
    return repaired, dict(sorted(counts.items()))


def cmd_extract(path, listing, d, repair_iris=True):
    os.makedirs(d, exist_ok=True)
    with open(listing) as f:
        lines = f.readlines()
    repairs_by_file = {}
    with zipfile.ZipFile(path) as z:
        names = {i.filename.split("/")[-1]: i for i in z.infolist() if "/files/" in i.filename}
        for line in lines:
            n = line.split("\t")[0].strip()
            if not n or n == "file":
                continue
            target = os.path.join(d, n)
            if not repair_iris:
                if os.path.exists(target) and os.path.getsize(target) == names[n].file_size:
                    continue
                with z.open(names[n]) as src, open(target + ".part", "wb") as dst:
                    while chunk := src.read(1 << 20):
                        dst.write(chunk)
                os.replace(target + ".part", target)
                continue

            raw_bytes = z.read(names[n])
            repaired_text, counts = repair_invalid_iris(
                raw_bytes.decode("utf-8", errors="surrogateescape")
            )
            if counts:
                out_bytes = repaired_text.encode("utf-8", errors="surrogateescape")
                repairs_by_file[n] = {
                    "file": n,
                    "original_sha256": hashlib.sha256(raw_bytes).hexdigest(),
                    "repaired_sha256": hashlib.sha256(out_bytes).hexdigest(),
                    "replacements": counts,
                }
                with open(target + ".part", "wb") as dst:
                    dst.write(out_bytes)
                os.replace(target + ".part", target)
            else:
                if os.path.exists(target) and os.path.getsize(target) == len(raw_bytes):
                    continue
                with open(target + ".part", "wb") as dst:
                    dst.write(raw_bytes)
                os.replace(target + ".part", target)

    manifest_path = os.path.join(d, "iri-repairs.json")
    if repair_iris:
        manifest = {
            "repaired": [repairs_by_file[k] for k in sorted(repairs_by_file)],
        }
        with open(manifest_path + ".part", "w", encoding="utf-8") as dst:
            dst.write(json.dumps(manifest, indent=2, sort_keys=True) + "\n")
        os.replace(manifest_path + ".part", manifest_path)
    elif os.path.exists(manifest_path):
        os.unlink(manifest_path)


def build_parser():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("scan")
    s.add_argument("zip_path")
    s.add_argument("out_path")
    s.add_argument("--task", choices=sorted(TASK_DIRS), default="classification")
    s.add_argument("--jobs", type=int, default=6)
    sel = sub.add_parser("select")
    sel.add_argument("scan_path")
    sel.add_argument("out_path")
    sel.add_argument("--inventory", action="append", default=[])
    ext = sub.add_parser("extract")
    ext.add_argument("zip_path")
    ext.add_argument("listing_path")
    ext.add_argument("out_dir")
    ext.add_argument(
        "--no-repair-iris",
        action="store_true",
        help="Write raw archive bytes without percent-encoding invalid IRI characters.",
    )
    return ap


def main(argv):
    ap = build_parser()
    try:
        args = ap.parse_args(argv)
    except SystemExit as exc:
        return exc.code if isinstance(exc.code, int) else 2
    if args.cmd == "scan":
        if args.jobs < 1:
            sys.stderr.write("--jobs takes a positive integer\n")
            return 2
        cmd_scan(args.zip_path, args.out_path, jobs=args.jobs, task=args.task)
    elif args.cmd == "select":
        cmd_select(args.scan_path, args.out_path, inventory_paths=args.inventory or None)
    elif args.cmd == "extract":
        cmd_extract(
            args.zip_path,
            args.listing_path,
            args.out_dir,
            repair_iris=not args.no_repair_iris,
        )
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
