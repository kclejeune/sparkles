---
description: Decide which clients, data and operational guarantees carry over from Jena and Fuseki, QLever, Fluree or Oxigraph to Sparkles.
---

# Sparkles compared

## Positioning overview

Sparkles combines SPARQL, versioned RDF and ontology tools in one Rust engine. It has a
single writer per dataset and is available as an experimental source build. The best fit
depends on the part of the current application that would be hardest to replace.

| If the application depends on… | What changes with Sparkles? |
|---|---|
| [Jena or Fuseki](#vs-apache-jena--fuseki) for Java extensions and SPARQL clients | Standard HTTP requests carry over. Java extensions need the JVM binding or a replacement. TDB2 files require conversion. |
| [QLever](#vs-qlever) for large analytical endpoints | Compare the application’s own queries, peak memory and update requirements. Check that both engines return the same answers before comparing times. |
| [Fluree](#vs-fluree) for signed ledger history | Sparkles supports branches and retained revisions. It does not sign commits or provide a quorum of writers. |
| [Oxigraph](#vs-oxigraph) for embedded applications | Sparkles offers native bindings and a server. Applications that run the store inside a browser still need a WebAssembly engine. |

The comparisons use documented interfaces, and the [reference setup](benchmarks/reference/README.md)
lists the versions measured. The [capability matrix](CAPABILITIES.md#capability-status) gives
current scope, and the [measured tradeoffs](BENCHMARKS.md#known-tradeoffs) list cases where
other engines are faster or smaller. [Divergences](#divergences-from-jena--qlever-decisions)
explains differences in results and server defaults.

## Feature comparison by engine

### vs. Apache Jena / Fuseki

#### Fuseki migration checklist

Test an existing client against a fresh dataset before changing its production URL.
The [Fuseki guide](USAGE.md#fuseki-and-jena-clients)
lists the Jena clients covered by integration tests.

| What carries over | What to configure or test | What needs a replacement |
|---|---|---|
| Standard SPARQL Query, Update and Graph Store requests | Set dataset URLs, authentication, CORS origins, timeouts and [response limits](#server-defaults). | Replace site-specific Java handlers. The native server cannot load Fuseki modules. |
| RDF data and graph names | Export TDB2 as N-Quads, load a fresh [store](storage/README.md#storage-and-indexes) and check default and named graph counts. | Keep the TDB2 files for rollback. Sparkles cannot open them as its own store. |
| Supported assembler and Shiro settings | Run `sparkles config import fuseki` and review the [conversion report](specs/G08-fuseki-configuration.md). | Translate manual settings and replace unsupported assemblers. `--fuseki-config` converts supported entries at startup. |
| Java applications using `DatasetGraph` | Build the [JVM binding](integrations/README.md#libraries-and-bindings) and inspect `dsg.stats()` for ARQ fallback. | The native HTTP server has no ARQ fallback. Port Java-only functions or keep them on the JVM. |

Under the default `AUTO` policy, the JVM binding runs a query that calls a `java:` function
in ARQ over the embedded dataset. Under `NEVER`, that query fails. `AUTO` can also send
small queries to ARQ. Check [Jena queries and updates](USAGE.md#jena-queries-and-updates)
before relying on native execution or transaction boundaries.

#### Jena and Fuseki feature coverage

Server measurements use Fuseki 5.1.0 with TDB2 6.2.0, and the
[embedded comparison](benchmarks/bindings/RESULTS.md#jvm) uses Jena 5.6.0. For
[durable writes](benchmarks/writes/RESULTS.md#writes-and-updates), TDB2 and Sparkles both
synchronize before they acknowledge a commit.

Jena's in-memory TIM store is faster than Sparkles for small lookups inside one JVM,
because each Sparkles call crosses the native boundary. A single-thread `Graph.contains`
takes 0.53 µs in TIM and 1.68 µs in Sparkles. TIM also leads on `knows-reach`,
`star-lookup`, `values-star` and `employee-docs`, and both TIM and TDB2 lead on
single-thread `ASK` and `SELECT ?o` point queries.

| Jena feature | Migration check |
|---|---|
| ARQ extensions | Test [syntax and functions](querying/README.md#jena-arq-extensions) separately. Sparkles supports selected property functions and aggregates. [Rust callbacks](specs/P03-query-extensions.md) apply per query. |
| Prepared query text | Replace Java substitution with typed parameters in [stored queries and updates](server/README.md#stored-queries) or the Rust query builder. Check private visibility and list parameters. |
| `SERVICE` | [Federation](querying/README.md#federated-queries) supports bound joins, bulk requests and caching. Sparkles does not learn endpoint limits. |
| Graph Store | Enable direct URL naming with `--gsp-direct-naming` if needed. The union graph stays read-only. Each HTTP request has its own transaction. |
| Administration | Verify the [dataset routes](API.md#datasets-admin) used by monitoring. A query-free GET on `/{ds}/sparql` returns a [service description](API.md#service-description) filtered by grants. |
| Shiro and graph permissions | Review [authentication and grants](server/README.md#access-control-and-security) for each caller, including branch and triple restrictions. Check actual query and write access. |
| RDF Patch | [Text and Thrift patches](storage/versioning.md#rdf-patch) support change feeds and `prev` checks. A multi-transaction patch applies as one transaction. Rotating logs require another tool. |
| Backups | Choose gzip for a consumer expecting Fuseki-style N-Quads dumps. [Incremental repositories](operations/README.md#backups) support optional encryption and separate restore procedures. |
| `jena-text` | Test [analyzers](search/README.md#full-text-search), language tags and stop words. BM25 indexes individual quads. A multi-field entity document needs a different mapping. |
| Apache SIS and GeoSPARQL | Check [coordinate order, distance and rewrite defaults](#geosparql). The supported coordinate systems and geometries differ. |
| Jena inference and `OntModel` | Choose [rule materialization or query rewriting](reasoning/README.md#reasoning) separately from [OWL classification](reasoning/owl-classification.md#owl-2-ontologies). The JVM binding includes an ontology model bridge. |
| SHACL and ShEx | Check [validation](reasoning/validation.md) against the [unsupported constraints](CAPABILITIES.md#compatibility-boundaries). SHACLC describes shapes only. Review [draft shapes](reasoning/validation.md#schema-discovery-and-drafted-shapes) before use. |
| RDF and result formats | Check the [format list](querying/formats-and-tooling.md#rdf-12-and-result-formats) for each operation. SPARQL Results Thrift and RDF graph serialization serve different purposes. |
| Command-line scripts | Compare [CLI commands](querying/formats-and-tooling.md#command-line), output and exit codes. The [formatter and linter](querying/formats-and-tooling.md#formatter-and-editor-support) also check embedded queries. |
| Fuseki UI | The [workbench](visualization/ui-tour.md) includes queries and uploads alongside graph exploration, version comparison and OWL, SKOS and shape editing. |

### vs. QLever

In the [full DBpedia run](benchmarks/dbpedia/RESULTS.md#dbpedia-at-124-billion-triples),
Sparkles stored 1,014,683,275 distinct triples from 1,237,418,025 N-Triples lines and QLever
counted 1,014,683,273. The two engines treat some numeric terms differently, so a migration
should compare the terms an application needs as well as row counts.

| Decision | What to test against QLever 0.5.48 |
|---|---|
| Serve a large read workload | Check cold reads and [memory](benchmarks/memory/RESULTS.md#server-memory-and-index-size). QLever used less peak resident memory under 16 readers on both synthetic datasets. |
| Accept updates | The reference QLever run kept updates in memory. Sparkles synchronizes persistent writes and compacts the [delta](specs/C13-automatic-compaction.md) online. |
| Run a large join | [Automatic execution](querying/README.md#planning-and-execution) streams queries, including those with initial bindings, when operators support streaming. Write transactions refuse explicit streaming and automatic requests. |
| Count predicates | [Predicate patterns](specs/X11-index-compression-and-predicate-patterns.md#outcome) support `ql:has-predicate` and distinct subjects. Triple counts need ordinary scans. |
| Port text and spatial queries | Translate `ql:contains-word` to [text search](search/README.md). Check predicate selection and highlighting. Spatial queries support `SERVICE spatialSearch:`. |
| Return the edges of a path | [Path search](search/README.md#path-search) accepts predicates or nested patterns and supports shortest, weighted and length-bounded paths. Check the path and direction requested. |
| Pin a result or watch progress | Sparkles [views](querying/incremental-views.md) maintain tables. Snapshot pins retain data. [Explain](querying/README.md#explaining-queries) reports completed or partial plans. Named result pins and live profiling remain unavailable. |
| Size the vocabulary | Sparkles defaults to front coding. [Optional FSST](storage/README.md#indexes-and-vocabulary) can shrink the vocabulary at a decoding cost. Numeric IRIs remain vocabulary entries. |

### vs. Fluree

[Fluree DB](https://github.com/fluree/db) 4.x is a versioned, permissioned ledger. This
comparison uses its public documentation, and the benchmarks use the 4.2.2 release binary.
Sparkles has no runtime dependency on Fluree.

In the [cold start study](benchmarks/synthetic/RESULTS.md#cold-against-fluree-at-105m) at
1.05M triples, the faster engine depends on when timing starts.

| Median `count-all` latency | Sparkles | Fluree |
|---|---:|---:|
| Immediately after readiness | 2.1 ms | 19.2 ms |
| After a one-second pause | 10.1 ms | 2.8 ms |

| Ledger requirement | Sparkles boundary |
|---|---|
| Verify who signed a commit | Sparkles supports optional chained SHA-256 digests and log checks. A digest cannot establish signer identity. Commits are unsigned. |
| Revisit a transaction or event | [Version history](storage/versioning.md) follows recording time and retention. [Validity intervals](ai/graphrag-and-ingestion.md#valid-time-profile) need explicit claim records. |
| Merge a branch | Compare retained commits, merge three ways, revert or cherry-pick. [History queries](API.md#history-queries) expose changes. Git export and ref import do not provide ledger rebase. |
| Reproduce policy | Sparkles stores [settings](operations/README.md#settings-and-notifications) outside data commits. Check the caller’s current grants when reading old data. Live files need host encryption. |
| Translate queries and writes | Use SPARQL, Graph Store or read-only GraphQL. JSON-LD queries and openCypher need translation. [Write previews](storage/versioning.md#commits) roll back without consuming a revision. |
| Combine sources | Use HTTP `SERVICE` for remote SPARQL. [Mapping imports](storage/README.md#loading-data) load tabular or relational data into the store. They do not expose live virtual SQL graphs. |
| Preserve annotations | Sparkles supports directional literals and triple terms in object position. The [SPARQL 1.2 suite](querying/README.md#standards-conformance) tests query language coverage. |
| Replicate data | [Operations](operations/README.md) covers asynchronous replication of a single dataset’s `main` branch and manual promotion. Sparkles supports neither clustering nor automatic failover. |
| Monitor a deployment | Check [metrics and traces](operations/README.md#observability) for the signals used by existing dashboards. Sparkles supports Prometheus and OpenTelemetry. |
| Port search and inference | Check [hybrid ranking](search/README.md#search), the rule profile and classification coverage independently. Query rewriting and materialized rules affect how an application reads inferred facts. |
| Connect an assistant | [MCP and Ask](ai/README.md) expose scoped tools and cited memory. Ingestion accepts text and office documents, with optional OCR for PDFs. Audio input is unsupported. |

### vs. Oxigraph

Sparkles uses RDF terms, parsers and serializers from
[Oxigraph](https://github.com/oxigraph/oxigraph), but has its own storage engine, planner
and executor. The shared crates do not imply matching write guarantees.

| Decision | What to test against Oxigraph 0.5.11 |
|---|---|
| Embed the database | Compare the native Rust and Python APIs and the JavaScript runtime. Sparkles builds a Node.js addon from source. Oxigraph also offers a browser WebAssembly package. |
| Move a persistent store | Export RDF from RocksDB and load it into [Sparkles storage](storage/README.md). A RocksDB checkpoint cannot serve as a Sparkles backup. |
| Compare spatial queries | Check [GeoSPARQL](search/README.md#geosparql) functions and coordinate order. Sparkles can build a spatial index per dataset. |
| Compare writes | The reference Oxigraph configuration wrote the RocksDB log without synchronizing it. Sparkles waits for a [durability fence](storage/README.md#transactions-and-durability), shared by default across concurrent commits. |

The reference Oxigraph configuration does not synchronize its RocksDB log, so these
[write results](benchmarks/writes/RESULTS.md#writes-and-updates) compare different durability
guarantees.

| Write workload | Sparkles | Oxigraph |
|---|---:|---:|
| [Serial commit](benchmarks/writes/RESULTS.md#durable-commit-latency), range of medians | 1.075 to 1.284 ms | 0.549 to 0.929 ms |
| Churn of 5,000 commits at 10.5M triples | 684 commits/s | 715 commits/s |
| Reads beside a writer with 16 unpaced readers, 1.05M triples | 2,101 to 2,198 reads/s | 12 to 16 reads/s |

The serial run predates write-through fences in Sparkles. The churn results tie within the
[10% reference band](benchmarks/reference/README.md#setup). With 16 readers, Oxigraph commits
faster while its read rate falls.

The [embedded comparison](benchmarks/bindings/RESULTS.md#python) shows where other
libraries lead.

| Embedded measurement | Sparkles | Leading library |
|---|---:|---:|
| Python peak memory, read process | 135 MiB | 97 MiB, `pyoxigraph` |
| Python `knows-reach` | 0.063 ms | 0.042 ms, `pyoxigraph` |
| Node.js `export-500k` | 586.8 ms | 406.8 ms, N3.js with Comunica |

Python `values-star` ties within the reference band at 0.131 ms against 0.120 ms. In
[Node.js](benchmarks/bindings/RESULTS.md#nodejs), `oxigraph` also leads the small lookups.

## What the measurements cover

The [workload index](benchmarks/README.md#workloads) links the methods and data. Each report
states its answer checks, host, build and workload.

| Evidence | What it establishes |
|---|---|
| Peer measurements | [SPARQL](benchmarks/synthetic/RESULTS.md#synthetic-suite-at-105m-triples), [full-text](benchmarks/full-text/RESULTS.md#full-text-search) and [bindings](benchmarks/bindings/RESULTS.md#bindings) compare named engines. The text study compares counts alone for two queries. |
| Reasoning and classification | [OWL 2 EL](benchmarks/owl-el.md), [OWL 2 DL](benchmarks/owl-dl.md) and [OWL 2 RL and QL](benchmarks/owl-rl-ql.md) compare named reasoners. Nemo uses less memory on smaller inputs, and ELK stays faster on large removals. |
| Measurements within Sparkles | [Vector recall](benchmarks/vector/RESULTS.md#vector-search) uses exact search as its reference. [Typeahead](benchmarks/entity-search/RESULTS.md#typeahead-latency) separates warm queries from [index construction](benchmarks/entity-search/RESULTS.md#index-build-and-memory). |
| Comparisons between configurations | [Paths](benchmarks/graph/RESULTS.md#path-search) compare query forms. [Spatial queries](benchmarks/spatial/RESULTS.md#spatial-queries) compare index settings. |
| Correctness checks | The [GeoSPARQL 1.0 benchmark](benchmarks/spatial/RESULTS.md#geosparql-compliance-benchmark) checks requirements by configuration. It gives no comparative latency for GeoSPARQL 1.1. |
| Missing comparisons | The [coverage summary](BENCHMARKS.md#measurement-coverage) identifies unmeasured work, including peer comparisons for evidence and durable jobs. |

For small Python calls, the [per-call study](benchmarks/bindings/RESULTS.md#per-call-costs)
measured `contains` at 3.1 µs in rdflib Memory and 4.0 µs through the Sparkles plugin.
`Graph.value` took 5.1 µs and 6.7 µs. These figures do not predict the time to read a
complete SPARQL answer.

## Divergences from Jena / QLever (decisions)

### General

| Decision | Consequence |
|---|---|
| Rust engine | The [language decision](AUDIT.md#3-language-decision-rust) records the parser choice. The [patched grammar](../vendor/spargebra/PATCHED.md) accepts selected [ARQ extensions](API.md#arq-syntax-extensions). |
| Sorted blocks and a write-ahead log | Seven index orders include graph-leading scans. Writes enter a separate delta, so readers can keep a snapshot while compaction rebuilds blocks. |
| Front coding and LZ4 | [FSST measurements](specs/X11-index-compression-and-predicate-patterns.md#phase-2a-measurements) show a 29–32% smaller vocabulary but only 2.6–8.9% less storage overall. Some reads cost more. |
| Alternative block codecs | [Compression trials](specs/X11-index-compression-and-predicate-patterns.md#phase-3-column-codecs) estimated 19% less total space at 10.5M and 12% less on DBpedia with zstd. Both missed the 25% target. |
| RDF term identity | `"01"^^xsd:integer` and `"1"^^xsd:integer` compare equal numerically but remain distinct terms. Only canonical lexical forms are eligible for numeric inlining. |
| Blank nodes and triple terms | Stored labels use `_:b<hex>` and query-created labels use `_:q<hex>` per result. Triple terms use vocabulary keys that preserve blank-node identity. |
| Decimal formatting | A computed decimal four can serialize as `"4"^^xsd:decimal` where a Jena client expects `"4.0"^^xsd:decimal`. Compare numeric values when spelling is immaterial. |
| Aggregate syntax and ties | `agg:median` and `agg:mode` round-trip to keywords. If every value occurs once, `MODE` returns the first value. `GROUP_CONCAT` returns a simple literal. |
| Dates and durations | Accessors preserve signs and normalize `PT90M` to one hour and thirty minutes. Gregorian casts preserve time zones, and `xsd:unsignedByte` is available. |
| Filter and graph scope | The planner places filters and handles equality. Plain patterns can bind the graph as a scan column. `OPTIONAL` and `MINUS` can require per-graph evaluation. |
| Projection and filtering | `REDUCED` may retain duplicates. Rebinding a variable already in scope with `AS` fails. Ill-typed numeric and boolean terms raise effective boolean value errors. |
| `DESCRIBE` | The default includes reifiers. Set `"reifiers": false` for Jena-style blank-node closure. Under `unionDefaultGraph`, descriptions also consult the default graph. |
| Inference | Materialized facts live in `urn:x-sparkles:inferred`. Check freshness or select query-time reasoning when answers must reflect recent edits. |
| Text analysis | Snowball is the default and Fuseki import maps a subset of language tags. With [matching analyzers](search/README.md#full-text-search), 1,576 of 1,590 queries agreed and the 14 stop-word-only queries returned `400`. |
| Language and visibility | `lang:en` also matches `en-GB`. Text changes flush on search or a timer, with results scoped to the query snapshot. |
| N-Quads dumps | [Backup medians](benchmarks/memory/RESULTS.md#compression-105m-triples) at 10.5M triples were 9.70 s and 81.5 MB for default zstd-3 against 45.11 s and 74.9 MB for gzip-6. |

### Server defaults

| Default | Deployment consequence |
|---|---|
| Loopback on `127.0.0.1` | Configure authentication before binding externally. Unauthenticated non-loopback binds require `--allow-open-network` because reachable clients have administrative access. |
| Host checks on unauthenticated servers | Cross-origin browser access requires an explicit `--cors-origin`. Review the public host names and allowed origins together. |
| A 1 GiB query response limit | `--max-result-mb` limits serialized query results. Graph Store GET has a separate `--max-export-mb` limit, unlimited by default. |
| [Background compaction](storage/README.md#compaction-clones-and-integrity) | Writes pause briefly during the final switch. `--no-auto-compact` leaves scheduling to the operator. |
| A 60-second query timeout | Updates have no default deadline. Clients can request timeouts up to 1,800 seconds by default. |

### GeoSPARQL

| Decision | Consequence |
|---|---|
| WGS 84 geodesics | For spherical distance calculations like Jena’s, select `"distance": "haversine"` in `geo.json`. |
| Coordinate order follows the CRS | EPSG:4326 uses latitude then longitude. The legacy `.../def/crs/EPSG/4326` maps to CRS84. Bounds use literal axes. |
| Unknown coordinate systems | Coordinates stay planar and outside the index. Metric operations and calls mixing incompatible systems fail. |
| Topological relations | Empty geometries satisfy `sfDisjoint`. Equal points satisfy `sfEquals`. RCC8 applies to regions, and curve crossing uses `0********`. |
| Optional spatial index and query rewrite | Enabling the index leaves asserted-triple semantics in place. Set `"queryRewrite": true` separately to enable spatial rewriting. |
| Accessor types | `geof:getSRID` returns `xsd:anyURI`. For empty geometries, `geof:dimension` uses the type dimension or `-1` for an empty collection. |
| Concavity and angle | `concaveHull` scales `targetPercent / 25`. `spatialF:angle` measures clockwise from the positive y-axis. |
| Additional coordinate systems | `--geo-crs` loads proj4 definitions. The geometry library accepts datum grids through `register_grid_dir`, and the server CLI loads them through `--geo-grids`. |
| Geometry types | `infer --vocab geosparql` uses WKT and GML keywords to derive types such as `sf:Polygon`. |

The [architecture](ARCHITECTURE.md#storage-immutable-indexes-with-transactional-overlays)
and [optimization reference](internals/OPTIMIZATIONS.md) explain the storage and
execution choices. The [known gaps](CAPABILITIES.md#known-gaps) list the remaining limits.
