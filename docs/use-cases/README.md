---
description: Five engineering domains where typed RDF graphs, formal reasoning, provenance, and versioned snapshots solve problems that break conventional stores.
---

# Use cases

Typed RDF graphs, formal logic, RDF 1.2 reifiers, and commit-pinned snapshots solve
problems where schema drift, transitive structure, or provenance breaks relational tables
and plain vector stores. Each page outlines the domain problem, the graph model, the
queries and workbench views, and its limits.

**Load a demo dataset** on the web console's Datasets page loads small datasets for these
examples with prefilled starter queries and guided tours. The software operations demo
covers cited agent memory as well. See the [workbench
guide](../guides/workbench.md#administration).

![Load a demo dataset dialog listing the four demo presets and dataset options.](../images/ui-demo-presets-dialog.png)

## Agents and documents

- **[Cited agent memory](agent-memory.md):** models agent claims, source IRIs, verbatim
  quotes, and supersession chains in per-source graphs with RDF 1.2 PROV-O reifiers.
  Blocks undeclared predicates before commit, stamps invalidation times on replaced facts,
  and replays earlier commits.
- **[Document question answering with GraphRAG](document-qa-graphrag.md):** models
  extracted claims, document revisions, verbatim spans, and audience boundaries in named
  graphs. Joins BM25 quote hits to triples, summarizes themes with Leiden reports, and
  enforces graph grants inside the query engine.

## Linked systems and models

- **[Software operations and advisory triage](software-operations.md):** models services,
  owners, transitive dependencies, scanner aliases, and advisories in one versioned graph.
  Traces dependency chains with shortest-path search, stages patches on zero-copy
  branches, and audits pre-patch exposure from pinned snapshots.
- **[Biomedical ontology curation and release validation](biomedical-ontology.md):**
  models disease and anatomy hierarchies, transitive part-whole relations, property chains,
  and disjointness as OWL 2 axioms. Recomputes inferred parents, catches unsatisfiable
  classes before merge, and validates release labels with SHACL.
- **[Geospatial asset and network analytics](geospatial-network.md):** models substation
  coordinates as GeoSPARQL geometries beside feeders carrying RDF 1.2 distance weights.
  Locates the nearest substation with a Hilbert R-tree and routes reserve power by
  shortest weighted path in one query.
