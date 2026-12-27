---
description: BM25 and approximate nearest neighbors produce ranked candidates that a graph query can join to exact service identifiers.
---

# Full-text and vector search

A search for "ledger" matches the incident labeled "Ledger connection timeout", yet an
operator asking about a stalled database connection may use none of those words. Hybrid
search combines lexical evidence from term occurrences with geometric similarity between
numeric embeddings of the texts.

## An inverted index

A text analyzer splits a literal field into normalized tokens, and an inverted index maps
each token to a posting list of matching documents, optionally storing term frequencies
and positions. A query requiring two tokens intersects their posting lists.

BM25 ranks a match by term rarity across the corpus, term frequency within the document
and document length. For documents of equal length and fixed corpus statistics, two
occurrences of a term contribute more than one, while each additional occurrence adds a
smaller increment. Length normalization then discounts matches that arise simply because a
field is long.

In the [lesson dataset](../rdf-graphs.md#named-graphs-and-the-operations-dataset), a
label search restricted to the default graph misses the incident stored in telemetry, so
graph selection determines which records compete for a rank.

## Neighbors in a vector space

An embedding model maps each passage to a fixed-dimension vector. For two nonzero vectors,
cosine similarity divides their dot product by the product of their lengths, reducing to
the dot product alone when vectors are unit-normalized. Because retraining or switching a
model can rotate the space without changing its dimension, indexed passages and incoming
queries must use compatible encoders.

Exact search scores every eligible vector, whereas a hierarchical navigable small world
(HNSW) index links nearby vectors across layered graphs, stepping quickly through sparse
upper layers before exploring a wider neighborhood at the base layer. Widening that search
examines more candidates at higher cost; exact rescoring can reorder the visited
candidates, but it cannot recover a neighbor the search never visited.

Recall at k measures the fraction of the exact top k present in the approximate top k
under identical vectors, metric, filters and tie handling. Relevance asks a separate
domain question about whether a retrieved passage helps the operator resolve the incident.

## Rank fusion

Sparkles combines candidate subjects from both ranked lists with
[reciprocal rank fusion](../../API.md#hybrid-text-and-vector-search). With equal weights,
each appearance at rank r contributes `1 / (60 + r)`, and an absent subject contributes
zero for that list.

| Illustrative passage | Text rank | Vector rank | Fused score |
|---|---|---|---|
| Timeout investigation | 2 | 2 | 0.03226 |
| Ledger glossary | 1 | Absent | 0.01639 |
| Database troubleshooting | Absent | 1 | 0.01639 |

The timeout investigation wins through agreement across both lists, yet truncating each
input list at one candidate would discard it before fusion. Per-index candidate depth and
the final fused limit therefore serve separate roles.

## Evidence for a graph answer

Suppose an incident collection has a text index over labels and a three-dimensional vector
index over embeddings. The Sparkles query below uses an illustrative query vector and a
shared subject linking each incident's label, embedding and affected service.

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

This example assumes one active graph containing both catalog and incident facts, whereas
the original lesson keeps them in separate graphs and includes no embeddings. Any ranked
candidate lacking the required `ops:affects` edge drops out in the join, so fewer than ten
rows can survive.

In graph retrieval-augmented generation (GraphRAG), ranked search selects passages for
context while explicit graph edges supply the affected service and owning team. A
[cited answer](../../use-cases/document-qa-graphrag.md) keeps both the passage and the
graph evidence available for independent inspection.
