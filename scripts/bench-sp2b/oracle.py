#!/usr/bin/env python3
"""Reconstruct SP2Bench q4, q5a, q6, q8 and q12b from source triples, independently of a SPARQL engine.

The generator's names are xsd:string and years are xsd:integer. Refuse other terms
rather than extending those query-specific assumptions silently. q4 keeps only one
name's partner set in memory. The complete row hashes spill to disk before sorting.
With --answers and --validation-out, emits a v1 answer-validation.json bound to the
source checksum, query checksums and recorded answer fingerprints.
"""

import argparse
import hashlib
import importlib.util
import json
import os
import pathlib
import subprocess
import sys
import tempfile
from collections import defaultdict
from decimal import Decimal

HERE = pathlib.Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("benchmark_terms", HERE.parent / "bench-answers.py")
TERMS = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(TERMS)
XSD = "http://www.w3.org/2001/XMLSchema#"
RDF_TYPE = "<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>"
SUBCLASS = "<http://www.w3.org/2000/01/rdf-schema#subClassOf>"
DOCUMENT = "<http://xmlns.com/foaf/0.1/Document>"
ARTICLE = "<http://localhost/vocabulary/bench/Article>"
INPROCEEDINGS = "<http://localhost/vocabulary/bench/Inproceedings>"
PERSON = "<http://xmlns.com/foaf/0.1/Person>"
NAME = "<http://xmlns.com/foaf/0.1/name>"
CREATOR = "<http://purl.org/dc/elements/1.1/creator>"
ISSUED = "<http://purl.org/dc/terms/issued>"
JOURNAL = "<http://swrc.ontoware.org/ontology#journal>"
SUPPORTED_QUERIES = ("q4", "q5a", "q6", "q8", "q12b")
QUERY_SHA256 = {
    "q4": "ba7af5ada891455f72ba06917c031e25c9c1ffdf0f87c4f6e475623950ade60d",
    "q5a": "a78215b8611dcf9ccd19e7c8dcf1e5e77fbb64f39b98cbc7b7dbb33ac3097136",
    "q6": "e635ca91c381cfa5def7a93737e283a4ff9fc697385ac595e3b76338550ede65",
    "q8": "29e2736f82bfc0ee91bdd597700eea247f5cf352e87ecf0dc872da0cb22eaac7",
    "q12b": "8af476514e16d98c20da3f83a5c6d2e6704e80bc33ea304bc3af505e035aefbf",
}
POLICY = "sp2bench-source-triple-reconstruction-v1"
DEFAULT_MAX_TRIPLES = 100_000_000


def exceeds_triple_limit(source, max_triples, triples_hint=None):
    """Return True when the dataset meets or exceeds max_triples (0 disables the guard)."""
    if max_triples <= 0:
        return False
    if triples_hint is not None and triples_hint >= max_triples:
        return True
    seen = 0
    with open(source, "rb") as stream:
        for chunk in iter(lambda: stream.read(8 << 20), b""):
            seen += chunk.count(b"\n")
            if seen >= max_triples:
                return True
    return False


def digest_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as source:
        for chunk in iter(lambda: source.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def source_tables(source):
    tables = {key: defaultdict(set) for key in (RDF_TYPE, SUBCLASS, NAME, CREATOR, ISSUED, JOURNAL)}
    with open(source) as stream:
        for line in stream:
            fields = line.split(None, 2)
            if len(fields) < 3 or fields[1] not in tables:
                continue
            match = TERMS.NT_LINE.fullmatch(line.strip())
            if not match:
                raise ValueError("invalid source triple")
            subject, predicate, obj = match.groups()
            tables[predicate][subject].add(obj)
    names = {}
    for author, values in tables[NAME].items():
        parsed = [TERMS.term(TERMS.nt_term(value), False) for value in values]
        if any(value[0] != "lit" or value[2] != XSD + "string" for value in parsed):
            raise ValueError("the name oracle requires xsd:string")
        names[author] = {value[1] for value in parsed}
    years = {}
    for document, values in tables[ISSUED].items():
        parsed = [TERMS.term(TERMS.nt_term(value), False) for value in values]
        if any(value[0] != "lit" or value[2] != XSD + "integer" for value in parsed):
            raise ValueError("the year oracle requires xsd:integer")
        years[document] = parsed
    return tables, names, years


def q4_rows(tables, names):
    journals = defaultdict(set)
    for article, types in tables[RDF_TYPE].items():
        if ARTICLE not in types:
            continue
        people = {name for author in tables[CREATOR].get(article, ()) for name in names.get(author, ())}
        for journal in tables[JOURNAL].get(article, ()):
            journals[journal].update(people)
    memberships = defaultdict(list)
    for people in journals.values():
        for name in people:
            memberships[name].append(people)
    for first in sorted(memberships):
        partners = {second for people in memberships[first] for second in people if first < second}
        for second in partners:
            yield (("lit", first, XSD + "string"), ("lit", second, XSD + "string"))


def q6_rows(tables, names, years):
    classes = {cls for cls, bases in tables[SUBCLASS].items() if DOCUMENT in bases}
    documents = {doc: len(types & classes) for doc, types in tables[RDF_TYPE].items() if types & classes}
    earliest = {}
    for document in documents:
        for year in years.get(document, ()):
            value = int(year[1])
            for author in tables[CREATOR].get(document, ()):
                earliest[author] = min(value, earliest.get(author, value))
    for document, multiplicity in documents.items():
        doc_term = TERMS.term(TERMS.nt_term(document), False)
        if doc_term[0] != "uri":
            raise ValueError("the streamed q6 oracle requires IRI documents")
        for year in years.get(document, ()):
            for author in tables[CREATOR].get(document, ()):
                if int(year[1]) != earliest[author]:
                    continue
                for name in names.get(author, ()):
                    for _ in range(multiplicity):
                        yield (doc_term, ("lit", name, XSD + "string"), year)


def q5a_rows(tables, names):
    """SELECT DISTINCT ?person ?name with matching Article and Inproceedings creator names."""
    inproc_names = {
        name
        for doc, types in tables[RDF_TYPE].items()
        if INPROCEEDINGS in types
        for author in tables[CREATOR].get(doc, ())
        for name in names.get(author, ())
    }
    article_creators = {
        author
        for doc, types in tables[RDF_TYPE].items()
        if ARTICLE in types
        for author in tables[CREATOR].get(doc, ())
    }
    seen = set()
    for person in article_creators:
        person_term = TERMS.term(TERMS.nt_term(person), False)
        for name in names.get(person, ()):
            if name in inproc_names:
                row = (("lit", name, XSD + "string"), person_term)
                if row not in seen:
                    seen.add(row)
                    yield row


def q8_rows(tables, names):
    """SELECT DISTINCT ?name of Paul Erdoes coauthors at distance 1 or 2."""
    erdoes_nodes = {
        person
        for person, types in tables[RDF_TYPE].items()
        if PERSON in types and "Paul Erdoes" in names.get(person, ())
    }
    if not erdoes_nodes:
        return
    authored = defaultdict(set)
    for doc, authors in tables[CREATOR].items():
        for author in authors:
            authored[author].add(doc)
    found = set()
    for erdoes in erdoes_nodes:
        for doc in authored.get(erdoes, ()):
            for author in tables[CREATOR].get(doc, ()):
                if author == erdoes:
                    continue
                found.update(names.get(author, ()))
                for doc2 in authored.get(author, ()):
                    if doc2 == doc:
                        continue
                    for author2 in tables[CREATOR].get(doc2, ()):
                        if author2 == erdoes or author2 == author:
                            continue
                        found.update(names.get(author2, ()))
    for name in sorted(found):
        yield (("lit", name, XSD + "string"),)


def _preview_term(term_tuple):
    kind = term_tuple[0]
    if kind == "uri":
        return f"<{term_tuple[1]}>"
    if kind == "bnode":
        return f"_:{term_tuple[1]}"
    if kind == "lit":
        val, dt = term_tuple[1], term_tuple[2]
        quoted = json.dumps(val, ensure_ascii=False)
        return quoted if dt == XSD + "string" else f"{quoted}^^<{dt}>"
    return str(term_tuple)


def fingerprint(rows, directory, var_names=None):
    path = pathlib.Path(directory) / "rows"
    count = 0
    first_key = last_key = first_row = last_row = None
    with open(path, "wb") as out:
        for row in rows:
            out.write(hashlib.sha256(repr(row).encode()).hexdigest().encode() + b"\n")
            count += 1
            if var_names is not None:
                vals = tuple(_preview_term(t) for t in row)
                if first_key is None or vals < first_key:
                    first_key = vals
                    first_row = dict(zip(var_names, vals))
                if last_key is None or vals > last_key:
                    last_key = vals
                    last_row = dict(zip(var_names, vals))
    h = hashlib.sha256()
    with subprocess.Popen(["sort", "--parallel=1", "-S", "64M", "-T", directory, str(path)],
                          stdout=subprocess.PIPE, env=dict(os.environ, LC_ALL="C")) as proc:
        for chunk in iter(lambda: proc.stdout.read(1 << 20), b""):
            h.update(chunk)
        proc.stdout.close()
        if proc.wait():
            raise ValueError("oracle row sorting failed")
    path.unlink()
    rec = {"rows": count, "exact": "row-sha256-v1:" + h.hexdigest()}
    if var_names is not None:
        rec["first_row"] = first_row
        rec["last_row"] = last_row
    return rec


def canonical_fingerprint(rows, var_names):
    materialized = list(rows)
    digest = TERMS.canon(materialized)
    first_key = last_key = first_row = last_row = None
    for row in materialized:
        vals = tuple(_preview_term(t) for t in row)
        if first_key is None or vals < first_key:
            first_key = vals
            first_row = dict(zip(var_names, vals))
        if last_key is None or vals > last_key:
            last_key = vals
            last_row = dict(zip(var_names, vals))
    return {"rows": len(materialized), "exact": digest, "value": digest,
            "first_row": first_row, "last_row": last_row}


def build_validation(source_sha256, expected_queries, answers, engines=None):
    report = {"version": 1, "source_sha256": source_sha256, "queries": {}, "expected": {}}
    for query, expected in expected_queries.items():
        report["expected"][query] = {
            k: expected[k] for k in ("rows", "exact", "value", "query_sha256", "first_row", "last_row", "boolean")
            if k in expected
        }
        per_engine = {}
        for engine, actual in sorted((answers.get(query) or {}).items()):
            if engines is not None and engine not in engines:
                continue
            if actual.get("rows") == "error":
                per_engine[engine] = {
                    "status": "capture-error",
                    "problems": [actual.get("error", "answer capture failed")],
                    "query_sha256": expected["query_sha256"],
                }
                continue
            exp_val = str(expected.get("value") or "")
            act_val = str(actual.get("value") or "")
            fingerprint_payload = {
                "rows": actual.get("rows"),
                "exact": actual.get("exact"),
                "value": actual.get("value"),
            }
            if "order" in actual:
                fingerprint_payload["order"] = actual["order"]
            exp_alg = "row-sha256-v1" if exp_val.startswith("row-sha256-v1:") else "canonical-sha256-v1"
            act_alg = "row-sha256-v1" if act_val.startswith("row-sha256-v1:") else "canonical-sha256-v1"
            if exp_alg != act_alg:
                per_engine[engine] = {
                    "status": "algorithm-mismatch",
                    "problems": [f"fingerprint algorithm {act_alg} differs from source oracle {exp_alg}"],
                    "policy": POLICY,
                    "query_sha256": expected["query_sha256"],
                    "fingerprint": fingerprint_payload,
                }
                continue
            problems = []
            if actual.get("query_sha256") != expected["query_sha256"]:
                problems.append("query_sha256 differs from source query file")
            if actual.get("rows") != expected["rows"]:
                problems.append(f"row count {actual.get('rows')}, expected {expected['rows']}")
            if actual.get("value") != expected["value"]:
                problems.append(f"value digest {actual.get('value')} differs from source oracle {expected['value']}")
            if actual.get("order") is not None:
                problems.append("unexpected ORDER BY digest for unordered SP2Bench oracle query")
            per_engine[engine] = {
                "status": "ok" if not problems else "disagrees",
                "problems": problems,
                "policy": POLICY,
                "query_sha256": expected["query_sha256"],
                "fingerprint": fingerprint_payload,
            }
        report["queries"][query] = per_engine
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=pathlib.Path)
    parser.add_argument("queries", type=pathlib.Path)
    parser.add_argument("out", type=pathlib.Path)
    parser.add_argument("--answers", type=pathlib.Path, default=None)
    parser.add_argument("--validation-out", type=pathlib.Path, default=None)
    parser.add_argument("--names", nargs="*", default=None)
    parser.add_argument("--engines", nargs="*", default=None)
    parser.add_argument("--triples", type=int, default=None,
                        help="optional dataset triple count hint for the memory guard")
    parser.add_argument("--max-triples", type=int, default=DEFAULT_MAX_TRIPLES,
                        help="skip in-memory oracle at or above this many triples (0 = unlimited)")
    args = parser.parse_args()
    selected = [q for q in SUPPORTED_QUERIES
                if (args.queries / (q + ".rq")).exists()
                and (args.names is None or q in args.names)]
    if not selected:
        if args.validation_out is not None:
            args.validation_out.write_text(json.dumps({"version": 1, "queries": {}}) + "\n")
        return
    if exceeds_triple_limit(args.source, args.max_triples, args.triples):
        reason = (f"dataset meets or exceeds in-memory oracle limit ({args.max_triples:,} triples); "
                  "skipping source-triple reconstruction to avoid OOM")
        print(f"sp2b-oracle: {reason}", file=sys.stderr, flush=True)
        args.out.write_text(json.dumps({
            "version": 1,
            "method": "source-triple-reconstruction",
            "skipped": True,
            "reason": reason,
            "queries": {},
        }, indent=2) + "\n")
        if args.validation_out is not None:
            args.validation_out.write_text(json.dumps({
                "version": 1,
                "skipped": True,
                "reason": reason,
                "queries": {},
            }, indent=1) + "\n")
        return
    query_hashes = {}
    for query in selected:
        qsha = digest_file(args.queries / (query + ".rq"))
        if qsha != QUERY_SHA256[query]:
            raise ValueError(f"unsupported SP2Bench {query} query bytes (sha256 {qsha})")
        query_hashes[query] = qsha
    tables, names, years = source_tables(args.source)
    source_sha = digest_file(args.source)
    record = {"version": 1, "method": "source-triple-reconstruction", "source_sha256": source_sha, "queries": {}}
    with tempfile.TemporaryDirectory(prefix="sp2b-oracle-") as directory:
        for query in selected:
            if query == "q4":
                rec = fingerprint(q4_rows(tables, names), directory, ("name1", "name2"))
                rec["value"] = rec["exact"]
            elif query == "q6":
                rec = fingerprint(q6_rows(tables, names, years), directory, ("document", "name", "yr"))
                # Require the canonical integer lexical forms used by the generator.
                if any(str(int(year[1])) != year[1] for values in years.values() for year in values):
                    raise ValueError("the generated years must have canonical integer lexical forms")
                # Numeric value normalization changes integer terms to ('num', value).
                # q6 therefore needs its own value pass rather than copying the exact digest.
                value_rows = ((doc, name, ("num", str(Decimal(year[1]).normalize()))) for doc, name, year in q6_rows(tables, names, years))
                rec["value"] = fingerprint(value_rows, directory)["exact"]
            elif query == "q5a":
                rec = canonical_fingerprint(q5a_rows(tables, names), ("name", "person"))
            elif query == "q8":
                rec = canonical_fingerprint(q8_rows(tables, names), ("name",))
            elif query == "q12b":
                has_match = any(True for _ in q8_rows(tables, names))
                d = TERMS.digest([(has_match,)])
                rec = {"rows": 1, "exact": d, "value": d, "boolean": has_match,
                       "first_row": {"boolean": has_match}, "last_row": {"boolean": has_match}}
            rec["query_sha256"] = query_hashes[query]
            record["queries"][query] = rec
            print(query, rec, flush=True)
    args.out.write_text(json.dumps(record, indent=2) + "\n")
    if args.validation_out is not None:
        answers = json.loads(args.answers.read_text()) if args.answers and args.answers.exists() else {}
        validation = build_validation(source_sha, record["queries"], answers,
                                      set(args.engines) if args.engines is not None else None)
        args.validation_out.write_text(json.dumps(validation, indent=1) + "\n")


if __name__ == "__main__":
    main()
