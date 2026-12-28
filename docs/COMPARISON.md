---
description: Honest comparison of Sparkles against open-source RDF stores, commercial knowledge graphs, property-graph databases, and versioned knowledge stores.
---

# Engine comparison

Sparkles combines SPARQL 1.0 to 1.2, versioned RDF, OWL 2 reasoning, SHACL and ShEx validation, and hybrid search in one single-writer Rust engine. Choosing between Sparkles and a peer depends on which guarantees matter most: Fuseki compatibility, multi-billion-triple read scale, managed cloud operations, SQL virtual graphs, cryptographic signing, or distributed clustering.

## Positioning overview

![Sparkles combines Apache Jena and Fuseki protocols, QLever-style columnar indexes, Fluree-inspired version history and Oxigraph RDF crates in one single-writer Rust store with optional async read replicas.](images/sparkles-positioning.svg)

See [Benchmarks](BENCHMARKS.md) for measured numbers, [known tradeoffs](BENCHMARKS.md#known-tradeoffs) where peers lead, [Feature index](FEATURES.md) for scope, and [Migration overview](get-started/migration/README.md) for the shared transfer workflow.

## Category comparisons

### Open-source RDF and SPARQL stores

| Engine | Focus | Reasoning and shapes | Runtime and topology | Distinct strength |
|---|---|---|---|---|
| Sparkles | Columnar RDF and workbench | OWL 2 EL/DL/RL/QL, SHACL, ShEx | Single-writer Rust, read replicas | Integrated reasoning, branches, UI |
| Apache Jena / Fuseki | Standard JVM RDF server | RDFS, OWL rules, SHACL | Single-writer TDB2, JVM | Mature Java and ARQ ecosystem |
| Oxigraph | Compact embedded RDF store | None built in | Embedded RocksDB, Rust, WASM | Browser WASM, tiny lookups |
| QLever | Analytical SPARQL reads | None built in | Single-node C++ | Multi-billion-triple read scale |
| Virtuoso Open Source | Hybrid RDF and SQL | Custom rules, partial RDFS | Single-node C | Combined SQL and RDF server |
| Eclipse RDF4J | Modular Java RDF toolkit | RDFS, custom rules, SHACL | Pluggable Java stores | SAIL storage-layer ecosystem |
| MillenniumDB | Hybrid graph query engine | None built in | Single-node C++ | Hybrid RDF and LPG queries |

### Commercial and managed knowledge graphs

| Engine | Deployment model | Reasoning and virtual data | Clustering and cloud | Distinct strength |
|---|---|---|---|---|
| Sparkles | Self-hosted binary, Apache-2.0 | OWL 2 EL/DL/RL/QL, mapped loads | Single writer, read replicas | Open-source all-in-one binary |
| GraphDB (Ontotext) | Commercial and free editions | RDFS, OWL-Horst/RL, Ontop SQL | Multi-node cluster, connectors | Ontop SQL, Kafka and ES connectors |
| Stardog | Commercial server and cloud | OWL 2 profiles, virtual SQL | Multi-node HA cluster | Live SQL virtual graphs |
| Amazon Neptune | Managed AWS service | None built in | Managed multi-AZ, replicas | Managed multi-AZ AWS operations |
| AllegroGraph | Commercial server and cloud | RDFS++, Prolog, SHACL | Multi-master and sharding | Neuro-symbolic platform and federation |

### Property-graph and multi-model databases

| Engine | Data model | Query languages | Execution and topology | Distinct strength |
|---|---|---|---|---|
| Sparkles | RDF 1.2 quads, IRIs | SPARQL 1.2, read-only Cypher | Disk-backed Rust, single writer | Standards, OWL 2, SHACL guards |
| Neo4j | Labeled property graph | Native Cypher and GQL | Disk-backed JVM, HA cluster | Native Cypher, GDS, clustering |
| Memgraph | Labeled property graph | Cypher, streaming triggers | In-memory C++, streaming | In-memory streaming and MAGE |
| SurrealDB | Multi-model document and graph | SurrealQL, GraphQL | Embedded, WASM, distributed | Multi-model SurrealQL and WASM |

### Versioned and typed-schema knowledge stores

| Engine | Versioning model | Schema and inference | Distribution | Distinct strength |
|---|---|---|---|---|
| Sparkles | Commits, zero-copy branches | OWL 2, SHACL, ShEx | Single writer, async replicas | Fast SPARQL with versioned branches |
| Fluree | Immutable signed ledger | SHACL, JSON-LD contexts | Multi-writer consensus option | Cryptographic signed ledger |
| TerminusDB | Git-like commits, push and pull | JSON-LD document schema | Distributed clone, push, pull | Distributed Git-like graph sync |
| TypeDB | Transactional graph store | Polymorphic type theory, rules | Server and cloud cluster | Polymorphic schema and inference |

## Engine takeaways and migration

Start with the [Migration overview](get-started/migration/README.md) for the shared export, bulk-load, verification, and rollback workflow, then review the engine-specific takeaways below.

- **Apache Jena and Fuseki:** standard SPARQL Query, Update, Graph Store, RDF Patch, and RDF Thrift clients carry over directly. TDB2 directories dump and reload as N-Quads, and custom Java handlers move to the [JVM library](reference/libraries/jvm.md) or external services; Jena TIM stays faster on tiny single-JVM lookups because Sparkles crosses JNI. See [Apache Jena and Fuseki migration](get-started/migration/fuseki-and-jena.md).
- **QLever:** QLever targets multi-billion-triple analytical read endpoints (100B+ triples) and used less peak RSS under 16 concurrent readers at 1.05M and 10.5M triples. Reference QLever held updates in memory and folds distinct lexical forms of equal floats, while Sparkles syncs WAL writes, compacts deltas online, and preserves exact RDF 1.1 lexical identity. See [QLever and Oxigraph migration](get-started/migration/qlever-and-oxigraph.md).
- **Oxigraph:** Sparkles reuses [Oxigraph](https://github.com/oxigraph/oxigraph) parsing crates over its own columnar engine. Oxigraph wins tiny single-call lookups, unsynced serial commits, and browser WebAssembly deployments; Sparkles leads joins, aggregations, and unblocked concurrent reads beside synced writes. See [QLever and Oxigraph migration](get-started/migration/qlever-and-oxigraph.md).
- **Eclipse RDF4J:** RDF4J centers on its Java SAIL storage and inference interface, which commercial engines such as GraphDB implement directly. Its built-in `NativeStore` uses B-tree indexes with tuple-at-a-time evaluation, and its servlet-based Workbench (running on Tomcat or Jetty) provides query, repository, and resource-graph pages without ontology authoring or merge review. RDF4J omits built-in branching, time-travel queries, OWL 2 EL and DL classification, hybrid vector search, and MCP tooling, whereas Sparkles ships a single columnar Rust binary with those features and an integrated workbench outside a Java SAIL plugin stack.
- **Virtuoso and MillenniumDB:** Virtuoso combines relational SQL and RDF in one server, and MillenniumDB evaluates hybrid RDF and labeled property-graph models in one engine. Sparkles focuses on a single self-contained RDF 1.2 engine without a relational SQL engine or native LPG write store.
- **GraphDB, Blazegraph, and Stardog:** Ontotext GraphDB adds clustering, Kafka and Elasticsearch connectors, and Ontop virtual SQL; Stardog adds live SQL virtual graphs, BI SQL endpoints, and multi-node HA clusters; Blazegraph remains a legacy RDF store without newer SHACL support. Sparkles replaces virtual SQL with batch [R2RML, RML, and YARRRML mappings](features/storage-and-loading.md) and ships OWL 2 EL and DL classification, branches, and Tantivy, HNSW, and GeoSPARQL indexes in one Apache-2.0 binary. See [Blazegraph and GraphDB migration](get-started/migration/blazegraph-and-graphdb.md) and [Stardog migration](get-started/migration/stardog.md).
- **Amazon Neptune and AllegroGraph:** Amazon Neptune provides managed multi-AZ AWS operations, automated failover, and cloud IAM integration without built-in OWL reasoning; AllegroGraph offers a commercial neuro-symbolic platform with multi-master replication, Prolog rules, and sharding. Sparkles is self-hosted with one writer and optional async read replicas.
- **Neo4j, Memgraph, and SurrealDB:** Neo4j provides native read/write Cypher and GQL, a standalone Graph Data Science library, and multi-node clusters; Memgraph focuses on in-memory real-time streaming and MAGE algorithms; SurrealDB combines document, relational, and graph models with SurrealQL and WebAssembly builds. Sparkles offers a read-only [openCypher](API.md#cypher) subset over HTTP and [Bolt](API.md#bolt), RDF 1.2 triple terms for edge properties, OWL 2 reasoning, and SHACL write guards. See [Property graphs and Neo4j migration](get-started/migration/property-graphs.md).
- **Fluree, TerminusDB, and TypeDB:** Fluree provides a cryptographically signed ledger with optional multi-writer consensus; TerminusDB provides distributed Git-like clone, push, and pull over JSON-LD documents; TypeDB provides a polymorphic type-theoretic schema and rule inference model. Sparkles adds optional chained SHA-256 commit digests without commit signatures or multi-writer quorum, local zero-copy branches with three-way merge without server-to-server Git sync, and W3C RDF, OWL 2, and SHACL semantics.

## Measurement scope

- **Peer-measured suites:** [Synthetic](benchmarks/synthetic/RESULTS.md#synthetic-suite-at-105m-triples), [WatDiv](benchmarks/watdiv/RESULTS.md), [SP²Bench](benchmarks/sp2bench/RESULTS.md), [DBpedia](benchmarks/dbpedia/RESULTS.md), [BSBM](benchmarks/bsbm/RESULTS.md), [full-text](benchmarks/full-text/RESULTS.md#full-text-search), [bindings](benchmarks/bindings/RESULTS.md#bindings), and [OWL 2 EL, DL, RL, and QL](BENCHMARKS.md#reasoning-and-ontologies).
- **Sparkles-only studies:** [vector recall](benchmarks/vector/RESULTS.md#vector-search), [typeahead](benchmarks/entity-search/RESULTS.md#typeahead-latency), [paths and graph algorithms](benchmarks/graph/RESULTS.md#path-search), and [GeoSPARQL](benchmarks/spatial/RESULTS.md#spatial-queries).
- **Unmeasured peers:** no published Sparkles benchmarks measure Virtuoso, RDF4J, MillenniumDB, Blazegraph, GraphDB, Stardog, Neptune, AllegroGraph, Neo4j, Memgraph, SurrealDB, TerminusDB, or TypeDB. See [measurement coverage](BENCHMARKS.md#measurement-coverage).

## Behavioral differences

### General

- **Core and grammar:** Sparkles runs a Rust core ([language decision](AUDIT.md#3-language-decision-rust)) with a [patched grammar](../vendor/spargebra/PATCHED.md) for selected [ARQ extensions](API.md#arq-syntax-extensions).
- **Storage and codecs:** seven LZ4 permutations plus a write delta keep snapshots unblocked during compaction. Front coding is default; [FSST](specs/X11-index-compression-and-predicate-patterns.md#phase-2a-measurements) cut vocabulary size 29 to 32% (2.6 to 8.9% total) and zstd blocks missed their 25% target ([codec trials](specs/X11-index-compression-and-predicate-patterns.md#phase-3-column-codecs)).
- **Terms and blank nodes:** `"01"^^xsd:integer` and `"1"^^xsd:integer` compare equal while staying distinct terms (only canonical forms inline). Stored blank nodes serialize with a `b` prefix, query blank nodes use a `q` prefix, and triple terms preserve blank-node identity.
- **Decimals and aggregates:** computed decimals can serialize without a trailing zero where Jena prints a decimal point and zero. `agg:median` and `agg:mode` round-trip to keywords, `MODE` returns the first value on ties, and `GROUP_CONCAT` returns a simple literal.
- **Dates and execution:** date accessors preserve signs, normalize `PT90M`, and keep time zones on Gregorian casts. Plain patterns bind the graph column while `OPTIONAL` and `MINUS` may evaluate per graph; `REDUCED` may keep duplicates, rebinding with AS fails, and ill-typed booleans error.
- **`DESCRIBE` and inference:** `DESCRIBE` includes reifiers by default (disable in config for Jena closure). Materialized facts live in `urn:x-sparkles:inferred`.
- **Text and dumps:** Snowball is default for English stemming (`lang:en` matches `en-GB`), matching 1,576 of 1,590 Fuseki queries with 14 stop-word-only HTTP 400s ([Search and spatial](features/search-and-spatial.md)). Default `zstd-3` dumps run over 4× faster than `gzip-6` ([compression](benchmarks/memory/RESULTS.md#compression-105m-triples)).

### Server defaults

- **Network bind:** the server defaults to loopback (`127.0.0.1`); enable authentication before external binds, because open-network mode grants admin access to reachable clients ([Access control](deploy/access-control.md)).
- **Host and CORS:** unauthenticated servers enforce Host checks, and browser CORS needs explicit allowed origins.
- **Limits and compaction:** queries cap responses at 1 GiB and time out at 60 s (max requested 1,800 s); Graph Store exports and updates have no default cap. Background compaction pauses writes briefly at generation switch unless disabled ([Configuration](reference/configuration.md)).

### GeoSPARQL

- **Geodesics and CRS:** WGS 84 geodesics are default; `geo.json` can switch distance to haversine for Jena spherical distance. Coordinate order follows the CRS (EPSG:4326 uses latitude then longitude; the legacy EPSG:4326 URI maps to CRS84), and unknown CRS values stay planar outside the index.
- **Topology and rewrites:** empty geometries satisfy `sfDisjoint`, equal points satisfy `sfEquals`, and curve crossing uses `0********`. Spatial indexing preserves asserted-triple semantics until query rewrite is enabled.
- **Accessors, hulls, and angles:** `geof:getSRID` returns an `xsd:anyURI` value, and `geof:dimension` returns the type dimension or -1 for an empty collection. Concave hulls scale the target percentage by 25, and `spatialF:angle` runs clockwise from the positive y-axis.
- **CRS grids and typing:** extra CRS definitions and datum grids load via configuration flags, and GeoSPARQL vocabulary inference derives geometry classes.

See [Storage engine](reference/architecture/storage-engine.md), [Query planner and executor](reference/architecture/query-engine.md), and [Limits and tradeoffs](reference/limits.md) for storage internals and operational boundaries.
