---
description: Standards conformance matrix, capability maturity status, and Apache Jena, Fuseki, QLever, and Oxigraph compatibility boundaries for Sparkles.
---

# Standards and compatibility

Sparkles targets W3C Semantic Web standards and Apache Jena Fuseki protocol compatibility
on a custom Rust columnar engine. Query evaluation suites run in both collected and
streaming cursor modes. Read
[Correctness and verification](reference/architecture/correctness.md) for test harness
details and [Limits and tradeoffs](reference/limits.md) for subsystem caps.

## Standards conformance

| Standard | Status | Scope and evidence |
|---|---|---|
| RDF 1.1 and RDF 1.2 | Complete | Turtle, TriG, N-Triples, and N-Quads syntax, differential, and RDF 1.2 tests pass. Also supports RDF/XML, Thrift, and JSON-LD I/O ([limits](reference/limits.md#storage-and-durability)). |
| SPARQL 1.0, 1.1, and 1.2 | Complete | Passes 482 SPARQL 1.0, 328 Query, 157 Update, and 269 SPARQL 1.2 W3C tests, including cursor and forced-spill modes ([limits](reference/limits.md#querying-and-execution)). |
| SPARQL Protocol and Graph Store | Complete | Supports HTTP query, update, Graph Store, conditional `If-Match` writes, and optional direct graph naming. Omits Java Fuseki plugins ([limits](reference/limits.md#libraries-server-and-deployment)). |
| RDF Patch | Complete | Applies text and RDF Thrift patches atomically with dataset-local blank labels and `prev` checks. Multiple `TX ... TC` blocks commit together ([limits](reference/limits.md#versioning-and-branches)). |
| Composite datatypes (CDTs) | Complete | Passes all 655 reported CDT conformance cases and tested ARQ property functions ([limits](reference/limits.md#querying-and-execution)). |
| Jena ARQ extensions | Partial | Supports `LATERAL`, `LET`, `UNFOLD`, `FOLD`, path ranges, and `shortest(...)`. Omits `js:`, `afn:context`, selected `lfn:` functions, and ARQ JSON queries ([limits](reference/limits.md#querying-and-execution)). |
| SHACL and SHACLC | Complete | Passes 98 Core, 20 SPARQL, 8 list, 146 node-expression, and SHACLC tests. Omits select SHACL 1.2 keywords and custom functions ([limits](reference/limits.md#reasoning-and-validation)). |
| ShEx 2.2 | Partial | Passes the syntax suite and 99.9% of validation tests. Remaps stored blank-node labels and omits `RESTRICTS`, `EXACTLY`, and selected ShExR forms ([limits](reference/limits.md#reasoning-and-validation)). |
| OWL 2 RL, QL, EL, and DL | Partial | Matches 97 of 102 RL verdicts per mode (4 unchecked, 1 outside RL). Supports factored QL with demand fallback, native EL and Horn, and bounded DL ([limits](reference/limits.md#reasoning-and-validation)). |
| CSVW | Complete | Passes all 270 of 270 W3C CSVW RDF tests with zero exclusions ([limits](reference/limits.md#querying-and-execution)). |
| R2RML, RML, and YARRRML | Partial | Runs batch mappings over CSV, JSON, Parquet, and SQLite. Omits virtual PostgreSQL or DuckDB graphs and selected SQLite or invalid-IRI edge cases ([limits](reference/limits.md#querying-and-execution)). |
| JSON-LD 1.1 | Partial | Passes in-scope 1.1 tests with inline contexts. Remote loading requires registered contexts, and RDF 1.2 triple terms and 1.0 mode are excluded ([limits](reference/limits.md#querying-and-execution)). |
| GeoSPARQL 1.1 | Partial | Passes 37 of 44 Oxigraph tests (axis order and unclosed rings). Omits GML solids, 3D constructions, exact curves, and splitting line unions ([limits](reference/limits.md#search-spatial-and-graph-algorithms)). |
| GraphQL | Partial | Supports schema-mapped reads, stored documents, and single-graph HTTP `POST` writes. Omits subscriptions, multi-graph writes, and automatic persisted-query registration ([limits](reference/limits.md#querying-and-execution)). |
| openCypher and Bolt | Partial | Provides a read-only openCypher subset and Bolt listener. Omits writes, selected list helpers (`head`, `last`, `tail`), comprehensions, shortest-path lowering, temporal constructors, and PROXY protocol ([limits](reference/limits.md#querying-and-execution)). |
| OpenAPI 3.1 and MCP | Complete | Serves OpenAPI 3.1 specifications plus stdio and Streamable HTTP MCP with OAuth 2.1 discovery ([limits](reference/limits.md#ai-agents-and-ingestion)). |

## Capability status

Sparkles is preparing its `0.1.0` release with a versioned on-disk format and versioned
HTTP, CLI, and language-binding interfaces. Readers verify format versions and refuse
unknown versions cleanly. Inspect any installed binary and its supported format versions with:

```sh
sparkles tools version --verbose
```

| Subsystem | Status | Scope and guide |
|---|---|---|
| Storage, versioned WAL, compaction, history | Implemented | Durable commits, Format 6 default (`flat` and Unix `lsm` opt-in), snapshots, and branches ([Storage](features/storage-and-loading.md), [limits](reference/limits.md#storage-and-durability)). |
| SPARQL execution and incremental views | Implemented with restrictions | Streaming cursors, disk spill, table and graph views, and SSE/WebSocket live streams ([SPARQL](features/sparql-and-execution.md), [limits](reference/limits.md#querying-and-execution)). |
| Full-text, vector, entity, and spatial search | Implemented with restrictions | Tantivy BM25F, filtered quantized HNSW, typeahead, CSR graph algorithms, and partial GeoSPARQL ([Search](features/search-and-spatial.md), [limits](reference/limits.md#search-spatial-and-graph-algorithms)). |
| Rule reasoning, OWL classification, validation | Partial by profile | Strict mode rejects incomplete DL modules. Verify `complete` and proof coverage per profile ([OWL 2](features/owl-classification.md), [limits](reference/limits.md#reasoning-and-validation)). |
| Access control, TLS, backups, replication | Implemented | Engine-enforced grants, hybrid TLS 1.3, encrypted backup repos, and async single-main replication with manual promotion ([Deploy](deploy/README.md), [limits](reference/limits.md#libraries-server-and-deployment)). |
| MCP, Ask, agent memory, and GraphRAG | Implemented with restrictions | Cited memory needs no LLM, Ask accuracy varies by model, and durable jobs omit batch mode ([MCP and Ask](features/mcp-and-ask.md), [limits](reference/limits.md#ai-agents-and-ingestion)). |
| Language bindings (Rust, Python, Node, JVM) | Implemented from source | Embedded libraries and HTTP clients with small API differences. No browser WebAssembly database build ([Libraries](reference/libraries/README.md), [limits](reference/limits.md#libraries-server-and-deployment)). |

## Engine compatibility

Detailed migration steps live in [Migrating to Sparkles](get-started/migration/README.md), and
measured performance comparisons live in [Engine comparison](COMPARISON.md).

### Apache Jena and Fuseki

- **Direct compatibility:** SPARQL Query, SPARQL Update, Graph Store Protocol, RDF Patch,
  RDF Thrift, standard Jena `RDFConnectionFuseki` clients, tested `/$/` admin routes, and
  supported `config.ttl` or `shiro.ini` settings imported via `sparkles config`.
- **Default differences:** computed decimals can omit a trailing `.0`, aggregate errors
  follow Jena rules by default (`--aggregate-errors`), and `DESCRIBE` includes RDF 1.2
  reifiers by default. Materialized facts live in `urn:x-sparkles:inferred`, GeoSPARQL
  defaults to WGS 84 geodesics over spherical haversine, and applicable language analyzers
  default to Snowball stemming.
- **Excluded features:** native `sparkles serve` does not load Java servlets, Fuseki Java
  modules, JavaScript or context ARQ extensions, or raw TDB2 and Lucene directories. Dump
  TDB2 to N-Quads to migrate, or embed `sparkles-jena` in Java for `DatasetGraph` with
  configurable AUTO, NEVER, or ALWAYS ARQ fallback.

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
