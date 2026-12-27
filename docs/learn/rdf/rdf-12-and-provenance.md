---
description: RDF 1.2 triple terms and reifiers keep independent observations of one dependency separate from the current catalog assertion.
---

# RDF 1.2 and statement provenance

An architecture record and a trace both report that billing uses the ledger. The catalog
needs one dependency edge for traversal and two observations for audit. RDF 1.2 gives the
edge a value that both observations can reference.

## A claim without an assertion

A triple term represents a subject, predicate and object together. In the following
standalone graph it occurs as the object of two triples. Each subject that points to it
through the reification predicate is a reifier.

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX prov: <http://www.w3.org/ns/prov#>

ops:design-review rdf:reifies <<( ops:billing-api ops:dependsOn ops:ledger-db )>> ;
    prov:wasDerivedFrom ops:arch-doc-42 .
ops:trace-review rdf:reifies <<( ops:billing-api ops:dependsOn ops:ledger-db )>> ;
    prov:wasDerivedFrom ops:trace-7 .
```

The graph contains four triples. A dependency traversal starting at billing finds no
edge. A query about recorded claims finds both sources.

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

Adding the dependency itself brings the count to five. Removing it again leaves the
four observation triples intact. An application that shows only observations of current
edges needs to match the dependency in the same query.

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

The [Turtle annotation syntax](https://www.w3.org/TR/rdf12-turtle/) supplies a fresh
blank node for the unnamed reifier. Loading a second independent copy can therefore add
another observation even when the dependency already exists. A stable review IRI gives
a retry the same subject.

Attaching two sources and two verification dates to one reifier loses the pairing.
Joining dates to sources through that node gives four combinations. Separate reifiers
with one date and source each give two. The choice of subject determines the unit of
evidence a query can recover.

## Graph membership and source withdrawal

A named graph groups triples for replacement, access and export. Its name acquires a
source interpretation through the publisher's convention. A triple term contains no
graph name, so the same term can describe an edge found in several graphs.

| Change | Current dependency in the catalog | Review records in a separate graph |
|---|---|---|
| The catalog adds the edge. | Present | Both remain. |
| The trace publisher retracts its review. | Present | The design review remains. |
| The catalog retires the edge. | Absent | The design review remains. |

A query for the latest review also needs an ordering rule. Two reports can carry the
same timestamp. A stable review identifier breaks ties for display, while a policy
that requires independent agreement can retain both reports.

A system that derives the catalog from approved reviews needs a separate maintenance
rule. It removes an edge when the last approved source withdraws support. Ordinary RDF
deletion removes only the selected triples. [Cited agent memory](../../use-cases/agent-memory.md)
uses named source graphs and reifiers to keep the record of superseded claims.
