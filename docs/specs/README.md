# Feature specs

These design specs cover Sparkles capabilities and application data profiles beyond its
core port of Apache Jena, Fuseki and QLever's engine. Each spec is written before
implementation from public standards, published papers, the Sparkles codebase, and the
documentation and permissively licensed code of other projects. The
[provenance index](PROVENANCE.md) locates each spec's source and dependency records.

Each spec has a landing page giving its status, shipped phases and links to user guides.
Its design closes with an **Outcome** section summarizing what shipped, material
departures from the design and remaining work. Larger delivery records live in a linked
`OUTCOME.md` with implementation decisions, conformance results, measurements and deferred
work. Original designs are kept as written; where code and design diverge, the code,
[the API reference](../API.md) and [the feature list](../FEATURES.md) describe current
behaviour, and the Outcome explains the difference.

[System architecture](../reference/architecture/overview.md) connects the implemented decisions across these
specs with an overview of the library, storage, execution and server boundaries.

## Spec layout

Every new spec uses a directory named for its stable ID and descriptive name, with
`README.md` and `SPEC.md` as the default files. This applies to small specs too.

```text
docs/specs/<ID-and-name>/
  README.md
  SPEC.md
```

`README.md` is the engineering landing page. It owns the spec's current status and
phase summary, and links to the design, relevant user guides and remaining roadmap
items. Keep it brief and scannable rather than repeating the design.

`SPEC.md` holds the design, rationale, contracts and acceptance criteria. Its closing
Outcome section gives a concise delivery overview, important departures from the design
and links to remaining work. Small specs can keep their complete outcome there.

Add `OUTCOME.md` when the implementation record benefits from its own sections, such as
multiple delivered phases, substantial design decisions or detailed validation and
measurements. Organize that record by phase or topic, keep the Outcome overview in
`SPEC.md` linked to it, and link back from `OUTCOME.md` to the overview. Supporting
diagrams and fixtures live beside these files when needed.

Keep short source and adoption records in a Provenance section in `SPEC.md`. When a
record needs substantial detail, keep a summary and link there and put the complete
record in the bundle's `PROVENANCE.md`, linking back to the spec. Update the
[central provenance index](PROVENANCE.md) when adding or moving a record.
[Shared records](shared/PROVENANCE.md) cover dependencies and sources shared by several
specs. Preserve source, licensing and adoption history separately from current delivery
status, including earlier draft records that differ from final decisions.

Existing single-file specs keep their paths until migrated. Their opening status block
serves as their landing page, and their Outcome section holds the delivery record. A
migration preserves the spec ID and original design, separates the current summary from
the detailed record, and updates repository links and heading anchors in the same change
because a Markdown stub does not redirect an old heading anchor.

User-facing capability guides hold current capabilities, configuration, usage and feature
roadmaps, and link to the relevant specs here. One spec may support several feature
guides.

## How to use them

* **Design rationale.** A spec explains why a feature works the way it does, covering
  goals, non-goals, rejected alternatives, compatibility choices (usually with Jena or
  Fuseki), failure modes and acceptance examples. Read the spec before changing the
  feature.
* **Kept with the code.** When a change alters behaviour, update the spec's status,
  Outcome overview and detailed delivery record in the same change while leaving the
  original design intact. A new feature of similar size gets a new spec bundle with a
  new ID and its own provenance record linked from the provenance index.
* **Cross-references.** Specs refer to each other by ID and section, such as
  [C10 §6.2](C10-write-time-validation.md). A `§` number names a section of that spec,
  and labels such as `A1` and `A2` number acceptance examples.

## IDs

| Prefix | Group |
|---|---|
| `A` | Application data profiles, source mappings and acceptance contracts built over shared evidence and temporal resources without new native engine semantics. |
| `CI` | Durable commit identity: the commit sequence, dataset IDs, receipts, change digests and change feed that later features build on. |
| `C` | Server, governance and agent capabilities: observability, schema discovery, GraphQL, tabular imports, cloning, inference freshness, access control, write-time validation, MCP, compaction, previews, stored queries, agent memory, natural-language workflows, settings, prefixes, notifications, GraphRAG, triggers, JSON query languages, evidence, durable jobs, valid time, resource catalogs and audit. |
| `F` | Larger storage, query and reasoning features: Cypher, the Bolt protocol, full-text and vector search, path search, local and remote embeddings, backup repositories, history and point-in-time reads, branches and merges, replication, encryption at rest, incremental views, graph algorithms, large-scale and query-time reasoning, explanations, mappings and virtual graphs, local-first WASM, ontology API, analysis lifecycles and ML integration. |
| `G` | Apache Jena compatibility gaps beyond the first release: GeoSPARQL, ShEx, SHACL Compact Syntax, command-line tools, ARQ extensions, Fuseki configuration import and the SERVICE enhancer. |
| `P` | Language bindings, clients and embedding APIs: Python, Rust HTTP client, query extensions, JVM (Apache Jena), Node.js and TypeScript, and the shared library administration API. |
| `X` | Internal engine and engineering architecture: compression codecs, formatter, linter, OpenAPI and completions, streaming execution, benchmark coverage, cold reads, disk spill and memory pools, group commit, reusable plans, index compression, release engineering, unified execution, join planning, storage consolidation, tiered segments, fragment composition, charged buffers and formal verification. |
| `U` | Web UI and desktop features spanning server capabilities: time slider, shape-driven forms, query by example, live query profiling, notebooks, large-graph rendering, data-quality timeline and schema diagram, visual query builder, path finder, canvas lenses, linked views, ontology workbench, desktop application, named instances and user-defined live dashboards. |

Numbers are stable. Gaps in the numbering correspond to roadmap items without a spec,
such as Cypher writes and property-graph storage. G01 replaced an earlier narrower
geospatial item, F17 and C24 replaced the Datalog frontend, and F15 is unused.
[ROADMAP.md](../ROADMAP.md) orders specified and unbuilt work by priority.

## Specs

A spec's status describes delivery within its named scope. *Implemented* means the listed
phase contract shipped. *Implemented in part* means usable functionality shipped with
listed phases or follow-up items still open. *In progress* is reserved for active
unshipped implementation rather than a design or unfinished validation run. *Specified*
means the design is written and unimplemented. *Implemented* maps to Complete,
*implemented in part* maps to Core complete, Partial or Early depending on remaining
phases, and *specified* maps to Planned in the
[feature index](../FEATURES.md). A completed phase does not imply
every later extension or compatibility goal is built.

| Spec | Summary | Status |
|---|---|---|
| [A01](A01-shared-entity-representation/README.md) | Versioned entity profiles, cross-domain fixtures, offline replay and managed integration over C25, C27, C26 and F22 records. | implemented |
| [A02](A02-nimbus-binary-cache-backend/README.md) | Self-hosted `nimbus` Nix binary-cache all-Sparkles backend over `urn:nimbus:*` named graphs, graph-native closure GC and build-time SBOM correlation. | specified (post-0.1.0, Wave G) |
| [CI](CI-commit-identity.md) | Durable dataset IDs, gap-free commit sequences, commit receipts, `/$/commits`, `sparkles log`, change digests, ETags and the change feed. | implemented (Phases 1–3) |
| [C01](C01-observability-and-budgets.md) | Sparkles supports request IDs, access logs, readiness, derived-index health, WAL replay progress, metrics, OpenTelemetry, budgets, disconnect cancellation and container headroom. Wave G covers further diagnostics (1735) and streaming observability (467). | implemented in part |
| [C02](C02-schema-discovery.md) | Server-computed dataset schema at `GET /$/schema/{ds}` with VoID exports, SHACL constraints, class profiles, commit diffs, drafted shapes, CLI and UI browser. | implemented |
| [C03](C03-graphql/README.md) | GraphQL endpoint per dataset with `@rdf`-mapped schemas drafted from shapes or data, compiled to batched SPARQL under caller views and budgets, with optional generated mutations. | implemented in part (Phases 1 and 2, without the benchmark) |
| [C05](C05-tabular-imports.md) | CSV and TSV imports using default mappings, W3C CSVW metadata or Tarql-style CONSTRUCT templates in `sparkles load`, `sparkles csv` and HTTP uploads. | implemented |
| [C06](C06-clone-to-sandbox.md) | Local clones preserve the selected state and lineage, and in-memory clones preserve paused views, write-time validation and stored queries. Clones between servers and through archives share one cancellable transfer contract. Settings lost through memory (1783) remain open. | implemented in part |
| [C08](C08-inference-freshness.md) | Materialized inference freshness tracking, incremental re-runs, inconsistency diagnostics, `owl:imports` input graphs and RDFS on read. | implemented (Phases 1–4) |
| [C09](C09-dataset-access-control.md) | Authentication (Basic, API tokens, OIDC, trusted proxies, Cloudflare Access, CLI logins, native TLS) and per-dataset authorization. | implemented (Phases 1–2; Phase 3 as C12) |
| [C10](C10-write-time-validation.md) | Per-dataset SHACL or ShEx write guard that validates post-write state before commit, with UI configuration and rejected-write reports. | implemented (Phases 1–3) |
| [C11](C11-mcp-server.md) | Model Context Protocol server over stdio (`sparkles mcp`) and HTTP (`/$/mcp`) with query, schema, search, validation, formatting, opt-in update and stored-query tools. | implemented (Phases 1–3) |
| [C12](C12-graph-access-control.md) | Per-graph and per-endpoint access grants enforced through a filtered dataset view in the engine. | implemented |
| [C12b](C12b-triple-access-control.md) | Triple-level protections that hide triples by predicate, subject class or caller-bound SPARQL pattern, lifted by grants through a masked snapshot. | implemented |
| [C13](C13-automatic-compaction.md) | Background compaction triggered by delta size, log size, age or idle time while writes continue. | implemented |
| [C15](C15-write-previews.md) | Dry runs for SPARQL updates, Graph Store writes, uploads, RDF Patches and MCP writes that report changes, validation, quota and preconditions before rolling back. | implemented |
| [C16](C16-stored-queries.md) | Versioned named queries per dataset with typed parameters, execution by name, MCP tools and saved queries in the UI. | implemented |
| [C17](C17-agent-memory.md) | Server-side MCP tools for agent knowledge graphs: schema-checked queries, entity linking, cited fact recall, RDF 1.2 provenance writes, duplicate checks and scratchpad branches. | implemented in part (Phases 1a–1c) |
| [C18](C18-natural-language-questions-and-ingest/README.md) | Ask, cited ingestion, query explanations and agent memory are available. Verified rewrites, grounding and evaluation have [remaining work](C18-natural-language-questions-and-ingest/SPEC.md#outcome). | implemented in part |
| [C19](C19-layered-settings.md) | Layered dataset and server settings merging defaults, declared files and runtime overrides, with field locks, `/$/settings`, `sparkles settings`, UI controls and provider presets. | implemented |
| [C20](C20-declared-prefixes.md) | Global and per-dataset declared prefixes managed via settings files, HTTP, CLI and UI, with locks, shadow warnings and editor/LSP completion. | implemented |
| [C21](C21-outbound-notifications.md) | Signed webhooks, ntfy and email support retries, deduplication and server settings. | implemented for adopted channels |
| [C22](C22-graph-rag-community-summaries.md) | Hierarchical Leiden community summaries written as cited RDF triples, refreshed within a token budget and used by Ask, recall and memory briefs. | implemented in part (Phases 1 and 3, parts of Phase 2) |
| [C22b](C22b-report-configurations.md) | Named community-report configurations scoped by principal, projection and language with shared budget enforcement. | implemented in part |
| [C23](C23-batched-updates-and-triggers.md) | Resumable batched updates from SELECT results and commit triggers that run SPARQL updates or webhooks with ordering, recursion limits and a run log. | specified |
| [C24](C24-json-query-languages.md) | JSON-LD node-pattern queries and JSON-LD 1.1 frames compiled to SPARQL algebra, plus n-ary Datalog queries evaluated via F17 demand transformation. | specified |
| [C25](C25-evidence-and-assessments.md) | Shared sources, unasserted claims, evidence references, review decisions, reversible identity matches and managed accepted projections across Rust, HTTP, MCP, Ask, ingestion, GraphRAG and language bindings. | implemented in part |
| [C26](C26-durable-jobs-and-delivery.md) | The durable ledger supports atomic output, outbox delivery and schedules. Built-in consumers include [classification](F24-owl-classification/SPEC.md#durable-and-automatic-classification) and [Git import](F25-git-sync-and-remotes/SPEC.md#outcome). | implemented in part |
| [C27](C27-valid-time-profiles.md) | Validity intervals, uncertain temporal bounds, observation availability, `temporal` settings, `POST /{ds}/temporal/select` projection helper plus event-time controls, embedded bindings and fenced assessment expiry. | implemented |
| [C28](C28-chatgpt-model-access.md) | Personal ChatGPT-plan model connections with local sign-in, protected credentials, Responses streaming and delegated background access. | specified |
| [C29](C29-bounded-view-preparation/README.md) | Request-scoped memory, cancellation and deadlines for historical snapshot replay and permission-filtered view preparation. | implemented in part (Phases 1–2) |
| [C30](C30-resource-catalog/README.md) | Server catalog of licensed sources with verified loads, a chunked source store, grants, update checks, mirrors and a management view. Fragment composition and Croissant export remain open. | implemented in part (Phases 1 to 3C) |
| [C31](C31-checks-and-protected-merges/README.md) | RDF-defined gate suites, protected-branch checks, general merge requests, preview verdicts, lint checks, managed runs-graph registration and configurable bounds are available across HTTP, MCP, the CLI, C, bindings and the web UI. | implemented in part |
| [C32](C32-linked-data-publishing/README.md) | Server-local IRI negotiation, term and ontology documentation, catalog search and an OLS4 API subset. | implemented for server-local publishing |
| [C33](C33-agent-platform-controls/README.md) | MCP tool profiles, shape templates, agent update approval queues, change resources, composite tools, branch handoff, framework adapters and A2A skills. | implemented in part |
| [C34](C34-audit-and-erasure/README.md) | Tamper-evident access and agent audit streams, personal-data erasure across history and backups, field-level encryption, PII detection and verifiable credentials. | specified |
| [C35](C35-read-receipts/README.md) | One versioned receipt of what a read answered from, shared by the engine, the HTTP description and the web UI, with reserved members for later digests and signatures. | implemented in part (Phase 1, part of Phase 2) |
| [C36](C36-cdc-and-external-index-sync/README.md) | Durable cursor-checkpointed CDC streams over committed RDF deltas with pluggable asynchronous sinks (webhooks, Kafka, NATS, Elasticsearch/OpenSearch, Qdrant) preserving MVCC and ACL isolation. | specified (0.2.0) |
| [C37](C37-otel-threat-correlation-graph/README.md) | OTLP telemetry and security threat correlation graph combining batched eBPF, audit, SBOM and advisory feeds, standing F13 rules, F14 analytics and optional Tier-2 raw log drill-down. | implemented in part (Phase 1) |
| [C38](C38-model-catalog-and-billing/README.md) | Offline-first bundled model catalog with explicit `models.dev` sync, exact endpoint and ID mapping, lock-aware UI fill, per-attempt tiered cost estimates and billing reconciliation. | implemented in part (part of Phase 1) |
| [F01](F01-cypher.md) | Read-only openCypher subset compiled to SPARQL algebra over a property-graph view of RDF using RDF 1.2 reifiers, served at `/{ds}/cypher` and `sparkles cypher`. | implemented in part (Phase 1) |
| [F03](F03-full-text-search/README.md) | BM25 full-text search over literals with Tantivy via Jena's `text:query`, supporting Lucene query syntax, highlighting and per-language stemming. | implemented in part (Phases 1–2, most of Phase 3) |
| [F04](F04-vector-search.md) | `spk:vector` literals, similarity functions, `spk:vectorSearch`, per-predicate HNSW vector indexes and hybrid ranking with full-text search. | implemented in part (Phases 1, 1b, 2, most of Phase 3) |
| [F05](F05-snapshot-repositories/README.md) | Incremental, deduplicated backup repositories on local filesystems or S3 with restore, verification, retention policies and garbage collection. | implemented in part (Phase 1, most of Phase 2) |
| [F06](F06-snapshots-and-point-in-time.md) | Point-in-time reads with `?at=`, named snapshots, retention windows, JSON and RDF Patch diffs, change feeds, change logs, history queries and settings history. | implemented (Phases 1–3 and extensions) |
| [F07](F07-path-search.md) | Shortest, all-shortest, k-shortest and bounded-length path search via `SERVICE path:search` with predicate filters, directions and reifier weights. | implemented in part (Phases 1–2) |
| [F08](F08-embeddings-on-write.md) | Post-commit vector embeddings computed from selected literals via OpenAI-compatible endpoints, with catch-up, chunking, rate limits and metrics. | implemented (Phases 1–2) |
| [F09](F09-branches-and-merges.md) | Persistent and in-memory branches over shared immutable indexes with three-way and replayed merges, recursive virtual bases, relinking and a commit graph. | implemented in part (Phases 1–2, parts of Phase 3) |
| [F10](F10-replication.md) | Fuseki `patch` operations with `H prev` concurrency checks, single-dataset asynchronous read replicas on `main` with verified capture or backup bootstrap and manual promotion, and the Phase 2b/3 design covering branch and managed-state replication, continuous archiving, authority-fresh reads, strict synchronous quorum and dual-fenced failover. | implemented in part (Phases 1 and 2a; Phases 2b and 3 specified) |
| [F11](F11-encryption-at-rest.md) | Client-side encrypted backup repositories with keyed blob IDs, chunking, post-quantum recovery recipients and write-only access, plus AES-256-GCM encryption at rest for datasets under KMS-wrapped keys. | implemented in part (parts of Phases 1 and 2) |
| [F12](F12-local-embeddings.md) | In-process local embedding models using Candle (`embed-local`), a verified model store via `sparkles models`, the `local` provider kind and Nix helpers. | implemented |
| [F13](F13-incremental-views-and-provenance.md) | Maintained asynchronous table, graph, branch and inferred views, WebSocket live queries, parallel passes, `view:witness`/`view:why` provenance and MCP, binding and UI surfaces are available. Commit-time views remain open. | implemented in part |
| [F14](F14-graph-algorithms.md) | Graph algorithms via `SERVICE algo:…` (PageRank, centrality, components, Louvain, Leiden, similarity, triangles, k-core, BFS, FastRP, node2vec) with budgets and write-back. | implemented in part (Phases 1–2, Phase 3 embeddings) |
| [F16](F16-materialization-at-scale.md) | Large-scale rule materialization directly over index permutations with parallel semi-naive evaluation, opt-in `storage=layer` disposable derived-fact storage, canonical `owl:sameAs` representatives and incremental equality maintenance. Durable block-file derived storage remains open. | implemented in part (Phases 1–4 bounded) |
| [F17](F17-query-time-reasoning.md) | Demand-driven query-time reasoning with magic sets, cost-based `auto` selection, F13-maintained demand tables with `why` provenance, Jena backward and hybrid rules, and OWL 2 QL rewriting. | implemented in part (Phases 1–3) |
| [F18](F18-explanations-and-entailment-diffs.md) | Derivation trees, bounded why-not explanations, entailment diffs, minimal justifications and proof-based visibility for triple protections, Ask and C25 evidence reads. | implemented (Phases 1–3) |
| [F19](F19-mappings-and-virtual-graphs/README.md) | R2RML, RML and YARRRML mappings over CSV, JSON, Parquet and SQL sources, plus virtual graphs that unfold SPARQL into SQL over external tables. | implemented in part (most of Phase 1) |
| [F20](F20-local-first-engine.md) | WebAssembly engine over browser OPFS and edge runtimes with offline local branches, RDF Patch sync and F09 conflict-aware merges. | specified |
| [F21](F21-ontology-api.md) | OWL 2 axiom reads and edits, profile checks, `imports=fetch` across ontology reads and ontology bindings. Item 539 tracks remaining cold-read scale measurements. The [Outcome](F21-ontology-api.md#outcome) records syntax coverage. | implemented for the adopted API |
| [F22](F22-analysis-lifecycle.md) | Reproducible analysis runs, read dependencies, alternative evidence supports, freshness tracking, guarded publication and maintained assessments. | implemented in part |
| [F23](F23-reasoner-core/README.md) | Specialized closure operators, complete OWL 2 RL rules, cost-based rule planning, a columnar derived tier, compact provenance, an n-ary Datalog core and shared maintenance. | implemented in part |
| [F24](F24-owl-classification/README.md) | EL and bounded native DL classification with input-selected rooted and counting attempts, incremental supported edits and persisted results. | EL complete, native DL implemented in part |
| [F25](F25-git-sync-and-remotes/README.md) | Canonical Git trees, branch export and durable Git ref imports. Sparkles-to-Sparkles remotes remain planned. | implemented in part (Phases 1–3) |
| [F26](F26-temporal-paths/README.md) | Time-respecting paths and temporal projections over valid time, custody-chain checks and time-slice algorithm results with change-point detection. | specified |
| [F27](F27-impact-and-identity-primitives/README.md) | Generic entity-resolution primitives, tier and concentration metrics, decaying weighted reachability, recommendation explanations and survivorship rules. | specified |
| [F28](F28-ml-and-probabilistic-integration/README.md) | Integration with ML pipelines, model registries and probabilistic engines via Croissant, Parquet, MLflow, Hugging Face Hub, ONNX, KServe, Triton, Feast, OpenLineage, PSL and ProbLog. | specified |
| [F29](F29-bolt-protocol/README.md) | Read-only Bolt v5 listener for Neo4j drivers, `cypher-shell` and Neo4j Browser over the F01 compiler, with pinned read transactions, commit bookmarks, streaming results and routing. | implemented |
| [F30](F30-lease-based-automatic-failover/README.md) | Opt-in automatic primary failover for `main` using CAS external leases (S3, Kubernetes, Option B Raft/etcd-compatible), monotonic fencing epochs, `PrimaryFailover.tla`, bounded-RPO backpressure and optional zero-RPO semi-synchronous receipts. | specified (0.2.0) |
| [G01](G01-geosparql/README.md) | OGC GeoSPARQL 1.1 functions, Jena spatial extensions, a spatial index, spatial joins and map views in the web UI. | implemented in part (Phases 1–2, part of Phase 3) |
| [G02](G02-shex/README.md) | ShEx validation in ShExC, ShExJ and ShExR, shape maps, `POST /{ds}/shex`, write-time ShEx guards and dataset ShExR graphs. | implemented in part (Phases 1–2, most of Phase 3) |
| [G03](G03-shaclc.md) | SHACL Compact Syntax (`text/shaclc`) read and write support across shape endpoints and SHACL 1.2 list constraints. | implemented in part (Phase 1 and follow-ups) |
| [G05](G05-command-line-tools.md) | Jena-compatible CLI utilities (`convert`, `qparse`, `uparse`, `compare`, `iri`, `langtag`, `rsparql`, `rupdate`, `rset`, `rdfpatch`) and IRI/language-tag validation. | implemented |
| [G06](G06-arq-query-extensions.md) | Jena ARQ extensions (`LATERAL`, property path ranges `{n,m}`, `GRAPH` in CONSTRUCT templates) and configurable DESCRIBE strategies. | implemented (Phases 1–3) |
| [G08](G08-fuseki-configuration.md) | `sparkles config import fuseki` and `serve --fuseki-config` to translate Fuseki assembler files and Shiro auth into Sparkles scripts and settings. | implemented |
| [G10](G10-service-enhancer.md) | Jena SERVICE enhancer (`loop`, `bulk`, `cache`), correlated SERVICE via `LATERAL`, per-caller result caching and `urn:x-arq:self`. | implemented |
| [P01](P01-python-bindings.md) | Embedded `sparkles` Python package with sync and async queries, bounded cursors and transactions, built with PyO3 and maturin as abi3 wheels. | implemented in part (Phase 1, most of Phase 2) |
| [P02](P02-rust-client.md) | Async and blocking `sparkles-client` crate with streaming `oxrdf` results, receipts, Graph Store Protocol, `Retry-After` retries and OpenAPI conformance tests. | implemented |
| [P03](P03-query-extensions.md) | Per-query registered scalar functions, property functions and aggregates with budgets, access-filtered reads and batched callbacks. | implemented in part (Rust registries and JVM callbacks) |
| [P04](P04-jvm-bindings/README.md) | `sparkles-jena` Kotlin library over UniFFI embedding Sparkles behind Jena's `DatasetGraph` and query/update engines, with ARQ fallback, Fuseki assembler and TDB2 import. | implemented in part (core and administration) |
| [P05](P05-node-bindings.md) | Node.js and TypeScript napi-rs embedded addon with async batched iteration, `AbortSignal` transactions, RDF/JS terms, a Comunica source and a typed remote client. | implemented in part (Phases 1–2) |
| [P06](P06-library-admin-api.md) | Shared Rust embedding administration API (`Dataset`, `Catalog`, `Control`) backing server routes and language bindings with OpenAPI parity tests. | implemented (Phases 1–3) |
| [P07](P07-custom-sparql-udfs-and-property-functions/README.md) | Cross-language custom SPARQL scalar functions and ARQ-style property functions across Rust, Python, Node.js and JVM bindings with C29 memory budgets, cancellation and graph-visibility isolation. | specified (0.2.0) |
| [X01](X01-compression-codecs.md) | Zstd and Brotli alongside gzip and LZ4 for inputs, HTTP responses, dumps, backups and UI assets. | implemented in part (Phase 1) |
| [X02](X02-formatter/README.md) | Opinionated SPARQL and RDF formatter in `sparkles fmt`, `POST /$/format`, `sparkles lsp` and the web UI. | implemented |
| [X03](X03-openapi-and-completions.md) | Route-checked OpenAPI 3.1 schema at `/$/openapi.json`, `sparkles openapi`, shell completions and man pages. | implemented (Phases 1–2) |
| [X04](X04-linter.md) | SPARQL, Turtle and TriG linter (`sparkles lint`, `POST /$/lint`, `sparkles lsp`, UI editor) with configurable severities and safe quick fixes. | implemented |
| [X05](X05-streaming-query-execution.md) | Snapshot-owning streaming cursors, resumable joins, budget-charged operator state, HTTP/binding backpressure and automatic execution mode selection. | implemented in part |
| [X06](X06-benchmark-coverage.md) | Reproducible benchmark suites (BSBM, SP²Bench, LUBM, OWL2Bench, LDBC SNB/Graphalytics, Wikidata 1.24B, spatial, vector, writes) with immutable JSON records and regression checks. | implemented in part (Phase 1 published) |
| [X07](X07-cold-sparse-reads.md) | Per-query I/O accounting, batched constant resolution, plan-time prefetch, per-scan read policies, segmented index blocks and optional prewarm for cold point lookups. | implemented in part (Phases 1–4) |
| [X08](X08-disk-spill-and-server-memory.md) | Server-wide shared caches, a `small` memory profile, byte-admitted query memory pools, batch join/grouping kernels and crash-safe disk spill with optional encryption. | implemented in part (Phases 1–2) |
| [X09](X09-group-commit-by-default.md) | Group commit enabled by default for persistent stores (`SPARKLES_GROUP_COMMIT=off` opt-out) across all write paths, with latency, durability and compaction gates. | implemented in part |
| [X10](X10-reusable-query-plans.md) | Parsed-query and parameterized plan caches with cardinality-class re-planning, compaction invalidation and prepared queries across language bindings. | specified |
| [X11](X11-index-compression-and-predicate-patterns.md) | QLever-style predicate patterns (`spk:hasPredicate`), FSST vocabulary compression, inline numeric IRI suffixes and versioned compressed index blocks. | implemented in part (Phase 1, optional Phase 2a) |
| [X12](X12-release-engineering.md) | Unified release workflow, multi-arch binaries and container images with provenance attestations, cross-platform wheels, format compatibility policy and `sparkles migrate`. | implemented in part (Phase 3) |
| [X13](X13-per-crate-nix-builds.md) | Evaluation of per-crate Nix builds with crate2nix versus Crane under matched conditions before any packaging migration. | specified (deferred investigation) |
| [X14](X14-unified-executor/README.md) | Single morsel-driven pull executor where eager execution is a consumption policy, with unified memory accounting, shared operator kernels and one execution-policy entry point. | implemented in part |
| [X15](X15-join-algorithms-and-estimation/README.md) | Correlation-aware cardinality estimation, worst-case-optimal Leapfrog Triejoin, range/band inequality joins, factorized aggregation, scalable join enumeration, adaptive re-optimization, OPTIONAL reordering and reachability indexes. | implemented in part |
| [X16](X16-storage-consolidation/README.md) | First-release format cutoff, unified budgeted `Control` readers, shared commit publish tail, single load plan and partitioned vocabularies. | implemented in part (Phases 1–6) |
| [X17](X17-tiered-segments/README.md) | Immutable generation tiering to S3 with a verified local disk cache, server transfer scheduling, lazy dataset open and idle unload are implemented. Timing and scale gates remain open. | implemented in part |
| [X18](X18-fragment-composition/README.md) | Immutable fragment generations indexing each source version once, composed into datasets by k-way merging fragment vocabularies and sorted permutations. | specified |
| [X19](X19-charged-buffers/README.md) | Cursor operator buffers whose memory charge tracks allocation directly, paired with a heap audit covering every cursor operator. | implemented in part |
| [X20](X20-formal-verification/README.md) | Protocol models, bounded code checks and mechanized proofs for storage, concurrency, admission, access control, reasoning and query rewrites. Four bounded BFS model-checking suites (WAL/MVCC, replication and branch retirement, OWL Tier D, and SPARQL memory) have shipped. | implemented in part |
| [U01](U01-time-slider.md) | Time slider across query results, Explore graphs, entities and schemas with commits, snapshots, branches, compare mode, time-lapse and graph diffs. | implemented (Phases 1–4) |
| [U02](U02-shape-driven-forms/README.md) | Editing forms generated from SHACL shapes and DASH hints with client/server validation, C15 previews, branch saves and field-level conflict checks. | implemented in part |
| [U03](U03-query-by-example.md) | Visual query construction from selected Explore nodes and edges, parameter conversion, stored-query search phrases and future Cypher output. | specified |
| [U04](U04-live-query-profiling.md) | Live per-operator row counts and states via `GET /$/running/{id}` (JSON/SSE), hot-spot plan trees, stop-and-explain, verified rewrites and pattern-graph overlays. | implemented in part (Phases 1, 2 and 4) |
| [U05](U05-notebooks.md) | RDF-backed notebooks of Markdown, SPARQL, parameter, Ask, chart and map cells with history, branches, commit pinning, MCP tools and Jupyter/Markdown export. | specified |
| [U06](U06-large-graph-rendering.md) | WebGL graph renderer using sigma.js and ForceAtlas2 for up to 100,000 nodes, class-level overviews, server-side community grouping and semantic zoom. | implemented in part (Phases 1–2) |
| [U07](U07-data-quality-and-schema-diagram.md) | Per-commit SHACL/ShEx quality timeline tracking introducing commits, plus a schema diagram with observed/declared cardinalities, Mermaid export and graph badges. | implemented |
| [U08](U08-visual-query-builder.md) | Two-way visual query canvas synced with the SPARQL editor via text splices, schema-backed predicates and locked blocks for unsupported syntax. | implemented |
| [U09](U09-path-finder.md) | Shortest, all-shortest and k-shortest path finder animated in Explore and query graphs, with reifier weights, excluded predicates and hub degree limits. | implemented |
| [U10](U10-canvas-lenses.md) | Graph canvas lenses for node size, colour, badges, dashed inferred edges, cached F14 algorithm metrics and inferred-edge derivation trees. | implemented (Phases 1–3) |
| [U11](U11-linked-views.md) | Selection-linked map arcs, server-computed facet histograms and vector-index embedding maps whose brushes and lassos filter the query and graph. | implemented (Phases 1–3) |
| [U12](U12-ontology-workbench/README.md) | Ontology and thesaurus editing, inferred browsing, DL Query, SHACL editing, vocabulary governance and co-editing. The editable schema diagram remains planned. | implemented in part |
| [U13](U13-desktop-application/README.md) | Tauri v2 desktop shell for local datasets with Linux Nix package and platform installers. Remote connections, signing, parity checks and GPUI remain open. | implemented in part |
| [U14](U14-unified-connections/README.md) | Named instances connect the CLI, web workbench and Desktop to local catalogs and remote servers with shared login storage and local recovery. | specified |
| [U15](U15-live-dashboards/README.md) | User-defined and directory-provisioned live dashboards over stored queries, F13 views, GeoSPARQL maps, OTel telemetry, GraphRAG communities, HNSW clusters and provenance drawers with ACL-safe coalescing. | implemented in part (Phase 1) |

### Interop and query surfaces

Roadmap item 465 groups remaining interoperability and query-surface work. It has no
separate spec because most of its work extends the spec that owns the surface, recorded
under Roadmap follow-ups in that spec's Outcome. The Bolt bridge has its own spec and item.

| Surface | Spec |
|---|---|
| GraphQL aggregates, edge annotations, response assembly and keyset cursors | [C03](C03-graphql/OUTCOME.md#interop-and-query-surfaces-workstream) |
| Interactive multi-request transactions and blank-node-aware graph sync | [C15](C15-write-previews.md#interop-and-query-surfaces-workstream) |
| A SQL surface over shape-derived tables | [C24](C24-json-query-languages.md#interop-and-query-surfaces-workstream) |
| GQL and SQL/PGQ | [F01](F01-cypher.md#interop-and-query-surfaces-workstream) |
| The Bolt v5 protocol bridge (item 1791) | [F29](F29-bolt-protocol/README.md) |
| Arrow and Parquet results, DuckDB, CSV in virtual graphs, ontology rewriting and reconciliation | [F19](F19-mappings-and-virtual-graphs/OUTCOME.md#interop-and-query-surfaces-workstream) |
| Geometry validity and GIS file import | [G01](G01-geosparql/OUTCOME.md#interop-and-query-surfaces-workstream) |
| The remaining ShEx conformance cases | [G02](G02-shex/OUTCOME.md#interop-and-query-surfaces-workstream) |
| SHACL 1.2 Core and its Working Group suite | [G03](G03-shaclc.md#interop-and-query-surfaces-workstream) |
| Archive inputs, HDT and `--check` severities | [G05](G05-command-line-tools.md#interop-and-query-surfaces-workstream) |
| Fuseki status codes and Linked Data Fragments endpoints | [G08](G08-fuseki-configuration.md#interop-and-query-surfaces-workstream) |
| `SERVICE` over another local dataset | [G10](G10-service-enhancer.md#interop-and-query-surfaces-workstream) |
| RDF/XML formatting | [X02](X02-formatter/OUTCOME.md#interop-and-query-surfaces-workstream) |
| The SHACL query prefix contract | [X04](X04-linter.md#interop-and-query-surfaces-workstream) |

Two surfaces stay out of scope:

* **LDP containers and the Solid Protocol.** Sparkles does not serve LDP containers, the
  Solid Protocol, WebID or WAC and ACP documents. The Graph Store protocol and the access
  model of C09 and C12 cover the same data without a second resource model.
* **Gremlin server and traversal API.** Sparkles does not serve Gremlin traversals.
  openCypher (item 20), served over HTTP and Bolt (item 1791), and GQL after it are the
  property-graph query languages it adopts.

### Extension decision records

[EXTENSION-DECISIONS.md](EXTENSION-DECISIONS.md) evaluates the seven candidate extensions
sequenced under [Wave G](../ROADMAP-DETAILS.md#wave-g-evidence-gated-breadth-and-distributed-operation)
against real tasks and existing Sparkles capabilities, recording which proposals proceed
into Wave G and the concrete evidence required to reopen deferred ones.

### How the graph-interaction features are grouped

Ten graph-interaction features are organized across existing and dedicated UI specs. Three
extend specs that already own their data: the plan drawn on the query's pattern is U04
Phase 4 (plan views and redactions), the validation overlay is U07 Phase 4 (validation
results and access rules), and the time-lapse and graph diff are U01 Phase 4 (slider,
compare mode and marks).

The other seven form four dedicated specs. The visual query builder is U08 rather than a
phase of U03, because U03 starts from selected Explore data without a round trip from
query text, whereas U08 edits query text directly. The path finder stands alone as U09
with its own server phase. Algorithm lenses and inferred-edge explanations share one lens
model in U10, which U07 Phase 4 also uses for validation badges. Selection-linked views
beside the canvas—map arcs, facet histograms and the embedding map—are grouped in U11.

The [provenance index](PROVENANCE.md) locates the records for these specs, the allocator,
the vendored spargebra and development tools.
