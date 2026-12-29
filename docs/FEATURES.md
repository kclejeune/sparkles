---
description: Concise capability index mapping every Sparkles feature area to its canonical feature guide, deployment guide, or reference page.
---

# Feature index

Sparkles is a single-writer RDF database built in Rust, preparing its `0.1.0` release. It
combines SPARQL 1.0 to 1.2 querying, OWL 2 reasoning, SHACL and ShEx validation, hybrid
search, versioned branches, AI agent memory, and a browser workbench over one core engine.
For hands-on onboarding, see [Quick start](get-started/quick-start.md); for hard caps and
unsupported modes, see [Limits and tradeoffs](reference/limits.md).

## Web workbench

| Capability | Scope | Guide |
|---|---|---|
| Responsive workbench and command palette | Browser UI at `/ui/` with `Ctrl+K` navigation, dark and light themes, and demo dataset presets. | [UI tour and gallery](features/ui-tour.md) |
| Query, explore, and visual analytics | SPARQL editor with synced Pattern pane, live profiler, WebGL graph explorer, lenses, maps, and embedding scatter plots. | [Query, explore, and analytics](features/ui-query-and-explore.md) |
| Ontology, SKOS, and shape curation | Asserted and inferred class trees, Manchester frames, DL Query, SKOS thesaurus, visual SHACL editor, and nested forms. | [Ontology and schema workbench](features/ui-ontology-workbench.md) |
| Dataset, branch, and server admin | Dataset views, branch graphs, three-way merge conflict resolver, release board, watches, Ask console, and admin panels. | [Datasets, branches, and admin](features/ui-datasets-and-admin.md) |

## Storage and versioning

| Capability | Scope | Guide |
|---|---|---|
| Columnar storage and bulk loading | Seven compressed permutations, WAL v3 with group commit, online compaction, quotas, CSVW, and R2RML/RML/YARRRML imports. Function maps support RDF 1.2 directional literals. | [Storage, loading, and mappings](features/storage-and-loading.md) |
| Commits, snapshots, and time travel | Gap-free monotonic commits, read receipts, point-in-time queries, named snapshot pins, change feeds, and diffs. | [Versions and branches](features/versions-and-branches.md) |
| Zero-copy branches, gates, and Git | Isolated branches sharing immutable base files, three-way merges, required gate suites, RDF Patch, `.spkx` archives, and Git sync. | [Versions and branches](features/versions-and-branches.md) |
| Storage engine internals | 64-bit tagged term IDs, Format 5, 6, and 7 layouts, S3 segment tiering, and cold-read prefetching. | [Storage engine](reference/architecture/storage-engine.md) |

## Querying, search, and graphs

| Capability | Scope | Guide |
|---|---|---|
| SPARQL 1.0 to 1.2 and protocols | Full SPARQL query and update, Jena ARQ extensions, federated `SERVICE` caching, GraphQL, read-only openCypher, and Bolt. | [SPARQL, protocols, and execution](features/sparql-and-execution.md) |
| Streaming execution and disk spill | Unified pull-cursor execution, cost-based DPccp join ordering, memory admission budgets, and optional encrypted disk spill. | [Query planner and executor](reference/architecture/query-engine.md) |
| Incremental views and live queries | Z-set materialized table and graph views updated on commit with SSE and WebSocket delta streams. | [Incremental views and live queries](features/incremental-views.md) |
| Full-text, vector, entity, and spatial search | Tantivy BM25F with CJK and Thai analyzers, filtered quantized HNSW vectors, typo-tolerant typeahead, and GeoSPARQL 1.1. | [Text, vector, entity, and spatial search](features/search-and-spatial.md) |
| Shortest paths and graph algorithms | Reifier-weighted `SERVICE path:search`, CSR algorithms (PageRank, Leiden, Louvain, betweenness, FastRP, node2vec), and Arrow export. | [Paths and graph algorithms](features/paths-and-graph-algorithms.md) |

## Reasoning and validation

| Capability | Scope | Guide |
|---|---|---|
| Forward and query-time reasoning | Incremental RDFS, OWL 2 RL, Jena rules, Datalog, DL-safe SWRL, RDFS on read, demand derivation, and OWL 2 QL rewriting. | [Reasoning and rules](features/reasoning-and-rules.md) |
| Explanations and entailment diffs | Derivation proof trees (`Why` and `Why not`), minimal inconsistency justifications, and commit-to-commit entailment diffs. | [Reasoning and rules](features/reasoning-and-rules.md) |
| OWL 2 classification and ROBOT | Tiered EL, Horn-SHIQ, and bounded DL classification, Manchester DL queries, locality modules, and ROBOT command chains. | [OWL 2 classification](features/owl-classification.md) |
| SHACL, ShEx, and write guards | Pre-commit SHACL, ShEx 2.2, and combined write guards, dry-run previews, OWL-compiled guards, quality history, and schema discovery. | [SHACL, ShEx, and write guards](features/validation-and-guards.md) |

## AI, tooling, and operations

### AI, CLI, and editors

| Capability | Scope | Guide |
|---|---|---|
| MCP server and grounded Ask | Stdio and Streamable HTTP MCP profiles with OAuth 2.1, plain-language Ask with verified SPARQL citations, and approval queues. | [MCP server and grounded Ask](features/mcp-and-ask.md) |
| Agent memory, GraphRAG, and ingestion | Cited PROV-O RDF 1.2 memory without an LLM, valid-time claims, Markdown/Office/PDF ingestion, durable jobs, and community reports. | [Agent memory, GraphRAG, and ingestion](features/agent-memory-and-graphrag.md) |
| CLI, formatting, and linting | Single-binary local and remote tools, Jena-compatible file utilities, `.sparklesfmt.toml` formatter, and semantic linter with auto-fixes. | [CLI, formatting, and linting](features/cli-and-formatting.md) |
| Editor integration and LSP | Stdio language server (`sparkles tools lsp`) providing diagnostics, formatting, quick fixes, and live schema completions. | [Editor integration and LSP](features/editor-integration.md) |

### Libraries and operations

| Capability | Scope | Guide |
|---|---|---|
| Embedded libraries and HTTP clients | Native in-process bindings for Rust, Python (`sparkles.aio`, Arrow), Node.js (RDF/JS), and JVM (Apache Jena) plus HTTP clients. | [Libraries overview](reference/libraries/README.md) |
| Server configuration | Versioned JSONC and YAML files compose disjoint sections. The CLI validates them and shows the source of each setting. | [Configuration](USAGE.md#deployment-limits) |
| Packaging and deployment | Single binary, Debian and OCR Docker images, Compose, single-replica Kubernetes Helm chart, NixOS, and Home Manager modules. | [Choose a deployment](deploy/choose-a-deployment.md) |
| Configuration, security, and TLS | Layered locked settings, [online sealing key rotation](USAGE.md#rotating-the-sealing-key-online), post-quantum hybrid TLS 1.3, mTLS/PKCS#11, OIDC, tokens, and engine-enforced grants. | [Access control and security](deploy/access-control.md) |
| Backups, replication, and monitoring | Encrypted, deduplicated local or S3 backups preserve dataset settings and quarantine external actions. Sparkles supports asynchronous `main` read replicas, readiness probes, Prometheus, OpenTelemetry and webhooks. | [Backup, restore, and replication](deploy/backup-and-replication.md) |
| Reference lookup and benchmarks | Full CLI, HTTP API, configuration, standards, limits, architecture essays, and peer engine benchmarks. | [Reference overview](reference/README.md) |
