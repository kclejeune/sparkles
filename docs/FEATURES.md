---
description: Concise capability index mapping every Sparkles feature area to its canonical feature guide, deployment guide, or reference page.
---

# Feature index

Sparkles 0.1.1-rc.3 is a single-writer RDF database built in Rust. It
combines SPARQL 1.0 to 1.2 querying, OWL 2 reasoning, SHACL and ShEx validation, hybrid
search, versioned branches, AI agent memory, and a browser workbench over one core engine.
Follow the [Quick start](get-started/quick-start.md) for a first run, or read
[Limits and tradeoffs](reference/limits.md) for hard caps and unsupported modes.

## Web workbench

| Capability | Scope |
|---|---|
| [Responsive workbench and command palette](features/ui-tour.md) | Browser UI at `/ui/` with `Ctrl+K` navigation, light/dark themes, and demo presets. |
| [Dashboards](features/ui-query-and-explore.md#dashboards) | Versioned dashboards over queries and views with viewer-scoped access, global time controls and read-only provisioned definitions. |
| [Query, explore, and visual analytics](features/ui-query-and-explore.md) | SPARQL editor, synced Pattern pane, profiler, WebGL graph, lenses, maps, and scatter plots. |
| [Ontology, SKOS, and shape curation](features/ui-ontology-workbench.md) | Asserted/inferred class trees, Manchester frames, DL Query, SKOS thesaurus, SHACL editor, and forms. |
| [Dataset, branch, and server admin](features/ui-datasets-and-admin.md) | Dataset views, branches, three-way merge resolver, release board, watches, Ask, and admin panels. |

## Storage and versioning

| Capability | Scope |
|---|---|
| [Columnar storage and bulk loading](features/storage-and-loading.md) | Seven compressed quad indexes, group-commit WAL, online compaction, quotas, CSVW, R2RML/RML/YARRRML, and RDF 1.2. |
| [Commits, snapshots, and time travel](features/versions-and-branches.md) | Gap-free commits, read receipts, point-in-time queries, snapshot pins, change feeds, and diffs. |
| [Zero-copy branches, gates, and Git](features/versions-and-branches.md) | Isolated branches, three-way merges, gate suites, RDF Patch, `.spkx` archives, and Git sync. |
| [Source registries](API.md#source-registries) | Built-in and configured registries of ontologies and datasets can be browsed, read from a mirror or disabled. The bundled vocabularies need no network. |
| [Pinning on first use](API.md#trust-on-first-use) | The server can download a file without a published checksum once, on request, and record its SHA-256 digest. Every later load is verified against it. |
| [Storage engine internals](reference/architecture/storage-engine.md) | 64-bit tagged term IDs, Formats 5–7, S3 tiering, and cold-read prefetching. |

## Querying, search, and graphs

| Capability | Scope |
|---|---|
| [SPARQL 1.0 to 1.2 and protocols](features/sparql-and-execution.md) | Full SPARQL query and update, Jena ARQ extensions, federated `SERVICE` caching, GraphQL, read-only openCypher, and Bolt. |
| [Streaming execution and disk spill](reference/architecture/query-engine.md) | Streaming cursor execution, cost-based join ordering, memory budgets, and optional encrypted disk spill. |
| [Incremental views and live queries](features/incremental-views.md) | Materialized table and graph views updated incrementally on commit with SSE and WebSocket change streams. |
| [Full-text, vector, entity, and spatial search](features/search-and-spatial.md) | Tantivy BM25F with CJK and Thai analyzers, filtered quantized HNSW vectors, typo-tolerant typeahead, and GeoSPARQL 1.1. |
| [Shortest paths and graph algorithms](features/paths-and-graph-algorithms.md) | Weighted shortest paths via `SERVICE path:search`, PageRank, community detection, centrality, node embeddings, and Arrow export. |

## Reasoning and validation

| Capability | Scope |
|---|---|
| [Forward and query-time reasoning](features/reasoning-and-rules.md) | Incremental RDFS, OWL 2 RL, Jena rules, Datalog, DL-safe SWRL, RDFS on read, demand derivation, and QL rewriting. |
| [Explanations and entailment diffs](features/reasoning-and-rules.md) | Proof trees (`Why` and `Why not`), minimal inconsistency justifications, and entailment diffs. |
| [OWL 2 classification and ROBOT](features/owl-classification.md) | Tiered EL, Horn-$\mathcal{SHIQ}$, and bounded DL classification, DL queries, locality modules, and ROBOT chains. |
| [SHACL, ShEx, and write guards](features/validation-and-guards.md) | Pre-commit SHACL, ShEx 2.2, write guards, dry-run previews, OWL-compiled guards, quality history, and schema discovery. |

## AI, tooling, and operations

### AI, CLI, and editors

| Capability | Scope |
|---|---|
| [MCP server and grounded Ask](features/mcp-and-ask.md) | Stdio/HTTP MCP with OAuth 2.1, Ask with verified SPARQL citations, and approval queues. |
| [Agent memory, GraphRAG, and ingestion](features/agent-memory-and-graphrag.md) | Cited PROV-O memory without an LLM, valid-time claims, document ingestion, jobs, and reports. |
| [CLI, formatting, and linting](features/cli-and-formatting.md) | Local/remote CLI, Jena-compatible utilities, `.sparklesfmt.toml` formatter, and semantic linter with auto-fixes. |
| [Editor integration and LSP](features/editor-integration.md) | Stdio LSP (`sparkles tools lsp`) for diagnostics, formatting, quick fixes, and schema completions. |

### Libraries and operations

| Capability | Scope |
|---|---|
| [Embedded libraries and HTTP clients](reference/libraries/README.md) | In-process Rust, Python (`sparkles.aio`, Arrow), Node.js (RDF/JS), and JVM (Jena) bindings plus HTTP. |
| [Desktop workspaces](../desktop/README.md#included-features) | Local workspaces run Ask, memory, ingestion, Cypher, mappings and backups in process. Local inference, OCR and network listeners are left out. |
| [Desktop recovery](../desktop/README.md#local-recovery) | Native confirmation protects preference reset and data removal in workspaces that Desktop created and owns. |
| [Desktop updates](../desktop/README.md#updates) | Opt-in checks verify signed releases before installation. Package manager installations show the upgrade command. |
| [Workbench launch](USAGE.md#workbench-launch) | Desktop and the CLI share [saved logins](USAGE.md#saved-logins) and recognize [running local owners](USAGE.md#running-local-owners). |
| [Server configuration](USAGE.md#deployment-limits) | JSONC/YAML files define [named CLI instances](USAGE.md#named-instances) and [published workbenches](deploy/configure.md#published-workbenches). Each hostname authenticates its own browser session. The CLI and [Desktop](../desktop/README.md#storage-layout) share native and XDG configuration discovery. |
| [Offline mode](USAGE.md#offline-mode) | One switch refuses every outbound request, and stored source files keep loading. [Another](API.md#kill-switches) turns off the AI features that call a provider but not in-process embedding models. |
| [Packaging and deployment](deploy/choose-a-deployment.md) | Single binary, Debian/OCR Docker images, Compose, Helm chart, NixOS, and Home Manager. |
| [Security, TLS, and access control](deploy/access-control.md) | Pinned settings, [online sealing key rotation](USAGE.md#rotating-the-sealing-key-online), hybrid TLS 1.3, mTLS/PKCS#11, OIDC, tokens, and grants. |
| [Backups, replication, and monitoring](deploy/backup-and-replication.md) | Encrypted local/S3 backups, async `main` replicas, readiness probes, Prometheus, OpenTelemetry, and webhooks. |
| [Reference lookup and benchmarks](reference/README.md) | CLI, HTTP API, configuration, standards, limits, architecture essays, and peer benchmarks. |
