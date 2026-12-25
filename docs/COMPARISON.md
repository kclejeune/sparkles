---
description: Compare Sparkles with Apache Jena and Fuseki, QLever, Oxigraph, Fluree, Blazegraph, GraphDB, Stardog and property graphs, and plan a migration.
---

# Sparkles compared

Sparkles combines SPARQL 1.0 to 1.2, versioned RDF, OWL 2 reasoning, SHACL and ShEx validation
and hybrid search in one single-writer Rust engine. Choosing between Sparkles and another store
depends on which guarantees matter most: Fuseki compatibility, multi-billion-triple read scale,
signed ledgers, embedded runtimes or multi-node clustering.

## Positioning overview

Which parts of existing RDF engines does Sparkles unify, and where does its single-writer
design stop?

![Sparkles combines Apache Jena and Fuseki protocols, QLever-style columnar indexes, Fluree-inspired version history and Oxigraph RDF crates in one single-writer Rust store with optional async read replicas.](images/sparkles-positioning.svg)

- **Apache Jena and Fuseki:** standard HTTP requests carry over; Java handlers need the JVM
  binding or a port, and TDB2 files require export and reload
  ([Fuseki and Jena guide](compare/fuseki-and-jena.md)).
- **QLever:** both use columnar permutations; compare your own queries, peak RSS under load and
  persistent update needs after verifying answer parity
  ([QLever and Oxigraph guide](compare/qlever-and-oxigraph.md)).
- **Oxigraph:** shared RDF/SPARQL parser crates over a new columnar engine; native Rust, Python
  and Node.js apps can move, while browser WebAssembly stores stay on Oxigraph
  ([QLever and Oxigraph guide](compare/qlever-and-oxigraph.md)).
- **Fluree:** commits, point-in-time reads and branches without cryptographic signing or a
  multi-writer consensus quorum.
- **Blazegraph, GraphDB and Stardog:** standard RDF and SPARQL 1.1 carry over; vendor hints,
  live virtual SQL graphs, external Elasticsearch connectors and clusters require design changes
  ([Blazegraph and GraphDB](compare/blazegraph-and-graphdb.md),
  [Stardog](compare/stardog.md)).
- **Property graphs and Neo4j:** RDF 1.2 triple terms model edge properties and SPARQL replaces
  Cypher, adding global IRIs, OWL 2 reasoning and SHACL validation
  ([property graphs and Neo4j](compare/property-graphs.md)).

See [Benchmarks](BENCHMARKS.md) for measured numbers,
[known tradeoffs](BENCHMARKS.md#known-tradeoffs) where peers lead,
[capability status](CAPABILITIES.md#capability-status) for scope and
[Migration to Sparkles](compare/migration.md) for the shared transfer workflow.

## Feature comparison by engine

### vs. Apache Jena / Fuseki

Benchmarks compare against Fuseki 5.1.0 with TDB2 6.2.0 and embedded Jena 5.6.0
([Benchmarks](BENCHMARKS.md#workload-summaries)). Both TDB2 and Sparkles synchronize persistent
commits. Jena TIM stays faster on tiny single-JVM lookups because Sparkles crosses JNI
([known tradeoffs](BENCHMARKS.md#known-tradeoffs)).

#### Fuseki migration checklist

Test clients against a fresh dataset before switching production URLs. See the
[Fuseki and Jena guide](compare/fuseki-and-jena.md) for step-by-step cutover commands and
[Fuseki clients](USAGE.md#fuseki-and-jena-clients) for tested Jena clients.

- **Carries over:** SPARQL Query, Update, Graph Store, RDF Patch, RDF Thrift and RDF data with
  default and named graphs (`RDFConnectionFuseki` and `RDFConnectionRemote` connect directly).
- **Configure and test:** dataset URLs, auth grants, CORS, timeouts,
  [server defaults](#server-defaults), direct Graph Store naming and the Fuseki config importer
  report ([conversion rules](specs/G08-fuseki-configuration.md)).
- **Needs replacement:** Java servlets and Fuseki modules cannot load in the native server, and
  TDB2 stores must be dumped to N-Quads (keep TDB2 for rollback). Use the
  [JVM binding](integrations/README.md#libraries-and-bindings) when Java code needs
  `DatasetGraph`.

Under default `AUTO` fallback, the JVM binding routes `java:` functions and tiny queries to
ARQ; `NEVER` fails unsupported queries immediately. Inspect `dsg.stats()` and review
[Jena queries and updates](USAGE.md#jena-queries-and-updates) before cutover.

#### Jena and Fuseki feature coverage

- **ARQ and stored queries:** test [ARQ extensions](querying/README.md#jena-arq-extensions)
  and attach [Rust callbacks](specs/P03-query-extensions.md) per query; replace Java query
  substitution with typed [stored queries](server/README.md#stored-queries).
- **Federation and Graph Store:** `SERVICE` supports bound joins, bulk calls and caching
  without endpoint limit discovery ([federation](querying/README.md#federated-queries)). Direct
  URL naming is opt-in, the union graph is read-only and each HTTP request runs one transaction.
- **Admin and Shiro:** check [dataset admin routes](API.md#datasets-admin), grant-filtered
  [service descriptions](API.md#service-description) and translated
  [access grants](server/README.md#access-control-and-security) for every caller.
- **Patches and backups:** [RDF Patch](storage/versioning.md#rdf-patch) supports text, Thrift
  and `prev` preconditions as one atomic commit; pick gzip for Fuseki-style dumps or
  [incremental backup repositories](operations/README.md#backups).
- **Text, GeoSPARQL, inference and shapes:** verify `jena-text` analyzers
  ([full-text](search/README.md#full-text-search)), [GeoSPARQL defaults](#geosparql),
  [reasoning](reasoning/README.md#reasoning) versus
  [OWL 2 classification](reasoning/owl-classification.md#owl-2-ontologies) and
  [SHACL/ShEx limits](CAPABILITIES.md#compatibility-boundaries).
- **Formats, CLI and UI:** check [RDF 1.2 formats](querying/formats-and-tooling.md#rdf-12-and-result-formats),
  [CLI exit codes](querying/formats-and-tooling.md#command-line) and the
  [workbench](visualization/ui-tour.md).

### vs. QLever

On 1.24B-line English DBpedia, Sparkles stored 1,014,683,275 distinct triples while QLever
counted 1,014,683,273 because QLever folds distinct lexical forms of equal floats; check term
spelling alongside counts ([Benchmarks](BENCHMARKS.md#workload-summaries),
[QLever and Oxigraph guide](compare/qlever-and-oxigraph.md)).

- **Memory and cold reads:** QLever 0.5.48 used less peak RSS under 16 concurrent readers at
  1.05M and 10.5M triples ([known tradeoffs](BENCHMARKS.md#known-tradeoffs)).
- **Persistent updates:** reference QLever kept updates in memory and reached 27 GiB RSS in a
  one-minute write smoke run; Sparkles syncs WAL writes and compacts deltas online
  ([compaction](storage/README.md#compaction-clones-and-integrity)).
- **Streaming joins:** [automatic execution](querying/README.md#planning-and-execution) streams
  eligible reads; write transactions refuse explicit streaming requests.
- **QLever extensions:** `ql:has-predicate` maps to predicate patterns, `ql:contains-word` to
  [full-text search](search/README.md#full-text-search), `SERVICE spatialSearch:` to
  [GeoSPARQL](search/README.md#geosparql) and edge walks to
  [path search](search/README.md#path-search).
- **Pins and codecs:** Sparkles provides [incremental views](querying/incremental-views.md),
  snapshot pins and [query explain](querying/README.md#explaining-queries), without named
  result pins or live progress; front coding is default with optional FSST
  ([indexes](storage/README.md#indexes-and-vocabulary)).

### vs. Oxigraph

Sparkles reuses [Oxigraph](https://github.com/oxigraph/oxigraph) parsing crates over its own
columnar engine ([QLever and Oxigraph guide](compare/qlever-and-oxigraph.md)).

- **Runtimes:** both support Rust, Python and JavaScript; Sparkles builds a native Node.js
  addon, while Oxigraph also ships a browser WebAssembly package.
- **Durability and mixed load:** unsynced RocksDB commits run faster serially in Oxigraph
  0.5.11 while stalling concurrent readers; Sparkles syncs commits and keeps snapshot readers
  unblocked ([known tradeoffs](BENCHMARKS.md#known-tradeoffs)).
- **Small lookups:** `pyoxigraph` and Oxigraph JS win tiny single-call lookups, while Sparkles
  leads joins and aggregations ([bindings results](benchmarks/bindings/RESULTS.md)).
- **Storage transfer:** RocksDB checkpoints do not open in Sparkles; export N-Quads, load a
  fresh [store](storage/README.md#loading-data) and add a
  [spatial index](search/README.md#geosparql) if needed.

### vs. Fluree

[Fluree DB](https://github.com/fluree/db) 4.x is a permissioned cryptographic ledger (public
docs; benchmarks run 4.2.2; zero runtime dependency).

- **Signing and consensus:** Sparkles offers optional chained SHA-256 digests without
  cryptographic commit signatures or multi-writer consensus.
- **History and branches:** [version history](storage/versioning.md) adds branches, three-way
  merges, reverts and zero-revision previews; valid-time intervals use explicit claim records
  ([valid-time profile](ai/graphrag-and-ingestion.md#valid-time-profile)).
- **Policy and replication:** access grants live outside data commits and apply current rules
  on historical reads; replication is asynchronous single-dataset `main`-branch with manual
  promotion ([operations](operations/README.md)).
- **Queries and AI:** SPARQL 1.0 to 1.2, Graph Store, read-only GraphQL,
  [mapped tabular loads](storage/README.md#loading-data) (no live virtual SQL) and scoped
  [MCP, Ask and GraphRAG](ai/README.md).
- **Cold starts:** Sparkles wins immediately after readiness at 1.05M, while Fluree wins
  `count-all` after a 1 s pause ([known tradeoffs](BENCHMARKS.md#known-tradeoffs)).

### vs. Blazegraph, GraphDB and Stardog

No published benchmarks compare Sparkles against these three engines. See
[Blazegraph and GraphDB](compare/blazegraph-and-graphdb.md) and [Stardog](compare/stardog.md)
for full migration guides.

- **Blazegraph:** RDF and SPARQL 1.1 carry over; strip `hint:Query` hints and replace
  `bds:search` and GAS programs with [full-text](search/README.md#full-text-search) and
  [graph algorithms](search/README.md#graph-algorithms). High-availability write quorums have
  no equivalent.
- **Ontotext GraphDB:** SPARQL, RDFS/RL rules and SHACL move cleanly; multi-node clusters,
  Elasticsearch or Solr connectors, Ontop virtual SQL graphs and Kafka connectors have no
  drop-in match, while Sparkles embeds OWL 2 EL/DL classification, branches and
  Tantivy/HNSW/GeoSPARQL indexes in one Apache-2.0 binary.
- **Stardog:** SPARQL, OWL 2 profiles and SHACL/ICV constraints map directly; live virtual
  SQL graphs, the BI/SQL endpoint and clusters have no direct match, so relational data loads
  through [R2RML, RML or YARRRML mappings](USAGE.md#mappings-r2rml-rml-and-yarrrml).

### vs. Property graphs and Neo4j

No published benchmarks compare Sparkles against Neo4j. See
[Property graphs and Neo4j](compare/property-graphs.md) for mapping and Cypher translation.

- **Model:** global IRIs unify schemas without ID mapping, and RDF 1.2 triple terms attach
  properties to edges ([RDF graphs](learn/rdf-graphs.md#statements-about-statements)).
- **Queries and algorithms:** Sparkles does not run openCypher; traversals translate to SPARQL
  property paths, [path search](search/README.md#path-search) and
  [graph algorithms](guides/analyze.md).
- **Tradeoff:** Sparkles brings OWL 2 reasoning, SHACL/ShEx write guards and branches; Neo4j
  keeps native Cypher/GQL ergonomics, a wider standalone GDS library and multi-node clustering.

## Measurement scope

- **Peer-measured suites:** [Synthetic](benchmarks/synthetic/RESULTS.md#synthetic-suite-at-105m-triples),
  [WatDiv](benchmarks/watdiv/RESULTS.md), [SP²Bench](benchmarks/sp2bench/RESULTS.md),
  [DBpedia](benchmarks/dbpedia/RESULTS.md), [BSBM](benchmarks/bsbm/RESULTS.md),
  [full-text](benchmarks/full-text/RESULTS.md#full-text-search),
  [bindings](benchmarks/bindings/RESULTS.md#bindings) and
  [OWL 2 EL/DL/RL/QL](BENCHMARKS.md#reasoning-and-ontology-classification) compare named peers.
- **Internal studies:** [vector recall](benchmarks/vector/RESULTS.md#vector-search),
  [typeahead](benchmarks/entity-search/RESULTS.md#typeahead-latency),
  [paths](benchmarks/graph/RESULTS.md#path-search) and
  [GeoSPARQL](benchmarks/spatial/RESULTS.md#spatial-queries) measure Sparkles configurations
  and compliance without peer timings.
- **Gaps:** [measurement coverage](BENCHMARKS.md#measurement-coverage) lists unmeasured engines
  and scales.

## Divergences from Jena / QLever (decisions)

### General

- **Core and grammar:** Rust core ([language decision](AUDIT.md#3-language-decision-rust)) with
  a [patched grammar](../vendor/spargebra/PATCHED.md) for selected
  [ARQ extensions](API.md#arq-syntax-extensions).
- **Storage and codecs:** seven LZ4 permutations plus a write delta keep snapshots unblocked
  during compaction. Front coding is default; [FSST](specs/X11-index-compression-and-predicate-patterns.md#phase-2a-measurements)
  cut vocabulary size 29 to 32% (only 2.6 to 8.9% total) and zstd blocks missed their 25%
  target ([codec trials](specs/X11-index-compression-and-predicate-patterns.md#phase-3-column-codecs)).
- **Terms and blank nodes:** `"01"^^xsd:integer` and `"1"^^xsd:integer` compare equal yet stay
  distinct terms (only canonical forms inline). Stored labels use `_:b<hex>`, query labels use
  `_:q<hex>` and triple terms preserve blank-node identity.
- **Decimals:** computed decimals can serialize as `"4"^^xsd:decimal` where Jena prints
  `"4.0"^^xsd:decimal`.
- **Aggregates:** `agg:median` and `agg:mode` round-trip to keywords, `MODE` returns the first
  value on ties and `GROUP_CONCAT` returns a simple literal.
- **Dates:** accessors preserve signs, normalize `PT90M` and keep time zones on Gregorian casts.
- **Execution semantics:** plain patterns bind the graph column while `OPTIONAL` and `MINUS`
  may evaluate per graph. `REDUCED` may keep duplicates, rebinding with `AS` fails and
  ill-typed booleans error.
- **`DESCRIBE` and inference:** `DESCRIBE` includes reifiers by default (disable in config for
  Jena closure). Materialized facts live in `urn:x-sparkles:inferred`.
- **Text and dumps:** Snowball is default (`lang:en` matches `en-GB`), matching 1,576 of 1,590
  Fuseki queries with 14 stop-word-only HTTP 400s ([full-text](search/README.md#full-text-search)).
  Default `zstd-3` dumps run over 4× faster than `gzip-6`
  ([compression](benchmarks/memory/RESULTS.md#compression-105m-triples)).

### Server defaults

- **Network bind:** defaults to `127.0.0.1`; configure auth before external binds, as
  `--allow-open-network` grants admin access to reachable clients.
- **Host and CORS:** unauthenticated servers enforce Host checks, and browser CORS requires
  explicit `--cors-origin` entries.
- **Limits and timeouts:** queries cap responses at 1 GiB (`--max-result-mb`) and time out at
  60 s (max requested 1,800 s); Graph Store exports (`--max-export-mb`) and updates have no
  default limit.
- **Compaction:** [background compaction](storage/README.md#compaction-clones-and-integrity)
  pauses writes briefly at generation switch unless disabled with `--no-auto-compact`.

### GeoSPARQL

- **Geodesics and CRS:** WGS 84 geodesics are default (set `"distance": "haversine"` in
  `geo.json` for Jena spherical distance). Coordinate order follows the CRS (EPSG:4326 uses
  latitude then longitude, while the legacy EPSG:4326 URI maps to CRS84), and unknown CRS
  values stay planar outside the index.
- **Topology and rewrites:** empty geometries satisfy `sfDisjoint`, equal points satisfy
  `sfEquals` and curve crossing uses `0********`. Spatial indexing preserves asserted-triple
  semantics until `"queryRewrite": true` is set.
- **Accessors:** `geof:getSRID` returns `xsd:anyURI`, and `geof:dimension` returns the type
  dimension or `-1` for an empty collection.
- **Concavity and angles:** `concaveHull` scales `targetPercent / 25`, and `spatialF:angle`
  runs clockwise from the positive y-axis.
- **CRS grids and geometry typing:** `--geo-crs` and `--geo-grids` load extra CRS definitions
  or datum grids, and GeoSPARQL vocabulary inference derives geometry classes.

See [Architecture](ARCHITECTURE.md#storage-immutable-indexes-with-transactional-overlays),
[optimizations](internals/OPTIMIZATIONS.md) and [known gaps](CAPABILITIES.md#known-gaps) for
storage internals and remaining operational limits.
