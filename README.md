# Sparkles ✨

Sparkles is a graph database and ontology workbench written in Rust. It brings
the people who define a model and the people who build applications around it
to the same RDF graph.

**Who engraved *Salt Marsh*?** A museum links two names for the same artist.
Suddenly her catalog includes a print made four years after she died.
The names match. The engraving credit is wrong.

[Work through the collection](docs/examples/museum/README.md) to see how a
curator tests the link on a branch, a developer checks which works appear in
a SPARQL query, and an AI assistant cites the source behind each answer.

Sparkles aims for state-of-the-art reasoning and query performance so that
even on a large graph, the consequences of one edit can guide the next.

> [!WARNING]
> **Sparkles is experimental.** There are no releases or published binding packages.
> The disk format, CLI, HTTP API and library APIs can change without a migration path.
> Use only data you can regenerate. Keep the originals, rebuild steps and a compatible build.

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

## Choose your starting path

| Task | What to check |
|---|---|
| [Curate an ontology](docs/GETTING-STARTED.md#browse-and-curate-an-ontology) | Follow `Professor` through `Staff` to `Person`. Review a label change on a branch before merging it in the web UI. |
| [Query the books dataset over HTTP](#query-the-same-graph-over-http) | Check that the server returns `1`. Add a second title and repeat the query to get `2`. |
| [Store a fact for an AI assistant](docs/ai/README.md#agent-memory) | Recall the title locally and find the quote, source graph `urn:catalog` and commit. This needs no model or API key. |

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

## Highlights

* [Pin a snapshot](docs/storage/README.md#versioning-and-history) to keep a committed version readable across compaction.
* [Choose a reasoner](docs/reasoning/README.md) for OWL 2 RL inference, QL query rewriting, EL or Horn-SHIQ classification, or bounded DL classification.
* [Combine text and vector search](docs/search/README.md#search) or [connect an AI agent](docs/ai/README.md#ai-and-agents) to a dataset with scoped grants.

### Web UI

**Does every professor count as a teacher?** In the example below, the ontology
defines a teacher as a person who teaches a course. The asserted tree lists
`Professor` under `Employee`. The classifier also places it under `Teacher`.

![The asserted tree places Professor under Employee. The inferred tree also places Professor under Teacher.](docs/images/ontology-inferred.png)

With the [web UI](docs/visualization/README.md#web-ui) built, open
<http://localhost:3030/ui/> and select an ontology dataset. In the
[ontology editor](docs/visualization/ontology-workbench.md#ontology-editor),
check which axioms the classifier handled before relying on a result.
The [Web UI tour](docs/visualization/README.md#web-ui-tour) covers the other views.

### Philosophy

A curator should be able to explain why a professor appears in the catalog.
A developer should be able to reproduce yesterday's answer. Pinning a snapshot
before editing preserves the data and definitions needed to check both versions.

### Architecture

The server, CLI and [embedded libraries](docs/integrations/README.md#libraries-and-bindings)
share a [Rust storage and query engine](docs/ARCHITECTURE.md).
The [architecture diagram](docs/images/architecture-overview.svg) shows where
each interface calls the engine. Check [transaction and result handling](docs/integrations/README.md)
when choosing a [library or client](docs/README.md#libraries-and-clients).
The JVM binding can fall back to Jena ARQ.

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

The classification time covers the reasoner alone. Separate studies measure
[reclassification after an edit](docs/benchmarks/el-classification/RESULTS.md#incremental-classification-against-elk-item-793)
and [opening the editor](docs/benchmarks/web-ui-scale/RESULTS.md#opening-the-editor).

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

## Documentation

The [documentation index](docs/README.md) links to [tutorials](docs/README.md#learning),
[how-to guides](docs/README.md#how-to-guides), [explanations](docs/README.md#explanation)
and [reference material](docs/README.md#reference).
Check the [feature overview](docs/FEATURES.md) and [known gaps](docs/CAPABILITIES.md#known-gaps).
The [published guides](https://sparkles.kclj.io/) cover
[installation and deployment](docs/GETTING-STARTED.md#install-and-try-sparkles),
[operations](docs/operations/README.md) and the [HTTP API](docs/API.md).
Contributors use the [development setup](docs/DEVELOPMENT.md) for builds and tests.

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

AI models wrote much of the code, tests and documentation under the maintainer's
direction and review.
Bug reports are welcome.

Sparkles uses the [Apache License 2.0](LICENSE). Vendored `spargebra` retains its
MIT OR Apache-2.0 license. See the third-party licenses for
[Rust](THIRD_PARTY_LICENSES.md) and the [web UI](THIRD_PARTY_LICENSES-UI.md).
