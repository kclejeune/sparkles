---
description: Worked examples of problems that fit a versioned RDF graph with reasoning, search, provenance, and access control.
---

# Use cases

A versioned graph with an ontology helps when several sources describe the same things, when a logical definition changes query answers, or when every claim needs an auditable source. Each worked use case starts from where conventional stores fail, walks through a runnable example, and links to the underlying guides.

## Agents and documents

- **[Cited agent memory](agent-memory.md):** record agent observations in per-source graphs with RDF 1.2 PROV-O reifiers, supersede drifted claims, and audit past states without overwriting history.
- **[Document question answering with GraphRAG](document-qa-graphrag.md):** pair span-verified RDF 1.2 claims, BM25 retrieval, and Leiden community reports with engine-enforced graph grants for separate audiences.

## Linked systems and models

- **[Software operations and advisory triage](software-operations.md):** trace vulnerability blast radius across transitive dependencies and package aliases, stage patches on branches, and audit pre-incident snapshots.
- **[Biomedical ontology curation and release validation](biomedical-ontology.md):** classify OWL 2 edits on demand, answer Manchester DL queries, catch unsatisfiable classes early, and enforce SHACL release checks.
- **[Geospatial asset and network analytics](geospatial-network.md):** combine GeoSPARQL nearest-neighbor indexing with weighted RDF 1.2 path search in one query snapshot.

## Archived example

The [museum catalog](../examples/museum/README.md) corrects a disputed attribution on a branch and keeps both answers explainable. It still runs on a local store.
