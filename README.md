# Sparkles ✨

Sparkles is an RDF database and ontology workbench written in Rust. It combines
[Apache Jena and Fuseki](docs/COMPARISON.md#fuseki-migration-checklist) compatibility
with a compressed columnar index inspired by [QLever](https://github.com/ad-freiburg/qlever).
One binary provides a SPARQL server, CLI and optional web UI. The same engine
also runs inside [Rust, Python, Node.js and JVM applications](docs/integrations/README.md#libraries-and-bindings).

Sparkles brings ontology authors and application developers together around
the same versioned graph. Editing a class definition can alter a query result
even when the data stays the same. A team can test the edit on a branch,
inspect what the reasoner infers and run the application’s queries before
merging. A pinned snapshot keeps the earlier graph available for comparison.

[Get started](#getting-started) · [Browse the guides](https://sparkles.kclj.io/) · [Compare benchmarks](docs/BENCHMARKS.md)

> [!WARNING]
> **Sparkles is experimental.** There are no releases or published binding packages.
> The disk format, CLI, HTTP API and library APIs can change without a migration path.
> Use only data you can regenerate. Keep the originals, rebuild steps and a compatible build.
>
> Much of the code, tests, and documentation was written with AI models under the
> maintainer's direction and review. W3C conformance suites and differential tests guard
> behavior, but expect bugs. Issues and bug reports are welcome.

![A CONSTRUCT query's results drawn as a graph of people, who they know and where they work, with one person's neighborhood highlighted](docs/images/graph.png)

See the [Web UI highlights](#web-ui) below or browse every workflow in the
[Web UI tour](docs/visualization/README.md#web-ui-tour).

## Choose your starting path

Start with the [local quickstart](#getting-started) to run a first query.
The [learning paths](docs/LEARN.md) offer short exercises, and the guides
below cover individual parts of the system.

| Task | Guide |
|---|---|
| Edit an OWL ontology or SKOS vocabulary and review changes on a branch. | [Ontology workbench](docs/GETTING-STARTED.md#browse-and-curate-an-ontology) |
| Load RDF, run SPARQL queries and choose which inferences to include. | [Querying](docs/querying/README.md) and [reasoning](docs/reasoning/README.md) |
| Connect an agent to a dataset and trace a recalled fact to its source. | [AI and agents](docs/ai/README.md) |
| Combine graph traversal with text, vector or spatial search. | [Search and graph analysis](docs/search/README.md) |
| Compare versions, pin snapshots and manage changes across branches. | [Storage and history](docs/storage/README.md) |
| Embed Sparkles in an application or deploy a server. | [Libraries and integrations](docs/integrations/README.md) and [operations](docs/operations/README.md) |

## Architecture

The server, CLI and language bindings share a synchronous Rust core. It
plans and executes queries over seven compressed orderings of RDF quads.
Multi-version concurrency control lets readers query a consistent snapshot
while writers commit changes. The [architecture guide](docs/ARCHITECTURE.md)
describes the storage layout and query engine.

![Sparkles architecture: CLI, Fuseki HTTP and SPARQL, Web UI, MCP, and Python, JVM, and Node bindings call Sparkles Core for planning, reasoning, and search over the columnar MVCC store](docs/images/architecture-overview.svg)

## Philosophy

* **Use existing standards.** Applications can keep their SPARQL queries and
  Fuseki request formats. The [compatibility guide](docs/COMPARISON.md)
  describes where the implementations differ.
* **Measure performance on reproducible workloads.** The [benchmark reports](docs/BENCHMARKS.md)
  pair timings and memory use with answer checks and workload details.
* **Share one engine.** The same database runs inside an application or
  behind an HTTP endpoint. Each binding documents its own
  [transaction and result handling](docs/integrations/README.md).
* **Keep answers traceable.** A commit identifies the graph version behind
  a result. A [pinned snapshot](docs/storage/README.md#versioning-and-history)
  keeps that version readable across compaction.
* **Review model changes like code.** A review can compare both the axioms
  someone edited and the conclusions the reasoner drew from those edits.

## Highlights

* **Ontology editing.** The [workbench](docs/visualization/ontology-workbench.md#ontology-editor)
  shows asserted and inferred class hierarchies side by side. Inspect the
  axioms behind a classification and check which axioms the reasoner handled.
* **Queries and reasoning.** Sparkles supports streaming SPARQL execution
  with disk spill. The [reasoning guide](docs/reasoning/README.md) covers
  OWL 2 RL inference, QL query rewriting, EL and Horn-SHIQ classification
  and bounded DL classification.
* **Search and graph analysis.** Combine [BM25 text search and HNSW vector search](docs/search/README.md#search)
  with graph patterns, explore paths and communities or map GeoSPARQL results.
* **AI and GraphRAG.** [MCP tools](docs/ai/README.md#ai-and-agents) respect dataset
  grants. Agent memory records sources, and community reports summarize
  connected parts of a graph.
* **Versioning and validation.** Query earlier commits, compare branches
  and check proposed merges against [SHACL shapes or ShEx schemas](docs/reasoning/validation.md).
* **Embedding and deployment.** The [JVM binding](docs/integrations/README.md#libraries-and-bindings)
  exposes a Jena `DatasetGraph` and can fall back to Jena ARQ. Rust, Python
  and Node.js applications can also use the engine directly.

## Performance

How long does it take to rebuild a hierarchy, rerun a query or load the full
dataset? The [benchmark reports](docs/BENCHMARKS.md) measure these steps separately.
The results below come from [Forge](docs/benchmarks/reference/README.md), an Intel
Core i5-13500 with 16 GiB of RAM.

| Task | Observed result |
|---|---|
| [Classify the Gene Ontology](docs/benchmarks/el-classification/RESULTS.md#against-elk) | Median OWL 2 EL classification time was **77 ms** on eight threads, excluding parsing. ELK returned the same hierarchy. |
| [Run SPARQL over HTTP](docs/benchmarks/watdiv/RESULTS.md#watdiv) | After warm-up, the geometric mean was **4.63 ms** across 20 WatDiv templates on 10.97 million triples. All five engines agreed on all 88 query instances. |
| [Build an index from English DBpedia](docs/benchmarks/loading/RESULTS.md#bulk-loading) | One load of [1.24 billion input lines](docs/benchmarks/dbpedia/RESULTS.md#dbpedia-at-124-billion-triples) took **480 s** under a 14 GiB limit. Peak resident memory was **6,059 MiB**. |

The classification time covers the reasoner alone. A separate study measures
[reclassification after an edit](docs/benchmarks/el-classification/RESULTS.md#incremental-classification-against-elk).

Memory use is one of the [measured tradeoffs](docs/BENCHMARKS.md#known-tradeoffs).
With 16 readers on 10.5 million synthetic triples,
[peak server RSS](docs/benchmarks/memory/RESULTS.md#server-memory-and-index-size)
was 1,339 MiB for Sparkles and 939 MiB for QLever. The server shares its
[decoded-block cache](docs/USAGE.md#memory-and-caches) across datasets. Its default
budget is 1 GiB on sufficiently large hosts, or 256 MiB with the small profile.

## How Sparkles compares

Existing Fuseki clients can reuse standard SPARQL and Graph Store requests.
Export TDB2 data as RDF and load it into Sparkles. Check the
[Fuseki migration checklist](docs/COMPARISON.md#fuseki-migration-checklist)
for configuration changes and Java extensions the native server cannot load.

Sparkles passes the [listed W3C SPARQL suites](docs/querying/README.md#standards-conformance).
Review the [limits of SHACL, ShEx 2.2 and OGC GeoSPARQL 1.1](docs/CAPABILITIES.md#compatibility-boundaries)
and [compare engines](docs/COMPARISON.md) against the needs of the application.

## Web UI

The optional [web UI](docs/visualization/README.md#web-ui) runs at `/ui/`.
These six views show how to inspect data, edit queries and check the effects
of a change to the graph or its schema.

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

**Load one book and count its triples with SPARQL.** The source build needs
Git and the [pinned Rust toolchain](rust-toolchain.toml). Linux also needs
system CA certificates. To include the optional [web UI](#web-ui), follow the
[Node.js and pnpm steps](docs/GETTING-STARTED.md#build-from-source) before `cargo build`.

```sh
git clone https://github.com/kclejeune/sparkles
cd sparkles
cargo build --release -p sparkles-server
export PATH="$PWD/target/release:$PATH"
cd "$(mktemp -d)"
```

The last command opens a fresh directory. In the same terminal, load and query the book.

```sh
cat > books.ttl <<'EOF'
<https://example.org/book> <https://example.org/title> "A book" .
EOF
sparkles load --loc ./books books.ttl
sparkles query --loc ./books --results csv 'SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
```

The graph contains one triple. The query prints a CSV header and one row.

```csv
n
1
```

### Query the same graph over HTTP

In the first terminal, start the server from the directory containing `books.ttl`.
While it holds the store lock, use HTTP. Stop it with Ctrl+C before running
another local `--loc` command on the same store.

```sh
sparkles serve --data ./data --loc books=./books
```

In a second terminal, use `curl` to check that `books` is open. If the server
returns `503` while opening the dataset, wait and retry.

```sh
curl --retry 5 -fsS 'http://localhost:3030/$/ready'
```

Run the same count over HTTP.

```sh
curl -fsS localhost:3030/books/sparql -H 'Accept: text/csv' \
  --data-urlencode 'query=SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
```

The response again contains `n` and `1`. Follow
[steps 5 and 6 of the quickstart](docs/GETTING-STARTED.md#quickstart) to insert
a second title and repeat the query.

## Documentation

| Document | Contents |
|---|---|
| [Getting started and operations](docs/GETTING-STARTED.md) | Installation, compatibility checks, securing a server, and planning backups. |
| [Learn](docs/LEARN.md) | Exercises in querying, reasoning, validation and version history. |
| [Features](docs/FEATURES.md) | Feature overview and links to category guides. |
| [Capability matrix](docs/CAPABILITIES.md) | Delivery status, compatibility boundaries, and known gaps. |
| [Benchmarks](docs/benchmarks/README.md) | Methodology, published results, charts, raw run catalogs, and measured losses. |
| [Comparison](docs/COMPARISON.md) | Feature gaps and design tradeoffs against Jena, QLever, Fluree, and Oxigraph. |
| [Architecture](docs/ARCHITECTURE.md) | Crate boundaries, storage layout, execution engine, and design decisions. |
| [Usage](docs/USAGE.md) | Server operations, CLI tools, bindings, MCP, backups, Docker, and NixOS. |
| [HTTP API](docs/API.md) | Fuseki endpoints, Sparkles extensions, status codes, and formats. |
| [Development](docs/DEVELOPMENT.md) | Repository layout, builds, test suites, and mise tasks. |
| [Roadmap](docs/ROADMAP.md) | Project direction and links to the engineering roadmap. |
| [Design specs](docs/specs/README.md) | Design rationale, scope, and outcome of each major feature. |

Browse [the documentation index](docs/README.md) for every guide and reference. The same
public pages are published at <https://sparkles.kclj.io>, built from the files in `docs/`.

## Acknowledgments and dependencies

Sparkles uses [Oxigraph](https://github.com/oxigraph/oxigraph) libraries for RDF and
SPARQL, targets [Jena and Fuseki](https://jena.apache.org/) protocols and draws on
[QLever](https://github.com/ad-freiburg/qlever) for indexing. Public
[Fluree](https://github.com/fluree/db) documentation inspired its clean-room history
and branching design.

[ELK](https://github.com/liveontologies/elk-reasoner), Sequoia and [ROBOT](https://robot.obolibrary.org/)
inform ontology workflows. [HermiT](http://www.hermit-reasoner.com/) and
[Nemo](https://github.com/knowsys/nemo) serve as references.
[Tantivy](https://github.com/quickwit-oss/tantivy) powers text search and
[GeoRust](https://georust.org/) supports GeoSPARQL. See the [provenance index](docs/specs/PROVENANCE.md).

## Status and license

The [capability matrix](docs/CAPABILITIES.md#capability-status) describes the
current source tree. The [roadmap](docs/ROADMAP.md) lists remaining work.

Sparkles uses the [Apache License 2.0](LICENSE). Vendored `spargebra` retains its
MIT OR Apache-2.0 license. See the third-party licenses for
[Rust](THIRD_PARTY_LICENSES.md) and the [web UI](THIRD_PARTY_LICENSES-UI.md).
