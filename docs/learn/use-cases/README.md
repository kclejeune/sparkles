---
description: Five worked knowledge-graph blueprints tying RDF 1.2, SPARQL, OWL 2 reasoning, SHACL validation, and versioned snapshots together.
---

# 9. Applied use cases

These five domain architectures combine RDF 1.2 provenance, SPARQL, OWL 2 reasoning, SHACL validation, and ontology alignment for workloads where schema drift, multi-hop paths, or auditability break flat tables and chunk-only vector stores (text-chunk embedding stores).

Open **Load a demo dataset** at `/ui/datasets` on a running Sparkles server to seed any preset below with starter queries and guided browser tours (`ops-demo` powers both software operations and agent memory). See [Datasets, branches, and admin](../../features/ui-datasets-and-admin.md).

![Load a demo dataset dialog listing the four demo presets and dataset options.](../../images/ui-demo-presets-dialog.png)

## Agents and documents

- **[Cited agent memory](agent-memory.md):** per-source named graphs with RDF 1.2 PROV-O (Provenance Ontology) reifiers, revision chains, review inboxes, and point-in-time replay.
- **[Document QA and GraphRAG](document-qa-graphrag.md):** span-cited claims in audience-scoped graphs combining BM25 lexical ranking, semantic vectors, and Leiden community reports for graph-structured retrieval-augmented generation (GraphRAG).

## Linked systems and models

- **[Software operations](software-operations.md):** dependency and alias traversal across services, staged patch branches, and pre-patch exposure audits.
- **[Biomedical ontologies](biomedical-ontology.md):** OWL 2 classification, Manchester Description Logic (DL) queries, unsatisfiability proofs, and SHACL release gates in one store.
- **[Geospatial networks](geospatial-network.md):** OGC GeoSPARQL proximity lookups chained into weighted RDF 1.2 shortest-path routing.
