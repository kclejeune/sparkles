---
description: Feature gaps, additions and deliberate design divergences between Sparkles and Apache Jena/Fuseki, QLever, Fluree and Oxigraph.
---

# Sparkles compared

This page compares Sparkles with Apache Jena/Fuseki, QLever, Fluree and Oxigraph. It details what each engine provides that Sparkles lacks and where Sparkles deliberately diverges from Jena and QLever. [ARCHITECTURE.md](ARCHITECTURE.md) explains the engine design, the [query optimization reference](internals/OPTIMIZATIONS.md) records operator fast paths, [BENCHMARKS.md](BENCHMARKS.md#known-tradeoffs) lists measured results including losses, and [FEATURES.md](FEATURES.md) owns the capability matrix.

Sparkles is an unreleased development build. Comparisons reflect the documented scope rather than guaranteeing parity with every version or configuration of another engine; the [benchmark reference setup](benchmarks/reference/README.md) records the compared versions.

## Positioning overview

```mermaid
flowchart LR
    jena["Apache Jena and Fuseki · Protocols, semantics and CLI"] --> spk["Sparkles · Single-writer Rust RDF store with async read replicas"]
    qlever["QLever · Columnar permutations and fast joins"] --> spk
    fluree["Fluree · Commits, history, branches and search"] --> spk
    oxigraph["Oxigraph · Shared RDF and SPARQL parser crates"] --> spk
```

| Engine | Core strength | Storage and runtime | Best fit |
|---|---|---|---|
| Sparkles | Fuseki compatibility on columnar indexes with MVCC commits, branches, validation and search. | Rust binary and bindings; 7 compressed permutations plus WAL delta. | Single-writer RDF workloads (with optional async read replicas) needing fast analytics, Jena protocols and versioning. |
| Apache Jena / Fuseki | Broadest RDF ecosystem, ARQ extensions, Java APIs and pluggable assemblers. | JVM runtime; TDB2 copy-on-write B+trees and Lucene indexes. | Java applications requiring `OntModel`, Shiro or Java plugin hooks. |
| QLever | Multi-billion-triple analytical SPARQL throughput with lazy block streaming. | C++ server; compressed permutation indexes with FSST vocabularies. | Read-heavy public endpoints at tens of billions of triples. |
| Fluree | Signed, permissioned multi-ledger version history with Raft clustering and Cypher. | Rust server; columnar novelty indexes on file, S3 or DynamoDB. | Cryptographically verified ledgers and distributed multi-ledger deployments. |
| Oxigraph | Lightweight embedded RDF store and WASM toolkit on RocksDB. | Rust, Python and JS/WASM; RocksDB LSM tree with 9 orders. | Minimal embedded or browser RDF stores without server administration. |

* [Feature gaps by engine](#feature-gaps-by-engine)
  * [vs. Apache Jena / Fuseki](#vs-apache-jena--fuseki)
  * [vs. QLever](#vs-qlever)
  * [vs. Fluree](#vs-fluree)
  * [vs. Oxigraph](#vs-oxigraph)
* [Divergences from Jena / QLever (decisions)](#divergences-from-jena--qlever-decisions)
  * [General](#general)
  * [Server defaults](#server-defaults)
  * [GeoSPARQL](#geosparql)
  * [Out of scope for v1](#out-of-scope-for-v1)
* [Optimizations adopted from QLever](#optimizations-adopted-from-qlever)
* [Further scan and filter optimizations](#further-scan-and-filter-optimizations)

## Feature gaps by engine

### vs. Apache Jena / Fuseki

| Area | Jena / Fuseki | Sparkles |
|---|---|---|
| Full-text search | `jena-text` (Lucene) and `text:query`. | `text:query` with Lucene syntax, highlighting and per-language Tantivy BM25 updated on commit. Multi-field BM25F entity indexing lives in `sparkles-text` and is not wired into SPARQL `text:query`. |
| Spatial | GeoSPARQL functions, property functions, spatial index and Apache SIS CRS conversion. | GeoSPARQL 1.1 functions, spatial index and supported Jena spatial functions with narrower CRS and geometry coverage ([GeoSPARQL](search/README.md#geosparql)). |
| Shape languages | ShEx (`jena-shex`) and SHACL Compact Syntax (SHACLC) as an RDF syntax. | SHACL (including SHACL 1.2 node expressions) and ShEx 2.2 (`EXTENDS`, `ABSTRACT`, SPARQL selectors). SHACLC covers shapes and drafting, not data endpoints. |
| Inference | On-the-fly inference, forward and backward rules, OWL profiles and RDFS on read. | Incremental materialization (RDFS, OWL 2 RL, Jena, Datalog, SHACL-AF, SPIN), RDFS on read, OWL 2 QL, demand derivation, `reasoning=auto` and `@hybrid jena` ([reasoning](reasoning/README.md#reasoning)). |
| Ontology API | `jena-ontapi` `OntModel`. | OWL 2 axiom APIs, functional/Manchester syntax and native EL, Horn-SHIQ and bounded disjunctive Tier D classification verified against HermiT and Konclude. JVM `SparklesOnt.model` bridges to `jena-ontapi`, without native `OntModel` ([OWL 2 ontologies](reasoning/README.md#owl-2-ontologies)). |
| Parameterized queries | `ParameterizedSparqlString` and Java substitution; Fuseki stores no queries. | Versioned stored queries (`/$/queries/{ds}`, `sparkles queries`) run at `/{ds}/queries/{name}` with typed parameters and MCP exposure; `querybuilder::set_var` covers substitution. |
| Linting | None (`qparse` and `riot` check syntax errors only). | `sparkles lint` checks SPARQL, RDF and shapes for common issues, applies safe fixes and validates SHACL query literals ([limits](querying/README.md#sparql-and-formats)). |
| Shape drafting | None. | Drafts SHACL shapes and ShEx schemas from observed data at `/$/schema/{ds}/shapes`, reporting support thresholds and excluded instances. |
| SPARQL extensions | ARQ property functions, syntax extensions, aggregates and function libraries. | Selected ARQ syntax, functions and property functions including `LATERAL` and composite datatypes. JavaScript functions and some ARQ extensions stay unsupported ([ARQ extensions](querying/README.md#jena-arq-extensions)). |
| Service description | Fuseki returns `404` for a GET on the query endpoint without a query. | SPARQL 1.1 Service Description listing endpoints, extensions, aggregates, entailment and default dataset, filtered by caller grants ([API.md](API.md#service-description)). |
| Extension points | Registries for functions, aggregates, SERVICE executors, DESCRIBE handlers, algebra transforms and engines. | Per-query Rust registries for scalar, aggregate and property callbacks with budgets ([P03](specs/P03-query-extensions.md)), plus three built-in DESCRIBE modes ([API.md](API.md#describe)). No server plugin API. |
| SPARQL parser | JavaCC grammar. | Vendored `spargebra` 0.4.8 patched for W3C conformance fixes ([`vendor/spargebra/PATCHED.md`](../vendor/spargebra/PATCHED.md)). |
| RDF formats | W3C syntaxes plus RDF Thrift, RDF Protobuf, TriX and RDF/JSON. | W3C syntaxes plus TriX, RDF Thrift, RDF Protobuf and RDF/JSON streamed across server, CLI, `LOAD` and bindings, plus SPARQL Results Thrift ([FEATURES.md](FEATURES.md#known-gaps)). |
| Tabular data | No built-in CSV reader; uses external tools such as Tarql or CSVW processors. | `load`, `csv` and uploads map CSV/TSV via default, W3C CSVW or Tarql templates ([C05](specs/C05-tabular-imports.md)); `sparkles map` runs R2RML, RML and YARRRML ([F19](specs/F19-mappings-and-virtual-graphs/README.md)). |
| Change logs | RDF Patch (`jena-rdfpatch`) logs changes to rotating files; Fuseki `patch` applies text patches. | Text and RDF Thrift patches for diffs, long-poll/SSE change feeds and `/{ds}/patch` with `prev` preconditions. Rotating patch log files are unsupported ([RDF Patch](storage/README.md#rdf-patch)). |
| Fuseki operations | Shiro auth, `fuseki-access` graph ACLs, Prometheus `/$/metrics`, `config.ttl`, `/$/validate/*` and prefixes. | Basic, Bearer, OIDC, Cloudflare Access and proxy auth, rustls HTTPS (`--tls-cert`), graph/endpoint/triple protections ([access control](server/README.md#access-control-and-security)), `/$/metrics` (`--metrics-fuseki-names`, no JVM metrics) and `/{ds}/prefixes`. |
| SERVICE | Correlated, bulk and cached `SERVICE` (`loop:`, `bulk:`, `cache:`, `urn:x-arq:self`) with slice caching and limit learning. | Automatic bound-join `VALUES` pushdown for plain `SERVICE` plus `loop:`, `bulk:`, `cache:` and `urn:x-arq:self` ([API.md](API.md#service-options-loop-bulk-and-cache)). Caller-isolated slice cache includes `se:cacheLs`/`se:cacheRm`, without limit learning ([G10](specs/G10-service-enhancer.md)). |
| Transactions over HTTP | One request per transaction. | One request per transaction, matching Fuseki. |
| Backups | `/$/backup/{ds}` writes a gzipped N-Quads dump locally for reload into a new dataset. | Same dumps (zstd default; gzip, brotli, LZ4 optional), plus incremental deduplicated filesystem or S3 repositories with direct restore, verification, schedules and retention ([backups](operations/README.md#backups)). |
| Admin API | `/$/datasets` (assemblers, `?state=offline`), `/$/server`, `/$/backup`, `/$/compact`, `/$/tasks`, `/$/stats`, `/$/ping`, `/$/metrics`, `/$/validate/*`. | Same routes and JSON shapes plus commits, snapshots, schema, reasoning, validation, indexes, quotas and clones ([API.md](API.md#datasets-admin)). Refuses unsupported assemblers and `deleteOld=false`; offline state is transient. |
| Graph Store naming | Indirect (`?graph=`, `default`, `union`) and per-service direct URL naming. | Both modes, keeping `?graph=union` read-only and enabling per-dataset direct naming via `serve --gsp-direct-naming`. |
| Fuseki modules | Fuseki Main loads modules via `ServiceLoader` or `--modules`. | Equivalent features compile in through Cargo features and CLI flags, without dynamic plugin loading. |
| Command-line tools | `riot`, `arq`/`sparql`, `qparse`, `uparse`, `update`, `rsparql`, `rupdate`, `rset`, `rdfdiff`, `infer`, `shacl`, `shex`, `rdfpatch`, `iri`, `langtag`, `schemagen`, `tdb2.*`. | Subcommands cover `tdb2.*`, `arq`, `riot`, `qparse`, `uparse`, `rdfdiff`, `infer`, `shacl`, `shex`, `iri`, `langtag`, `rsparql`, `rupdate`, `rset`, `rdfpatch` and `patch` ([command line](querying/README.md#command-line)). `schemagen` is absent. |
| Configuration | Assembler TTL files (`config.ttl`, `run/configuration/*.ttl`) and `shiro.ini` or password files. | Server flags, per-dataset settings and TOML auth. `sparkles config import fuseki`, `serve --fuseki-config` and `POST /$/datasets` translate supported assemblers and flag unmapped parts ([G08](specs/G08-fuseki-configuration.md)). |
| Storage | TDB2 on copy-on-write B+trees (TDB1 is deprecated). | Seven sorted compressed permutation files with a WAL-backed delta. TDB files are not read directly; migrate through N-Quads or RDF dumps. |
| RDFConnection / RDFLink | Unified local and remote query, update, GSP and transaction API (`RDFConnectionRemote`, `RDFConnectionFuseki`). | Local `Dataset` (Rust, Python, JVM `sparkles-jena`, Node.js) plus streaming Rust (`sparkles-client`) and TypeScript (`@sparkles-rdf/client`) HTTP clients (no Python remote client). Jena HTTP clients pass `mise run test:jena-clients` ([libraries](integrations/README.md#libraries-and-bindings)). |
| Query builder | `jena-querybuilder` (`SelectBuilder`, `ConstructBuilder`, `AskBuilder`, `DescribeBuilder`, `UpdateBuilder`, `WhereBuilder`, `ExprFactory`). | `sparkles::querybuilder` supplies the same builders, typed terms, escaped literals and `set_var`. |
| Commons RDF | `jena-commonsrdf` adapts Jena terms to Apache Commons RDF. | Rust uses `oxrdf` terms; Python converts directly to and from `rdflib` terms. |
| IRIs and language tags | `jena-iri3986` checks RFC 3986/3987 with configurable severities; `jena-langtag` canonicalizes BCP 47 tags. | `oxiri` and `oxilangtag` reject invalid syntax on parse; opt-in scheme (`http`, `https`, `urn`, `file`, `did`), normalization and BCP 47 checks run in CLI and `/$/validate/*` with fixed severities. |

### vs. QLever

| Area | QLever | Sparkles |
|---|---|---|
| Scale | Tested to tens of billions of triples (Wikidata, UniProt). | Measured up to 1.24B input triples on English DBpedia; see [DBpedia results](benchmarks/dbpedia/RESULTS.md#dbpedia-at-124-billion-triples) for timings, index size and limits. |
| Streaming execution | Lazy block-wise scans, joins, filters and `GROUP BY` streamed to clients. | Automatic mode streams large scans (at least 1,000 rows), groupings and heavy plans with default disk spill, pairing DP planning with Leapfrog Triejoin WCOJ, range joins and factorized aggregation ([ARCHITECTURE.md](ARCHITECTURE.md#eager-execution-and-cursors-have-different-memory-costs), [memory report](benchmarks/memory/RESULTS.md#memory-and-the-speed-it-buys)). |
| Block prefiltering | `FILTER` ranges and `STRSTARTS` check block min/max bounds to skip blocks. | Inline numeric ranges, vocabulary prefix/ID ranges for `STRSTARTS` and anchored `REGEX`, selective column decoding and a numeric value column ([optimization reference](internals/OPTIMIZATIONS.md)). |
| Pattern trick | `ql:has-predicate` and per-subject predicate patterns. | Per-subject predicate patterns for default and union graphs, delta-adjusted, serving `spk:hasPredicate`, `ql:has-predicate`, subject counts and `SELECT DISTINCT ?p` ([X11](specs/X11-index-compression-and-predicate-patterns.md#outcome)). |
| Text and spatial | `ql:contains-word`, BM25 scoring, spatial joins and a geo index. | BM25 search via `text:query` (no text/entity co-occurrence index), plus GeoSPARQL functions, a spatial index, spatial joins and nearest-neighbour `ORDER BY`. |
| Path search | `pathSearch` returns all paths with nested subquery edges, edge properties and depth or target caps. | `SERVICE path:search` returns one, all or k shortest and length-bounded paths with Dijkstra weights over predicates, all triples or nested patterns ([F07](specs/F07-path-search.md)). |
| Vocabulary compression | FSST string compression and numeric IRIs encoded as IDs. | Front coding by default, with optional FSST suffixes saving roughly 30% of vocabulary size; numeric IRIs are not specially encoded. |
| Pinned results and views | `pin-result-with-name` and materialized views. | Subtree result cache, incremental table views via `SERVICE view:read` and SSE live queries. Named pins, graph views and commit-time maintenance are unavailable. |
| Live query monitoring | Runtime progress updates over a WebSocket. | Executed physical plan returned after completion. |

In the other direction, Sparkles preserves Jena capabilities outside QLever's scope: exact RDF term identity without lossy inlining, the Graph Store Protocol, Fuseki endpoints and admin API, materialized reasoning, SHACL validation and an embeddable library.

### vs. Fluree

[Fluree DB](https://github.com/fluree/db) 4.x is the closest peer: a Rust RDF database with a SPARQL 1.1 endpoint, compressed columnar indexes and in-memory novelty over immutable index files. It is built as a versioned, permissioned ledger with JSON-LD, SPARQL and openCypher interfaces under BUSL-1.1 (each release becomes Apache-2.0 after four years). Sparkles does not depend on Fluree; Fluree is downloaded only at benchmark time, and this comparison uses its public documentation.

| Area | Fluree | Sparkles |
|---|---|---|
| History | Immutable content-addressed commit chain queried by transaction, time or event time, with rebase, merge and revert. | Durable commits, point-in-time reads while retained, snapshots, diffs, change feeds, history queries and branch merges, reverts and cherry-picks without rebase ([USAGE.md](USAGE.md#branches-and-merges)). |
| Security | In-ledger access policies, JWS/`did:key` signed requests and commits, OIDC and encryption at rest. | Dataset, graph, triple, branch and endpoint grants with Basic, token, OIDC and proxy auth. Live dataset files stay unencrypted and unsigned, while spill files (`--spill encrypted`), runtime secrets and backup repositories encrypt ([FEATURES.md](FEATURES.md#known-gaps)). |
| Verifiability | JWS/`did:key` signed requests, transactions and commits verified by `fluree verify`. | Optional SHA-256 commit change digests (`--commit-digests`) and WAL continuity checks via `sparkles check`; commits are not signed. |
| Interfaces | SPARQL, JSON-LD query/transaction language, openCypher (Bolt) and schema-derived GraphQL with NDJSON streaming. | SPARQL, Graph Store, Rust/Python/JVM/Node.js APIs, MCP (stdio/HTTP) and read-only GraphQL over reviewed SDL. JSON-LD is syntax only; no JSON query language or Cypher. |
| Writes | SPARQL Update plus JSON-LD, Turtle and TriG insert, upsert, sync and staged previews. | SPARQL Update, Graph Store (`PUT` records net changes; `If-Match`), uploads, bulk loads and dry-run previews reporting changes, validation and quotas. SPARQL Update covers upserts. |
| RDF 1.2 | Annotations and reifiers bridged to Cypher; triple terms limited to `rdf:reifies` objects without triple functions. | Full RDF/SPARQL 1.2 across all syntaxes (269/269 W3C tests), including triple terms in any position, annotations, reifiers, base direction and triple functions. No property-graph view. |
| Ledgers and datasets | Branched ledgers (`name:branch`) in file, S3 or DynamoDB nameservices with reserved config/commit graphs. | Fuseki named datasets with durable UUIDs and sequences via `/$/datasets`, `/$/commits`, catalog APIs and CLI. `SERVICE hist:changes` queries changes ([API.md](API.md#history-queries)), without a commit catalog view. |
| Multi-source queries | Multi-ledger `FROM` or local `SERVICE`, plus search, Iceberg/Delta Lake and virtual R2RML SQL graphs. | Queries target one dataset and federate via HTTP `SERVICE`. R2RML, RML, YARRRML and CSVW import CSV, TSV, JSON, Parquet and SQLite at load time. |
| Search | Indexed or inline BM25, optional HNSW vectors, point/S2 spatial indexes and `geof:distance`. | Stemmed BM25 (`text:query`), exact and quantized (`sq8` default, `f16`, `bq`, `pq`) filtered HNSW vector search with commit-time embeddings, result caching, reciprocal rank fusion and indexed GeoSPARQL 1.1 ([search](search/README.md#search)). |
| Reasoning | Query- or ledger-scoped RDFS/OWL 2 QL rewriting plus budgeted query-time OWL 2 RL and Datalog overlays. | Incremental materialization (RDFS, OWL 2 RL, Jena, Datalog, SHACL-AF, SPIN), RDFS on read, OWL 2 QL, demand derivation, `reasoning=auto` and native OWL 2 EL, Horn-SHIQ and bounded disjunctive DL classification ([reasoning](reasoning/README.md#reasoning)). |
| Validation | Transaction-time and endpoint SHACL validation plus property uniqueness constraints. | W3C-passing SHACL Core, SHACL-SPARQL and ShEx 2.2 on demand or as incremental write guards (reject, warn or block new violations). SHACL-SPARQL handles uniqueness. |
| Configuration | Policy, SHACL, reasoning, rule and uniqueness settings stored as versioned triples in each ledger. | Server flags and per-dataset JSON settings managed through admin API and CLI outside dataset commit history; stored queries keep separate version history. |
| Deployment | Memory, file, S3/DynamoDB or IPFS storage with Raft clusters, event-stream peers and push/pull. | Single-writer primary on local disk via binary, Docker, Helm or NixOS with incremental filesystem/S3 backups and single-dataset async read replicas on `main` with manual promotion. Clustering, branch replication and synchronous quorum remain open. |
| AI agents | MCP schema and byte-budgeted SPARQL tools, assistant memory and PDF, Office and Markdown chunking. | Scoped MCP profiles, cited memory, Ask pipeline, GraphRAG reports and Markdown, HTML, text, PDF (optional OCR) and Office ingestion with review. Images and audio stay unsupported ([AI and agents](ai/README.md#ai-and-agents)). |
| Observability | OpenTelemetry traces, structured logs, health/stats endpoints and time/fuel limits; Prometheus planned. | Access logs, Prometheus metrics, readiness checks, OpenTelemetry traces, metrics and logs, plus per-query memory, row and work budgets. |
| Embedding | Async Tokio Rust API over memory, file or S3 storage across feature-flagged crates. | Synchronous Rust library (no HTTP/async deps), Python, Jena JVM `DatasetGraph` and Node.js packages with reasoner, validators, formatter and server split into crates. |

Sparkles leads Fluree in four areas:

* Sparkles passes the W3C SPARQL 1.0, 1.1 and 1.2 suites in full alongside SHACL Core (98/98) and SHACL-SPARQL (20/20), whereas Fluree's docs note unsupported SPARQL 1.1 tests (such as timezone-offset retention) and no SPARQL 1.2 suite run.
* Sparkles ships Fuseki endpoints, the `/$/` admin API, Jena-style CLI and rules, and general `SERVICE` federation to any HTTP endpoint, whereas Fluree federates only between its own ledgers and omits remote `LOAD`.
* Sparkles implements GeoSPARQL 1.1 functions with a spatial index and spatial joins, plus ShEx validation alongside SHACL.
* Sparkles maintains seven index orders with a dynamic-programming planner, worst-case-optimal Leapfrog Triejoin, range/band inequality joins and factorized aggregation compared to Fluree's four orders and greedy planner, compacting in-memory deltas automatically by base-index share, size or age ([C13](specs/C13-automatic-compaction.md)).

[BENCHMARKS.md](BENCHMARKS.md) reports the head-to-head measurements.

### vs. Oxigraph

[Oxigraph](https://github.com/oxigraph/oxigraph) (MIT / Apache-2.0) is a Rust RDF database and toolkit built on RocksDB. Sparkles reuses Oxigraph's crates for RDF terms, parsers, serializers, SPARQL parsing and XSD datatypes (`oxrdf`, `oxttl`, `oxrdfio`, `spargebra`, `sparesults`, `oxsdatatypes`), while implementing its own storage engine, planner and executor.

| Area | Oxigraph | Sparkles |
|---|---|---|
| Embedding | Rust library, Python (`pyoxigraph`), JavaScript/WebAssembly packages and an in-memory store. | Persistent or in-memory Rust, Python (`pyoxigraph`-style API plus transactions, reasoning, validation, history and `rdflib` plugin), JVM (`sparkles-jena`) and Node.js packages, unpublished and without WASM ([libraries](integrations/README.md#libraries-and-bindings)). |
| Storage | RocksDB LSM tree with 9 index orders (6 named, 3 default), string dictionary, in-place updates and hard-linked checkpoints. | Seven immutable sorted-block orders with a WAL-backed delta merged by compaction, plus incremental deduplicated filesystem or S3 backup repositories with verification, schedules and retention. |
| Spatial | GeoSPARQL functions (`spargeo` in CLI) without a spatial index. | GeoSPARQL 1.1 functions (geodesic measures, EPSG:4326 axis order, metric buffers) backed by a per-dataset spatial index. |
| Write durability | One RocksDB transaction per request written to RocksDB's WAL without `fsync` by default. | Commits `fdatasync` the WAL before acknowledgement, syncing new-term files in parallel and adding one sync when messages or change digests are enabled. |

Workload-specific measurements appear in [query measurements](benchmarks/synthetic/RESULTS.md#synthetic-suite-at-105m-triples), [write measurements](benchmarks/writes/RESULTS.md#writes-and-updates) and [binding comparisons](benchmarks/bindings/RESULTS.md#bindings).

Oxigraph omits reasoning, SHACL, full-text and vector search, path search, CSV imports, point-in-time reads, authentication and per-dataset permissions, the Fuseki admin API, GraphQL, query budgets, result caching and a web UI.

## Divergences from Jena / QLever (decisions)

### General

| Decision | Rationale |
|---|---|
| Rust instead of Java or C++ | [AUDIT.md](AUDIT.md#3-language-decision-rust) §3: `spargebra` and `oxttl` supply the RDF/SPARQL parser stack without garbage collection for predictable latency. |
| Sorted-block permutations instead of TDB2 B+trees | Accelerates scan-heavy analytics with smaller index files; updates land in an in-memory delta compacted online rather than mutating blocks in place. |
| Inline only canonical lexical forms | QLever inlines lossily, dropping mantissa bits and spelling. Sparkles preserves exact term identity (`"01"^^xsd:integer` != `"1"^^xsd:integer`) like Jena, keeping non-canonical or wide literals in the vocabulary. |
| Keep distinct lexical forms even when numerically equal | RDF 1.1 distinguishes literals by lexical form and datatype, matching Jena over QLever's float/double folding. English DBpedia counts 1,014,683,275 triples vs. QLever's 1,014,683,273 across two such pairs. |
| Graph as fourth column in every permutation plus GSPO | Matches QLever's graph column while GSPO adds TDB2-style graph-leading scans for dumps and `GRAPH ?g {}`. |
| Persistent B+tree delta sets logged to the WAL | Publishes MVCC snapshots in O(1); per-block delta indexing like QLever's remains a future option. |
| Stored blank nodes serialize as `_:b<hex>` | Stored blank nodes keep stable labels across requests and bindings, while query-created blank nodes serialize as `_:q<hex>` per result. |
| LZ4 index blocks and front-coded vocabulary by default | Prioritizes decode speed while reserving zstd for backups, dumps, HTTP and text. Optional `--vocab-codec fsst` saves ~30% of vocabulary size; zstd blocks would save 12%–19% of index size. |
| XSD 1.1 canonical decimals (`"4"^^xsd:decimal`) instead of Jena's `"4.0"` | Inherited from `oxsdatatypes`; numeric values stay equal so value-based comparisons remain unaffected. |
| Vendored `spargebra` instead of ARQ's JavaCC grammar | Supplies SPARQL 1.1/1.2 algebra and ARQ syntax (`LATERAL`, `LET`, `FOLD`, `UNFOLD`, aggregates, path ranges, `CONSTRUCT` with `GRAPH`) plus `apf:` functions ([API.md](API.md#arq-syntax-extensions)). `p{0,}` matches zero length like `p{*}`, unlike Jena 6.2.0. |
| `agg:median` and `agg:mode` accepted beside `MEDIAN` and `MODE` | ARQ accepts only the keywords and rejects the IRIs. Sparkles accepts both so parsed queries round-trip cleanly to keyword syntax. |
| `MODE` with no repeated values returns the first row's value | Every value ties at count 1 so the first wins under ARQ's rule, whereas ARQ throws `NumberFormatException` and fails `MODE(DISTINCT ...)`. |
| Duration accessors normalize components and preserve sign | Follows F&O 3.1 §8.2 (`PT90M` yields 1 hour, 30 minutes). ARQ returns raw unsigned fields, yielding 90 minutes for `PT90M` and 0 hours for `-PT90M`. |
| Casts from `xsd:dateTime`/`xsd:date` to Gregorian types keep timezones | Follows F&O 3.1 §19.1.5 (`"2024-05-06T10:00:00Z"` becomes `"--05-06Z"`), whereas ARQ drops the timezone (`"--05-06"`). |
| `xsd:unsignedByte(...)` is a supported cast | ARQ omits `unsignedByte` from its derived integer casts and rejects it as unknown. |
| Filter placement and equality substitution run in the planner | Matches ARQ's `TransformFilterPlacement` and `TransformFilterEquality` with one fewer pass over the algebra. |
| `REDUCED` is a no-op | Permitted directly by the SPARQL specification. |
| `DESCRIBE` includes reifiers by default (W3C CBD) | Jena's `DescribeBNodeClosure` omits reifiers and drops annotations. Results match without reifiers, and `"reifiers": false` reproduces Jena everywhere. |
| `DESCRIBE` without a dataset clause reads the default graph even under `unionDefaultGraph` | Matches Jena's TDB2 handler by reading the default graph and each named graph containing the resource individually. |
| `GRAPH ?g { P }` binds `?g` as a scan column for plain groups | Optimizes common scans while falling back to per-graph evaluation (like Jena's `OpGraph`) to preserve `OPTIONAL` and `MINUS` scoping. |
| `GROUP_CONCAT` always returns a simple literal | Follows the SPARQL specification; Jena preserves a shared language tag. |
| Triple terms store in the vocabulary with canonical nested keys | Keeps 64-bit IDs and permutations unchanged; ordering triple terms between literals and IRIs preserves O(1) term-kind checks and blank-node identity. |
| Effective boolean value of ill-typed boolean or numeric literals errors | Follows SPARQL 1.2 §17.2.2; SPARQL 1.1 returned `false`. |
| Materialized forward chaining into `urn:x-sparkles:inferred` is default | Runs queries at index speed with freshness tracking and `--auto-reason`, while opt-in RDFS on read, OWL 2 QL, `@hybrid jena` and `reasoning=auto` provide budgeted on-the-fly inference. |
| Rejects `AS ?v` targets already in scope (SPARQL §18.2.1) | `spargebra` omits this check, so Sparkles enforces it to match Jena and QLever. |
| Default stemming uses Tantivy Snowball instead of Lucene analyzers | Opt-in Lucene-compatible analyzers cover 28 languages plus CJK (29 analyzers) alongside CJK dictionary segmenters; Fuseki import currently maps the earlier 23-tag subset (item 251). Matching analyzers agree with Jena on 1,576/1,590 stemmed queries vs. 1,302 default; 14 stop-word-only queries return `400`. |
| Literal language matching uses the primary subtag (`en-GB` matches `lang:en`) | Jena matches language tags verbatim and excludes `en-GB` from `lang:en`. |
| Full-text index commits lazily on text reads or a 1 s tick | Amortizes Tantivy segment flushes across write bursts while keeping exact snapshot visibility and WAL recovery; Jena commits per transaction. |
| N-Quads backups default to zstd level 3 (`.nq.zst`) over gzip | At 10.5M triples, zstd runs 5x faster (8.2 s, 81.5 MB) than gzip level 6 (41 s, 74.9 MB). `?compression=gzip` or `--compress gzip` selects Fuseki's format. |

### Server defaults

| Decision | Rationale |
|---|---|
| `serve` binds `127.0.0.1` and requires `--allow-open-network` (`SPARKLES_ALLOW_OPEN_NETWORK=1`) for non-loopback binds without `--auth-config` | Unauthenticated servers grant full admin access, so network exposure must be explicit (unlike Fuseki's all-interface bind) and warns when open or unthrottled. |
| Unauthenticated servers disable CORS without `--cors-origin`, block cross-site writes and check `Host` | Stops arbitrary web pages or DNS rebinding from reading, writing or loading local files on an open admin server, unlike Fuseki's open CORS default. |
| `--max-export-mb` defaults to `0` (unlimited); query results cap at 1 GiB (`--max-result-mb`) | Graph Store `GET` streams dataset exports from one snapshot without truncating dumps. Exposed servers should set `--max-export-mb` and rate-limit `query`. |
| Background compaction runs by default (`--no-auto-compact` disables it), unlike TDB2's blocking compaction | Keeps statistics and scans fast as deltas grow ([compaction](storage/README.md#compaction-clones-and-integrity)), pausing writes milliseconds at switch while trading rebuild I/O and a full next incremental backup. |
| Client `timeout=` caps at `--max-timeout` (1800 s); queries default to 60 s and writes have no deadline (`--update-timeout 0`) | Stops runaway queries from pinning workers while letting long loads finish unless the client disconnects, which cancels the write. |

### GeoSPARQL

| Decision | Rationale |
|---|---|
| Distances, lengths and areas use WGS 84 Karney geodesics; `geo.json` `"distance": "haversine"` selects Jena's sphere | Up to 0.5% more accurate than Jena's spherical formula (R = 6,371,008.7714 m) at a small per-call cost. |
| Literals follow CRS axis order (EPSG:4326 is lat/lon); legacy `.../def/crs/EPSG/4326` maps to CRS84 | Follows GeoSPARQL Req 16, with `minX`...`maxY` reporting the literal's own axes as in Jena. |
| Unknown CRSs stay valid for same-CRS planar calls, error on metric/mixed-CRS calls and skip indexing | Avoids Jena's silent fallback of treating unknown coordinates as CRS84 degrees. |
| DE-9IM relations: empty geometries are `sfDisjoint`, equal points satisfy `sfEquals`, curve `sfCrosses` is `0********`, RCC8 covers regions only | Jena returns false for all relations on empty geometries and uses `TFFFTFFFT` for `sfEquals`, making equal points unequal. |
| Spatial query rewrite is opt-in (`geo.json` `"queryRewrite": true`) | Unlike Jena's enabled default, turning on a spatial index never silently alters asserted-triple queries or adds unexpected spatial join costs. |
| `geof:getSRID` returns `xsd:anyURI`; `geof:dimension` on empty geometries returns the type's dimension (`-1` for collections) | Matches GeoSPARQL 1.1 signatures (Jena returns `xsd:string`) without throwing type errors on empty geometries. |
| `geof:concaveHull` scales `targetPercent / 25`; `geof:aggConcaveHull` uses default concavity; `spatialF:angle` runs clockwise from +y | GeoSPARQL leaves concavity implementation-defined, aggregates accept one expression, and Jena's `angle` is off by 90 degrees in two quadrants. |
| Extra CRSs load from `--geo-crs` proj4 files via `proj4rs` or the EPSG table (`geo-epsg` feature); exact Helmert shifts run without warnings and NTv2/NADCON datum grids load via `sparkles_geometry::crs::register_grid_dir` | Replaces Jena's Apache SIS EPSG database while keeping EPSG license terms opt-in for embedded callers; grid-superseded legacy datums warn until grids load (server `--geo-grids` remains under item 24). |
| `infer --vocab geosparql` derives geometry types (`sf:Polygon`, `gml:Polygon`) from literal keywords | Lets `?g a sf:Polygon` match WKT and GML literals directly without parsing coordinates. |
| Spatial indexes are opt-in (`geo.json`); `geof:` works unindexed and refines every index hit exactly | Guarantees identical answers with or without an index, unlike Jena's startup-wide index and envelope-only box hits. |

### Out of scope for v1

The original v1 exclusions are recorded in [AUDIT.md](AUDIT.md#5-explicit-non-goals-for-v1), and Sparkles now implements several of them. Remaining [known gaps](FEATURES.md#known-gaps) include JavaScript functions, a native Jena `OntModel` without `jena-ontapi` (the JVM binding bridges to `jena-ontapi` through `SparklesOnt.model`), Lucene index-file compatibility and Shiro as an authentication runtime. Demand derivation supports Jena backward and hybrid rules within [documented limits](reasoning/README.md#reasoning), and `sparkles config import fuseki` translates supported Shiro users and URL rules into Sparkles auth configuration.

## Optimizations adopted from QLever

[ARCHITECTURE.md](ARCHITECTURE.md#storage-immutable-indexes-with-transactional-overlays) explains the storage and execution mechanisms adopted from QLever, including tagged IDs, sorted vocabularies, permutation blocks, MVCC overlays, columnar execution and join planning.

## Further scan and filter optimizations

The [query optimization reference](internals/OPTIMIZATIONS.md) records operator fast paths, applicability rules, switches and implementation measurements. [ARCHITECTURE.md](ARCHITECTURE.md#query-execution-and-where-optimizations-live) places them in the query pipeline, and [BENCHMARKS.md](BENCHMARKS.md) owns the performance comparisons.
