---
description: Feature comparison, additions and deliberate design divergences between Sparkles and Apache Jena/Fuseki, QLever, Fluree and Oxigraph.
---

# Sparkles compared

This page compares Sparkles with Apache Jena/Fuseki, QLever, Fluree and Oxigraph across feature coverage, remaining differences and deliberate design divergences. [ARCHITECTURE.md](ARCHITECTURE.md) explains the engine design, the [query optimization reference](internals/OPTIMIZATIONS.md) records operator fast paths, [BENCHMARKS.md](BENCHMARKS.md#known-tradeoffs) lists measured results including losses, and [CAPABILITIES.md](CAPABILITIES.md) owns the capability matrix.

Sparkles is an unreleased development build. Comparisons reflect documented scope rather than parity with every version or configuration; the [benchmark reference setup](benchmarks/reference/README.md) records the compared versions.

## Positioning overview

![Sparkles positioning overview combining Apache Jena and Fuseki compatibility, QLever-style columnar indexes, Fluree-inspired commits and branches, and shared Oxigraph parser crates](images/sparkles-positioning.svg)

| Engine | Core strength | Storage and runtime | Best fit |
|---|---|---|---|
| Sparkles | Fuseki compatibility on columnar indexes with MVCC commits, branches, OWL/SHACL and search. | Rust binary and bindings; 7 compressed permutations plus WAL delta. | Single-writer RDF workloads (with optional async read replicas) needing fast analytics, Jena protocols and versioning. |
| Apache Jena / Fuseki | Broadest RDF ecosystem, ARQ extensions, Java APIs and pluggable assemblers. | JVM runtime; TDB2 copy-on-write B+trees and Lucene indexes. | Java applications requiring `OntModel`, Shiro or Java plugin hooks. |
| QLever | Multi-billion-triple analytical SPARQL throughput with lazy block streaming. | C++ server; compressed permutation indexes with FSST vocabularies. | Read-heavy public endpoints at tens of billions of triples. |
| Fluree | Signed, permissioned multi-ledger version history with Raft clustering and Cypher. | Rust server; columnar novelty indexes on file, S3 or DynamoDB. | Cryptographically verified ledgers and distributed multi-ledger deployments. |
| Oxigraph | Lightweight embedded RDF store and WASM toolkit on RocksDB. | Rust, Python and JS/WASM; RocksDB LSM tree with 9 orders. | Minimal embedded or browser RDF stores without server administration. |

* [Feature comparison by engine](#feature-comparison-by-engine)
  * [vs. Apache Jena / Fuseki](#vs-apache-jena--fuseki)
  * [vs. QLever](#vs-qlever)
  * [vs. Fluree](#vs-fluree)
  * [vs. Oxigraph](#vs-oxigraph)
* [Divergences from Jena / QLever (decisions)](#divergences-from-jena--qlever-decisions)
  * [General](#general)
  * [Server defaults](#server-defaults)
  * [GeoSPARQL](#geosparql)

## Feature comparison by engine

### vs. Apache Jena / Fuseki

#### Fuseki migration checklist

| What carries over | What to configure | What needs a replacement |
|---|---|---|
| Standard SPARQL Query, Update and Graph Store requests | Set dataset URLs, authentication, CORS origins and request limits in Sparkles. | Export TDB2 data as RDF and load it into a new Sparkles store. |
| Jena applications using `DatasetGraph` | [Check which queries fall back to ARQ](integrations/README.md) in the JVM binding. | The native server cannot load Java plugins or Fuseki assembler configurations. |

#### Jena and Fuseki feature coverage

| Area | Jena / Fuseki | Sparkles |
|---|---|---|
| Full-text search | `jena-text` (Lucene) and `text:query`. | Tantivy BM25 `text:query` with highlighting, 29 Lucene analyzers and CJK segmenters. Multi-field BM25F awaits query wiring ([search](search/README.md#full-text-search)). |
| Spatial | GeoSPARQL functions, property functions, spatial index and Apache SIS CRS conversion. | GeoSPARQL 1.1, packed R-tree index, spatial joins and Jena spatial functions with narrower CRS and geometry scope ([GeoSPARQL](search/README.md#geosparql)). |
| Shape languages | ShEx (`jena-shex`) and SHACL Compact Syntax (SHACLC) as an RDF syntax. | SHACL Core, SPARQL and 1.2 plus ShEx 2.2 (`EXTENDS`, `ABSTRACT`, SPARQL selectors). SHACLC covers shapes only ([validation](reasoning/validation.md)). |
| Inference | On-the-fly inference, forward and backward rules, OWL profiles and RDFS on read. | Incremental RDFS, OWL 2 RL, Jena, Datalog, SHACL-AF and SPIN, plus query-time RDFS, OWL 2 QL and demand ([reasoning](reasoning/README.md#reasoning)). |
| Ontology API | `jena-ontapi` `OntModel`. | OWL 2 axiom API, functional/Manchester syntax, native EL/Horn-SHIQ/bounded DL classifier and JVM `jena-ontapi` bridge ([OWL 2](reasoning/owl-classification.md#owl-2-ontologies)). |
| Web workbench | Fuseki web UI for SPARQL queries, uploads and dataset management. | Embedded SvelteKit UI for SPARQL, WebGL graphs, maps, time travel, OWL 2, SKOS and visual SHACL ([web UI](visualization/README.md)). |
| Parameterized queries | `ParameterizedSparqlString` and Java substitution; Fuseki stores no queries. | Versioned stored queries and updates with typed/list parameters, private visibility and MCP tools, plus `querybuilder::set_var` ([stored queries](server/README.md#stored-queries)). |
| Linting | None (`qparse` and `riot` check syntax errors only). | `sparkles lint` runs 19 SPARQL, RDF, JSON-LD and SHACLC rules with safe fixes and SHACL query checks ([tooling](querying/formats-and-tooling.md#formatter-and-editor-support)). |
| Shape drafting | None. | Drafts SHACL and ShEx shapes from observed profiles at `/$/schema/{ds}/shapes` ([schema discovery](reasoning/validation.md#schema-discovery-and-drafted-shapes)). |
| SPARQL extensions | ARQ property functions, syntax extensions, aggregates and function libraries. | Selected ARQ syntax, functions, property functions, `LATERAL` and CDTs. JS functions and some extensions stay unsupported ([ARQ](querying/README.md#jena-arq-extensions)). |
| Service description | Fuseki returns `404` for a GET on the query endpoint without a query. | Grant-filtered SPARQL 1.1 Service Description listing endpoints, extensions, aggregates, entailment and default dataset ([API.md](API.md#service-description)). |
| Extension points | Registries for functions, aggregates, SERVICE, DESCRIBE, algebra transforms and engines. | Per-query Rust scalar, aggregate and property callbacks ([P03](specs/P03-query-extensions.md)) plus three `DESCRIBE` modes. No server plugin API. |
| SPARQL parser | JavaCC grammar. | Vendored `spargebra` 0.4.8 patched for W3C 1.0–1.2 and ARQ syntax ([PATCHED.md](../vendor/spargebra/PATCHED.md)). |
| RDF formats | W3C syntaxes plus RDF Thrift, RDF Protobuf, TriX and RDF/JSON. | Supports RDF graph and quad formats, OWL functional syntax and SPARQL Results Thrift ([formats](querying/formats-and-tooling.md#rdf-12-and-result-formats)). |
| Tabular data | No built-in CSV reader; relies on external Tarql or CSVW tools. | Built-in CSV/TSV, CSVW and Tarql imports, plus R2RML/RML/YARRRML over CSV, JSON, Parquet and SQLite ([loading](storage/README.md#loading-data)). |
| Change logs | RDF Patch (`jena-rdfpatch`) rotating log files; Fuseki `patch` applies text patches. | Text and Thrift RDF Patch for diffs, SSE feeds and `/{ds}/patch` (`prev` checks). No rotating log files ([RDF Patch](storage/versioning.md#rdf-patch)). |
| Fuseki operations | Shiro auth, `fuseki-access` graph ACLs, `/$/metrics`, `config.ttl`, `/$/validate/*` and prefixes. | Basic, token, OIDC, Cloudflare and proxy auth, rustls HTTPS, graph/triple/branch grants, `/$/metrics` (no JVM) and prefixes ([security](server/README.md#access-control-and-security)). |
| SERVICE | Correlated, bulk and cached `SERVICE` (`loop:`, `bulk:`, `cache:`, `urn:x-arq:self`) with limit learning. | Bound-join `VALUES` pushdown plus `loop:`, `bulk:`, `cache:`, `parallel:`, `urn:x-arq:self` and `se:cacheLs`/`Rm`, without limit learning ([federation](querying/README.md#federated-queries)). |
| Transactions over HTTP | One request per transaction. | One request per transaction, matching Fuseki. |
| Backups | `/$/backup/{ds}` writes a local gzipped N-Quads dump for reload. | Same dumps (zstd default; gzip optional) plus encrypted incremental local/S3 repositories with restore and schedules ([backups](operations/README.md#backups)). |
| Admin API | `/$/datasets`, `/$/server`, `/$/backup`, `/$/compact`, `/$/tasks`, `/$/stats`, `/$/ping`, `/$/metrics`, `/$/validate/*`. | Same routes plus commits, branches, schema, reasoning, validation, indexes and quotas. Unsupported assemblers are refused ([API.md](API.md#datasets-admin)). |
| Graph Store naming | Indirect (`?graph=`, `default`, `union`) and per-service direct URL naming. | Both modes. `?graph=union` stays read-only and direct naming enables at startup via `--gsp-direct-naming`. |
| Fuseki modules | Fuseki Main loads modules via `ServiceLoader` or `--modules`. | Equivalent features compile in via Cargo features and CLI flags, without dynamic plugin loading. |
| Command-line tools | `riot`, `arq`, `qparse`, `uparse`, `update`, `rsparql`, `rupdate`, `rset`, `rdfdiff`, `infer`, `shacl`, `shex`, `rdfpatch`, `iri`, `langtag`, `schemagen`, `tdb2.*`. | Single binary covers every listed tool except `schemagen`, plus mapping, ontology and Git commands ([CLI](querying/formats-and-tooling.md#command-line)). |
| Configuration | Assembler TTL files (`config.ttl`, `run/configuration/*.ttl`) and `shiro.ini` or password files. | CLI flags, layered settings and TOML auth. `config import fuseki` and `--fuseki-config` translate supported assemblers ([G08](specs/G08-fuseki-configuration.md)). |
| Storage | TDB2 on copy-on-write B+trees (TDB1 is deprecated). | Seven compressed sorted-block permutations plus WAL delta. Migrate TDB2 via N-Quads or RDF dumps ([storage](storage/README.md#storage-and-indexes)). |
| RDFConnection / RDFLink | Unified local and remote query, update, GSP and transaction API. | Embedded Rust, Python, JVM (`sparkles-jena`) and Node.js APIs plus Rust/TypeScript HTTP clients. No Python client ([libraries](integrations/README.md#libraries-and-bindings)). |
| Query builder | `jena-querybuilder` (`SelectBuilder` through `UpdateBuilder`, `WhereBuilder`, `ExprFactory`). | `sparkles::querybuilder` supplies the same builders, typed terms, escaped literals and `set_var`. |
| Commons RDF | `jena-commonsrdf` adapts Jena terms to Apache Commons RDF. | Rust uses `oxrdf` terms; Python converts directly to and from `rdflib` terms. |
| IRIs and language tags | `jena-iri3986` checks RFC 3986/3987 with configurable severities; `jena-langtag` canonicalizes BCP 47. | `oxiri`/`oxilangtag` check syntax on parse. Opt-in scheme, normalization and BCP 47 checks use fixed severities. |

### vs. QLever

| Area | QLever | Sparkles |
|---|---|---|
| Scale | Tested to tens of billions of triples (Wikidata, UniProt). | Measured up to 1.24B input triples on English DBpedia ([DBpedia results](benchmarks/dbpedia/RESULTS.md#dbpedia-at-124-billion-triples)). |
| Streaming execution | Lazy block-wise scans, joins, filters and `GROUP BY` streamed to clients. | Auto-streaming cursors with default disk spill, DP planning, Leapfrog Triejoin WCOJ, range joins and factorized aggregation ([querying](querying/README.md#planning-and-execution)). |
| Block prefiltering | `FILTER` ranges and `STRSTARTS` check block min/max bounds to skip blocks. | Inline numeric ranges, vocabulary prefix ranges (`STRSTARTS`, anchored `REGEX`), selective decoding and numeric side column ([optimizations](internals/OPTIMIZATIONS.md)). |
| Pattern trick | `ql:has-predicate` and per-subject predicate patterns. | Delta-adjusted per-subject predicate patterns for default/union graphs serving `spk:hasPredicate`, `ql:has-predicate` and `SELECT DISTINCT ?p` ([X11](specs/X11-index-compression-and-predicate-patterns.md#outcome)). |
| Text and spatial | `ql:contains-word`, BM25 scoring, spatial joins and a geo index. | Tantivy BM25 (`text:query`, no co-occurrence index), indexed GeoSPARQL 1.1, spatial joins, k-NN and `SERVICE spatialSearch:` ([search](search/README.md)). |
| Path search | `pathSearch` returns all paths with nested subquery edges, edge properties and depth caps. | `SERVICE path:search` returns one, all or k shortest and length-bounded Dijkstra paths over predicates or nested patterns ([path search](search/README.md#path-search)). |
| Vocabulary compression | FSST string compression and numeric IRIs encoded as IDs. | Front coding by default; optional FSST saves ~30% vocabulary size. Numeric IRIs are not ID-encoded ([storage](storage/README.md#indexes-and-vocabulary)). |
| Pinned results and views | `pin-result-with-name` and materialized views. | Subtree result cache, incremental table views (`SERVICE view:read`) and SSE live queries. No named pins or graph views ([views](querying/incremental-views.md)). |
| Live query monitoring | Runtime progress updates over a WebSocket. | Executed physical plan returned on completion, or partial plan on timeout or budget stop ([explain](querying/README.md#explaining-queries)). |

In the other direction, Sparkles adds capabilities outside QLever's scope: exact RDF term identity without lossy inlining, Graph Store and Fuseki admin protocols, versioning and branches, RDFS/OWL/SHACL/ShEx reasoning and validation, vector search, MCP/Ask, an embedded workbench and in-process language bindings.

### vs. Fluree

[Fluree DB](https://github.com/fluree/db) 4.x is the closest peer: a Rust RDF database with a SPARQL 1.1 endpoint, compressed columnar indexes and in-memory novelty over immutable index files. It is built as a versioned, permissioned ledger with JSON-LD, SPARQL and openCypher interfaces under BUSL-1.1 (each release becomes Apache-2.0 after four years). Sparkles does not depend on Fluree; Fluree is downloaded only at benchmark time, and this comparison uses its public documentation.

| Area | Fluree | Sparkles |
|---|---|---|
| History | Content-addressed commit chain queried by transaction, time or event time, with rebase, merge and revert. | Commits, `AS OF` time travel, snapshots, diffs, change feeds, branches, 3-way merges, reverts, cherry-picks and Git sync without rebase ([versioning](storage/versioning.md)). |
| Security | In-ledger access policies, JWS/`did:key` signed requests and commits, OIDC and encryption at rest. | Dataset, graph, triple, branch and endpoint grants with Basic/token/OIDC/proxy auth. Spill, secrets and backups encrypt; live data stays unencrypted ([security](server/README.md#access-control-and-security)). |
| Verifiability | JWS/`did:key` signed requests, transactions and commits verified by `fluree verify`. | Optional chained SHA-256 commit digests (`--commit-digests`) and WAL audits via `sparkles check`. Commits are unsigned. |
| Interfaces | SPARQL, JSON-LD query/transaction language, openCypher (Bolt) and GraphQL with NDJSON streaming. | SPARQL 1.2, Graph Store, read-only GraphQL, MCP, web workbench and Rust/Python/JVM/Node.js APIs. No JSON query language or Cypher. |
| Writes | SPARQL Update plus JSON-LD, Turtle and TriG insert, upsert, sync and staged previews. | SPARQL Update (upserts), Graph Store (`If-Match`, net-change `PUT`), uploads, bulk loads and dry-run previews ([versioning](storage/versioning.md#commits)). |
| RDF 1.2 | Annotations and reifiers bridged to Cypher; triple terms limited to `rdf:reifies` objects. | Supports directional literals and triple terms in object position. The [269 cases](querying/README.md#standards-conformance) test SPARQL 1.2. |
| Ledgers and datasets | Branched ledgers (`name:branch`) in file, S3 or DynamoDB with reserved config/commit graphs. | Fuseki datasets with UUIDs, branches (`ds@branch`) and `SERVICE hist:changes` queries. No commit catalog view ([API.md](API.md#history-queries)). |
| Multi-source queries | Multi-ledger `FROM`/local `SERVICE`, Iceberg/Delta Lake and virtual R2RML SQL graphs. | Single-dataset queries federating via HTTP `SERVICE`. R2RML/RML/YARRRML/CSVW import CSV, JSON, Parquet and SQLite at load ([loading](storage/README.md#loading-data)). |
| Search | Indexed or inline BM25, optional HNSW vectors, point/S2 spatial indexes and `geof:distance`. | Tantivy BM25, quantized filtered HNSW (`sq8`/`f16`/`bq`/`pq`), commit-time embeddings, RRF hybrid search, entity search and GeoSPARQL 1.1 ([search](search/README.md#search)). |
| Reasoning | Query- or ledger-scoped RDFS/OWL 2 QL rewriting plus query-time OWL 2 RL and Datalog overlays. | Incremental RDFS/OWL 2 RL/Jena/Datalog/SHACL-AF/SPIN, query-time RDFS/OWL 2 QL/demand and native OWL 2 EL/Horn-SHIQ/bounded DL classification ([reasoning](reasoning/README.md#reasoning)). |
| Validation | Transaction-time and endpoint SHACL validation plus property uniqueness constraints. | W3C-passing SHACL Core/SPARQL/1.2 and ShEx 2.2 on demand, as incremental write guards or as branch gate suites ([validation](reasoning/validation.md)). |
| Configuration | Policy, SHACL, reasoning, rule and uniqueness settings stored as versioned triples. | CLI flags and layered per-dataset JSON settings outside commit history. Stored queries keep separate version history ([settings](operations/README.md#settings-and-notifications)). |
| Deployment | Memory, file, S3/DynamoDB or IPFS storage with Raft clusters, peers and push/pull. | Single-writer primary (binary, Docker, Helm, NixOS), local/S3 backups and async `main` read replicas. Clustering and quorum stay open ([operations](operations/README.md)). |
| AI agents | MCP schema and byte-budgeted SPARQL tools, assistant memory and PDF, Office and Markdown chunking. | Scoped MCP, Ask, cited memory, GraphRAG reports, evidence records and Markdown/HTML/PDF (OCR)/Office ingestion. No image/audio ingestion ([AI](ai/README.md)). |
| Observability | OpenTelemetry traces, structured logs, health/stats endpoints and time/fuel limits; Prometheus planned. | Access/audit logs, Prometheus metrics, readiness checks, OpenTelemetry traces/metrics/logs and memory, row and work budgets ([operations](operations/README.md#observability)). |
| Embedding | Async Tokio Rust API over memory, file or S3 storage across feature-flagged crates. | Sync Rust library, Python (`sparkles`, `sparkles.aio`), JVM (`sparkles-jena`) and Node.js packages across feature-flagged crates ([libraries](integrations/README.md#libraries-and-bindings)). |

The following differences affect migration from Fluree.

* Sparkles passes the [listed SPARQL and SHACL suites](querying/README.md#standards-conformance). The [compatibility boundaries](CAPABILITIES.md#compatibility-boundaries) list unsupported constraints.
* Sparkles ships Fuseki endpoints, the `/$/` admin API, Jena-style CLI and rules, an embedded Ontology/SKOS/SHACL workbench and general HTTP `SERVICE` federation, whereas Fluree federates only between its own ledgers and omits remote `LOAD`.
* Sparkles implements GeoSPARQL 1.1 with a packed R-tree spatial index and spatial joins, native OWL 2 EL/Horn-SHIQ/bounded DL classification and ShEx 2.2 alongside SHACL.
* Sparkles maintains seven index orders with DP planning, Leapfrog Triejoin WCOJ, range/band inequality joins and factorized aggregation compared to Fluree's four orders and greedy planner, with automatic online compaction ([C13](specs/C13-automatic-compaction.md)).

[BENCHMARKS.md](BENCHMARKS.md) reports the head-to-head measurements.

### vs. Oxigraph

[Oxigraph](https://github.com/oxigraph/oxigraph) (MIT / Apache-2.0) is a Rust RDF database and toolkit built on RocksDB. Sparkles reuses Oxigraph's crates for RDF terms, parsers, serializers, SPARQL parsing and XSD datatypes (`oxrdf`, `oxttl`, `oxrdfio`, `spargebra`, `sparesults`, `oxsdatatypes`), while implementing its own storage engine, planner and executor.

| Area | Oxigraph | Sparkles |
|---|---|---|
| Embedding | Rust library, Python (`pyoxigraph`), JavaScript/WebAssembly packages and an in-memory store. | Persistent or in-memory Rust, Python (`pyoxigraph`-style, async, `rdflib`), JVM (`sparkles-jena`) and Node.js packages, unpublished and without WASM ([libraries](integrations/README.md#libraries-and-bindings)). |
| Storage | RocksDB LSM tree with 9 index orders, string dictionary, in-place updates and hard-linked checkpoints. | Seven compressed sorted-block orders, WAL delta with online compaction and encrypted incremental local/S3 backup repositories ([storage](storage/README.md)). |
| Spatial | GeoSPARQL functions (`spargeo` in CLI) without a spatial index. | GeoSPARQL 1.1 functions (geodesic measures, EPSG:4326 axis order, metric buffers) backed by a packed Hilbert R-tree spatial index ([GeoSPARQL](search/README.md#geosparql)). |
| Write durability | One RocksDB transaction per request written to RocksDB's WAL without `fsync` by default. | Group-committed WAL fences (write-through on FUA drives or `fdatasync`) before acknowledgement; `--no-group-commit` restores solo fences ([durability](storage/README.md#transactions-and-durability)). |

Workload-specific measurements appear in [query measurements](benchmarks/synthetic/RESULTS.md#synthetic-suite-at-105m-triples), [write measurements](benchmarks/writes/RESULTS.md#writes-and-updates) and [binding comparisons](benchmarks/bindings/RESULTS.md#bindings).

Oxigraph omits reasoning, OWL classification, SHACL/ShEx, full-text and vector search, path search, graph algorithms, CSV/RML imports, time travel and branches, authentication and ACLs, the Fuseki admin API, GraphQL, MCP, query budgets, result caching and a web workbench.

## Divergences from Jena / QLever (decisions)

### General

| Decision | Rationale |
|---|---|
| Rust instead of Java or C++ | [AUDIT.md](AUDIT.md#3-language-decision-rust) §3: `spargebra` and `oxttl` supply the RDF/SPARQL parser stack without garbage collection for predictable latency. |
| Sorted-block permutations over TDB2 B+trees | Accelerates scan-heavy analytics with smaller index files; updates land in a WAL-backed delta compacted online instead of mutating blocks in place. |
| Inline only canonical lexical forms | Preserves exact term identity (`"01"^^xsd:integer` != `"1"^^xsd:integer`) like Jena, keeping non-canonical or wide literals in the vocabulary instead of QLever's lossy inlining. |
| Keep distinct numerically equal lexical forms | RDF 1.1 distinguishes literals by lexical form and datatype, matching Jena over QLever's float/double folding (DBpedia counts 1,014,683,275 triples vs. QLever's 1,014,683,273). |
| Graph as fourth column plus GSPO | Matches QLever's graph column while GSPO adds TDB2-style graph-leading scans for dumps and `GRAPH ?g {}`. |
| Persistent B+tree delta sets logged to WAL | Publishes MVCC snapshots in O(1); per-block delta indexing like QLever's remains a future option. |
| Stored blank nodes serialize as `_:b<hex>` | Keeps blank-node labels stable across requests and bindings, while query-created blank nodes serialize as `_:q<hex>` per result. |
| LZ4 index blocks and front-coded vocabulary default | Prioritizes decode speed, reserving zstd for backups, dumps, HTTP and text. Optional `--vocab-codec fsst` saves ~30% vocabulary size; zstd blocks would save 12%–19% index size. |
| XSD 1.1 canonical decimals (`"4"^^xsd:decimal`) | Inherited from `oxsdatatypes` rather than Jena's `"4.0"`; numeric values stay equal for comparisons. |
| Vendored `spargebra` over ARQ JavaCC grammar | Supplies SPARQL 1.1/1.2 algebra, ARQ syntax (`LATERAL`, `LET`, `FOLD`, `UNFOLD`, aggregates, path ranges, `CONSTRUCT` `GRAPH`) and `apf:` ([API.md](API.md#arq-syntax-extensions)). `p{0,}` matches zero length like `p{*}`. |
| `agg:median` and `agg:mode` accepted beside keywords | ARQ rejects the IRIs; Sparkles accepts both so parsed queries round-trip cleanly to keyword syntax. |
| `MODE` with unique values returns the first value | Every value ties at count 1 so the first wins under ARQ's rule, whereas ARQ throws `NumberFormatException` and fails `MODE(DISTINCT ...)`. |
| Duration accessors normalize and preserve sign | Follows F&O 3.1 §8.2 (`PT90M` yields 1 hour, 30 minutes), whereas ARQ returns raw unsigned fields (90 minutes for `PT90M`, 0 hours for `-PT90M`). |
| Gregorian casts from dates preserve timezones | Follows F&O 3.1 §19.1.5 (`"2024-05-06T10:00:00Z"` becomes `"--05-06Z"`), whereas ARQ drops the timezone (`"--05-06"`). |
| `xsd:unsignedByte(...)` is a supported cast | ARQ omits `unsignedByte` from its derived integer casts and rejects it as unknown. |
| Filter placement and equality run in planner | Matches ARQ's `TransformFilterPlacement` and `TransformFilterEquality` in one fewer algebra pass. |
| `REDUCED` is a no-op | Permitted directly by the SPARQL specification. |
| `DESCRIBE` includes reifiers by default (W3C CBD) | Jena's `DescribeBNodeClosure` omits reifiers and drops annotations; `"reifiers": false` reproduces Jena everywhere. |
| `DESCRIBE` reads default graph under `unionDefaultGraph` | Matches Jena's TDB2 handler by reading the default graph and each named graph containing the resource individually. |
| `GRAPH ?g { P }` binds `?g` as a scan column | Optimizes plain groups while falling back to per-graph evaluation (like `OpGraph`) to preserve `OPTIONAL` and `MINUS` scoping. |
| `GROUP_CONCAT` returns a simple literal | Follows the SPARQL specification; Jena preserves a shared language tag. |
| Triple terms store in vocabulary with canonical keys | Keeps 64-bit IDs and permutations unchanged; ordering between literals and IRIs preserves O(1) term-kind checks and blank-node identity. |
| EBV of ill-typed boolean or numeric literals errors | Follows SPARQL 1.2 §17.2.2; SPARQL 1.1 returned `false`. |
| Materialized forward chaining (`urn:x-sparkles:inferred`) is default | Runs queries at index speed with freshness tracking and `--auto-reason`, while opt-in RDFS on read, OWL 2 QL, `@hybrid jena` and `reasoning=auto` provide on-the-fly inference. |
| Rejects `AS ?v` targets already in scope (SPARQL §18.2.1) | `spargebra` omits this check, so Sparkles enforces it to match Jena and QLever. |
| Tantivy Snowball default over Lucene analyzers | Opt-in Lucene-compatible analyzers cover 28 languages plus CJK (29 analyzers) alongside CJK dictionary segmenters; Fuseki import maps only the earlier language-tag subset (item 251). Matching analyzers agree with Jena on 1,576/1,590 stemmed queries; 14 stop-word-only queries return `400`. |
| Language matching uses primary subtag (`en-GB` matches `lang:en`) | Jena matches language tags verbatim and excludes `en-GB` from `lang:en`. |
| Full-text commits lazily on reads or 1 s tick | Amortizes Tantivy flushes across write bursts while keeping exact snapshot visibility and WAL recovery; Jena commits per transaction. |
| N-Quads backups default to zstd level 3 (`.nq.zst`) | At 10.5M triples, zstd runs 5× faster (8.2 s, 81.5 MB) than gzip level 6 (41 s, 74.9 MB). `?compression=gzip` or `--compress gzip` selects Fuseki's format. |

### Server defaults

| Decision | Rationale |
|---|---|
| The default bind is `127.0.0.1`. | Configure authentication before binding externally. Unauthenticated non-loopback binds require `--allow-open-network` because every reachable client has administrative access. |
| Unauthenticated servers disable CORS without `--cors-origin` and check `Host` | Stops arbitrary web pages or DNS rebinding from reading, writing or loading local files, unlike Fuseki's open CORS default. |
| `--max-export-mb` defaults to `0`; query results cap at 1 GiB (`--max-result-mb`) | Streams Graph Store `GET` exports without truncation. Exposed servers should set `--max-export-mb` and rate-limit `query`. |
| Background compaction runs by default (`--no-auto-compact` disables) | Keeps statistics and scans fast as deltas grow ([compaction](storage/README.md#compaction-clones-and-integrity)), pausing writes milliseconds at switch instead of TDB2's blocking compaction. |
| Client `timeout=` caps at 1800 s; queries default to 60 s and writes have no deadline | Stops runaway queries from pinning workers while letting long loads finish unless the client disconnects. |

### GeoSPARQL

| Decision | Rationale |
|---|---|
| Distances, lengths and areas use WGS 84 Karney geodesics | Up to 0.5% more accurate than Jena's sphere (R = 6,371,008.7714 m); `geo.json` `"distance": "haversine"` selects Jena's sphere. |
| Literals follow CRS axis order (EPSG:4326 is lat/lon) | Follows GeoSPARQL Req 16; legacy `.../def/crs/EPSG/4326` maps to CRS84 and `minX`–`maxY` report literal axes as in Jena. |
| Unknown CRSs stay planar, error on metric/mixed calls and skip indexing | Avoids Jena's silent fallback of treating unknown coordinates as CRS84 degrees. |
| DE-9IM: empty geometries are `sfDisjoint`; equal points satisfy `sfEquals` | Curve `sfCrosses` is `0********` and RCC8 covers regions only; Jena returns false on empties and `TFFFTFFFT` for `sfEquals`. |
| Spatial query rewrite is opt-in (`geo.json` `"queryRewrite": true`) | Unlike Jena's enabled default, enabling a spatial index never silently alters asserted-triple queries or adds join costs. |
| `geof:getSRID` returns `xsd:anyURI`; empty `geof:dimension` returns type dimension | Matches GeoSPARQL 1.1 signatures (Jena returns `xsd:string`), using `-1` for empty collections without type errors. |
| `concaveHull` scales `targetPercent / 25`; `spatialF:angle` runs clockwise from +y | GeoSPARQL leaves concavity implementation-defined (`aggConcaveHull` uses default concavity), and Jena's `angle` is off by 90 degrees in two quadrants. |
| Extra CRSs load via `--geo-crs` proj4, `geo-epsg` and `register_grid_dir` datum grids | Replaces Apache SIS while keeping EPSG terms opt-in; exact Helmert shifts run cleanly and grid-superseded datums warn until loaded (server `--geo-grids` is item 24). |
| `infer --vocab geosparql` derives geometry types from literal keywords | Lets `?g a sf:Polygon` match WKT and GML literals directly without parsing coordinates. |
| Spatial indexes are opt-in (`geo.json`) and refine every hit exactly | Guarantees identical answers with or without an index, unlike Jena's startup-wide index and envelope-only box hits. |

For storage and execution internals adopted from QLever, see [ARCHITECTURE.md](ARCHITECTURE.md#storage-immutable-indexes-with-transactional-overlays) and the [query optimization reference](internals/OPTIMIZATIONS.md). For remaining capability gaps, see [known gaps](CAPABILITIES.md#known-gaps).
