---
description: Five worked knowledge-graph blueprints tying RDF 1.2, SPARQL, OWL 2 reasoning, SHACL validation, and versioned snapshots together.
---

# 7. Applied use cases

Chapters 1 through 6 introduced triples, RDF 1.2 provenance, SPARQL, RDFS and OWL axioms, deterministic reasoning, and SHACL or ShEx validation on one small service catalog. These five domain blueprints combine those building blocks into complete systems where schema drift, multi-hop paths, or auditability break flat tables and chunk-only vector stores.

Open **Load a demo dataset** at `/ui/datasets` on a running Sparkles server to seed any preset below with starter queries and guided browser tours (`ops-demo` powers both software operations and agent memory). See [Datasets, branches, and admin](../../features/ui-datasets-and-admin.md).

![Load a demo dataset dialog listing the four demo presets and dataset options.](../../images/ui-demo-presets-dialog.png)

## Agents and documents

- **[Cited agent memory](agent-memory.md):** per-source named graphs with RDF 1.2 PROV-O reifiers, supersession chains, review inboxes, and point-in-time replay.
- **[Document QA and GraphRAG](document-qa-graphrag.md):** span-cited claims in audience-scoped graphs combining BM25, vectors, and Leiden community reports.

## Linked systems and models

- **[Software operations](software-operations.md):** dependency and alias traversal across services, staged patch branches, and pre-patch exposure audits.
- **[Biomedical ontologies](biomedical-ontology.md):** OWL 2 classification, Manchester DL Query, unsatisfiability proofs, and SHACL release gates in one store.
- **[Geospatial networks](geospatial-network.md):** GeoSPARQL proximity lookups chained into weighted RDF 1.2 shortest-path routing.
