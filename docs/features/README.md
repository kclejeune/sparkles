---
description: Capabilities of Sparkles across the web workbench, storage, versioning, SPARQL, search, graph analytics, reasoning, AI agents, and developer tools.
---

# Features

Sparkles combines an Apache Jena and Fuseki compatible RDF store with a browser workbench, versioned storage, incremental views, multi-modal search, OWL 2 reasoning, and AI tooling in one binary. For a compact status matrix across every subsystem, open the [feature index](../FEATURES.md).

## Web workbench

- [UI tour and gallery](ui-tour.md): screenshot gallery across querying, graphs, ontologies, history, and administration at `/ui/`.
- [Query, explore, and analytics](ui-query-and-explore.md): SPARQL and GraphQL editors, visual query patterns, WebGL graph exploration, proofs, maps, and time sliders.
- [Ontology and schema workbench](ui-ontology-workbench.md): term browsing, OWL 2 ontology authoring, SKOS thesauri, visual SHACL shapes, stored mappings, and nested forms.
- [Datasets, branches, and admin](ui-datasets-and-admin.md): dataset management, demo presets, branch merges, release boards, sources, watches, and server administration.

## Storage and versioning

- [Storage, loading, and mappings](storage-and-loading.md): bulk loading, tabular and RML imports, compaction, storage quotas, and dataset integrity checks.
- [Versions and branches](versions-and-branches.md): numbered commits, point-in-time queries, named snapshots, zero-copy branches, three-way merges, change feeds, and Git sync.

## Query, search, and graphs

- [SPARQL, protocols, and execution](sparql-and-execution.md): SPARQL 1.2, Jena ARQ extensions, federated queries, GraphQL, streaming execution, disk spill, and query plans.
- [Incremental views and live queries](incremental-views.md): Z-set materialized views, graph views, SSE and WebSocket deltas, and provenance witnesses.
- [Text, vector, entity, and spatial search](search-and-spatial.md): BM25 full-text, filtered HNSW vectors, hybrid search, ontology typeahead, and GeoSPARQL 1.1.
- [Paths and graph algorithms](paths-and-graph-algorithms.md): shortest-path search, CSR graph algorithms, batched write-back, and Arrow projection exports.

## Reasoning, AI, and tooling

- [Reasoning and rules](reasoning-and-rules.md), [OWL 2 classification](owl-classification.md), and [SHACL, ShEx, and write guards](validation-and-guards.md): inference, ontology classification, and write-time validation.
- [MCP server and grounded Ask](mcp-and-ask.md) and [Agent memory, GraphRAG, and ingestion](agent-memory-and-graphrag.md): MCP tools, grounded Q&A, cited memory, and document ingestion.
- [CLI, formatting, and linting](cli-and-formatting.md) and [Editor integration and LSP](editor-integration.md): terminal utilities, formatting, linting, and editor language server setup.
