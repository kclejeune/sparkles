# Sparkles ✨

Sparkles is a graph database and ontology workbench written in Rust. An ontologist can
change a class definition on a branch and check the consequences before merging.
Database developers query the same RDF graph with SPARQL. AI applications can recall
a fact with its source and cite the version that supplied it.

Sparkles aims to lead graph databases across the [benchmark suite](docs/BENCHMARKS.md),
from bulk loading and query latency to reasoning, durable writes and memory use.
Each report gives the workload, answer checks and [tradeoffs](docs/BENCHMARKS.md#known-tradeoffs).

> [!WARNING]
> Sparkles is experimental and has no releases. The on-disk format, HTTP API, CLI, and
> library APIs can change in any commit without a migration path, so do not use it for data
> you cannot regenerate. Keep the originals, the steps to rebuild them and a compatible build.
>
> Much of the code, tests, and documentation was written with AI models under the
> maintainer's direction and review. W3C conformance suites and differential tests guard
> behavior, but expect bugs. Issues and bug reports are welcome.

![A CONSTRUCT query's results drawn as a graph of people, who they know and where they work, with one person's neighborhood highlighted](docs/images/graph.png)

See the [Web UI highlights](#web-ui) below or browse every workflow in the
[Web UI tour](docs/visualization/README.md#web-ui-tour).

## Choose your starting path

* [Classify an ontology and review a change](docs/GETTING-STARTED.md#browse-and-curate-an-ontology).
* [Build the server, load a graph and query it](docs/GETTING-STARTED.md#install-and-try-sparkles).
* [Store and recall a fact with its source](docs/ai/README.md#agent-memory).

The [documentation site](https://sparkles.kclj.io/) covers deployment, standards and the
[feature guides](docs/FEATURES.md).

## Architecture

Every interface calls the same synchronous Rust core, which plans and executes queries over seven compressed quad permutations and a durable MVCC commit layer. See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for crate boundaries, storage internals, and design decisions.

![Sparkles architecture: CLI, Fuseki HTTP and SPARQL, Web UI, MCP, and Python, JVM, and Node bindings call Sparkles Core for planning, reasoning, and search over the columnar MVCC store](docs/images/architecture-overview.svg)

## Philosophy

A change to an ontology can affect application queries and the evidence an agent
retrieves. Keeping the data, schema and history together lets a team inspect those
effects before publishing a change and revisit a retained version afterwards.

The server, CLI and bindings share native storage and execution. Each binding has its
own [transaction and result handling](docs/integrations/README.md). The JVM binding
can fall back to Jena ARQ for queries outside native execution.

## Highlights

* **Ontology and vocabulary workbench.** Browser-native OWL 2 and SKOS editors at `/ui/`
  pair with live DL Query backed by the native OWL 2 EL, Horn-SHIQ, and bounded DL
  classifier, isolated branch editing, axiom and entailment diffs, Why and Why-not
  explanations, SHACL 1.2 and ShEx 2.2 merge guards, ROBOT-compatible pipelines, and
  schema-driven forms. See the
  [ontology curation walkthrough](docs/GETTING-STARTED.md#browse-and-curate-an-ontology)
  and [Web UI guide](docs/visualization/README.md#web-ui).
* **Grounded AI agents and GraphRAG.** A grant-checked MCP server (`explore`, `memory`,
  and `admin` profiles) pairs with cited agent memory with provenance and time travel,
  Leiden GraphRAG community reports, schema-checked plain-language `ask`, document
  ingestion, hybrid BM25 and HNSW vector search with embeddings on write, scratch-branch
  handoffs, `sparql_update` approval queues, and SHACL write guards. See
  [AI and agents](docs/ai/README.md#ai-and-agents).
* **SPARQL and reasoning.** Sparkles passes the listed
  [W3C SPARQL suites](docs/querying/README.md#standards-conformance). SHACL, ShEx 2.2
  and OGC GeoSPARQL 1.1 have [documented limits](docs/CAPABILITIES.md#compatibility-boundaries).
  [OWL 2 reasoning](docs/reasoning/README.md) includes RL rule inference, QL query
  rewriting, EL and Horn-SHIQ classification and bounded DL classification.
* **Graph analytics, hybrid search, and spatial.** Shortest, k-shortest, and weighted path
  search, PageRank, Leiden communities, node similarity, and FastRP embeddings execute
  alongside Tantivy BM25 full-text search (29 Lucene-compatible analyzers and CJK
  dictionary segmenters), quantized HNSW vector indexes (`sq8`, `f16`, `bq`, `pq`),
  reciprocal rank fusion (`spk:hybridSearch`), OGC GeoSPARQL 1.1 spatial indexes with map
  views, and read-only GraphQL. See the [search guide](docs/search/README.md#search).
* **Versioned graphs.** A committed change creates a version. Pin a snapshot to
  keep it readable across compaction. Branches share immutable base files and support
  conflict-checked merges. Sparkles can encrypt backups and temporary spill files.
  Live indexes, vocabulary and write-ahead logs need encryption from the host.
  See [storage and history](docs/storage/README.md#versioning-and-history).
* **Embedded everywhere and single-binary operations.** The same synchronous Rust core
  embeds directly in Rust, Python, JVM (Jena `DatasetGraph`), and Node.js applications
  alongside native Rust and TypeScript HTTP clients, or deploys as a single binary through
  Docker, NixOS, and Kubernetes (Helm) with Prometheus metrics, OpenTelemetry tracing, and
  incremental S3 or filesystem backups. See
  [libraries and bindings](docs/integrations/README.md#libraries-and-bindings) and the
  [operations guide](docs/operations/README.md).

See [docs/FEATURES.md](docs/FEATURES.md) for the feature overview and
[docs/CAPABILITIES.md](docs/CAPABILITIES.md) for the complete capability matrix and
[known gaps](docs/CAPABILITIES.md#known-gaps), including compatibility differences from Jena.

## Performance

Reference comparisons run on an Intel Core i5-13500 with 16 GiB of RAM, with each engine
running alone, result caches disabled, and answer checks qualifying the reported numbers.

| Workload | Sparkles | Reference engines | Report |
|---|---:|---|---|
| Bulk load, 10.5M synthetic triples | **3.67 s** | QLever 9.35 s, Fluree 10.20 s, Oxigraph 18.22 s, TDB2 45.70 s | [Loading](docs/benchmarks/loading/RESULTS.md) |
| Synthetic queries, 10.5M triples (28 queries) | **Lowest mean on 27 of 28** | Median 3.8× faster than QLever; ties Fluree within 10% on `count-all` | [Synthetic](docs/benchmarks/synthetic/RESULTS.md) |
| Throughput, 16 clients (`star-join`, 10.5M) | **239 queries/s** | QLever 90, Fluree 22, Fuseki 12, Oxigraph 1.7 | [Synthetic](docs/benchmarks/synthetic/RESULTS.md) |
| WatDiv v0.6, 10.97M triples (20 templates) | **4.63 ms geomean** | Fluree 6.97 ms, Fuseki 13.6 ms, Oxigraph 16.2 ms, QLever 17.9 ms | [WatDiv](docs/benchmarks/watdiv/RESULTS.md) |
| English DBpedia load, 1.24B input triples | **480 s** (6,059 MiB peak RSS) | QLever 1,674 s (11,401 MiB), Fluree 2,919 s (12,366 MiB) | [DBpedia](docs/benchmarks/dbpedia/RESULTS.md) |
| OWL 2 EL & DL classification | **77 ms** GO EL (8T); **9.48 ms** 44-file Horn DL geomean (4T) | ELK 579 ms on GO; Konclude 116.6 ms & HermiT 390.6 ms on 44-file Horn DL | [EL & DL classification](docs/benchmarks/el-classification/RESULTS.md) |

* **Large-scale queries and reasoning.** On 1.24B-triple English DBpedia, Sparkles beats
  QLever on 29 qualified warm queries and 29 of 31 cold queries. On OWL 2 EL
  classification with eight threads, Sparkles classifies GO in 77 ms and ChEBI lite in
  393 ms against ELK 0.6.0's 579 ms and 2,591 ms
  ([EL classification](docs/benchmarks/el-classification/RESULTS.md#against-elk)). On
  matched-host Intel `atlas` runs across the 44 ORE 2015 DL Horn-with-individuals
  ontologies completed by HermiT 1.4.5.519, the geometric mean classification latency is
  9.48 ms for Sparkles on four threads against 116.6 ms for Konclude on four threads and
  390.6 ms for HermiT on one thread, which is 12.3× faster than Konclude and 41.2× faster
  than HermiT. The [47-file comparison](docs/benchmarks/el-classification/RESULTS.md#the-horn-rules-with-individuals-against-konclude)
  measured 11.5× and 12.0× against Konclude at one and four threads respectively.
  The [separate parity study](docs/benchmarks/el-classification/RESULTS.md#ore-2015-dl-held-out-and-final-set-item-603-phase-8)
  at `d8c62b212` obtained complete results on 249 of 384 inputs. Konclude agreed on all 249 and
  HermiT agreed on the 236 it completed.
* **Comparison limits.** In the 10.5M synthetic suite, Fluree uses a different TSV
  encoding and exceeds the 12 GiB memory limit on `optional-chain`. The
  [synthetic report](docs/benchmarks/synthetic/RESULTS.md) records the qualification rules
  and raw samples.
* **Memory tradeoffs.** Sparkles trades memory for speed with a configurable decoded-block
  cache shared across server datasets and memory-mapped index files. On sufficiently
  large hosts the default cache budget is 1 GiB, or 256 MiB with the small profile. The
  [memory report](docs/benchmarks/memory/RESULTS.md) breaks down cache, execution, and
  index costs.
* **Measured losses.** Other engines lead on unsynchronized serial writes, writes under
  mixed load, peak RSS under 16 readers, selected cold queries, and small FFI lookups in
  the JVM, Python, and Node.js bindings. See
  [known tradeoffs](docs/BENCHMARKS.md#known-tradeoffs) and the
  [benchmark summary](docs/BENCHMARKS.md).

## How Sparkles compares

Existing Fuseki clients can reuse standard SPARQL and Graph Store requests. Migrating
a TDB2 store requires an RDF export and import. Check the
[migration checklist](docs/COMPARISON.md#fuseki-migration-checklist) for server settings
and Java extensions. The [engine comparison](docs/COMPARISON.md) covers Jena,
QLever, Fluree and Oxigraph.

## Web UI

The server embeds a SvelteKit web UI at `/ui/`. The six views below highlight commit diff
graphs, visual query editing, GraphRAG communities, GeoSPARQL maps, shape-driven forms, and
OWL classification.

| ![The diff graph of one commit, drawing a new employee, a new job title and a move to Los Angeles in green and the removed job title, home city and acquaintance as dashed red ghosts](docs/images/diff-graph.png) | ![The query editor with the Pattern pane beside it, drawing the query's variables as nodes joined by its triple patterns, an optional part in a dashed hull, a filter as a chip under its variable and a BIND as a locked block, with the projection checkboxes, the count of matches and seven result rows](docs/images/pattern.png) |
|---|---|
| Inspect a commit's added and removed triples directly as a graph diff. | Inspect and edit SPARQL graph patterns visually beside the query text. |
| ![The Explore overview drawing seven GraphRAG communities of a freight network as circles sized by their members and coloured by report status, with the head office selected and its report, findings, sub-communities and members beside the picture](docs/images/explore-communities.png) | ![The resource explorer showing a freight company's graph as a world map, with arcs from its head office in Dubai to its offices, partners and employees on six continents, coloured by predicate](docs/images/map-arcs.png) |
| Explore GraphRAG communities sized by members alongside their reports. | Plot geographic entities and predicate relations as arcs on a world map. |
| ![The resource explorer with a person's graph and an editing form generated from SHACL shapes in the side panel, showing an email that fails the shape's pattern under its field and a server check that reports an employer which is not a company](docs/images/forms.png) | ![The ontology editor with the asserted and inferred class trees side by side, the EL classifier placing Professor under Teacher, which is defined as a Person who teaches some Course](docs/images/ontology-inferred.png) |
| Edit resources with SHACL-generated forms checked in the browser and on the server. | Compare asserted and EL-inferred OWL class hierarchies side by side. |

See the full [Web UI tour](docs/visualization/README.md#web-ui-tour) for the time slider,
branch merges, cited plain-language answers, agent memory, facets, embedding projections,
the ontology browser, and the thesaurus and SHACL shape editors.

## Getting started

Install the Rust toolchain listed in `rust-toolchain.toml`. Linux servers also need system
CA certificates. To include the embedded web UI, build it first with Node.js and pnpm.

```sh
pnpm -C ui install && pnpm -C ui build  # optional web UI
cargo build --release -p sparkles-server
export PATH="$PWD/target/release:$PATH"
```

The build produces `target/release/sparkles`. Create a small dataset and run a local
query before starting the server.

```sh
cat > books.ttl <<'EOF'
<https://example.org/book> <https://example.org/title> "A book" .
EOF
sparkles load --loc ./books books.ttl
sparkles query --loc ./books --results csv 'SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
```

The query prints the CSV header `n` and one row with `1`. Start the server in one
terminal.

```sh
sparkles serve --data ./data --loc books=./books
```

In another terminal, wait for `books` to open in the `/$/ready` report and query the server over HTTP. The response prints the CSV header `n`
and a row with `1`.

```sh
curl -fsS localhost:3030/books/sparql -H 'Accept: text/csv' \
  --data-urlencode 'query=SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
```

Datasets open asynchronously after the server binds its socket, so retry if a dataset is
still opening. While running, the server holds the database lock; query it over HTTP or
stop it before running local `--loc` commands. When built, the web UI is served at
<http://localhost:3030/ui/>. Run `sparkles help COMMAND` for subcommand options.

Nix and Docker provide alternative ways to run the server.

```sh
nix run github:kclejeune/sparkles -- serve --data ./data
docker compose up --build -d
```

Read [getting started and operations](docs/GETTING-STARTED.md) for deployment, security,
and backup guidance, and [libraries and clients](docs/README.md#libraries-and-clients) for
the Rust, Python, JVM, and Node.js bindings. Binding packages are built from source and
are not published to package registries.

## Documentation

| Document | Contents |
|---|---|
| [Getting started and operations](docs/GETTING-STARTED.md) | Installation, compatibility checks, securing a server, and planning backups. |
| [Features](docs/FEATURES.md) | Feature overview and links to category guides. |
| [Capability matrix](docs/CAPABILITIES.md) | Delivery status, compatibility boundaries, and known gaps. |
| [Benchmarks](docs/benchmarks/README.md) | Methodology, published results, charts, raw run catalogs, and measured losses. |
| [Comparison](docs/COMPARISON.md) | Feature gaps and design tradeoffs against Jena, QLever, Fluree, and Oxigraph. |
| [Architecture](docs/ARCHITECTURE.md) | Crate boundaries, storage layout, execution engine, and design decisions. |
| [Usage](docs/USAGE.md) | Server operations, CLI tools, bindings, MCP, backups, Docker, and NixOS. |
| [HTTP API](docs/API.md) | Fuseki endpoints, Sparkles extensions, status codes, and formats. |
| [Development](docs/DEVELOPMENT.md) | Repository layout, builds, test suites, and mise tasks. |
| [Roadmap](docs/ROADMAP.md) | Planned work in priority order with design spec links. |
| [Design specs](docs/specs/README.md) | Design rationale, scope, and outcome of each major feature. |

Browse [the documentation index](docs/README.md) for every guide and reference. The same
public pages are published at <https://sparkles.kclj.io>, built from the files in `docs/`.

## Acknowledgments and dependencies

Sparkles builds directly on open-source projects and published database and reasoning
research:

* **[Oxigraph](https://github.com/oxigraph/oxigraph) ecosystem.** `oxrdf`, `oxttl`,
  `oxrdfio`, `oxjsonld`, `oxiri`, `oxsdatatypes`, `oxilangtag`, `sparesults`, and vendored
  `spargebra` provide the RDF 1.2 term model, parsers, serializers, datatypes, and SPARQL
  algebra.
* **[Apache Jena](https://jena.apache.org/) and Fuseki.** Defines the SPARQL, Graph
  Store, and `/$/` administration protocols, ARQ extensions, `jena-text` conventions, and
  the `DatasetGraph` and `jena-ontapi` interfaces targeted by the JVM binding.
* **[QLever](https://github.com/ad-freiburg/qlever).** Inspired Sparkles' sorted
  compressed quad permutations, 64-bit inline term encoding, predicate-pattern
  optimization, and columnar execution model.
* **Reasoning and ontology research.** Consequence-based and ordered-resolution OWL
  classification draws on [ELK](https://github.com/liveontologies/elk-reasoner),
  Sequoia, and [ROBOT](https://robot.obolibrary.org/) conventions, with
  [HermiT](http://www.hermit-reasoner.com/) and [Nemo](https://github.com/knowsys/nemo)
  serving as differential and benchmark references.
* **[Fluree](https://github.com/fluree/db).** Public documentation inspired Sparkles'
  clean-room commit history, branching, and versioned graph workflows.
* **Core Rust and UI crates.** [Tantivy](https://github.com/quickwit-oss/tantivy) powers
  BM25 full-text search, [GeoRust](https://georust.org/) (`geo`, `geo-index`,
  `geographiclib-rs`, `proj4rs`) powers GeoSPARQL, `object_store` backs incremental S3 and
  filesystem backups, `tokio`, `axum`, and `rayon` drive server and parallel execution,
  `lsp-server` from rust-analyzer powers the language server, and SvelteKit powers the
  embedded web UI.

See [docs/specs/PROVENANCE.md](docs/specs/PROVENANCE.md) for per-feature design provenance
and [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md) for full dependency licenses.

## Status and license

Sparkles has no release. The [capability matrix](docs/CAPABILITIES.md#capability-status)
records the current status and remaining scope of each capability, and the
[roadmap](docs/ROADMAP.md) tracks the remaining correctness, performance, recovery, and
packaging work.

* Sparkles passes the [listed SPARQL suites](docs/querying/README.md#standards-conformance).
* Reasoning, incremental views, GeoSPARQL, GraphRAG, language bindings, and the web UI
  are available, with further phases planned.
* Evidence and valid-time vocabularies, shapes, query resources, authenticated evidence
  proposals, reference resolution, review decisions with accepted projections, reversible
  identity maps, and durable jobs with atomic quad publication, signed webhook outboxes,
  recurring schedules, and restore recovery are available.
* Maintained analysis, additional maintenance job kinds and binding surfaces, temporal
  runtime helpers, and additional model integrations remain planned.

Sparkles is licensed under the [Apache License 2.0](LICENSE). The vendored `spargebra`
crate retains its MIT OR Apache-2.0 license. Third-party crate and npm package licenses
bundled in the binary are listed in [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)
and [THIRD_PARTY_LICENSES-UI.md](THIRD_PARTY_LICENSES-UI.md).
