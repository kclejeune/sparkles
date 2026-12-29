---
description: Standards conformance matrix, capability maturity status, and Apache Jena, Fuseki, QLever, and Oxigraph compatibility boundaries for Sparkles.
---

# Standards and compatibility

Sparkles targets W3C Semantic Web standards and Apache Jena Fuseki protocol compatibility
while running on a custom Rust columnar engine. Query evaluation suites run in both
collected and streaming cursor modes; see
[Correctness and verification](reference/architecture/correctness.md) for test harness
details and [Limits and tradeoffs](reference/limits.md) for subsystem caps.

## Standards conformance

| Standard | Status | Scope and evidence |
|---|---|---|
| RDF 1.1 and RDF 1.2 | Complete | Turtle, TriG, N-Triples, and N-Quads syntax corpus, differential, and RDF 1.2 tests pass; RDF/XML, Thrift, and JSON-LD I/O are supported ([limits](reference/limits.md#storage-and-durability)). |
| SPARQL 1.0, 1.1, and 1.2 | Complete | 482 SPARQL 1.0, 328 Query, 157 Update, and 269 SPARQL 1.2 W3C tests pass; query evaluation also runs in cursor and forced-spill modes ([limits](reference/limits.md#querying-and-execution)). |
| SPARQL Protocol and Graph Store | Complete | Advertised HTTP query, update, Graph Store, conditional `If-Match` writes, and optional direct graph naming; omits Java Fuseki plugins ([limits](reference/limits.md#libraries-server-and-deployment)). |
| RDF Patch | Complete | Text and RDF Thrift atomic apply with dataset-local blank labels and `prev` checks; multiple `TX ... TC` blocks commit together ([limits](reference/limits.md#versioning-and-branches)). |
| Composite datatypes (CDTs) | Complete | All 655 reported CDT conformance cases and tested ARQ property functions pass ([limits](reference/limits.md#querying-and-execution)). |
| Jena ARQ extensions | Partial | Supports `LATERAL`, `LET`, `UNFOLD`, `FOLD`, path ranges, and `shortest(...)`; omits `js:`, `afn:context`, selected `lfn:`, and ARQ JSON queries ([limits](reference/limits.md#querying-and-execution)). |
| SHACL and SHACLC | Complete | 98 Core, 20 SPARQL, 8 list, 146 node-expression, and SHACLC tests pass; omits select SHACL 1.2 keywords and custom functions ([limits](reference/limits.md#reasoning-and-validation)). |
| ShEx 2.2 | Partial | Syntax suite and 99.9% of validation tests pass; remaps stored blank-node labels and omits `RESTRICTS`, `EXACTLY`, and selected ShExR forms ([limits](reference/limits.md#reasoning-and-validation)). |
| OWL 2 RL, QL, EL, and DL | Partial | 97 of 102 RL verdicts per mode (4 unchecked, 1 outside RL); factored QL with demand fallback; native EL/Horn; bounded DL modules ([limits](reference/limits.md#reasoning-and-validation)). |
| CSVW | Complete | All 270 of 270 W3C CSVW RDF tests pass with zero exclusions ([limits](reference/limits.md#querying-and-execution)). |
| R2RML, RML, and YARRRML | Partial | Batch mappings over CSV, JSON, Parquet, and SQLite; omits virtual PostgreSQL or DuckDB graphs and SQLite or invalid-IRI suite edge cases ([limits](reference/limits.md#querying-and-execution)). |
| JSON-LD 1.1 | Partial | In-scope 1.1 algorithm tests pass with inline contexts; CLI and server remote loading requires registered contexts, and RDF 1.2 triple terms and 1.0 mode are excluded ([limits](reference/limits.md#querying-and-execution)). |
| GeoSPARQL 1.1 | Partial | 37 of 44 Oxigraph tests pass (axis order and unclosed rings); omits GML solids, 3D constructions, exact curves, and splitting line unions ([limits](reference/limits.md#search-spatial-and-graph-algorithms)). |
| GraphQL | Partial | Schema-mapped reads, stored documents, and single-graph HTTP `POST` writes; omits subscriptions, multi-graph writes, and automatic persisted-query registration ([limits](reference/limits.md#querying-and-execution)). |
| openCypher and Bolt | Partial | Read-only openCypher subset and Bolt listener; omits writes, selected list functions (such as `head`, `last`, and `tail`), comprehensions, shortest-path lowering, temporal constructors, and PROXY protocol ([limits](reference/limits.md#querying-and-execution)). |
| OpenAPI 3.1 and MCP | Complete | Advertised OpenAPI 3.1 spec generation and serving, plus stdio and Streamable HTTP MCP with OAuth 2.1 discovery ([limits](reference/limits.md#ai-agents-and-ingestion)). |

## Capability status

Sparkles is preparing its `0.1.0` release with a versioned on-disk format and versioned
HTTP, CLI, and language-binding interfaces. Readers verify format versions and refuse
unknown versions cleanly. Inspect any installed binary and its supported format versions
with `sparkles tools version` or `tools version --verbose`.

| Subsystem | Status | Scope and guide |
|---|---|---|
| Storage, versioned WAL, compaction, history | Implemented | Durable commits, Format 6 default (`flat` and Unix `lsm` opt-in), snapshots, and branches ([Storage](features/storage-and-loading.md), [limits](reference/limits.md#storage-and-durability)). |
| SPARQL execution and incremental views | Implemented with restrictions | Streaming cursors, disk spill, table and graph views, and SSE/WebSocket live streams ([SPARQL](features/sparql-and-execution.md), [limits](reference/limits.md#querying-and-execution)). |
| Full-text, vector, entity, and spatial search | Implemented with restrictions | Tantivy BM25F, filtered quantized HNSW, typeahead, CSR graph algorithms, and partial GeoSPARQL ([Search](features/search-and-spatial.md), [limits](reference/limits.md#search-spatial-and-graph-algorithms)). |
| Rule reasoning, OWL classification, validation | Partial by profile | Strict mode rejects incomplete DL modules; verify `complete` and proof coverage per profile ([OWL 2](features/owl-classification.md), [limits](reference/limits.md#reasoning-and-validation)). |
| Access control, TLS, backups, replication | Implemented | Engine-enforced grants, hybrid TLS 1.3, encrypted backup repos, async single-main replication with manual promotion ([Deploy](deploy/README.md), [limits](reference/limits.md#libraries-server-and-deployment)). |
| MCP, Ask, agent memory, and GraphRAG | Implemented with restrictions | Cited memory needs no LLM; Ask accuracy varies by model; durable jobs omit batch mode ([MCP and Ask](features/mcp-and-ask.md), [limits](reference/limits.md#ai-agents-and-ingestion)). |
| Language bindings (Rust, Python, Node, JVM) | Implemented from source | Embedded libraries and HTTP clients with API differences; no browser WebAssembly database build ([Libraries](reference/libraries/README.md), [limits](reference/limits.md#libraries-server-and-deployment)). |

## Engine compatibility

Detailed migration steps live in [Migrating to Sparkles](get-started/migration/README.md), and
measured performance comparisons live in [Engine comparison](COMPARISON.md).

### Apache Jena and Fuseki

- **Direct compatibility:** SPARQL Query, SPARQL Update, Graph Store Protocol, RDF Patch,
  RDF Thrift, standard Jena `RDFConnectionFuseki` clients, tested `/$/` admin routes, and
  supported `config.ttl` or `shiro.ini` settings imported with `sparkles config`.
- **Default differences:** Sparkles keeps lexical term identity distinct
  from computed decimal serialization (which can omit trailing `.0`), uses Jena aggregate
  error semantics by default (configurable via `--aggregate-errors`), includes RDF 1.2
  reifiers in `DESCRIBE` by default, writes materialized inferences to
  `urn:x-sparkles:inferred`, defaults GeoSPARQL to WGS 84 geodesics over spherical
  haversine, and defaults applicable language analyzers to Snowball stemming.
- **Excluded features:** native `sparkles serve` does not load Java servlets, Fuseki Java
  modules, JavaScript or context ARQ extensions, or raw TDB2 and Lucene directories.
  Dump TDB2 to N-Quads to migrate, or embed `sparkles-jena` in Java for `DatasetGraph`
  with configurable AUTO, NEVER, or ALWAYS ARQ fallback.

### QLever and Oxigraph

- **Term identity:** unlike QLever, Sparkles preserves distinct lexical forms of equal
  numeric values (such as `"01"^^xsd:integer` and `"1"^^xsd:integer`) as distinct RDF
  terms while still comparing values numerically.
- **Parser reuse:** Sparkles reuses Oxigraph's RDF model, I/O, result serializers, and a
  patched `spargebra` 0.4.8 adding ARQ syntax extensions, nesting caps, and resolved-IRI
  byte budgets ([`vendor/spargebra/PATCHED.md`](../vendor/spargebra/PATCHED.md)). It does
  not use RocksDB, `sparopt`, or `spareval`, and does not open Oxigraph storage files or
  compile the database engine to browser WebAssembly.
- **Extension mapping:** QLever `ql:has-predicate`, `ql:contains-word`, and
  `SERVICE spatialSearch:` correspond to Sparkles predicate patterns, `text:query`, and
  GeoSPARQL spatial queries.
