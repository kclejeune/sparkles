---
description: Standards conformance matrix, capability maturity status, and Apache Jena, Fuseki, QLever, and Oxigraph compatibility boundaries for Sparkles.
---

# Standards and compatibility

Sparkles targets W3C Semantic Web standards and Apache Jena Fuseki protocol compatibility
while running on a custom Rust columnar engine. Verification suites run in both collected
and streaming cursor modes; see [Correctness and verification](reference/architecture/correctness.md)
for test harness details and [Limits and tradeoffs](reference/limits.md) for subsystem caps.

## Standards conformance

| Standard or protocol | Support level | Verification evidence and scope |
|---|---|---|
| RDF 1.1 and RDF 1.2 | Core complete | Turtle, TriG, N-Triples, N-Quads, RDF/XML, RDF Thrift, JSON-LD, triple terms, reifiers, annotations, and directional literals. |
| SPARQL 1.0, 1.1, and 1.2 | Complete | 482 SPARQL 1.0, 328 Query, 157 Update, and 269 SPARQL 1.2 W3C tests pass in collected, cursor, and spill modes. |
| SPARQL Protocol and Graph Store | Complete | Fuseki-compatible query, update, Graph Store, conditional writes (`If-Match`), and optional direct graph naming. |
| RDF Patch | Core complete | Text and RDF Thrift binary formats with atomic `prev` checks; multiple `TX ... TC` blocks commit together. |
| Jena ARQ and CDTs | Core complete | 655 composite datatype tests and ARQ property functions pass; `LATERAL`, `LET`, `UNFOLD`, `FOLD`, path ranges, `shortest(...)`. |
| SHACL and SHACLC | Core complete | 98 Core, 20 SPARQL, 8 list, 146 node-expression, and SHACLC tests pass; write guards and SHACL-AF rules included. |
| ShEx 2.2 | Core complete | Syntax suite and 99.9% of ShEx validation tests pass; supports imports, shape maps, and combined write guards. |
| OWL 2 RL, QL, EL, and DL | Partial to core complete | 97 of 102 OWL 2 RL verdicts per mode; factored QL rewriting; native EL/Horn classification; bounded SROIQ(D) DL modules. |
| CSVW, R2RML, RML, YARRRML | Core complete | 270 of 270 W3C CSVW tests pass; R2RML, RML-Core, and YARRRML over CSV, JSON, Parquet, and SQLite. |
| JSON-LD 1.1 | Core complete | W3C expansion, compaction, flattening, RDF conversion, and framing suites (`mise run test:jsonld`); registered contexts only. |
| GeoSPARQL 1.1 | Core complete | 37 of 44 Oxigraph GeoSPARQL tests pass (7 documented exceptions); WGS 84 geodesics default, optional haversine and datum grids. |
| GraphQL | Partial | Schema-mapped queries, nested connections, stored documents, and single-graph HTTP mutations; omits subscriptions. |
| openCypher and Bolt | Partial | Read-only openCypher subset over RDF and read-only Bolt listener tested with Python, JS, Go, and Java Neo4j drivers. |
| OpenAPI 3.1 and MCP | Core complete | Offline and served OpenAPI 3.1 specs; stdio and Streamable HTTP MCP with OAuth 2.1 protected-resource discovery. |

## Capability status

Sparkles is built from source as an experimental release. On-disk format versions and
public APIs may change across commits; inspect any installed binary with
`sparkles version --verbose`.

| Subsystem | Maturity | Notes and canonical guide |
|---|---|---|
| Storage, WAL v3, compaction, history | Core complete | Durable commits, Format 6 default (`flat` and Unix `lsm` opt-in), snapshots, and branches ([Storage](features/storage-and-loading.md)). |
| SPARQL execution and incremental views | Core complete | Streaming cursors, disk spill, table and graph views, and SSE/WebSocket live streams ([SPARQL](features/sparql-and-execution.md)). |
| Full-text, vector, entity, and spatial search | Core complete | Tantivy BM25F, filtered quantized HNSW, typeahead, CSR graph algorithms, and GeoSPARQL ([Search](features/search-and-spatial.md)). |
| Rule reasoning, OWL classification, validation | Core complete (DL partial) | Strict mode rejects incomplete DL modules; verify `complete` in classification reports ([OWL 2](features/owl-classification.md)). |
| Access control, TLS, backups, replication | Core complete (async replica) | Engine-enforced grants, post-quantum hybrid TLS 1.3, encrypted repos, manual replica promotion ([Deploy](deploy/README.md)). |
| MCP, Ask, agent memory, and GraphRAG | Partial to core complete | Cited memory needs no LLM; Ask accuracy varies by model; durable jobs omit batch mode ([MCP and Ask](features/mcp-and-ask.md)). |
| Language bindings (Rust, Python, Node, JVM) | Core complete (from source) | Built from source with shared `ErrorCategory`; no WebAssembly database build ([Libraries](reference/libraries/README.md)). |

## Compatibility boundaries with peer engines

Detailed migration steps live in [Migrating to Sparkles](get-started/migration/README.md), and
measured performance comparisons live in [Engine comparison](COMPARISON.md).

### Apache Jena and Fuseki

- **Carries over directly:** SPARQL Query, SPARQL Update, Graph Store Protocol, RDF Patch,
  RDF Thrift, standard Jena `RDFConnectionFuseki` clients, `/$/` admin routes, and
  supported `config.ttl` or `shiro.ini` configurations imported with `sparkles config`.
- **Intentional divergences:** Sparkles preserves exact lexical forms (computed decimals
  can serialize without trailing `.0`), uses Jena aggregate error semantics by default
  (configurable via `--aggregate-errors`), includes RDF 1.2 reifiers in `DESCRIBE` by
  default, stores materialized inferences in `urn:x-sparkles:inferred`, defaults GeoSPARQL
  to WGS 84 geodesics over spherical haversine, and defaults full-text stemming to
  Snowball.
- **Not supported:** native `sparkles serve` does not load Java servlets, Fuseki Java
  modules, JavaScript or context ARQ extensions, or raw TDB2 and Lucene directories.
  Dump TDB2 to N-Quads to migrate, or embed `sparkles-jena` in Java for `DatasetGraph`
  and automatic ARQ fallback.

### QLever and Oxigraph

- **Term identity:** unlike QLever, Sparkles never folds distinct lexical forms of equal
  numeric values (such as `"01"^^xsd:integer` and `"1"^^xsd:integer`), preserving exact
  RDF term identity while still comparing values numerically.
- **Parser reuse:** Sparkles reuses Oxigraph's RDF model, I/O, result serializers, and a
  patched `spargebra` 0.4.8 adding ARQ syntax extensions, nesting caps, and resolved-IRI
  byte budgets ([`vendor/spargebra/PATCHED.md`](../vendor/spargebra/PATCHED.md)). It does
  not use RocksDB, `sparopt`, or `spareval`, and does not open Oxigraph storage files or
  compile to browser WebAssembly.
- **Extension mapping:** QLever `ql:has-predicate`, `ql:contains-word`, and
  `SERVICE spatialSearch:` map to Sparkles predicate patterns, `text:query`, and
  GeoSPARQL spatial queries.
