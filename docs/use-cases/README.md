---
description: Five engineering domains where typed RDF graphs, formal reasoning, provenance, and versioned snapshots solve problems that break conventional stores.
---

# Use cases

Typed RDF graphs, formal logic, RDF 1.2 reifiers, and commit-pinned snapshots solve
problems where schema drift, transitive structure, or provenance breaks relational tables
and plain vector stores. Each page outlines the domain problem, the graph model, the
queries and workbench views Sparkles provides, and its limits.

**Load a demo dataset** on the web console's Datasets page loads small versions of these
examples with starter queries, without the command line. The demo for software operations
also covers agent memory. See the [workbench
guide](../guides/workbench.md#administration).

## Agents and documents

- **[Cited agent memory](agent-memory.md):** models agent claims, source IRIs, verbatim
  quotes, and supersession chains in per-source graphs with RDF 1.2 PROV-O reifiers.
  Blocks undeclared predicates before commit, stamps invalidation times on replaced facts,
  and replays earlier commits for audits.
- **[Document question answering with GraphRAG](document-qa-graphrag.md):** models
  extracted claims, document revisions, verbatim spans, and audience boundaries in
  separate named graphs. Joins BM25 quote hits to structured triples, summarizes
  cross-document themes with Leiden reports, and enforces graph grants inside the query
  engine.

## Linked systems and models

- **[Software operations and advisory triage](software-operations.md):** models services,
  owners, transitive library dependencies, scanner aliases, and advisories in one
  versioned graph. Traces exact dependency and alias chains with shortest-path search,
  isolates patches on zero-copy branches, and audits pre-patch exposure from pinned
  snapshots.
- **[Biomedical ontology curation and release validation](biomedical-ontology.md):**
  models disease and anatomy class hierarchies, transitive part-whole relations, property
  chains, and disjointness as OWL 2 axioms. Recomputes inferred parents on edit, catches
  unsatisfiable classes before merge, and validates release labels with SHACL shapes.
- **[Geospatial asset and network analytics](geospatial-network.md):** models substation
  coordinates as GeoSPARQL geometries beside directed feeders carrying RDF 1.2 distance
  weights. Locates the substation closest to a fault with a Hilbert R-tree and routes
  reserve power by shortest weighted path in one snapshot query.
