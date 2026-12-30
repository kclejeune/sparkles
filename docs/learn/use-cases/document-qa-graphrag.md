---
description: Answer document questions with span-verified RDF 1.2 claims, BM25 and GraphRAG community reports, and engine-enforced audience scoping.
---

# Document QA and GraphRAG

Document question answering needs verbatim citations for specific facts alongside corpus-wide synthesis without leaking restricted sources. Sparkles converts and redacts uploads into span-verified [RDF 1.2](../statements-and-provenance.md) claims inside audience-scoped named graphs. Those graphs are indexed for BM25 (Best Matching 25, a probabilistic lexical ranking function), dense semantic vectors, and [Leiden](https://doi.org/10.1038/s41598-019-41695-z) community reports for [GraphRAG](https://arxiv.org/abs/2404.16130), a graph-structured Retrieval-Augmented Generation architecture pairing entity graphs with hierarchical cluster summaries.

## Problem and graph model

Chunk-only vector Retrieval-Augmented Generation (RAG) retrieves isolated paragraphs by embedding similarity alone, misses themes spanning dozens of documents, and breaks citations when source files change. Post-retrieval access filtering leaks restricted rows into shared summaries or counts, and sending raw uploads straight to model APIs risks exposing secrets before redaction.

```mermaid
flowchart TD
    docs["Uploaded documents"] --> redact["Child-process<br/>convert + redact"]
    redact --> graphs["Audience named graphs<br/>(RDF 1.2 claims + quotes)"]
    graphs --> local["BM25, vector, and<br/>SPARQL retrieval"]
    graphs --> leiden["Leiden community<br/>reports (GraphRAG)"]
    local --> acl["Engine-enforced<br/>graph grants"]
    leiden --> acl
    acl --> answer["Cited local or<br/>global answer"]
```

- **Conversion and redaction:** Markdown, HTML, PDF, and Office files convert in an isolated Linux child process and run secret or personally identifiable information (PII) redaction before storage or model calls.
- **Audience named graphs:** public and internal documents occupy distinct graphs governed by engine-enforced read grants.
- **Span-cited RDF 1.2 claims:** each triple links via a reifier to [W3C PROV-O](https://www.w3.org/TR/prov-o/) `prov:wasDerivedFrom` and `spk:quote`. Claims are indexed for BM25 full-text search and [HNSW](https://arxiv.org/abs/1603.09320) vector lookup, using a Hierarchical Navigable Small World proximity graph for fast approximate nearest-neighbor search.
- **Leiden community reports:** GraphRAG clusters accepted entities (after entity resolution links mentions across documents that refer to the same real-world entity) using the Leiden graph-clustering algorithm and generates hierarchical summaries once review branches merge to `main`.

```trig
PREFIX ex:   <https://docs.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX spk:  <urn:x-sparkles:>

GRAPH <urn:docs:public> {
  ex:service-search ex:slaTarget "99.9%" .
  ex:claim-1 rdf:reifies <<( ex:service-search ex:slaTarget "99.9%" )>> ;
    prov:wasDerivedFrom ex:q1-status-report ;
    spk:quote "Search uptime target remains 99.9% for customer queries." .
}
```

## Queries, ingestion, and workbench

Ingestion, community builds, and grounded Ask run over HTTP on a live server:

```http
POST /api/v1/datasets/{ds}/ai/ingestions
POST /api/v1/datasets/{ds}/ai/graphrag/build
POST /api/v1/datasets/{ds}/ai/asks
```

Exact entity and quote lookups join BM25 full-text hits on `spk:quote` (via [Apache Jena `text:query`](https://jena.apache.org/documentation/query/text-query.html)) directly to typed RDF triples inside one SPARQL query:

```sparql
PREFIX spk:  <urn:x-sparkles:>
PREFIX text: <http://jena.apache.org/text#>

SELECT ?claim ?quote ?score WHERE {
  (?claim ?score ?quote) text:query (spk:quote "replica lag" 5) .
}
ORDER BY DESC(?score)
```

In `auto` Ask mode, thematic questions route to map-reduce over Leiden community reports (synthesizing partial answers from each relevant cluster summary and combining them into one final response) while specific lookups stay on local SPARQL. Explore's Communities view maps clusters beside their cited summaries.

![Explore overview showing seven GraphRAG communities with the selected report](../../images/explore-communities.png)

## Tradeoffs and limits

- **Model and feature settings:** extraction, Ask, and GraphRAG builds require configured model roles and enabled assistant or GraphRAG settings; BM25 and cited SPARQL queries run without a model.
- **Redaction defaults:** secret patterns run by default, while PII detectors are opt-in.
- **Report visibility:** reading community reports requires grants covering the build footprint (or a dedicated named report configuration per audience); restricted callers fall back to local SPARQL Ask.
- **Review-branch lag:** community summaries reflect newly ingested documents only after review branches merge to `main`.

## Demo preset and related guides

Open `/ui/datasets?demo=docqa-demo` on a running server to seed `docqa-demo` with public and internal claim graphs, a full-text index on `spk:quote`, starter queries, and a direct link to Search's Memory tab.

- [Agent memory, GraphRAG, and ingestion](../../features/agent-memory-and-graphrag.md)
- [MCP server and grounded Ask](../../features/mcp-and-ask.md)
- [Text, vector, entity, and spatial search](../../features/search-and-spatial.md)
- [Access control and security](../../deploy/access-control.md)
