---
description: Sparkles crate boundaries, QLever-style columnar storage, MVCC commit layer, query planner, execution modes and architectural tradeoffs.
---

# Sparkles architecture

Sparkles is an embeddable, single-writer RDF database with optional single-dataset asynchronous read replicas, a Rust storage and query engine, a Fuseki-compatible HTTP server, and Python, JVM and Node.js bindings. It pairs Apache Jena's observable semantics and operational model with QLever-style sorted indexes and columnar execution, adding durable commits, point-in-time history, branches and derived indexes on top.

Each section links design decisions to their [design specs](specs/README.md), where the Outcome section records what shipped. See [FEATURES.md](FEATURES.md) for current capabilities, [API.md](API.md) for the HTTP contract, [internals/OPTIMIZATIONS.md](internals/OPTIMIZATIONS.md) for operator fast paths, and [BENCHMARKS.md](BENCHMARKS.md) for performance evidence.

```mermaid
flowchart TD
    subgraph server_stack["Split server stack and clients"]
        bin["Binary, CLI and UI · sparkles-server, ui/"]
        http["HTTP and OpenAPI · sparkles-http, sparkles-openapi"]
        agents["MCP, Assist and LSP · sparkles-mcp, sparkles-assist, sparkles-lsp"]
        runtime["Server Runtime · sparkles-runtime"]
        clients["Clients and Bindings · sparkles-client, py, ffi, node"]
    end
    subgraph facade_exec["Facade, planning and execution"]
        rust["Rust Facade · sparkles"]
        views["Access Views and Budgets · sparkles-core, sparkles-budget"]
        planner["Cost Planner and Executor · Eager, Cursor, Spill, WCOJ"]
    end
    subgraph subsystems["Storage and extracted domain crates"]
        storage["Columnar Storage, MVCC and I/O · sparkles-core, sparkles-io, sparkles-alloc"]
        search["Search and Graph · sparkles-text, sparkles-geometry, sparkles-graph"]
        reason["Reasoning and Validation · reasoner, owl, ontology, shacl, shaclc, shex"]
        data["Views, Schema, Mappings and Tools · incremental, schema, mapping, evidence, graphql, backup, fmt, embed, office, memory-import"]
    end
    bin --> http
    bin --> agents
    bin --> runtime
    http --> runtime
    agents --> runtime
    runtime --> rust
    clients --> rust
    rust --> views
    views --> planner
    planner --> storage
    planner --> search
    planner --> reason
    planner --> data
    search --> storage
    reason --> storage
    data --> storage
```

| Layer | Primary crates | Responsibility |
|---|---|---|
| Core engine and I/O | `sparkles-core`, `sparkles-io`, `sparkles-budget`, `sparkles-alloc` | Owns 64-bit term IDs, sorted vocabularies, seven compressed permutations, MVCC deltas, WAL durability, access views, query execution, RDF/SPARQL I/O codecs, budgets and the global allocator. |
| Domain and search engines | `sparkles-geometry`, `sparkles-text`, `sparkles-graph`, `sparkles-incremental`, `sparkles-schema`, `sparkles-mapping`, `sparkles-evidence` | Provides GeoSPARQL geometry and R-trees, text analyzers and BM25F, CSR graph algorithms, incremental views, schema discovery, R2RML/RML/CSVW mappings and evidence records. |
| Reasoning, validation and tools | `sparkles-reasoner`, `sparkles-owl`, `sparkles-ontology`, `sparkles-shacl`, `sparkles-shaclc`, `sparkles-shex`, `sparkles-graphql`, `sparkles-backup`, `sparkles-fmt`, `sparkles-fmt-wasm`, `sparkles-embed`, `sparkles-modelstore`, `sparkles-office`, `sparkles-memory-import` | Implements forward and demand reasoning, OWL 2 axioms and EL/DL classification, SHACL/ShEx validation, GraphQL compilation, encrypted backups, formatting and linting, local embeddings, Office conversion and memory importers. |
| Facade and bindings | `sparkles`, `sparkles-client`, `sparkles-py`, `sparkles-ffi`, `sparkles-node` | Exposes `Dataset` and `Catalog` handles, persisted settings, write guards, admin handles, streaming HTTP clients and Python, JVM and Node.js adapters. |
| Split server stack and UI | `sparkles-runtime`, `sparkles-http`, `sparkles-mcp`, `sparkles-assist`, `sparkles-openapi`, `sparkles-lsp`, `sparkles-server`, `ui/` | Separates dataset runtime state, auth and replication from HTTP/Fuseki routes, MCP tools, Ask/GraphRAG/ingest, OpenAPI schemas, CLI/LSP tooling, binary assembly and the SvelteKit UI. |

* [Compatibility, execution and reuse](#compatibility-execution-and-reuse)
* [Library boundaries and entry points](#library-boundaries-and-entry-points)
* [Storage: immutable indexes with transactional overlays](#storage-immutable-indexes-with-transactional-overlays)
* [Query execution and where optimizations live](#query-execution-and-where-optimizations-live)
* [The commit boundary: durability, validation and previews](#the-commit-boundary-durability-validation-and-previews)
* [Compaction, history, branches and backups](#compaction-history-branches-and-backups)
* [Derived data: search, schema and inference](#derived-data-search-schema-and-inference)
* [Server policy, agents and tooling reuse the engine](#server-policy-agents-and-tooling-reuse-the-engine)
* [Implemented boundaries and evidence](#implemented-boundaries-and-evidence)

## Compatibility, execution and reuse

"Jena on QLever-style internals" describes a division of responsibilities rather than a runtime dependency. The Rust engine embeds neither Jena, Fuseki nor QLever. Only the JVM binding depends on Apache Jena to expose Java APIs and optional ARQ fallback.

| Influence | Adopted | Sparkles differences |
|---|---|---|
| Jena and ARQ | RDF and dataset semantics, SPARQL and ARQ extensions, functions, reasoning profiles, validation and tool behavior. | Runs a Rust planner and executor with term IDs, materialized reasoning with incremental maintenance, and native language APIs. |
| Fuseki and TDB2 | HTTP protocols, endpoint conventions, `/$/` administration, multiple readers with one writer, bulk loading, compaction and backups. | Uses Axum HTTP handling, engine-enforced access views, durable commit identity, retained point-in-time history and linked branches. |
| QLever | Tagged 64-bit IDs, sorted vocabularies, compressed permutation indexes, cost-based join planning, columnar tables and specialized operators. | Preserves exact RDF term identity, adds durable writes, persistent deltas, online compaction, historical reads and derived-index maintenance. |
| Oxigraph crates | `oxrdf` terms, RDF parsers and serializers, `sparesults`, `spargebra` algebra and parsing, and XSD value types. | Replaces the storage database, optimizer and evaluator; does not use RocksDB, `sparopt` or `spareval`. |

This split lets applications keep standard RDF protocols while changing the storage and execution model. Compatibility is verified at the behavioral level rather than binary compatibility with TDB2 files or Lucene indexes. Fuseki configuration import translates supported assembler declarations into Sparkles settings and migration commands rather than running a Java assembler runtime. See [AUDIT](AUDIT.md), [COMPARISON](COMPARISON.md), [G06](specs/G06-arq-query-extensions.md) and [G08](specs/G08-fuseki-configuration.md).

## Library boundaries and entry points

```mermaid
flowchart TB
    subgraph embedded["Embedded callers"]
        rust["Rust application"]
        py["Python · rdflib"]
        java["Java · Kotlin · Jena"]
        node["Node.js · RDF-JS"]
    end
    subgraph served["Server callers"]
        ui["Web UI · SvelteKit"]
        remote["SPARQL, GSP and admin clients"]
        agents["Agents · MCP stdio or HTTP"]
    end
    py --> pyo["sparkles-py · PyO3"]
    java --> ffi["sparkles-jena and sparkles-ffi"]
    node --> napi["sparkles-node · napi-rs"]
    ui --> server
    remote --> server
    agents --> server
    server["Server stack · server, http, runtime, mcp, assist, openapi, lsp"]
    rust --> lib
    pyo --> lib
    ffi --> lib
    napi --> lib
    server --> lib
    lib["sparkles · Dataset, Catalog"] --> core
    lib --> satellites
    satellites["Extracted domain crates · reasoner, owl, shacl, shex, text, geometry, graph, incremental"] --> core
    core["sparkles-core · storage, execution"] --> io["sparkles-io and Oxigraph crates · terms, codecs, parsers"]
```

Arrows indicate integration boundaries rather than an exhaustive Cargo dependency graph. Some satellites operate directly on core snapshots, while the formatter operates on syntax alone without a live store. The server also invokes satellite crates and lower-level APIs where process orchestration requires them.

### Core and application facade

`sparkles-core` owns data and execution invariants across IDs, vocabularies, indexes, bulk building, storage, access views, query execution, history, guards and derived-index lifecycles. Pure RDF and SPARQL I/O codecs live in `sparkles-io`, geometry and CRS transforms in `sparkles-geometry`, text analyzers and BM25F scoring in `sparkles-text`, CSR graph algorithms in `sparkles-graph`, incremental views in `sparkles-incremental`, evidence models in `sparkles-evidence`, schema discovery in `sparkles-schema`, tabular and RML mappings in `sparkles-mapping`, and OWL 2 structural axioms in `sparkles-ontology`. `sparkles-core` enforces permissions expressed as engine views without knowing about HTTP credentials or response codes.

`sparkles` provides the application-facing facade. `Dataset` is a cheap, shared handle around a `Store` and its persisted state, installing validation guards, query defaults, reasoning records, stored queries and GraphQL mappings on open. Administration handles expose history, branches, schema, indexes, settings, reasoning, validation and backups. `Catalog` manages named datasets, directory locks and reservations for clone and restore operations. Dataset names act as aliases while durable UUIDs identify datasets across renames.

### Feature flags and language bindings

The Rust facade enables no default Cargo features and requires neither an HTTP server nor an async runtime for ordinary database use. Optional features add text, geometry, reasoning, validation, GraphQL, backups and formatting; the backup facade provides a blocking bridge over its async repository engine, while the server enables a broader feature set.

Language adapters share database semantics while using distinct transport lifecycles:

* Python wraps the facade through PyO3.
* The JVM binding exposes Jena's `DatasetGraph` over a UniFFI library and can fall back to ARQ when native execution does not cover a Java-side feature.
* Node.js binds via napi-rs with RDF/JS terms and runs database work off the JavaScript thread.
* `sparkles-client` and `js/client` communicate with remote HTTP endpoints rather than embedding a local store.
* Only the syntax formatter ships a browser WASM build; the database engine has no WASM build.

### Server-only services

Keeping core invariants in the library makes them reusable everywhere, while a seven-crate server stack owns process-level services beyond storage and query execution. `sparkles-runtime` wraps `Dataset` with `DatasetState` for authentication, replication, backup runtime, layered operator settings, governance, notifications, durable jobs and observability. `sparkles-http` owns the Axum router and SPARQL, Graph Store, Fuseki and ontology routes; `sparkles-mcp` implements the MCP server and memory CLI; `sparkles-assist` implements Ask, Explain, ingestion and GraphRAG; `sparkles-openapi` builds the OpenAPI 3.1 schema; `sparkles-lsp` implements the formatter, linter and language server CLI; and `sparkles-server` remains the thin binary crate assembling the CLI, embedded web UI and HTTP router. The HTTP and library parity map tracks these deliberate boundaries so a new HTTP route does not automatically imply a method in every binding.

Primary implementations and specifications live in [facade](../crates/sparkles/src/lib.rs), [Dataset](../crates/sparkles/src/dataset.rs), [Catalog](../crates/sparkles/src/catalog/mod.rs), [server state](../crates/sparkles-runtime/src/state.rs), [HTTP and library parity](../crates/sparkles/tests/integration/parity.rs), [bindings matrix](../crates/sparkles/bindings.toml), [P01](specs/P01-python-bindings.md), [P02](specs/P02-rust-client.md), [P03](specs/P03-query-extensions.md), [P04](specs/P04-jvm-bindings/README.md), [P05](specs/P05-node-bindings.md) and [P06](specs/P06-library-admin-api.md).

## Storage: immutable indexes with transactional overlays

```mermaid
flowchart LR
    subgraph writes["Transactional write path"]
        write["Write"] --> wal["Checksummed WAL"]
        wal --> gc["Group Commit"]
        gc --> delta["Delta Overlay · Inserts and Deletes"]
    end
    subgraph base["Immutable generation"]
        bulk["Parallel Bulk Build"] --> gen["Segmented Permutations and Vocabulary"]
        delta --> compact["Partial or Full Compaction"]
        compact --> gen
    end
    delta --> snap["MVCC Snapshot · ArcSwap"]
    gen --> snap
    snap --> readers["Concurrent Readers and Cursors"]
```

### Terms stay compact without losing RDF identity

Every stored term maps to a 64-bit `Id` composed of a 4-bit tag and a 60-bit payload. Canonical, representable integers, decimals, doubles, booleans and dates store inline so arithmetic and comparison bypass dictionary lookups.

Inlining preserves both value and lexical identity. `"1"^^xsd:integer` stores inline, whereas `"01"^^xsd:integer` remains in the vocabulary. Both compare equal numerically without collapsing into the same RDF term, and values that cannot fit losslessly remain in the dictionary.

| Vocabulary domain | Ordering and lifecycle | Role in execution |
|---|---|---|
| Base | Immutable, front-coded and key-ordered per generation. | Supports prefix and range lookups via raw ID ranges. |
| Delta | Append-only and insertion-ordered for newly committed terms. | Captures live writes without rewriting base dictionary files. |
| Local | Ephemeral per query for constructed or computed terms. | Holds query-created terms without mutating store state. |

Because insertion-ordered delta IDs do not share base key order and raw ID order does not equal general SPARQL value order, the executor resolves ordering explicitly. A persisted numeric column also avoids repeatedly decoding numeric literals whose lexical spelling keeps them in the vocabulary.

### Sorted permutations make reads cheap and deltas make writes possible

The store maintains seven sorted permutations: six triple orders each carrying the graph column, plus GSPO for graph-leading scans. Blocks hold up to 32,768 rows with each column encoded independently using delta and zig-zag varints followed by LZ4 compression. Each column splits into independent 2,048-row frames described by an adjacent `.seg` metadata file. In-memory block bounds and frame offsets allow range skips, exact range counts, selective column decoding and decoded-frame caching.

The base vocabulary is front-coded and memory-mapped behind a sparse in-memory index that narrows cold lookups to a small group of blocks. Read hints suppress indiscriminate kernel read-ahead. Queries prefetch vocabulary groups for constants and blocks for small scans before execution, while longer scans maintain a rolling read-ahead window. Passing `profile=io` reports the reads performed by a query independently of result caching.

Rather than mutating sorted files in place, each permutation overlays structurally shared ordered sets for inserts and deletes. Transactions mutate a private delta and publish a new immutable snapshot atomically through `ArcSwap`, leaving active readers on their prior snapshots while a single writer serializes commits per store.

The bulk builder uses Rayon, partial vocabulary merges, bounded sort chunks and external runs to build partner permutations from shared streams while gathering statistics. Bulk publication replaces a generation atomically, whereas incremental writes append to the active generation's WAL and delta overlay.

Primary implementations live in [IDs](../crates/sparkles-core/src/id.rs), [vocabularies](../crates/sparkles-core/src/vocab.rs), [indexes and read hints](../crates/sparkles-core/src/index.rs), [builder](../crates/sparkles-core/src/builder.rs) and [store](../crates/sparkles-core/src/store.rs).

## Query execution and where optimizations live

```mermaid
flowchart LR
    ast["SPARQL AST · spargebra"] --> planner["Cost Planner · Rewrites and Join Order"]
    ctx["Access View, Stats and Budgets"] --> planner
    planner --> router{"Execution Mode Router"}
    router -->|"Small or selective plan"| eager["Eager · Columnar Tables"]
    router -->|"Large scan or resumable join"| cursor["Streaming Cursor · Batches"]
    router -->|"Exceeds memory budget"| spill["Disk-Spill Execution"]
    eager --> out["Resolve Terms and Serialize"]
    cursor --> out
    spill --> out
```

The `spargebra` parser produces syntax and SPARQL algebra, after which Sparkles chooses physical operators using its own statistics and cost model. Pruned dynamic programming searches connected join groups while preserving useful sort orders, bounded by a greedy plan or bounded rounds on larger groups. Estimates combine distinct-value counts, predicate multiplicities, characteristic sets and sampled filter selectivity so planning cost stays bounded.

Operators exchange columns of 64-bit IDs rather than per-row RDF objects. Sorted inputs run merge and galloping joins, while other shapes use hash or index joins. Every operator preserves SPARQL duplicate counts, unbound-variable compatibility, graph scoping and expression error semantics, with applicability checks guarding every fast path and falling back to generic evaluation.

| Optimization area | Mechanism | Avoided work |
|---|---|---|
| Storage scans | Bound-prefix scans, selective column decoding, block metadata, prefetch and decoded-block caching. | Skips irrelevant blocks and avoids decoding unused columns. |
| Filters | Numeric and lexical ID ranges, prefix and key-range pushdown, ID tests and distinct-value evaluation. | Avoids scanning rejected ranges and re-evaluating identical terms. |
| Join planning | Pruned dynamic programming with sampled selectivity, characteristic sets and worst-case-optimal Leapfrog Triejoin for cyclic subgraphs. | Prevents poor join orders, eliminates cyclic intermediate blowups and bounds planning overhead. |
| Selective joins | Batched distinct input keys, clustered index seeks, in-block galloping and range/band inequality joins. | Avoids full predicate scans for small left-hand inputs and range-filtered cross products. |
| Subject stars | Fuses consecutive constant-predicate index joins, choosing subject sweeps or probes by block cost. | Eliminates repeated subject seeks and intermediate join tables. |
| Counts and groups | Metadata and characteristic-set counts, factorized aggregation with multiplicity pushdown, run counts and incremental aggregates. | Avoids materializing rows needed only for counting or aggregation. |
| ORDER BY with LIMIT | Bounded top-k heaps, first-key screening, parallel radix sort keys and value-ordered index scans. | Eliminates full sorts and trailing key evaluation for excluded rows. |
| Paths and existence | Batched frontier expansion, eligible EXISTS decorrelation and specialized anti-joins. | Avoids per-row graph traversals and correlated subquery re-execution. |
| Search planning | Text subject restriction, spatial range, join and nearest-neighbor rewrites and quantized or filtered HNSW vector search. | Shrinks candidate sets before evaluating broader query structure. |
| Federation | Automatic bound-join `VALUES` pushdown for plain `SERVICE` plus `loop:`, `bulk:` and `cache:` batching with caller-scoped result caching. | Eliminates repeated remote round trips for correlated bindings. |

All optimizations live inside `sparkles-core` so embedded callers share them. [`Optimizations`](../crates/sparkles-core/src/sparql/ctx.rs) lists every toggleable switch exposed via `QueryOptions` and `SPARKLES_DISABLE_OPTIMIZATIONS`. Implementations span [join ordering](../crates/sparkles-core/src/sparql/joinorder.rs), [Leapfrog Triejoin](../crates/sparkles-core/src/sparql/join/leapfrog.rs), [inequality joins](../crates/sparkles-core/src/sparql/join/inequality.rs), [factorized aggregation](../crates/sparkles-core/src/sparql/factorize.rs), [sort keys](../crates/sparkles-core/src/sparql/sortkey.rs), [index joins and star fusion](../crates/sparkles-core/src/sparql/indexjoin.rs), [eager execution](../crates/sparkles-core/src/sparql/exec.rs), [bound SERVICE pushdown](../crates/sparkles-core/src/sparql/bound_service.rs) and [SERVICE enhancement](../crates/sparkles-core/src/sparql/enhancer.rs), with detailed applicability rules and measurements documented in the [query optimization reference](internals/OPTIMIZATIONS.md).

### Eager execution and cursors have different memory costs

| Mode | Selection and behavior | Memory and barrier rules |
|---|---|---|
| Eager | Default for small plans and non-streamable operators; materializes columnar intermediate tables. | Charges engine state against query memory budgets until completion. |
| Streaming cursor | Explicit via [X05](specs/X05-streaming-query-execution.md) or chosen automatically for plain immutable scans of at least 1,000 estimated rows. | Pulls bounded batches and shares read-only decoded columns; hash builds, `DISTINCT`, aggregates, top-k heaps, full sorts and `DESCRIBE` retain required state. |
| Disk spill | Enabled by default on the server ([X08](specs/X08-disk-spill-and-server-memory.md)); disables with `--spill off`. | Writes excess cursor sort, grouping, `DISTINCT`, hash join and merge join runs to disk when memory budgets fill. |

Automatic execution is the default over HTTP, in the CLI, in Node and in the JVM library. Unsupported operators materialize within the same budgets unless the caller sets `RejectMaterialization`.

HTTP streaming pairs execution with a producer and bounded response queues, preserving cancellation and backpressure through body completion. Streaming serialization of an eager result does not make upstream execution incremental, and foreign bindings incur their own batching and term-copy overhead. Query budgets charge engine state rather than application-retained copies or shared process caches.

### Caches are separated by what they can safely reuse

| Cache | Key and scope | Safety boundary |
|---|---|---|
| Decoded-block cache | Storage block and frame identity across readers. | Shares read-only decompressed index columns without caching query results. |
| Subtree-result cache | Canonical plan, generation instance, commit, dataset scope and triple mask, with cross-commit reuse across unrelated commits when a bounded delta walk proves no readable quad changed (also shared by algorithm projection and RDFS-on-read schema caches). | Excludes query-local terms, nondeterministic functions and `SERVICE`; respects request limits and invalidates whenever touched quads intersect the plan's read patterns. |
| SERVICE cache | Caller identity and remote endpoint. | Isolates credentials and visible data across callers. |

Decoded caching and eager tables trade memory for throughput. Because performance depends on workload shape and removing one cache leaves the others intact, consult [memory measurements](benchmarks/memory/RESULTS.md#memory-and-the-speed-it-buys) and [known tradeoffs](BENCHMARKS.md#known-tradeoffs) when evaluating specific queries.

Primary implementations and specifications live in [cursor execution](../crates/sparkles-core/src/sparql/cursor.rs), [result cache](../crates/sparkles-core/src/sparql/cache.rs), [SERVICE cache](../crates/sparkles-core/src/sparql/svccache.rs), [C01](specs/C01-observability-and-budgets.md), [G10](specs/G10-service-enhancer.md) and [P03](specs/P03-query-extensions.md).

## The commit boundary: durability, validation and previews

Every write path enters the same transaction boundary, covering SPARQL Update, graph writes, imports, RDF Patch, reasoning output, embedding output and merges.

```mermaid
sequenceDiagram
    participant A as App
    participant W as Writer
    participant G as Guard
    participant D as WAL
    participant R as Snapshot
    A->>W: Begin and apply changes
    W->>G: Check writes and post-state
    G-->>W: Permit or reject, with summary
    alt Preview requested
        W-->>A: Changes and checks, then roll back
    else Accepted commit with net changes
        W->>D: Write new terms and commit records
        W->>D: Sync durability-critical files
        D-->>W: Durable commit
        W->>R: Publish snapshot and commit ID
        W-->>A: Receipt · dataset ID, sequence
    end
```

### Durability and group commit

Readers continue reading the prior snapshot until publication completes. Each durable dataset pairs a UUID with a monotonic commit sequence, and transactions with no net change return the unchanged head without allocating a commit. Receipts carry identity, net counts and validation summaries, mirrored in HTTP response headers. Checksummed WAL replay separates committed records from torn tails, while an uncertain write or sync failure poisons the writer to prevent sequence reuse; the commit catalog repairs from durable storage.

Bulk loads bypass per-quad WAL logging by building and validating a replacement generation and atomically switching `CURRENT`. For ordinary persistent writes, group commit is enabled by default (`--no-group-commit` disables it) to share one durability fence across admitted writes and publish only the durable prefix. Ineligible writes such as bulk loads, forced commits and writes during full-text rebuilds use the direct commit path. Full-text changes enter the text index only after their durability fence and spatial views travel inside speculative snapshots, so no on-disk index references an unsynchronized commit. In-memory stores share the commit and snapshot model without disk persistence.

### Write guards and dry-run previews

The store runs any configured write guard on the candidate post-state before committing. The facade installs SHACL or ShEx guards supporting incremental affected-node validation with full-validation fallbacks, configurable warning or rejection modes, and baseline tracking for pre-existing violations. Missing required guard support fails closed. Keeping validation at the store boundary ensures no adapter can bypass it by avoiding HTTP.

Dry-run previews execute the same transaction machinery, reporting proposed changes, validation results, quota checks and preconditions before rolling back. Previews do not reserve the dataset head, so subsequent writes must pass commit preconditions to avoid race conditions.

Primary implementations and specifications live in [transaction commit](../crates/sparkles-core/src/store.rs), [group commit](../crates/sparkles-core/src/store/group.rs), [guard contract](../crates/sparkles-core/src/guard.rs), [library guard](../crates/sparkles/src/write_guard.rs), [CI](specs/CI-commit-identity.md), [C10](specs/C10-write-time-validation.md), [C15](specs/C15-write-previews.md) and [F10](specs/F10-replication.md).

## Compaction, history, branches and backups

Immutable generations serve as both a read-performance asset and the unit of storage lifecycle management.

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

Compaction prevents growing deltas from dominating scan cost without blocking writers during the rebuild. The compactor translates IDs into the new generation's vocabulary and replays concurrent commits into the replacement WAL under their original sequence numbers, so physical compaction never mints a logical data commit. Automatic policies trigger from delta size, WAL size, age or idle time, with the server handling scheduling and the engine owning the build, catch-up, atomic switch and generation reclamation governed by active snapshots and history holds.

```mermaid
flowchart TB
    subgraph history["History"]
        identity["Dataset identity and commits"] --> historical["Generations and WAL replay"]
        historical --> pins["Point-in-time reads, snapshots"]
        identity --> changes["Diffs, change feed, history"]
    end
    subgraph branching["Branches and merges"]
        base["Upstream generation at fork"] --> main["Main · later commits"]
        base --> branch["Branch · own delta and WAL"]
        main --> merge["Three-way or replay merge"]
        branch --> merge
        merge --> commit["Guarded merge transaction"]
    end
    subgraph backups["Backups"]
        capture["Capture at commit boundary"] --> repo["Deduplicated repository"]
    end
    holds["Generation holds"]
    pins --> holds
    branch --> holds
    capture --> holds
```

### History, diffs and change feeds

Point-in-time selectors resolve to commits whose generations remain retained. Reconstruction uses a sparse WAL index to replay forward or undo backward from a known state. Named snapshots and retention windows hold needed generations, and warm snapshots can keep materialized states resident. A retained change log alone does not guarantee state reconstruction once its base generation is reclaimed.

Diffs read logged commit changes when available and fall back to comparing sorted states across rebuild boundaries. Change feeds page or stream commits, and history queries expose changes in SPARQL. Large bulk commits into non-empty datasets may record counts only in the change log rather than individual quads.

### Linked branches and clones

A branch is a standard store with its own writes and history linked to an immutable upstream generation. Linked generations share base files while branch overlays and vocabulary boundaries isolate the fork from later upstream writes. Three-way and replayed merges use recorded ancestry, explicit conflict resolution and ordinary guarded commits on the target, with recursive virtual bases and offline relinking supported. A clone differs by creating an independent dataset copy that records its origin.

### Deduplicated backup repositories

Backup capture records a commit and its required file boundaries while holding a generation lease against reclamation. Repository manifests reference content-addressed chunks and appended file ranges to skip re-uploading unchanged data, and restore stages and verifies files before swapping the target. Filesystem and S3 repositories are the primary backends, while GCS and Azure remain optional features untested in CI. Policies, garbage collection and optional authenticated repository encryption with key-management workflows share the same repository engine.

Primary implementations and specifications live in [compaction](../crates/sparkles-core/src/store/compaction.rs), [linked generations](../crates/sparkles-core/src/store/link.rs), [backup capture](../crates/sparkles-core/src/store/backup.rs), [repository engine](../crates/sparkles-backup/src/lib.rs), [C06](specs/C06-clone-to-sandbox.md), [C13](specs/C13-automatic-compaction.md), [F05](specs/F05-snapshot-repositories/README.md), [F06](specs/F06-snapshots-and-point-in-time.md), [F09](specs/F09-branches-and-merges.md) and [F11](specs/F11-encryption-at-rest.md).

## Derived data: search, schema and inference

Stored RDF quads and durable commits remain the system of record. Each derived index or report maintains its own build identity, freshness model and failure semantics.

| Facility | Storage and query integration | Freshness and cost tradeoff |
|---|---|---|
| Full-text | Tantivy documents keyed by term keys serving `text:query`, BM25 and highlighting. | Stages documents in commit with deferred flushes and snapshot reconciliation; WAL recovery catches up or rebuilds, without general historical search. |
| Vectors | Packed generation vectors with quantization (`sq8` default, `f16`, `bq`, `pq`), filtered HNSW graphs, per-generation result caching, exact delta overlays and `spk:vectorSearch`. | Builds HNSW asynchronously while exact search stays available; quantization and HNSW trade recall for speed and memory while cosine and dot-product top-k stay exact. |
| Embeddings | Workers call external providers or local models on a dedicated pool ([F12](specs/F12-local-embeddings.md)) and commit vectors. | Keeps provider latency off writes, discards stale work on apply, tracks catch-up freshness and never self-schedules embedding commits. |
| Spatial | Parsed geometry column, packed R-tree base and snapshot overlays for GeoSPARQL and Jena spatial functions. | Accelerates range, spatial-join and nearest-neighbor plans with unindexed fallback until rebuilt; compaction prebuilds geometry state before switching. |
| Schema | Exact observed class and predicate counts, graph scope, declarations and SHACL constraints. | Updates incrementally from commit changes and diffs across commits; drafted shapes stay descriptive until installed as a write guard. |
| Inference | Semi-naive forward chaining (RDFS, OWL 2 RL, Jena rules, Datalog, SHACL-AF) with default-on Union-Find `owl:sameAs` compression, RDFS on read, OWL 2 QL rewriting and concurrent OWL 2 EL, Horn-SHIQ and bounded disjunctive DL classification. | Publishes via guarded writes, reports staleness explicitly and falls back to full runs when rules or history prevent incremental updates. |

### Recovery and generation binding

Because full-text documents key on term keys rather than generation-local IDs, compaction preserves the text index without rebuilding it. Vector and spatial indexes instead bind to a specific generation and verify persisted files against build and configuration identity. During startup recovery, full-text search can refuse queries while ordinary RDF reads proceed; spatial and vector queries instead retain unindexed scan and exact fallbacks.

### Query extensions, GraphQL and tabular imports

Schema discovery, reasoning and validation remain decoupled: schema discovery describes observed data, reasoning derives entailments and SHACL or ShEx validates contracts. Read-only GraphQL compiles mapped fields into batched SPARQL algebra on a single snapshot, sharing the caller's access view, deadline and work budget across fetch groups. CSVW and CONSTRUCT-template tabular imports load RDF into the store rather than introducing a separate tabular query engine. Registered Rust scalar, property and aggregate callbacks extend per-query evaluation with budgeted, access-filtered reads.

`SERVICE path:search` extends SPARQL property paths as an execution operator rather than a separate graph database. It returns one, all or k shortest paths and bounded-length enumerations from the active snapshot and graph view, accepting endpoint bindings from surrounding joins and edge weights from RDF reifiers.

Primary implementations and specifications live in [text lifecycle](../crates/sparkles-core/src/text.rs), [vector lifecycle](../crates/sparkles-core/src/store/vector.rs), [spatial lifecycle](../crates/sparkles-core/src/store/geo.rs), [reasoning facade](../crates/sparkles/src/reasoning/mod.rs), [C02](specs/C02-schema-discovery.md), [C03](specs/C03-graphql/README.md), [C05](specs/C05-tabular-imports.md), [C08](specs/C08-inference-freshness.md), [F03](specs/F03-full-text-search/README.md), [F04](specs/F04-vector-search.md), [F07](specs/F07-path-search.md), [F08](specs/F08-embeddings-on-write.md), [F12](specs/F12-local-embeddings.md), [G01](specs/G01-geosparql/README.md), [G02](specs/G02-shex/README.md) and [G03](specs/G03-shaclc.md).

## Server policy, agents and tooling reuse the engine

```mermaid
flowchart TB
    caller["Authenticated caller"] --> grants["Dataset, branch, endpoint grants"]
    grants --> tools["MCP tools and HTTP adapters"]
    tools --> view["Engine view and budgets"]
    question["Question"] --> ask["Ask · ground, draft, check, cite"]
    model["Model providers"] --> ask
    ask --> model
    ask --> tools
    docs["Documents and transcripts"] --> ingest["Extract with source spans"]
    model --> ingest
    ingest --> model
    ingest --> review["Review branch and provenance"]
    review --> guarded["Promotion or guarded merge"]
    guarded --> engine["Transactions and RDF storage"]
    view --> engine
    settings["Layered settings sources"] --> effective["Effective settings and locks"]
    effective --> ask
    effective --> ingest
```

### Engine-enforced access control

Authentication establishes a principal, and authorization derives dataset, branch and endpoint grants alongside engine-level graph and triple views. Queries, update `WHERE` clauses, schema reports, search candidates and diffs all execute against that view. Triple protections build a masked snapshot representing hidden quads as removals, and view-scoped caches prevent reusing unrestricted counts or results. Writes validate requested quads against both pre-state and post-state, including requests that would otherwise be no-ops.

Enforcing visibility below HTTP ensures GraphQL, MCP and optimized scans cannot bypass grants. Operations requiring a whole-dataset view, including full validation and data-dependent protected change feeds, explicitly reject restricted callers. The inferred graph carries separate protection because unrestricted entailments can leak hidden asserted triples. Visibility hides triples rather than every IRI referenced inside a visible triple.

### Agent memory, MCP and model workflows

Agent memory stores cited RDF facts with provenance, review state, deduplication, supersession and branch-based review without requiring a model inside the database. MCP tools validate queries against schema, resolve entities, recall cited facts and preview or execute authorized writes. Stored queries bind typed RDF terms instead of interpolating strings into SPARQL and can be exposed as MCP tools.

The server's Ask and ingestion services layer model orchestration on top of these primitives. Ask grounds questions in the caller's schema and tools, validates a read-only query draft, runs it within caller budgets and checks summary citations against returned rows. Ingestion extracts facts with cited source spans onto review branches, while direct agent assertions can remain usable yet marked unreviewed. Both workflows pass through standard access controls and write guards.

### Layered settings and notifications

Layered settings merge built-in defaults, operator defaults, dataset declarations and runtime patches in order across assistant, memory, ingestion and prefix configuration, with locks preserving authoritative values and API responses explaining effective sources. Declared prefixes ([C20](specs/C20-declared-prefixes.md)) start from well-known defaults and treat loaded store bindings as the runtime layer so imported data never overwrites a declared prefix.

Server-wide model configuration and write-only secrets extend the registry via `sparkles settings --global`, `sparkles secrets` and the server UI. Outbound notifications ([C21](specs/C21-outbound-notifications.md)) add a single delivery worker that sends signed webhooks and ntfy alerts when agent memory awaits review, a backup policy fails or a model budget expires. Dataset administration handles expose engine settings separately rather than wrapping every stored setting in the process registry.

### Observability and shared tooling

The server owns request IDs, access logs, Prometheus metrics and OpenTelemetry export, while the engine accepts budgets, cancellation tokens and progress callbacks through `Control`. Long-running library operations adapt to cancellable server tasks without placing a task queue inside the library. Query memory budgets estimate and charge engine state rather than imposing a hard allocator cap on the process.

CLI and editor tools reuse the same core crates. Jena-style file commands share the core parsers and serializers, and the formatter and semantic linter verify semantic preservation and idempotence across CLI, LSP, HTTP and the optional browser WASM build. Automated tests check the OpenAPI specification against the route table, and generated shell completions and man pages mirror the CLI. File and transport compression codecs remain separate from LZ4 block compression inside permutation indexes.

Primary implementations and specifications live in [graph access](../crates/sparkles-core/src/access.rs), [triple protections](../crates/sparkles-core/src/access/triples.rs), [layered settings](../crates/sparkles-runtime/src/settings/mod.rs), [C09](specs/C09-dataset-access-control.md), [C11](specs/C11-mcp-server.md), [C12](specs/C12-graph-access-control.md), [C12b](specs/C12b-triple-access-control.md), [C16](specs/C16-stored-queries.md), [C17](specs/C17-agent-memory.md), [C18](specs/C18-natural-language-questions-and-ingest/README.md), [C19](specs/C19-layered-settings.md), [G05](specs/G05-command-line-tools.md), [X01](specs/X01-compression-codecs.md), [X02](specs/X02-formatter/README.md), [X03](specs/X03-openapi-and-completions.md) and [X04](specs/X04-linter.md).

## Implemented boundaries and evidence

The single-writer, local-disk architecture defines these current operational boundaries:

| Area | Current boundary |
|---|---|
| Distribution | F10 Phase 1 RDF Patch application and Phase 2a single-dataset asynchronous read replicas on `main` (verified capture or backup bootstrap, persistent commit follow, `minCommit` freshness and manual promotion) are shipped. Branch-family replication, continuous archiving, synchronous quorum and automated failover remain in Phases 2b and 3 (roadmap item 66). |
| History | Historical reads require retained generations and exclude general full-text search or automatic pin rebasing. Branch backups run per dataset, without whole-server backup. |
| Encryption | F11 encrypts backup repositories with operator key workflows, `--spill encrypted` encrypts query spill files and `--secrets-key` seals runtime secrets, while live dataset files remain unencrypted. Content-defined chunking and KMS-backed live encryption are absent. |
| Execution | Automatic mode streams eligible scans while eager operators hold state within budgets. Server sorts, groupings, `DISTINCT` and joins spill to disk by default (`--spill off` disables spill). |
| Query languages | Read-only GraphQL ships with nested-query cost limits. Cypher remains [specified only](specs/F01-cypher.md) without a property-graph frontend. |
| Reasoning and shapes | Materialized reasoning, RDFS on read, OWL 2 QL, demand derivation (including Jena backward and hybrid rules) and native OWL 2 EL, Horn-SHIQ and bounded disjunctive DL classification ship without a native Jena `OntModel` API. ShEx 2.2 and SHACL 1.2 follow [compatibility boundaries](CAPABILITIES.md#compatibility-boundaries). |
| Agents and models | Model clients are tested against mock endpoints without a live-model evaluation matrix; live-model evaluation remains open ([C18](specs/C18-natural-language-questions-and-ingest/README.md)). |
| Packaging and scale | Bindings remain unpublished to package registries and the engine lacks a browser WASM build. Published measurements reach 1.24 billion triples on one host. |

Automated test suites enforce these boundaries continuously:

* W3C query, update and RDF suites verify standards conformance, while Jena contract and differential suites verify dataset behavior, extensions, functions and GeoSPARQL.
* Access-control tests verify restricted query output against stores holding only the caller's visible triples.
* Cursor tests verify small batch sizes, snapshot retention, cancellation and HTTP backpressure.
* Durability tests exercise WAL replay, online compaction, history reconstruction and branch merges.
* Parity maps verify API, library and binding coverage, and benchmark runners check answer correctness before recording timings.

These suites verify implemented paths without claiming coverage of unshipped spec phases or arbitrary deployment conditions. Consult the [spec status index](specs/README.md), individual Outcomes and the [development guide](DEVELOPMENT.md) when evaluating specific features. For architectural changes, keep each invariant with its owner: visibility and commit safety in `sparkles-core`, dataset lifecycle in `sparkles`, and caller identity and process orchestration in `sparkles-runtime` and the split server crates.
