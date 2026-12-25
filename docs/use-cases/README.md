---
description: Five engineering domains solved with typed RDF graphs, formal reasoning, provenance and versioned snapshots.
---

# Use cases

Typed RDF graphs, formal logic, RDF 1.2 reifiers and commit-pinned snapshots handle
problems where schema drift, transitive links or provenance break relational tables and
plain vector stores.

Open **Load a demo dataset** on `/ui/datasets` to seed any preset below with starter
queries and guided tours (`ops-demo` covers both software operations and agent memory).
See the [workbench guide](../guides/workbench.md#administration).

![Load a demo dataset dialog listing the four demo presets and dataset options.](../images/ui-demo-presets-dialog.png)

## Agents and documents

- **[Cited agent memory](agent-memory.md):** per-source named graphs with RDF 1.2 PROV-O
  reifiers, supersession chains, review gating and point-in-time replay.
- **[Document QA with GraphRAG](document-qa-graphrag.md):** span-cited claims in
  audience-scoped graphs combining BM25, vectors and Leiden community reports.

## Linked systems and models

- **[Software operations and advisory triage](software-operations.md):** dependency and
  alias traversal across services, staged patch branches and pre-patch exposure audits.
- **[Biomedical ontology curation](biomedical-ontology.md):** OWL 2 classification, DL
  Query, unsatisfiability proofs and SHACL release gates in one store.
- **[Geospatial asset and network analytics](geospatial-network.md):** GeoSPARQL
  proximity lookups chained into weighted RDF 1.2 shortest-path routing.
