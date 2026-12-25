# Sparkles ✨

Sparkles is a high-performance RDF database, OWL 2 reasoner, and ontology workbench
written in Rust and shipped as a single binary. It combines traditional ontology
authoring and management with modern database performance and git-like graph versioning
in one cohesive toolset.

[Get started](#getting-started) · [Documentation](https://sparkles.kclj.io/) · [Benchmarks](docs/BENCHMARKS.md) · [Web UI gallery](https://sparkles.kclj.io/visualization/ui-tour/)

> [!WARNING]
> **Sparkles is experimental.** There are no releases or published binding packages,
> and the disk format, CLI, HTTP API, and library APIs can change without a migration path.
> Use only regenerable data. Much of the code, tests, and documentation was written
> with AI models under the maintainer's direction and review; W3C conformance suites and
> differential tests guard behavior, but expect bugs.

![A CONSTRUCT query's results drawn as a graph of people, who they know and where they work, with one person's neighborhood highlighted](docs/images/graph.png)

## Start with a task

Choose a short exercise to try one part of Sparkles, or follow the [museum tutorial](docs/examples/museum/README.md) to connect queries, reasoning, validation, and provenance in one dataset.

| Reader | First task | Next step |
|---|---|---|
| Ontology curators | Follow the [museum ontology and validation tutorial](docs/examples/museum/ontology-and-validation.md) to trace attributions, preview `owl:sameAs` on a branch, and check SHACL baselines. | Explore the [ontology workbench](docs/visualization/ontology-workbench.md) and review branches in `/ui/`. |
| Application developers | [Create, update, and query a dataset over HTTP](docs/GETTING-STARTED.md#first-dataset-over-http-and-the-web-ui) or run the [local and HTTP quickstart](#getting-started) below. | Follow the [museum tutorial](docs/examples/museum/README.md) and pin a snapshot to compare original and corrected answers. |
| AI developers | Follow the [museum memory and evidence tutorial](docs/examples/museum/memory-and-evidence.md) without a model to review, recall, correct, and withdraw cited claims. | Connect an [MCP client](docs/ai/README.md#ai-and-agents) and check memory grants before enabling writes. |

## Design principles

Sparkles is built to feel cohesive end to end, pairing semantic web standards with
modern database engineering. Four core design principles guide the engine and tooling:

* **Shared core across CLI, server, and bindings.** Semantic web stacks often split
  across separate stores, external reasoners, and divergent client libraries, causing
  subtle drift between local scripts, embedded apps, and production services. Running
  storage, querying, reasoning, validation, search, and versioning in one Jena-inspired
  Rust core gives the CLI, [Fuseki-compatible HTTP server](docs/COMPARISON.md#fuseki-migration-checklist),
  MCP server, and [Apache Jena, rdflib, and RDF/JS bindings](docs/integrations/README.md#libraries-and-bindings)
  identical semantics.
* **Performance as a foundation.** Slow queries, multi-minute ontology classifications,
  and heavy memory footprints force interactive work into batch jobs. Compressed
  columnar storage, streaming execution with disk spill, and native Rust classification
  keep reasoning, diffs, and search fast enough to run live while authoring.
* **Data and schemas versioned together.** In an RDF graph, editing a class axiom or
  validation shape can change query answers even when the data stays the same. Naming
  branches, pinning commits, and diffing graphs treat schema and data changes as one
  unit so teams can inspect inferred effects and test application queries before merging.
* **First-class developer and curator tooling.** Ontology authors and application
  engineers rarely share one workflow, leaving schemas disconnected from the services
  that query them. Shipping the formatter, linter, language server, and browser workbench
  in the same binary as the database keeps both roles working against the same live graph.

## Highlights

* **Native OWL 2 reasoning.** Classifies OWL 2 EL, Horn-SHIQ, and DL ontologies,
  materializes OWL 2 RL incrementally, and rewrites OWL 2 QL queries without an
  external JVM reasoner ([reasoning guide](docs/reasoning/README.md)).
* **Validation and standards conformance.** Checks commits and proposed merges against
  [SHACL shapes and ShEx schemas](docs/reasoning/validation.md) and passes the
  [listed W3C SPARQL 1.0–1.2 suites](docs/querying/README.md#standards-conformance).
* **Hybrid search and graph analysis.** Combines [BM25 full-text search and HNSW vector similarity](docs/search/README.md#search)
  with SPARQL graph patterns, path and community algorithms, and OGC GeoSPARQL.
* **AI and GraphRAG.** [MCP tools](docs/ai/README.md#ai-and-agents) honor dataset
  grants, record cited provenance in agent memory, and summarize connected subgraphs
  through community reports.
* **Embedded and client bindings.** Runs in-process from Rust, Python (sync, `sparkles.aio`,
  and `rdflib`), Node.js (`RDF/JS` and Comunica), and the JVM (`DatasetGraph` with ARQ
  fallback), or over standard SPARQL and Graph Store endpoints ([integrations](docs/integrations/README.md#libraries-and-bindings)).

## Architecture

The server, CLI, and language bindings share one synchronous Rust core over seven
compressed quad orderings with MVCC snapshots so readers stay isolated while writers
commit. See the [architecture guide](docs/ARCHITECTURE.md) for the storage layout and
execution engine.

![Sparkles architecture: CLI, Fuseki HTTP and SPARQL, Web UI, MCP, and Python, JVM, and Node bindings call Sparkles Core for planning, reasoning, and search over the columnar MVCC store](docs/images/architecture-overview.svg)

## Performance

All published [benchmark reports](docs/BENCHMARKS.md) run on [Forge](docs/benchmarks/reference/README.md)
(Intel Core i5-13500, 16 GiB RAM):

| Workload | Sparkles | Peer comparison (geomean or wall speedup) |
|---|---|---|
| [SPARQL over HTTP (WatDiv)](docs/benchmarks/watdiv/RESULTS.md#watdiv) | **4.63 ms** warm geomean (20 templates, 10.97M triples) | **1.5×** faster than Fluree, **2.9×** vs Jena Fuseki, **3.5×** vs Oxigraph, **3.9×** vs QLever (all 5 agreed on all 88 instances). |
| [Bulk load (DBpedia & 10M–24M)](docs/benchmarks/loading/RESULTS.md#bulk-loading) | **480 s** on [1.24B lines](docs/benchmarks/dbpedia/RESULTS.md#dbpedia-at-124-billion-triples) (6,059 MiB RSS) | **3.5×** faster than QLever and **6.1×** vs Fluree on DBpedia (nearly half the RAM); **8–12×** faster than Jena `tdb2.tdbloader` on 10M–24M suites. |
| [OWL 2 EL (GO, ChEBI, `ore_ont_868`)](docs/benchmarks/owl-el.md#biomedical-and-large-ore-ontologies) | **77 ms** GO, **393 ms** ChEBI, **599 ms** `ore_ont_868` (8T) | **6.6–9.2×** faster than ELK and **10.6–20.4×** vs Konclude across the three ontologies, using a fraction of the peak RSS. |
| [OWL 2 DL (ORE 2015, 591 ontologies)](docs/benchmarks/owl-dl.md#ore-2015-dl-corpus-on-forge) | **591/591** under 120 s at 4T (**590/591** at 1T) | **2.79×** geomean (**4.91×** total wall, 552/580 wins) vs Konclude at 4T on 580 common strict completions; **25.73×** geomean (458/458 wins) vs HermiT at 1T on 458 common strict completions. |
| [OWL 2 RL materialization](docs/benchmarks/owl-rl-ql.md#owl-2-rl-materialization-against-nemo-0101) | **1.68 s** LUBM(10), **21.08 s** LUBM(100) (20T) | **14.5–23.6×** faster than Nemo total wall (**9.7×** vs Nemo reasoning on LUBM(100), 27% less RAM) with identical closures. |
| [OWL 2 QL query rewriting](docs/benchmarks/owl-rl-ql.md#owl-2-ql-query-answering-against-ontop-550) | **1.25 s** LUBM (14/14), **1.67 s** NPD (26/31 exact) | **25.6×** geomean faster than Ontop on LUBM, **71.4×** on NPD exact matches, and **20.2–39.2×** on OWL2Bench-1/-5. |

Memory and cache sizing are [measured tradeoffs](docs/BENCHMARKS.md#known-tradeoffs);
review [engine comparisons](docs/COMPARISON.md) and [compatibility boundaries](docs/CAPABILITIES.md#compatibility-boundaries)
before migrating an existing Fuseki deployment.

## Web UI

The optional [web UI](docs/visualization/ui-tour.md) runs at `/ui/` for visual query
authoring, graph diffs, ontology classification, and SHACL-guided editing:

| ![The diff graph of one commit, drawing a new employee, a new job title and a move to Los Angeles in green and the removed job title, home city and acquaintance as dashed red ghosts](docs/images/diff-graph.png) | ![The query editor with the Pattern pane beside it, drawing the query's variables as nodes joined by its triple patterns, an optional part in a dashed hull, a filter as a chip under its variable and a BIND as a locked block, with the projection checkboxes, the count of matches and seven result rows](docs/images/pattern.png) |
|---|---|
| Inspect a commit's added and removed triples directly as a graph diff. | Inspect and edit SPARQL graph patterns visually beside the query text. |
| ![The Explore overview drawing seven GraphRAG communities of a freight network as circles sized by their members and coloured by report status, with the head office selected and its report, findings, sub-communities and members beside the picture](docs/images/explore-communities.png) | ![The resource explorer showing a freight company's graph as a world map, with arcs from its head office in Dubai to its offices, partners and employees on six continents, coloured by predicate](docs/images/map-arcs.png) |
| Explore GraphRAG communities sized by members alongside their reports. | Plot geographic entities and predicate relations as arcs on a world map. |
| ![The resource explorer with a person's graph and an editing form generated from SHACL shapes in the side panel, showing an email that fails the shape's pattern under its field and a server check that reports an employer which is not a company](docs/images/forms.png) | ![The ontology editor with the asserted and inferred class trees side by side, the EL classifier placing Professor under Teacher, which is defined as a Person who teaches some Course](docs/images/ontology-inferred.png) |
| Edit resources with SHACL-generated forms checked in the browser and on the server. | Compare asserted and EL-inferred OWL class hierarchies side by side. |

Browse all 77 screenshots in the [interactive Web UI gallery](https://sparkles.kclj.io/visualization/ui-tour/).

## Getting started

Building from source requires Git, the [pinned Rust toolchain](rust-toolchain.toml),
and system CA certificates on Linux. The optional [web UI](#web-ui) needs Node.js and pnpm,
and the [source build guide](docs/get-started/install.md#source-build) shows when to build it.

```sh
git clone https://github.com/kclejeune/sparkles
cd sparkles
cargo build --release -p sparkles-server
export PATH="$PWD/target/release:$PATH"
cd "$(mktemp -d)"
```

Load a triple, verify the count, insert a second triple, and confirm the post-update count locally:

```sh
cat > books.ttl <<'EOF'
<https://example.org/book> <https://example.org/title> "A book" .
EOF
sparkles load --create --loc ./books books.ttl
sparkles query --loc ./books --results csv 'SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
sparkles update --loc ./books \
  'INSERT DATA { <https://example.org/book> <https://example.org/author> "M. Vale" }'
sparkles query --loc ./books --results csv 'SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
```

The first query prints `1` and the post-update query prints `2`.

### HTTP query

Start the server against the same store (stop it with Ctrl+C before running another
local `--loc` command):

```sh
sparkles serve --data ./data --loc books=./books
```

In a second terminal, wait for server and dataset readiness, then run the same query over HTTP:

```sh
curl --retry 5 -fsS 'http://localhost:3030/$/ready/books'
curl -fsS localhost:3030/books/sparql -H 'Accept: text/csv' \
  --data-urlencode 'query=SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
```

If `cargo build` fails, confirm `rustc --version` matches [rust-toolchain.toml](rust-toolchain.toml) and that system CA certificates are installed. If a local `--loc` command reports a lock, stop the server holding `sparkles.lock` or query it over HTTP. If port `3030` is busy, pass `--port 3031` to `sparkles serve`.

Continue with [creating and querying a dataset over HTTP](docs/GETTING-STARTED.md#first-dataset-over-http-and-the-web-ui) or the [museum tutorial](docs/examples/museum/README.md).

## Documentation

| Document | Contents |
|---|---|
| [Getting started](docs/GETTING-STARTED.md) | Installation, Docker/Nix deployment, compatibility checks, security, and backups. |
| [Museum tutorial](docs/examples/museum/README.md) | End-to-end walkthrough covering queries, reasoning, validation, and version history. |
| [Features](docs/FEATURES.md) | Feature overview and links to category guides. |
| [Capability matrix](docs/CAPABILITIES.md) | Delivery status, compatibility boundaries, and known gaps. |
| [Benchmarks](docs/benchmarks/README.md) | Methodology, published results, charts, raw run catalogs, and measured tradeoffs. |
| [Comparison](docs/COMPARISON.md) | Feature gaps and design tradeoffs against Jena, QLever, Fluree, and Oxigraph. |
| [Architecture](docs/ARCHITECTURE.md) | Crate boundaries, storage layout, execution engine, and design decisions. |
| [Usage](docs/USAGE.md) | Server operations, CLI tools, bindings, MCP, backups, Docker, and NixOS. |
| [HTTP API](docs/API.md) | Fuseki endpoints, Sparkles extensions, status codes, and formats. |
| [Development & roadmap](docs/DEVELOPMENT.md) | Repository layout, builds, test suites, [roadmap](docs/ROADMAP.md), and [design specs](docs/specs/README.md). |

Browse [the full documentation index](docs/README.md) or read the published site at <https://sparkles.kclj.io>.

## Acknowledgments and license

Sparkles uses [Oxigraph](https://github.com/oxigraph/oxigraph) libraries for RDF and
SPARQL, targets [Jena and Fuseki](https://jena.apache.org/) protocols, and draws on
[QLever](https://github.com/ad-freiburg/qlever) for indexing. Public
[Fluree](https://github.com/fluree/db) documentation inspired its clean-room history
and branching design. [ELK](https://github.com/liveontologies/elk-reasoner), Sequoia,
[ROBOT](https://robot.obolibrary.org/), [HermiT](http://www.hermit-reasoner.com/), and
[Nemo](https://github.com/knowsys/nemo) inform ontology workflows and benchmarks;
[Tantivy](https://github.com/quickwit-oss/tantivy) powers text search and
[GeoRust](https://georust.org/) supports GeoSPARQL. See the [provenance index](docs/specs/PROVENANCE.md).

Sparkles is licensed under the [Apache License 2.0](LICENSE). Vendored `spargebra`
retains its MIT OR Apache-2.0 license. See third-party licenses for
[Rust](THIRD_PARTY_LICENSES.md) and the [web UI](THIRD_PARTY_LICENSES-UI.md).
