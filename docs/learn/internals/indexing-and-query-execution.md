---
description: Dictionary encoding and sorted permutations turn a basic graph pattern into range scans that feed a join and a result cursor.
---

# Indexes and query execution

A query for callers of billing fixes the predicate and object while leaving the
subject open. In an index ordered by predicate and object, every candidate occupies
one contiguous range. An index led by subject scatters those candidates across the
catalog.

## Terms and dictionary IDs

Sparkles represents an RDF term with a tagged 64-bit identifier. A vocabulary maps
strings such as service IRIs to identifiers. Repeated occurrences of a long namespace
then require an identifier in each index row. Front coding compresses the vocabulary
itself by recording common prefixes of adjacent strings.

Some canonical numeric literals fit inside the identifier. The spelling of a
noncanonical literal still matters for term identity. This query separates term
comparison from arithmetic equality.

```sparql
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
SELECT (?a = ?b AS ?equal) (sameTerm(?a, ?b) AS ?same) WHERE {
  VALUES (?a ?b) { ("01"^^xsd:integer "1"^^xsd:integer) }
}
```

The values compare equal and the terms differ. Encoding both as the same machine
integer would lose information needed for graph matching and export. Sparkles retains
the noncanonical spelling in the [vocabulary](../../CONCEPTS.md#terms-and-indexes).

## Six triple orders and a graph order

Each of the three positions can lead a sort, and either remaining position can come
second. The resulting six permutations support different prefix scans. The letters
S, P and O stand for subject, predicate and object.

| Bound prefix | Order | Remaining values in the range |
|---|---|---|
| Service and dependency predicate | SPO | Dependency targets |
| Service and ledger | SOP | Relationships between them |
| Dependency predicate and service | PSO | Dependency targets |
| Dependency predicate and ledger | POS | Direct callers of the ledger |
| Ledger and service | OSP | Relationships between them |
| Ledger and dependency predicate | OPS | Direct callers of the ledger |

A B-tree can implement each order by descending to the first matching leaf and
scanning onward. Sparkles uses the QLever approach of immutable sorted column blocks.
Each triple order carries a graph column. A seventh logical order, GSPO, leads with
the graph. A partitioned base containing only the default graph can serve that order
from SPO.

[Block metadata](../../storage/README.md#indexes-and-vocabulary) lets a scan skip
ranges and decode selected columns in compressed frames. More orders require extra
storage and build work. They also give the planner a choice of output order for a join.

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

Starting with ownership gives four candidate services. Starting with the ledger
range gives billing alone. Probing the owner range for that subject yields the
payments team. The two plans agree on the answer and differ in intermediate size.
A dependency shared by every service would change the selectivity estimate.

A hash join stores one input keyed by the shared variable. A merge join advances two
inputs in key order and combines matching runs. A run of m rows on one side and n
on the other yields m times n pairs. The planner estimates these sizes from statistics
and probes. Correlated predicates can defeat an estimate based on independent counts.

## Streaming and materialization

A pull cursor requests batches from its inputs. An unordered limit can stop a scan
early. A global sort on a key absent from the input order needs to inspect all rows
before returning the smallest one. Even a streaming plan can therefore retain state
or spill sorted runs to disk.

Sparkles [execution modes](../../querying/README.md#planning-and-execution) share
operators between streamed and collected results. Eligible reads can return batches.
Write transactions collect results eagerly. A query explanation distinguishes the
chosen index and join order from the order of patterns in the source.
