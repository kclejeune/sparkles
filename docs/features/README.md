---
description: Capabilities of Sparkles across the web workbench, storage, versioning, SPARQL, search, graph analytics, reasoning, AI agents, and developer tools.
---

# Features

Sparkles combines an Apache Jena and Fuseki compatible RDF store with a browser workbench, versioned storage, incremental views, multi-modal search, OWL 2 reasoning, and AI tooling in one binary. For a compact status matrix across every subsystem, open the [feature index](../FEATURES.md).

## Web UI and workbench

- [UI tour and gallery](ui-tour.md) surveys the browser workbench at `/ui/` with screenshots across querying, graphs, ontologies, history, and administration.
- [Query, explore, and analytics](ui-query-and-explore.md) covers the SPARQL and GraphQL editors, visual query patterns, WebGL graph exploration, proofs, maps, and time sliders.
- [Ontology and schema workbench](ui-ontology-workbench.md) covers term browsing, OWL 2 ontology authoring, SKOS thesauri, visual SHACL shapes, stored mappings, and nested forms.
- [Datasets, branches, and admin](ui-datasets-and-admin.md) covers dataset management, demo presets, branch merges, release boards, sources, watches, and server administration.

## Data and storage

- [Storage, loading, and mappings](storage-and-loading.md) covers bulk loading, tabular and RML imports, compaction, storage quotas, and dataset integrity checks.
- [Versions and branches](versions-and-branches.md) covers numbered commits, point-in-time queries, named snapshots, zero-copy branches, three-way merges, change feeds, and Git sync.

## Query and analytics

- [SPARQL, protocols, and execution](sparql-and-execution.md) covers SPARQL 1.2, Jena ARQ extensions, federated queries, GraphQL, streaming execution, disk spill, and query plans.
- [Incremental views and live queries](incremental-views.md) covers Z-set materialized views, graph views, SSE and WebSocket deltas, and provenance witnesses.
- [Text, vector, entity, and spatial search](search-and-spatial.md) covers BM25 full-text, filtered HNSW vectors, hybrid search, ontology typeahead, and GeoSPARQL 1.1.
- [Paths and graph algorithms](paths-and-graph-algorithms.md) covers shortest-path search, CSR graph algorithms, batched write-back, and Arrow projection exports.

## Reasoning, AI, and tooling

- [Reasoning and rules](reasoning-and-rules.md), [OWL 2 classification](owl-classification.md), and [SHACL, ShEx, and write guards](validation-and-guards.md) cover inference and data validation.
- [MCP server and grounded Ask](mcp-and-ask.md) and [Agent memory, GraphRAG, and ingestion](agent-memory-and-graphrag.md) cover AI agents and cited knowledge extraction.
- [CLI, formatting, and linting](cli-and-formatting.md) and [Editor integration and LSP](editor-integration.md) cover terminal workflows and editor support.
