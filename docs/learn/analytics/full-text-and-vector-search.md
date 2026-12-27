---
description: BM25 and approximate nearest neighbors produce ranked candidates that a graph query can join to exact service identifiers.
---

# Full-text and vector search

A search for “ledger” can find the incident labeled “Ledger connection timeout”.
An operator asking about a stalled database connection may use none of those words.
A hybrid search combines evidence from term occurrences with similarity between
numeric representations of the texts.

## An inverted index

A text analyzer turns a field into tokens. An inverted index maps each token to a
posting list of the documents containing it. A posting can also record frequency
and positions. Searching for two required tokens intersects their lists.

BM25 scores a match using term rarity, frequency within the document and document
length. For documents of equal length and fixed corpus statistics, two occurrences
of a term contribute more than one. Each additional occurrence adds less to the
score. Length normalization accounts for the extra opportunities for a match in a
long field.

In the [lesson dataset](../rdf-graphs.md#named-graphs-and-the-operations-dataset)
a label search confined to the default graph misses the incident in telemetry.
Graph selection determines which records compete for a rank.

## Neighbors in a vector space

An embedding model maps each passage into a vector of fixed dimension. For two
nonzero vectors, cosine similarity divides their dot product by the product of their
lengths. With unit vectors the dot product alone gives the cosine. A model change
can rotate the space even if the dimension stays fixed. Stored passages and incoming
queries need compatible encoders.

An exact search scores every eligible vector. A hierarchical navigable small world
index (HNSW) links nearby vectors in layers. A search moves through sparse upper
layers toward the query and explores a larger set of neighbors at the base. A
wider search explores more candidates and consumes more work. Exact rescoring can
reorder those candidates. It cannot recover a neighbor the search never visited.

Recall at k measures the fraction of the exact top k found in the approximate top k.
Both runs need the same vectors, metric, filters and tie policy. A relevance judgment
asks a separate question about whether a retrieved passage helps the operator.

## Rank fusion

Sparkles uses [reciprocal rank fusion](../../API.md#hybrid-text-and-vector-search)
to combine subjects from both lists. With equal weights each appearance at rank r
adds `1 / (60 + r)`. An absent subject contributes zero for that list.

| Illustrative passage | Text rank | Vector rank | Fused score |
|---|---|---|---|
| Timeout investigation | 2 | 2 | 0.03226 |
| Ledger glossary | 1 | Absent | 0.01639 |
| Database troubleshooting | Absent | 1 | 0.01639 |

The investigation wins on agreement between lists. Truncating both inputs at one
would discard it. The number of candidates in each list and the number of answers
returned by fusion serve different purposes.

## Evidence for a graph answer

Suppose an incident collection has a text index over labels and a three-dimensional
vector index over embeddings. The following Sparkles query uses an illustrative vector
and a shared subject for the label, embedding and affected service.

```sparql
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX spk:  <urn:x-sparkles:>
SELECT ?incident ?score ?team WHERE {
  (?incident ?score ?textRank ?vectorRank) spk:hybridSearch (
    (rdfs:label "ledger" 20)
    (ops:embedding "[0.1, -0.2, 0.3]"^^spk:vector 20)
    10
  ) .
  ?incident ops:affects ops:billing-api .
  ops:billing-api ops:owner ?team .
}
ORDER BY DESC(?score)
```

The example assumes one active graph containing both catalog and incident facts.
The original lesson separates them and supplies no embeddings. A candidate without
the required edge disappears in the join, so fewer than ten rows may survive.

In graph retrieval-augmented generation (GraphRAG) the rank selects passages for
context. The affected-service edge supports the entity link, and the owner edge
supports the team name. A [cited answer](../../use-cases/document-qa-graphrag.md)
keeps the passage and the graph evidence available for separate inspection.
