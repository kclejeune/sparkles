---
description: System architecture of Sparkles, covering workspace crate layers, Apache Jena and QLever design division, MVCC concurrency, engine-enforced access control, and subsystem boundaries.
---

# System architecture

Sparkles runs embedded libraries, CLI tools, and the Fuseki-compatible HTTP server through
one Rust query and storage engine over MVCC snapshots. Every caller enters the same core
planner, columnar executor, write-guard boundary, and access-view layer, so server
endpoints, language bindings, and local commands share identical semantics.

![Sparkles layered architecture: HTTP/Fuseki API, CLI and Editor Tools, Embedded Bindings, and MCP Server pass through engine-enforced access views and budgets into Reasoning and Validation, Query and Update Engine, and Search Graph and AI over QLever-style columnar indexes, 64-bit term dictionary, and MVCC storage](../../images/architecture-layered.svg)

## Workspace crate layering

The workspace separates storage and execution primitives from optional domain engines,
language facades, and server orchestration.

![Crate boundaries across facade, domain crates, sparkles-core, and sparkles-io](../../images/crate-boundaries.svg)

| Layer | Primary crates | Responsibility |
|---|---|---|
| Core engine and I/O | `sparkles-core`, `sparkles-io`, `sparkles-budget`, `sparkles-alloc` | 64-bit term IDs, sorted vocabularies, seven compressed permutations, MVCC deltas, WAL v3, access views, query execution, RDF codecs, budgets, mimalloc. |
| Domain and search | `sparkles-geometry`, `sparkles-text`, `sparkles-graph`, `sparkles-incremental`, `sparkles-schema`, `sparkles-mapping`, `sparkles-evidence` | GeoSPARQL R-trees, BM25F text, CSR graph algorithms, incremental views, schema discovery, R2RML/RML/CSVW mappings, evidence records. |
| Reasoning and tools | `sparkles-reasoner`, `sparkles-owl`, `sparkles-ontology`, `sparkles-shacl`, `sparkles-shaclc`, `sparkles-shex`, `sparkles-graphql`, `sparkles-cypher`, `sparkles-bolt`, `sparkles-backup`, `sparkles-fmt`, `sparkles-fmt-wasm`, `sparkles-embed`, `sparkles-modelstore`, `sparkles-office`, `sparkles-memory-import` | Forward and demand reasoning, OWL 2 EL/DL classification, SHACL and ShEx, GraphQL, openCypher, Bolt protocol, encrypted backups, formatting, local embeddings, Office conversion, memory import. |
| Facade and bindings | `sparkles`, `sparkles-binding-support`, `sparkles-client`, `sparkles-py`, `sparkles-ffi`, `sparkles-node` | `Dataset` and `Catalog` handles, persisted settings, write guards, admin handles, shared binding helpers, HTTP client, Python/JVM/Node.js bindings. |
| Server stack and UI | `sparkles-runtime`, `sparkles-http`, `sparkles-mcp`, `sparkles-assist`, `sparkles-openapi`, `sparkles-lsp`, `sparkles-server`, `ui/` | Dataset runtime, auth, replication, Axum/Fuseki routes, MCP, Ask/GraphRAG/ingest, OpenAPI 3.1, CLI/LSP, binary assembly, SvelteKit UI. |

## Design division and external reuse

Sparkles pairs Apache Jena and Fuseki semantics with QLever-style columnar internals and
Oxigraph's syntax and term crates. Neither Apache Jena, Fuseki, nor QLever is embedded in
the Rust engine; only the JVM binding (`sparkles-jena`) links Apache Jena for Java API
integration and optional ARQ fallback.

| External project | Adopted surface | Sparkles differences |
|---|---|---|
| Apache Jena and ARQ | RDF and dataset semantics, SPARQL and ARQ extensions, built-in functions, reasoning profiles, validation, CLI tools. | Rust columnar planner and executor with 64-bit IDs, incremental materialized reasoning, native language bindings. |
| Fuseki and TDB2 | HTTP protocols, `/$/` admin routes, single-writer/multi-reader concurrency, bulk load, compaction, backups. | Axum server, engine-enforced access views, monotonic commit identity, retained history, zero-copy linked branches. |
| QLever | Tagged 64-bit term IDs, sorted vocabularies, compressed permutations, DP join planning, columnar operators. | Exact RDF lexical term identity, durable WAL v3 writes, persistent deltas, online compaction, historical reads, derived indexes. |
| Oxigraph crates | `oxrdf` terms, RDF/SPARQL parsers and serializers, `sparesults`, patched `spargebra`, XSD types. | Custom storage, optimizer, and evaluator; does not use RocksDB, `sparopt`, or `spareval`. |

Fuseki configuration import (`sparkles config import fuseki`) translates supported
assembler files into Sparkles flags and settings. Sparkles does not read TDB2 or Lucene
files directly; see [Apache Jena and Fuseki migration](../../get-started/migration/fuseki-and-jena.md).

## Facade boundaries and concurrency model

`sparkles-core` owns vocabularies, indexes, history, write guards, and filtered access
views, keeping HTTP and async runtimes out of the storage engine. The `sparkles` facade
wraps `sparkles-core` in two primary entry points:

- **`Dataset`:** a cheap shared handle around `Store` that loads persisted write-time
  validation guards, RDFS-on-read settings, query defaults, stored queries, reasoning
  records, and GraphQL mappings on open.
- **`Catalog`:** manages named dataset directories, exclusive `sparkles.lock` ownership,
  and clone or restore reservations. Dataset names are mutable aliases over durable
  UUIDs, so renames preserve identity.

The `sparkles` crate enables no default Cargo features. Optional features add text,
geometry, reasoning, ontology classification, SHACL, ShEx, GraphQL, Cypher, backups (via a
blocking bridge over the async repository engine), tabular mappings, and formatting.
Language bindings wrap this facade in process: PyO3 (`sparkles-py`), UniFFI/JNA
(`sparkles-ffi`), and napi-rs (`sparkles-node`). `sparkles-fmt-wasm` compiles the syntax
formatter for browsers only; the database engine has no WebAssembly build.

### Single-writer MVCC snapshots

One OS process owns each persistent dataset directory through `sparkles.lock`. Inside that
process, all mutations serialize through a single writer thread or transaction coordinator
while concurrent readers read lock-free immutable snapshots published atomically via
`ArcSwap`. Active readers never block writers, and writers never overwrite pages referenced
by live snapshots.

### Server runtime layer

`sparkles-runtime` wraps each `Dataset` in `DatasetState` to manage authentication,
authorization, replication, backup scheduling, layered settings, governance, outbound
notifications, durable jobs, and telemetry. Above it sit the protocol and tooling crates:

- **`sparkles-http`:** serves SPARQL, Graph Store, Fuseki, and ontology routes via Axum.
- **`sparkles-mcp`:** exposes MCP tools and the agent memory CLI.
- **`sparkles-assist`:** orchestrates Ask, Explain, ingestion, and GraphRAG.
- **`sparkles-openapi`:** builds the OpenAPI 3.1 schema.
- **`sparkles-lsp`:** drives `sparkles tools fmt`, `sparkles tools lint`, and `sparkles tools lsp`.
- **`sparkles-server`:** assembles the CLI binary and embedded SvelteKit UI.

## Engine-enforced access control and policy

HTTP endpoints, GraphQL, openCypher, MCP tools, grounded Ask, and document ingestion all
execute through engine-enforced access views, write guards, and review branches.

![Access control, Ask, and ingestion flowing through engine views and review branches into storage](../../images/access-ask-ingestion-flow.svg)

### Engine-enforced visibility

Authentication establishes a caller principal; authorization compiles dataset, branch,
endpoint, graph, and triple rules into an engine `AccessView` (`crates/sparkles-core/src/access.rs`,
`crates/sparkles-core/src/access/triples.rs`). Every read scan, update `WHERE` clause,
schema report, search candidate, and diff runs inside that view. Triple protections mask
hidden quads as removals and isolate result caches per visibility scope. Writes verify
both pre-state and post-state, including no-op updates.

Enforcing visibility inside `sparkles-core` prevents GraphQL, MCP, or index fast paths from
bypassing grants. Whole-dataset operations such as full validation and data-dependent
change feeds reject restricted callers. The materialized inferred graph carries separate
protection because derived facts can expose hidden asserted premises when inference
visibility is granted or `inferences = "show"` is configured. Visibility hides matching
triples; IRIs that also appear inside visible triples stay visible.

### Layered settings, notifications, and observability

Dataset and server settings merge built-in defaults, operator defaults, declared
configuration files, and runtime patches with explicit lock flags and source attribution.
Every runtime setting edit appends an audit entry (actor, old value, new value) to the
dataset's `settings-log.jsonl`. Declared prefixes layer above store-collected prefixes so
bulk imports never overwrite operator declarations. Outbound notifications deliver signed
webhooks, ntfy messages, and emails from a dedicated worker.

The server owns request IDs, access logs, Prometheus metrics, and OpenTelemetry spans;
`sparkles-core` accepts cooperative budgets, deadlines, cancellation tokens, and progress
callbacks through `Control` without embedding an HTTP server or task queue.

## Subsystem references

Stored quads and commit history are authoritative; derived indexes
(Tantivy full-text, quantized HNSW vectors, packed R-tree spatial, schema summaries,
materialized inferences) track their own build identity, freshness, and fallback rules.

- **[Storage engine](storage-engine.md):** 64-bit term IDs, front-coded and FSST
  vocabularies, Format 5, 6, and 7 layouts, WAL v3, group commit, load planning, segment
  tiering, cold-read prefetching, online compaction, linked branches, and backups.
- **[Query planner and executor](query-engine.md):** statistics, characteristic sets,
  DPccp join ordering, Leapfrog Triejoin, fused `StarJoin`, inequality joins, batched
  `LATERAL`, compound paths, streaming cursors, disk spill, and memory budgets.
- **[Reasoning and validation engine](reasoning-engine.md):** parallel semi-naive rule
  evaluation, SCC reachability, layered equality storage, auto-refresh worker scheduling,
  OWL 2 EL/Horn/DL classification, OWL 2 QL rewriting, and SHACL/ShEx compilation.
- **[Correctness and verification](correctness.md):** W3C conformance suites, dual-executor
  equivalence, differential testing, WAL fault injection, API compatibility contracts, and
  the X20 formal verification program.

Source entry points: [`crates/sparkles/src/lib.rs`](../../../crates/sparkles/src/lib.rs),
[`crates/sparkles/src/dataset.rs`](../../../crates/sparkles/src/dataset.rs),
[`crates/sparkles/src/catalog/mod.rs`](../../../crates/sparkles/src/catalog/mod.rs),
[`crates/sparkles-runtime/src/state.rs`](../../../crates/sparkles-runtime/src/state.rs),
and [`crates/sparkles/bindings.toml`](../../../crates/sparkles/bindings.toml).
