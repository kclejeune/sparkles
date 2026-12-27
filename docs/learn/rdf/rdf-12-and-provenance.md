---
description: RDF 1.2 triple terms and reifiers keep independent observations of one dependency separate from the current catalog assertion.
---

# RDF 1.2 and statement provenance

An architecture record and a trace both report that billing uses the ledger. The catalog
needs one dependency edge for traversal and two observations for audit. RDF 1.2 gives the
edge a value that both observations can reference.

## A claim without an assertion

A triple term packages a subject, predicate and object as one value. In the standalone
graph below, that triple term appears as the object of two `rdf:reifies` statements, and
each subject pointing to it is a reifier.

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX prov: <http://www.w3.org/ns/prov#>

ops:design-review rdf:reifies <<( ops:billing-api ops:dependsOn ops:ledger-db )>> ;
    prov:wasDerivedFrom ops:arch-doc-42 .
ops:trace-review rdf:reifies <<( ops:billing-api ops:dependsOn ops:ledger-db )>> ;
    prov:wasDerivedFrom ops:trace-7 .
```

Those four triples record two observations without asserting the dependency itself, so a
dependency traversal starting at billing finds no outgoing edge while a provenance query
returns both sources.

```sparql
PREFIX ops:  <https://ops.example/>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX prov: <http://www.w3.org/ns/prov#>

SELECT ?review ?source WHERE {
  ?review rdf:reifies <<( ops:billing-api ops:dependsOn ops:ledger-db )>> ;
          prov:wasDerivedFrom ?source .
}
ORDER BY ?review
```

Asserting the dependency raises the graph to five triples, and retracting it later leaves
the four observation triples intact. Any application meant to display evidence only for
active dependencies must therefore match the asserted edge alongside its reifier.

## Annotation shorthand

The [catalog annotation](../rdf-graphs.md#statements-about-statements) combines the
assertion and the record of its source. In isolation the following Turtle expands to
three triples.

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>

ops:billing-api ops:dependsOn ops:ledger-db
    {| prov:wasDerivedFrom ops:arch-doc-42 |} .
```

Because the [Turtle annotation syntax](https://www.w3.org/TR/rdf12-turtle/) mints a fresh
blank node for each unnamed reifier, reloading the same file adds a duplicate observation
even though the dependency triple deduplicates. Naming the review with a stable IRI gives
retries the same subject.

Attaching two sources and two verification dates to one reifier loses the pairing between
them, so joining dates to sources through that node produces four combinations. Giving
each review its own reifier with one source and one date preserves the two original pairs,
because the reifier defines the unit of evidence a query can recover.

## Graph membership and source withdrawal

A named graph groups triples for batch replacement, access control and export, gaining a
source interpretation from the publisher's convention. Because a triple term carries no
graph name, one reified claim can refer to an edge that appears in several graphs.

| Change | Current dependency in the catalog | Review records in a separate graph |
|---|---|---|
| The catalog adds the edge. | Present | Both remain. |
| The trace publisher retracts its review. | Present | The design review remains. |
| The catalog retires the edge. | Absent | The design review remains. |

Selecting the latest review also requires a tie-breaking rule when two reports share a
timestamp. A stable review identifier orders ties deterministically for display, while a
policy requiring independent agreement can retain both reports.

Deriving the live catalog from approved reviews requires a separate maintenance rule that
retracts an edge once its last approved source withdraws support, since ordinary RDF
deletion removes only the selected triples. [Cited agent memory](../../use-cases/agent-memory.md)
combines named source graphs with reifiers to preserve the record of superseded claims.
