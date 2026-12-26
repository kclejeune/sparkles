---
description: Sparkles crate boundaries, QLever-style columnar storage, MVCC commit layer, query planner, execution modes and architectural tradeoffs.
---

# Sparkles architecture

Embedded applications and HTTP clients execute through the same Rust query engine against a single MVCC snapshot. The server applies caller grants before entering the engine, while concurrent writers publish new versions without blocking in-flight readers.

![Sparkles layered architecture: HTTP/Fuseki API, CLI and Editor Tools, Embedded Bindings, and MCP Server pass through engine-enforced access views and budgets into Reasoning and Validation, Query and Update Engine, and Search Graph and AI over QLever-style columnar indexes, 64-bit term dictionary, and MVCC storage](images/architecture-layered.svg)

[Full-size diagram](images/architecture-layered.svg) · [Libraries and clients](integrations/README.md) · [Features](FEATURES.md) · [HTTP API](API.md) · [Design specs](specs/README.md) · [Optimizations](internals/OPTIMIZATIONS.md) · [Benchmarks](BENCHMARKS.md)

| Layer | Primary crates | Responsibility |
|---|---|---|
| Core engine and I/O | `sparkles-core`, `sparkles-io`, `sparkles-budget`, `sparkles-alloc` | 64-bit term IDs, sorted vocabularies, seven compressed permutations, MVCC deltas, WAL, access views, query execution, RDF/SPARQL codecs, budgets, allocator. |
| Domain and search | `sparkles-geometry`, `sparkles-text`, `sparkles-graph`, `sparkles-incremental`, `sparkles-schema`, `sparkles-mapping`, `sparkles-evidence` | GeoSPARQL R-trees, BM25F text, CSR graph algorithms, incremental views, schema discovery, R2RML/RML/CSVW mappings, evidence records. |
| Reasoning and tools | `sparkles-reasoner`, `sparkles-owl`, `sparkles-ontology`, `sparkles-shacl`, `sparkles-shaclc`, `sparkles-shex`, `sparkles-graphql`, `sparkles-cypher`, `sparkles-bolt`, `sparkles-backup`, `sparkles-fmt`, `sparkles-fmt-wasm`, `sparkles-embed`, `sparkles-modelstore`, `sparkles-office`, `sparkles-memory-import` | Forward/demand reasoning, OWL 2 EL/DL classification, SHACL/ShEx, GraphQL, openCypher, the Bolt protocol, encrypted backups, formatting/linting, local embeddings, Office conversion, memory import. |
| Facade and bindings | `sparkles`, `sparkles-binding-support`, `sparkles-client`, `sparkles-py`, `sparkles-ffi`, `sparkles-node` | `Dataset` and `Catalog` handles, persisted settings, write guards, admin handles, shared binding helpers, HTTP clients, Python/JVM/Node.js bindings. |
| Server stack and UI | `sparkles-runtime`, `sparkles-http`, `sparkles-mcp`, `sparkles-assist`, `sparkles-openapi`, `sparkles-lsp`, `sparkles-server`, `ui/` | Dataset runtime, auth, replication, Axum/Fuseki routes, MCP, Ask/GraphRAG/ingest, OpenAPI, CLI/LSP, binary assembly, SvelteKit UI. |

## Compatibility, execution and reuse

"Jena on QLever-style internals" is a design division, not a runtime dependency. The Rust engine embeds neither Jena, Fuseki, nor QLever; only the JVM binding depends on Apache Jena for Java APIs and optional ARQ fallback.

| Influence | Adopted | Sparkles differences |
|---|---|---|
| Jena / ARQ | RDF/dataset semantics, SPARQL/ARQ extensions, functions, reasoning profiles, validation, CLI conventions. | Rust planner/executor with 64-bit IDs, incremental materialized reasoning, native bindings. |
| Fuseki / TDB2 | HTTP protocols, `/$/` admin routes, single-writer/multi-reader concurrency, bulk load, compaction, backups. | Axum server, engine-enforced access views, monotonic commit identity, retained history, linked branches. |
| QLever | Tagged 64-bit IDs, sorted vocabularies, compressed permutations, DP join planning, columnar operators. | Exact RDF term identity, durable WAL writes, persistent deltas, online compaction, historical reads, derived indexes. |
| Oxigraph crates | `oxrdf` terms, RDF/SPARQL parsers and serializers, `sparesults`, `spargebra`, XSD types. | Custom storage, optimizer, and evaluator; does not use RocksDB, `sparopt`, or `spareval`. |

[Fuseki configuration import](specs/G08-fuseki-configuration.md) translates supported assembler files into Sparkles settings. Sparkles cannot read TDB2 or Lucene files directly; see the [migration checklist](COMPARISON.md#fuseki-migration-checklist) and [ARQ extensions](specs/G06-arq-query-extensions.md).

## Library boundaries and entry points

The workspace separates core storage and query execution from optional domain engines and server orchestration.

![Crate boundaries across facade, domain crates, sparkles-core, and sparkles-io](images/crate-boundaries.svg)

### Core and application facade

`sparkles-core` owns vocabularies, indexes, history, write guards, and filtered access views; the server translates HTTP credentials into views and errors into status codes. `sparkles-text` supports BM25F, while the [store text index](search/README.md#full-text-search) scores each quad separately.

The `sparkles` facade exposes `Dataset` (a cheap shared handle around `Store` that installs write guards, query defaults, reasoning state, stored queries, and GraphQL mappings on open) and `Catalog` (named dataset registry, directory locks, clone/restore reservations). Dataset names are aliases; durable UUIDs identify datasets across renames.

### Feature flags and language bindings

The `sparkles` crate enables no default Cargo features and needs neither HTTP nor an async runtime for embedded use. Optional features add text, geometry, reasoning, validation, GraphQL, backups (via a blocking bridge over the async repository engine), and formatting.

- **Python (`sparkles-py`):** Wraps the facade via PyO3.
- **JVM (`sparkles-ffi`):** Exposes Jena `DatasetGraph` over UniFFI with optional ARQ fallback.
- **Node.js (`sparkles-node`):** Binds via napi-rs with RDF/JS terms, running work off the JS thread.
- **HTTP clients (`sparkles-client`, `js/client`):** Remote streaming clients without embedded storage.
- **WASM (`sparkles-fmt-wasm`):** Browser syntax formatter only; the database engine has no WASM build.

### Server-only services

`sparkles-runtime` wraps datasets in `DatasetState` for auth, replication, backups, settings, governance, notifications, durable jobs, and observability. `sparkles-http` serves SPARQL, Graph Store, Fuseki, and ontology routes via Axum; `sparkles-mcp` provides MCP and memory CLI; `sparkles-assist` runs Ask, Explain, ingestion, and GraphRAG; `sparkles-openapi` generates OpenAPI 3.1; `sparkles-lsp` provides CLI/LSP formatting and linting; `sparkles-server` assembles the binary and embedded UI.

Sources: [facade](../crates/sparkles/src/lib.rs), [Dataset](../crates/sparkles/src/dataset.rs), [Catalog](../crates/sparkles/src/catalog/mod.rs), [server state](../crates/sparkles-runtime/src/state.rs), [bindings matrix](../crates/sparkles/bindings.toml).

## Storage: immutable indexes with transactional overlays

Reads scan compressed immutable base generations overlaid with an in-memory delta, while writes serialize through a WAL and publish snapshots atomically via `ArcSwap`.

![Storage and write path with WAL, delta overlay, ArcSwap publication, and background compaction](images/storage-write-path.svg)

### Compact term IDs and RDF identity

Every term maps to a 64-bit `Id` (4-bit tag, 60-bit payload). Canonical integers, decimals, doubles, booleans, and dates store inline so comparisons skip dictionary lookups. Non-canonical spellings (`"01"^^xsd:integer`) and non-fitting values stay in the vocabulary so numeric equality holds without collapsing RDF term identity.

| Vocabulary domain | Ordering and lifecycle | Role |
|---|---|---|
| Base | Immutable, front-coded, key-ordered per generation. | Prefix and range lookups via raw ID ranges. |
| Delta | Append-only, insertion-ordered for live writes. | Captures commits without rewriting base files. |
| Local | Ephemeral per query. | Holds constructed or computed terms. |

Because delta IDs are insertion-ordered and raw ID order differs from general SPARQL value order, the executor resolves ordering explicitly. A persisted numeric side column avoids repeatedly decoding lexical numeric literals.

### Sorted permutations and delta overlays

Sparkles maintains seven sorted permutations (six triple orders with graph column, plus GSPO). Each 32,768-row block stores columns separately using delta and zig-zag varints with LZ4 compression, split into independent 2,048-row frames indexed by `.seg` metadata for range skips, exact range counts, selective column decoding, and decoded-frame caching.

The memory-mapped front-coded base vocabulary uses a sparse in-memory index to bound cold lookups. Read hints suppress kernel read-ahead; queries prefetch constant vocabulary groups and small-scan blocks, while longer scans maintain a rolling read-ahead window (`profile=io` reports I/O counters).

Each permutation overlays structurally shared ordered sets for inserts and deletes. Transactions mutate a private delta and publish via `ArcSwap`, leaving active readers unaffected. The parallel Rayon bulk builder merges partial vocabularies, sorts bounded external runs, builds partner permutations from shared streams, and replaces generations atomically.

Sources: [IDs](../crates/sparkles-core/src/id.rs), [vocabularies](../crates/sparkles-core/src/vocab.rs), [indexes](../crates/sparkles-core/src/index.rs), [builder](../crates/sparkles-core/src/builder.rs), [store](../crates/sparkles-core/src/store.rs).

## Query execution and optimizations

`spargebra` parses SPARQL into algebra, which Sparkles plans using statistics, pruned dynamic programming (bounded by greedy/round fallbacks on large groups), characteristic sets, and sampled filter selectivity. Operators exchange 64-bit ID columns via merge, galloping, hash, or index joins, guarding every fast path with applicability checks and generic fallbacks.

![Query execution pipeline from SPARQL AST through cost planner and eager or cursor execution to serialization](images/query-execution-pipeline.svg)

| Area | Mechanism | Avoided work |
|---|---|---|
| Storage scans | Bound prefixes, selective column decoding, block metadata, prefetch, frame cache. | Skips irrelevant blocks and unused columns. |
| Filters | Numeric/lexical ID ranges, prefix/key pushdown, ID tests, distinct-value caching. | Avoids rejected ranges and duplicate evaluations. |
| Join planning | Pruned DP, sampled selectivity, characteristic sets, Leapfrog Triejoin. | Prevents poor orders and cyclic blowups. |
| Selective joins | Batched distinct keys, clustered seeks, in-block galloping, inequality/band joins. | Avoids full scans and range cross products. |
| Subject stars | Fused constant-predicate `StarJoin` choosing sweeps vs probes by block cost. | Eliminates repeated seeks and intermediate tables. |
| Counts / groups | Metadata and characteristic-set counts, factorized aggregation, run counts, incremental aggregates. | Avoids row materialization for counting/grouping. |
| ORDER BY + LIMIT | Bounded top-k heaps, first-key screening, parallel radix sort, value-ordered scans. | Eliminates full sorts and excluded-row key work. |
| Paths / EXISTS | Batched BFS frontiers, EXISTS decorrelation, specialized anti-joins. | Avoids per-row traversals and correlated subqueries. |
| Search planning | Text subject restriction, spatial range/join/k-NN rewrites, quantized/filtered HNSW. | Shrinks candidates before main query joins. |
| Federation | Bound-join `VALUES` pushdown for `SERVICE`, `loop:`/`bulk:`/`cache:` batching. | Eliminates per-binding remote round trips. |

All optimizations live in `sparkles-core` so embedded callers share them. Toggle switches live in [`Optimizations`](../crates/sparkles-core/src/sparql/ctx.rs) (`QueryOptions`, `SPARKLES_DISABLE_OPTIMIZATIONS`). See [OPTIMIZATIONS.md](internals/OPTIMIZATIONS.md) and implementations in [joinorder.rs](../crates/sparkles-core/src/sparql/joinorder.rs), [leapfrog.rs](../crates/sparkles-core/src/sparql/join/leapfrog.rs), [inequality.rs](../crates/sparkles-core/src/sparql/join/inequality.rs), [factorize.rs](../crates/sparkles-core/src/sparql/factorize.rs), [sortkey.rs](../crates/sparkles-core/src/sparql/sortkey.rs), [indexjoin.rs](../crates/sparkles-core/src/sparql/indexjoin.rs), [exec.rs](../crates/sparkles-core/src/sparql/exec.rs), [bound_service.rs](../crates/sparkles-core/src/sparql/bound_service.rs), and [enhancer.rs](../crates/sparkles-core/src/sparql/enhancer.rs).

### Streaming cursors and disk spill

| Mode | Selection and behavior | Memory and spill |
|---|---|---|
| Automatic (`auto`) | Default across HTTP, CLI, Node, and JVM; runs through the cursor executor (including queries with initial bindings), buffering small answers up to 1 MiB before committing headers so pre-commit errors return an error status. | Charges engine state against query budgets; pipeline barriers (hash builds, `DISTINCT`, aggregates, sorts, `DESCRIBE`) retain bounded state. |
| Streaming (`streaming`) | Commits HTTP headers and streams from the first cursor batch. | Pulls bounded batches with visible, budgeted materialization barriers. |
| Disk spill | Server default (`--spill off` disables) ([design](specs/X08-disk-spill-and-server-memory.md)). | Spills oversized sorts, groups, `DISTINCT`, hash joins, and merge joins to disk. |

Unsupported operators materialize within budgets unless `RejectMaterialization` is set. HTTP streaming uses bounded response queues with cancellation and backpressure; query budgets charge engine state, not client copies or shared caches.

### Cache boundaries

| Cache | Scope | Safety boundary |
|---|---|---|
| Decoded-block cache | Storage block/frame identity across readers. | Read-only index columns; no query results. |
| Subtree-result cache | Canonical plan, generation, commit, dataset scope, triple mask; cross-commit reuse via bounded delta walk (shared with algorithm projections and RDFS-on-read schemas). | Excludes local terms, nondeterministic functions, `SERVICE`; invalidates when touched quads intersect plan patterns. |
| SERVICE cache | Caller identity and remote endpoint. | Isolates credentials and visibility per caller. |

See [memory measurements](benchmarks/memory/RESULTS.md#memory-and-the-speed-it-buys), [known tradeoffs](BENCHMARKS.md#known-tradeoffs), [resource budgets](specs/C01-observability-and-budgets.md), [cursor.rs](../crates/sparkles-core/src/sparql/cursor.rs), [cache.rs](../crates/sparkles-core/src/sparql/cache.rs), and [svccache.rs](../crates/sparkles-core/src/sparql/svccache.rs).

## The commit boundary: durability, validation and previews

Writes pass through no-op detection, write guards, WAL durability, and atomic snapshot publication. Only accepted changes append to the WAL; [bulk rebuilds](storage/README.md#transactions-and-durability) validate replacement generations before switching `CURRENT`.

```mermaid
sequenceDiagram
    participant A as Caller
    participant W as Writer
    A->>W: Stage an update
    alt Preview
        opt Changed data
            W->>W: Check candidate state and record any refusal
        end
        W-->>A: Report and roll back
    else No net change
        W-->>A: Return current head
    else Changed data
        W->>W: Check candidate state
        alt Guard rejects
            W-->>A: Refuse the update
        else Accepted
            W->>W: Write terms and WAL
            W->>W: Wait for durability
            W->>W: Publish new snapshot
            W-->>A: Return commit receipt
        end
    end
```

### Durability and group commit

Each persistent dataset pairs a UUID with a monotonic commit sequence mirrored in receipts and HTTP headers. Checksummed WAL replay separates committed records from torn tails; uncertain sync failures poison the writer to prevent sequence reuse while the commit catalog repairs from durable storage.

Group commit is enabled by default (`SPARKLES_GROUP_COMMIT=off` disables) so concurrent writes share one durability fence and publish only the durable prefix. Bulk loads, forced commits, and writes during full-text rebuilds use the direct path. Full-text updates index only after the durability fence and spatial views travel in speculative snapshots, so no on-disk index references an unsynced commit. In-memory stores share the commit model without disk persistence.

### Write guards and dry-run previews

Configured SHACL or ShEx write guards inspect the candidate post-state at the store boundary (preventing bypass across adapters), supporting incremental affected-node checks, warning/rejection modes, and violation baselines. Missing required guard support fails closed.

Dry-run previews execute the same path, reporting diffs, validation, quotas, and preconditions before rolling back without reserving head, so follow-up writes should pass commit preconditions.

Sources: [store.rs](../crates/sparkles-core/src/store.rs), [group.rs](../crates/sparkles-core/src/store/group.rs), [commit identity](specs/CI-commit-identity.md), [guard.rs](../crates/sparkles-core/src/guard.rs), [write_guard.rs](../crates/sparkles/src/write_guard.rs), [validation](specs/C10-write-time-validation.md), [previews](specs/C15-write-previews.md).

## Compaction, history, branches and backups

Immutable generations serve as both the read-performance unit and the lifecycle unit for history, branching, and backups.

```mermaid
sequenceDiagram
    participant C as Compactor
    participant W as Store writer
    participant B as Bulk builder
    participant R as Readers
    C->>W: Capture snapshot, record new commits
    C->>B: Build replacement base, no writer lock
    W->>W: Keep committing for catch-up
    R->>R: Keep reading retained snapshots
    B-->>C: New immutable generation
    C->>C: Translate IDs, replay commits
    C->>W: Lock briefly for final catch-up
    C->>W: Switch CURRENT and publish
    C-->>W: Release writer lock
    C->>C: Collect unneeded generations
```

### Online compaction

Compaction translates concurrent commit IDs into the new generation's vocabulary and replays them under their original sequence numbers without minting a logical commit. Automatic policies trigger on delta size, WAL size, age, or idle time; the server schedules while the engine owns build, catch-up, atomic swap, and hold-gated reclamation.

![History, branches, and backups converging on immutable generation holds](images/generations-branches-backups.svg)

### History, diffs and change feeds

Point-in-time reads reconstruct retained commits via a sparse WAL index (replaying forward or undoing backward). Named snapshots and retention windows pin generations; warm snapshots keep states resident. A commit that no generation holds is rebuilt by undoing the change log's records from the next retained state. Diffs read logged changes or compare sorted states across rebuilds; large bulk loads into populated stores may log counts only.

### Linked branches and clones

Branches are full stores linked to an immutable upstream generation, sharing base files while isolating writes in branch overlays and vocabularies. Three-way and replayed merges use recorded ancestry, virtual bases, conflict resolution, and guarded commits; offline relinking is supported. Clones copy datasets independently while recording origin.

### Deduplicated backup repositories

Backups hold a generation lease while recording commit file boundaries into content-addressed chunks and appended ranges, skipping unchanged data. Restores stage and verify files before swapping. Filesystem and S3 are primary backends (GCS and Azure are optional with lighter test coverage); retention policies, GC, and authenticated encryption share one engine.

Sources: [compaction.rs](../crates/sparkles-core/src/store/compaction.rs), [link.rs](../crates/sparkles-core/src/store/link.rs), [backup.rs](../crates/sparkles-core/src/store/backup.rs), [sparkles-backup](../crates/sparkles-backup/src/lib.rs), [snapshot repos](specs/F05-snapshot-repositories/README.md).

## Derived data: search, schema and inference

Stored quads and commits remain the system of record; each derived facility tracks its own build identity, freshness, and fallback behavior.

| Facility | Integration | Freshness and tradeoff |
|---|---|---|
| Full-text | Tantivy docs keyed by term keys (`text:query`, BM25, highlights). | Staged at commit with deferred flushes and snapshot reconciliation; WAL catches up or rebuilds; no general historical search. |
| Vectors | Packed quantized vectors (`sq8` default, `f16`, `bq`, `pq`), filtered HNSW, exact delta overlays, `spk:vectorSearch`. | Async HNSW build while exact search runs; HNSW/quantization trade recall for speed; cosine/dot top-k stay exact. |
| Embeddings | Dedicated pool calling external or [local models](specs/F12-local-embeddings.md) and committing vectors. | Keeps provider latency off writes, discards stale work, never self-schedules embedding commits. |
| Spatial | Geometry column, packed R-tree base, snapshot overlays for GeoSPARQL/Jena spatial. | Accelerates range/join/k-NN with unindexed fallback; compaction prebuilds before swap. |
| Schema | Exact class/predicate counts, graph scope, declarations, SHACL constraints. | Incremental updates and commit diffs; drafted shapes remain descriptive until installed. |
| Inference | Semi-naive forward chaining (RDFS, OWL 2 RL, Jena rules, Datalog, SHACL-AF) with Union-Find `owl:sameAs`, RDFS on read, OWL 2 QL rewriting, concurrent OWL 2 EL/Horn-SHIQ/DL classification. | Guarded writes, explicit staleness reporting, full-run fallback when rules/history block incremental updates. |

See [OWL 2 reasoning optimizations](reasoning/optimizations.md).

### Recovery and generation binding

Full-text keys on term keys, so compaction preserves it without rebuilds. Vector and spatial indexes bind to a generation and verify build/config identity on open. During recovery, full-text can refuse queries while RDF reads continue; spatial and vector queries fall back to unindexed/exact scans.

### Query extensions, GraphQL and tabular imports

Schema discovery, reasoning, and validation stay decoupled. GraphQL compiles mapped fields into batched SPARQL algebra on one snapshot under caller views and budgets, and runs the generated mutations of a request as one write transaction. CSVW and CONSTRUCT imports load RDF into storage. Registered Rust callbacks run budgeted, access-filtered reads. `SERVICE path:search` executes shortest-path and bounded traversals directly on the active snapshot, accepting join bindings and reified edge weights.

Sources: [text.rs](../crates/sparkles-core/src/text.rs), [vector.rs](../crates/sparkles-core/src/store/vector.rs), [geo.rs](../crates/sparkles-core/src/store/geo.rs), [reasoning](../crates/sparkles/src/reasoning/mod.rs), [freshness](specs/C08-inference-freshness.md).

## Server policy, agents and shared tooling

HTTP endpoints, MCP tools, Ask, and ingestion share engine-enforced access views, write guards, and review branches.

![Access control, Ask, and ingestion flowing through engine views and review branches into storage](images/access-ask-ingestion-flow.svg)

### Engine-enforced access control

Authentication establishes a principal; authorization derives dataset, branch, endpoint, graph, and triple views. All reads, update `WHERE` clauses, schema reports, search candidates, and diffs execute against that view. Triple protections mask hidden quads as removals and isolate caches. Writes check both pre-state and post-state (including no-ops).

Enforcing visibility below HTTP prevents GraphQL, MCP, and optimized scans from bypassing grants. Whole-dataset operations, including full validation and data-dependent protected feeds, reject restricted callers. The inferred graph carries separate protection because materialized inferences can disclose hidden asserted facts when inference visibility is granted or `inferences = "show"` is configured. Visibility hides triples rather than IRIs referenced inside visible triples.

### Agent memory, MCP and model workflows

Agent memory stores cited RDF facts with provenance, review state, deduplication, supersession, and branch review without embedding an LLM. MCP tools validate queries, resolve entities, recall facts, and preview or run authorized writes. Stored queries bind typed RDF terms and can expose as MCP tools.

Ask and ingestion layer model orchestration above these primitives: Ask grounds questions in caller schema, validates read-only drafts, runs within budgets, and checks citations against rows; ingestion extracts cited spans onto review branches while direct agent assertions remain marked unreviewed.

### Layered settings and notifications

Settings merge built-in defaults, operator defaults, dataset declarations, and runtime patches with locks and source attribution. Each runtime change is appended to the dataset's `settings-log.jsonl` with its author and its old and new values. [Declared prefixes](specs/C20-declared-prefixes.md) layer store bindings below declared prefixes so imports never overwrite declarations. Global model settings and write-only secrets use `sparkles settings --global`, `sparkles secrets`, and `/ui/`. [Outbound notifications](specs/C21-outbound-notifications.md) deliver signed webhooks and ntfy alerts from one worker.

### Observability and shared tooling

The server owns request IDs, access logs, Prometheus metrics, and OpenTelemetry; the engine accepts budgets, cancellation, and progress callbacks via `Control` without embedding a task queue. CLI/editor tools share core parsers, serializers, formatter, and semantic linter (verified for semantic preservation and idempotence across CLI, LSP, HTTP, and browser WASM).

Sources: [access.rs](../crates/sparkles-core/src/access.rs), [triples.rs](../crates/sparkles-core/src/access/triples.rs), [settings](../crates/sparkles-runtime/src/settings/mod.rs), [access control](server/README.md#access-control-and-security), [MCP](ai/README.md#mcp-server).

## Implemented boundaries and evidence

Each dataset uses local files and a single writer. Key deployment boundaries:

| Area | Boundary |
|---|---|
| Distribution | [RDF Patch](storage/versioning.md#rdf-patch) applies atomically; [async replicas](operations/README.md#replication) follow `main` only, support `minCommit`, and need manual promotion. |
| Recovery | No branch-family replication, continuous archiving, quorum, or auto-failover; backups cover single datasets, multi-dataset runs, and whole-server state. |
| History | Needs retained generations; historical full-text needs text pins; pins do not auto-rebase. |
| Encryption | [Backups](specs/F11-encryption-at-rest.md), spills (`--spill encrypted`), and secrets (`--secrets-key`) encrypt separately; live files need host encryption. Backup keys can wrap to post-quantum recipients; there is no KMS. |
| Execution | Automatic reads use streaming cursors (including queries with initial bindings); write txns and collected results default to eager. |
| Query languages | GraphQL caps nested cost; [openCypher](API.md#supported-cypher) reads a subset and refuses writes. |
| Reasoning / shapes | JVM binding exposes `SparklesOnt.model` (`OntModel`) while the native server has no Java `OntModel`; see [classification coverage](reasoning/owl-classification.md#completeness-partial-results-and-benchmarks) and [SHACL/ShEx limits](guides-limitations.md#reasoning-and-validation). |
| Agents / models | [Ask](specs/C18-natural-language-questions-and-ingest/README.md) validates against caller schema; [accuracy and latency](benchmarks/natural-language/RESULTS.md) vary by model. |
| Packaging / scale | Build [bindings](integrations/README.md) from source; no database WASM build; [DBpedia](benchmarks/dbpedia/RESULTS.md) measured 1.24B triples on one host. |
