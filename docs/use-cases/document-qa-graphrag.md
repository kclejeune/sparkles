---
description: Answer document questions with span-verified RDF 1.2 claims, BM25 and GraphRAG community reports, and engine-enforced audience scoping.
---

# Document question answering with GraphRAG

Questions over document collections fail when a team needs both verbatim citations for
specific facts and synthesis across dozens of reports without leaking restricted sources.
Sparkles stores extracted claims with exact quotes inside audience-scoped named graphs,
indexes them for ranked full-text and vector search, and builds hierarchical community
summaries under access control.

## The problem

Chunk-only vector RAG and untyped full-text indexes break down whenever citation accuracy,
corpus synthesis, and access boundaries must hold together. Top-k similarity search pulls
isolated paragraphs and misses themes spread across many documents, while pasting loose
chunks into prompts detaches each claim from its source revision. Post-retrieval filtering
also lets restricted facts bleed into shared summaries or aggregate counts, and forwarding
raw uploads to external models risks exposing secrets before redaction runs.

## The graph model

How do extracted claims stay traceable to their source passages while respecting reader
permissions?

```mermaid
flowchart TD
    docs["Uploaded documents"] --> redact["Conversion and redaction"]
    redact --> graphs["Audience named graphs (RDF 1.2 claims + quotes)"]
    graphs --> local["BM25, vector, and SPARQL retrieval"]
    graphs --> leiden["Leiden community reports (GraphRAG)"]
    local --> acl["Engine-enforced graph grants"]
    leiden --> acl
    acl --> answer["Cited local or global answer"]
```

- **Conversion and redaction:** uploaded files convert to Markdown in a memory-bounded
  process and pass secret or personal-data redaction before claim extraction runs.
- **Audience-scoped named graphs:** public reports and internal postmortems land in
  separate named graphs (such as `urn:docs:public` and `urn:docs:internal`) governed by
  engine-enforced read grants.
- **RDF 1.2 span-cited claims:** each extracted triple carries a reifier linking to its
  document revision (`prov:wasDerivedFrom`) and verbatim quote (`spk:quote`), indexed for
  BM25 full-text and HNSW vector lookup.
- **Leiden community reports:** hierarchical graph clustering builds cross-document
  summaries for broad thematic questions once review branches merge to `main`.

```trig
GRAPH <urn:docs:public> {
  ex:service-search ex:slaTarget "99.9%" .
  ex:claim-1 rdf:reifies <<( ex:service-search ex:slaTarget "99.9%" )>> ;
    prov:wasDerivedFrom ex:q1-status-report ;
    spk:quote "Search uptime target remains 99.9% for customer queries." .
}
```

## Answers and workbench view

- **Span-verified hybrid search:** joins BM25 or vector hits on `spk:quote` directly to
  typed RDF triples, returning structured facts alongside their exact source passage.
- **Local and global routing:** answers entity lookups and counts with checked SPARQL and
  routes corpus-wide synthesis through map-reduce over Leiden community reports.
- **Engine-enforced audience isolation:** evaluates graph grants inside the query engine
  so restricted graphs stay invisible across SPARQL, full-text search, and Ask history.
- **Review-branch staging:** writes ingested claim proposals onto a review branch first so
  curators audit extractions before summaries incorporate them.

Explore displays the Leiden communities alongside each generated report and its member
entities for audit.

![Explore overview showing seven GraphRAG communities with the selected report](../images/explore-communities.png)

## Limits

- **Model and build setup:** document ingestion and Ask require `assistant.enabled`,
  `assistant.ingest`, and a configured model role, and global community answers
  additionally require `graphrag.enabled` and a completed GraphRAG build.
- **Redaction defaults:** built-in secret patterns run by default during server ingestion,
  while optional personal-data detectors must be enabled explicitly in configuration.
- **Report visibility:** reading GraphRAG community reports requires grants covering the
  entire build footprint; callers without report access fall back to local SPARQL Ask over
  their visible graphs.
- **Review branch lag:** automatic ingestion stages claims on a review branch by default,
  so community summaries reflect new documents only after those branches merge into
  `main`.

## Local preview and guides

### Workbench demo

Start a local server (source builds require the optional UI build for `/ui/`):

```sh
sparkles serve
```

Open [http://localhost:3030/ui/datasets?demo=docqa-demo](http://localhost:3030/ui/datasets?demo=docqa-demo)
to launch the **Document question answering** preset in **Load a demo dataset**. **Load
demo data** creates the `docqa-demo` dataset with the public and internal named graphs,
span-cited claims, and a full-text index on `urn:x-sparkles:quote`, then offers three
prefilled starter queries and a **See what is known about Search** link to Explore's
Memory tab. Ask answers and Leiden community reports still require the assistant and
GraphRAG settings listed under Limits.

- **Every claim with its passage:** shows each fact with its audience, source document,
  and quoted passage.
- **What the public documents say:** reads claims from the public graph alone, as an
  external reader would.
- **Search the passages for "replica lag":** ranks the quoted passages with full-text
  search and returns the claims behind them.

### Related guides

- [Document ingestion](../ai/graphrag-and-ingestion.md#document-ingestion) covers file
  conversion, redaction settings, and claim-proposal mode.
- [Community reports (GraphRAG)](../ai/graphrag-and-ingestion.md#community-reports-graphrag)
  details Leiden clustering, budgets, and incremental refresh.
- [Questions in plain language](../ai/README.md#questions-in-plain-language) explains Ask
  grounding, local versus global routing, and repair switches.
- [Full-text search](../search/README.md#full-text-search) covers BM25 indexing, stemmers,
  and hybrid search with vectors.
- [Graph and triple protections](../server/README.md#graph-and-triple-protections)
  documents audience grants and triple-level masking.
