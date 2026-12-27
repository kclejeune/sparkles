---
description: Dictionary encoding and sorted permutations turn a basic graph pattern into range scans that feed a join and a result cursor.
---

# Indexes and query execution

A query for callers of billing fixes the predicate and object while leaving the subject
open. In an index ordered by predicate and object, every matching caller sits in one
contiguous range, whereas an index led by subject scatters those candidates across the
catalog.

## Terms and dictionary IDs

Sparkles encodes each RDF term as a tagged 64-bit integer identifier and stores string
values such as service IRIs in a vocabulary, so repeated namespaces occupy one integer per
index row. Front coding compresses the sorted vocabulary further by storing shared
prefixes across adjacent strings.

Canonical numeric literals can be inlined directly inside the 64-bit identifier, yet the
spelling of a noncanonical literal still matters for term identity. The query below
separates arithmetic equality from RDF term identity.

```sparql
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
SELECT (?a = ?b AS ?equal) (sameTerm(?a, ?b) AS ?same) WHERE {
  VALUES (?a ?b) { ("01"^^xsd:integer "1"^^xsd:integer) }
}
```

The two literals compare equal numerically while remaining distinct RDF terms. Collapsing
both into the same machine integer would lose lexical information required for graph
matching and round-trip export, so Sparkles preserves noncanonical spellings in its
[vocabulary](../../CONCEPTS.md#terms-and-indexes).

## Six triple orders and a graph order

Any of the three triple positions (S for subject, P for predicate, O for object) can lead
a sort, and either remaining position can come second. The resulting six permutations turn
every bound subset of positions into a prefix range scan.

| Bound prefix | Order | Remaining values in the range |
|---|---|---|
| Service and dependency predicate | SPO | Dependency targets |
| Service and ledger | SOP | Relationships between them |
| Dependency predicate and service | PSO | Dependency targets |
| Dependency predicate and ledger | POS | Direct callers of the ledger |
| Ledger and service | OSP | Relationships between them |
| Ledger and dependency predicate | OPS | Direct callers of the ledger |

While a B-tree serves each order by descending to the first matching leaf and scanning
forward, Sparkles follows QLever's layout of immutable sorted column blocks. Every triple
order carries a graph column, and a seventh logical order, GSPO, leads with the graph
(a partitioned base holding only the default graph can serve GSPO directly from SPO).

[Block metadata](../../storage/README.md#indexes-and-vocabulary) lets a scan skip
irrelevant ranges and decode only the requested columns from compressed frames. Extra
orders add storage footprint and build cost, while giving the planner pre-sorted inputs
that can eliminate sorts before a join.

## Join order and intermediate rows

The following query finds owners of direct callers of the ledger in the
[original catalog](../rdf-graphs.md#named-graphs-and-the-operations-dataset).

```sparql
PREFIX ops: <https://ops.example/>
SELECT ?service ?team WHERE {
  ?service ops:owner ?team ;
           ops:dependsOn ops:ledger-db .
}
```

Starting from `ops:owner` produces four candidate services, whereas starting from the
ledger dependency range isolates billing immediately and probes its owner range for the
payments team. Both plans produce the same answer while differing in intermediate row
count; a dependency shared by all four services equalizes the two initial candidate
counts.

A hash join indexes one input in memory by the shared join key. A merge join walks two
pre-sorted inputs in lockstep, emitting `m × n` pairs for each matching run of lengths m
and n. The planner estimates those sizes from statistics and probes, though correlated
predicates can still defeat estimates that treat pattern selectivities as independent.

## Streaming and materialization

A pull cursor requests row batches from its child operators, letting an unordered `LIMIT`
halt a scan early. A global `ORDER BY` on a key that does not match the input order must
still consume every row before emitting the smallest one, so even a streaming plan can
buffer state or spill sorted runs to disk.

Sparkles [execution modes](../../querying/README.md#planning-and-execution) share the
same operators across streamed and materialized plans. Eligible read queries return
batches incrementally, write transactions materialize eagerly, and `EXPLAIN` output
reveals the chosen index and join order independently of pattern order in the query text.
