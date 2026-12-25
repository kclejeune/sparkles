---
description: Answer document questions with span-verified RDF 1.2 claims, BM25 and GraphRAG community reports and engine-enforced audience scoping.
---

# Document question answering with GraphRAG

Document Q&A needs both verbatim citations for specific facts and synthesis across many
reports without leaking restricted sources. Sparkles stores extracted claims and exact
quotes in audience-scoped named graphs, indexed for BM25, vectors and community reports.

## Problem

Chunk-only vector RAG retrieves isolated paragraphs, loses corpus-wide themes and detaches
claims from source revisions. Post-retrieval filtering leaks restricted facts into shared
summaries or counts, and sending raw uploads to models risks exposing secrets before
redaction.

## Graph model

Uploaded documents pass redaction into audience-scoped graphs before local retrieval and
community clustering run under engine-enforced grants.

```mermaid
flowchart TD
    docs["Uploaded documents"] --> redact["Conversion and redaction"]
    redact --> graphs["Audience named graphs (RDF 1.2 claims + quotes)"]
    graphs --> local["BM25, vector and SPARQL retrieval"]
    graphs --> leiden["Leiden community reports (GraphRAG)"]
    local --> acl["Engine-enforced graph grants"]
    leiden --> acl
    acl --> answer["Cited local or global answer"]
```

- **Conversion and redaction:** files convert to Markdown and run secret or personal-data
  redaction before claim extraction.
- **Audience named graphs:** public and internal documents occupy separate graphs governed
  by engine-enforced read grants.
- **Span-cited RDF 1.2 claims:** each triple links via a reifier to `prov:wasDerivedFrom`
  and `spk:quote`, indexed for BM25 and HNSW vectors.
- **Leiden community reports:** clustering summarizes cross-document themes once review
  branches merge to `main`.

```trig
GRAPH <urn:docs:public> {
  ex:service-search ex:slaTarget "99.9%" .
  ex:claim-1 rdf:reifies <<( ex:service-search ex:slaTarget "99.9%" )>> ;
    prov:wasDerivedFrom ex:q1-status-report ;
    spk:quote "Search uptime target remains 99.9% for customer queries." .
}
```

## Queries and workbench

- **Span-verified hybrid search:** joins BM25 or vector hits on `spk:quote` to typed RDF
  triples with exact passages.
- **Local and global routing:** routes entity lookups to checked SPARQL and thematic
  questions to Leiden community reports.
- **Review-branch staging:** writes extracted claim proposals onto a review branch before
  merging into `main`.

![Explore overview showing seven GraphRAG communities with the selected report](../images/explore-communities.png)

## Status and limits

- **Configuration requirements:** ingestion and Ask require `assistant.enabled`,
  `assistant.ingest` and a configured model role; global answers also require
  `graphrag.enabled` and a finished build.
- **Redaction defaults:** secret patterns run by default; personal-data detectors are
  opt-in.
- **Report visibility:** reading reports requires grants covering the full build
  footprint; restricted callers fall back to local SPARQL Ask.
- **Review-branch lag:** summaries reflect new documents only after review branches merge
  to `main`.

## Demo and guides

Start a server with UI assets, then open
[http://localhost:3030/ui/datasets?demo=docqa-demo](http://localhost:3030/ui/datasets?demo=docqa-demo)
to load `docqa-demo`. It seeds public and internal claim graphs with a full-text index on
`urn:x-sparkles:quote`, starter queries (all claims, public claims, BM25 search for
`"replica lag"`) and a link to Search's Memory tab. Ask and community reports still
require the settings above.

```sh
sparkles serve
```

- [Document ingestion](../ai/graphrag-and-ingestion.md#document-ingestion)
- [Community reports (GraphRAG)](../ai/graphrag-and-ingestion.md#community-reports-graphrag)
- [Questions in plain language](../ai/README.md#questions-in-plain-language)
- [Full-text search](../search/README.md#full-text-search)
- [Graph and triple protections](../server/README.md#graph-and-triple-protections)
