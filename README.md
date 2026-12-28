# Sparkles ✨

Sparkles is a high-performance RDF database, OWL 2 reasoner, and ontology workbench
written in Rust and shipped as a single binary. It combines ontology authoring and
management with modern database performance, SHACL and ShEx validation, hybrid search,
and git-like graph versioning in one cohesive toolset.

[Get started](#getting-started) · [Documentation](https://sparkles.kclj.io/) · [Benchmarks](docs/BENCHMARKS.md) · [Web UI gallery](https://sparkles.kclj.io/features/ui-tour/)

> [!WARNING]
> **Sparkles is experimental.** There are no releases or published binding packages,
> and the disk format, CLI, HTTP API, and library APIs can change without a migration path.
> Use only regenerable data. Much of the code, tests, and documentation was written
> with AI models under the maintainer's direction and review; W3C conformance suites and
> differential tests guard behavior, but expect bugs.

![A CONSTRUCT query's results drawn as a graph of people, who they know and where they work, with one person's neighborhood highlighted](docs/images/graph.png)

## Starting paths

Pick a focused path to try one part of Sparkles, or follow the [quick start](docs/get-started/quick-start.md) and [Learn the Semantic Web](docs/learn/README.md) to connect queries, reasoning, proofs, and validation on one dataset.

| Reader | First task | Next step |
|---|---|---|
| Ontology curators | Tour the [ontology workbench](docs/features/ui-ontology-workbench.md) and [UI tour](docs/features/ui-tour.md) to edit OWL 2 classes, SKOS vocabularies, and SHACL shapes on branches. | Run [OWL 2 reasoning](docs/features/reasoning-and-rules.md) and gate merges with [SHACL and ShEx](docs/features/validation-and-guards.md). |
| Application developers | Follow the [quick start](docs/get-started/quick-start.md) or run the [local and HTTP quickstart](#getting-started) below, then check [installation options](docs/get-started/install.md). | Configure production servers in [Deploy](docs/deploy/README.md) or embed a library from [language libraries](docs/reference/libraries/README.md). |
| AI developers | Connect cited memory and scoped MCP tools in [MCP server and grounded Ask](docs/features/mcp-and-ask.md) and read the [agent memory use case](docs/learn/use-cases/agent-memory.md). | Review [document QA and GraphRAG](docs/learn/use-cases/document-qa-graphrag.md) and check memory grants before enabling writes. |

## Design principles

Sparkles pairs semantic web standards with modern database engineering across storage,
querying, reasoning, and authoring:

- **Shared core across CLI, server, and bindings:** storage, querying, reasoning,
  validation, search, and versioning run in one Jena-inspired Rust core, giving the CLI,
  [Fuseki-compatible HTTP server](docs/get-started/migration/fuseki-and-jena.md), MCP
  server, and [Apache Jena, rdflib, and RDF/JS libraries](docs/reference/libraries/README.md)
  identical semantics.
- **Performance as a foundation:** compressed columnar storage, streaming execution with
  disk spill, and native Rust classification keep queries, reasoning, diffs, and search
  fast enough to run live while authoring.
- **Data and schemas versioned together:** named branches, pinned commits, and graph
  diffs treat class axioms, validation shapes, and RDF data as one unit so teams inspect
  inferred effects and test application queries before merging.
- **First-class developer and curator tooling:** the formatter, linter,
  [language server](docs/features/editor-integration.md), and browser workbench ship in the same binary as
  the database, keeping ontology authors and application engineers on the same live graph.

## Highlights

- **Native OWL 2 reasoning and proofs:** classifies OWL 2 EL, Horn-SHIQ, and DL
  ontologies, materializes OWL 2 RL incrementally, rewrites OWL 2 QL queries, and
  explains derived facts with step-by-step proofs and entailment diffs
  ([reasoning guide](docs/features/reasoning-and-rules.md)).
- **Validation and standards conformance:** checks writes and proposed merges against
  [SHACL shapes and ShEx schemas](docs/features/validation-and-guards.md) and passes the
  [listed W3C SPARQL 1.0–1.2 and SHACL suites](docs/CAPABILITIES.md#standards-conformance).
- **Hybrid search and graph analysis:** combines
  [BM25 full-text search and HNSW vector similarity](docs/features/search-and-spatial.md) with
  SPARQL graph patterns, retrieval explanations, path and community algorithms, and OGC
  GeoSPARQL.
- **Grounded AI and GraphRAG:** [MCP tools](docs/features/mcp-and-ask.md#mcp-server) honor dataset
  grants and record cited provenance in agent memory. The workbench traces Ask answers
  and GraphRAG community reports to their sources and commits, and marks stale answers
  and reports.
- **Interactive browser workbench:** [the web UI](docs/features/ui-tour.md) combines a
  synchronized visual Pattern pane (covering optional, union, named-graph, and negation
  patterns), query plan overlays, ontology and SKOS editors, SHACL forms, and a
  [release board](docs/features/ui-datasets-and-admin.md) for merge impact previews.
- **Embedded and client bindings:** runs in-process from Rust, Python (sync,
  `sparkles.aio`, and `rdflib`), Node.js (`RDF/JS` and Comunica), and the JVM
  (`DatasetGraph` with ARQ fallback), or over standard SPARQL and Graph Store endpoints
  ([libraries overview](docs/reference/libraries/README.md)).

## Architecture

The server, CLI, and language bindings share one synchronous Rust core over seven
compressed quad orderings with MVCC snapshots so readers stay isolated while writers
commit. Read the [system architecture](docs/reference/architecture/overview.md) and
[storage engine](docs/reference/architecture/storage-engine.md) references for crate
layering, storage layout, and execution internals.

![Sparkles architecture: CLI, Fuseki HTTP and SPARQL, Web UI, MCP, and Python, JVM, and Node bindings call Sparkles Core for planning, reasoning, and search over the columnar MVCC store](docs/images/architecture-overview.svg)

## Performance

The results below come from [Forge](docs/benchmarks/reference/README.md) (Intel Core
i5-13500, 16 GiB RAM). The [benchmark reports](docs/BENCHMARKS.md) label runs on other
hosts.

| Workload | Sparkles | Peer comparison (geomean or wall speedup) |
|---|---|---|
| [SPARQL over HTTP (WatDiv)](docs/benchmarks/watdiv/RESULTS.md#watdiv) | **4.63 ms** warm geomean (20 templates, 10.97M triples) | **1.5×** faster than Fluree, **2.9×** vs Jena Fuseki, **3.5×** vs Oxigraph, **3.9×** vs QLever (all 5 agreed on all 88 instances). |
| [Bulk load (DBpedia & 10M–24M)](docs/benchmarks/loading/RESULTS.md#bulk-loading) | **480 s** on [1.24B lines](docs/benchmarks/dbpedia/RESULTS.md#dbpedia-at-124-billion-triples) (6,059 MiB RSS) | **3.5×** faster than QLever and **6.1×** vs Fluree on DBpedia (nearly half the RAM); **8–12×** faster than Jena `tdb2.tdbloader` on 10M–24M suites. |
| [OWL 2 EL (GO, ChEBI, `ore_ont_868`)](docs/benchmarks/owl-el.md#biomedical-and-large-ore-ontologies) | **77 ms** GO, **393 ms** ChEBI, **599 ms** `ore_ont_868` (8T, post-parse) | **6.6–9.2×** faster than ELK and **10.6–20.4×** vs Konclude across the three ontologies, using a fraction of the peak RSS. |
| [OWL 2 DL (ORE 2015, 591 ontologies)](docs/benchmarks/owl-dl.md#ore-2015-dl-corpus-on-forge) | **591/591** under 120 s at 4T (**590/591** at 1T) | **2.79×** geomean (**4.91×** total wall, 552/580 wins) vs Konclude at 4T on 580 common strict completions; **25.73×** geomean (458/458 wins) vs HermiT (30 s limit) at 1T on 458 common strict completions. |
| [OWL 2 RL materialization](docs/benchmarks/owl-rl-ql.md#owl-2-rl-materialization-against-nemo-0101) | **0.83 s** OWL2Bench(1), **1.68 s** LUBM(10), **21.08 s** LUBM(100) (20T) | **14.5–23.6×** faster than single-threaded Nemo total wall (**9.7×** vs Nemo reasoning on LUBM(100), 27% less RAM) with identical closures. |
| [OWL 2 QL query rewriting](docs/benchmarks/owl-rl-ql.md#owl-2-ql-query-answering-against-ontop-550) | **1.25 s** LUBM (14/14), **1.67 s** NPD (26/31 exact) | **25.6×** geomean faster than Ontop on LUBM, **71.4×** on NPD exact matches, and **20.2–39.2×** on OWL2Bench-1/-5. |

Memory and cache sizing are [measured tradeoffs](docs/BENCHMARKS.md#known-tradeoffs);
review [engine comparisons](docs/COMPARISON.md) and
[limits and tradeoffs](docs/reference/limits.md) before
migrating an existing Fuseki deployment.

## Web UI

The optional [web workbench](docs/features/ui-tour.md) runs at `/ui/` for visual query
authoring, graph diffs, ontology classification, SHACL-guided editing, Ask citation
drilldowns, and merge release boards:

| ![Commit diff graph showing added triples in green and removed triples as dashed red ghosts](docs/images/diff-graph.png) | ![Query editor beside the synchronized visual Pattern pane and seven result rows](docs/images/pattern.png) |
|---|---|
| Inspect a commit's added and removed triples as a graph diff. | Edit SPARQL graph patterns visually beside the query text. |
| ![Explore overview showing seven GraphRAG communities sized by members beside community reports](docs/images/explore-communities.png) | ![Resource explorer plotting a freight network as predicate-colored arcs across a world map](docs/images/map-arcs.png) |
| Explore GraphRAG communities sized by members beside their reports. | Plot geographic entities and relations as arcs on a world map. |
| ![SHACL-generated resource editing form reporting inline and server validation errors](docs/images/forms.png) | ![Ontology editor comparing asserted and OWL 2 EL inferred class hierarchies side by side](docs/images/ontology-inferred.png) |
| Edit resources with SHACL-generated forms checked inline and on the server. | Compare asserted and EL-inferred OWL class hierarchies side by side. |

Explore the curated gallery in the
[interactive Web UI tour](https://sparkles.kclj.io/features/ui-tour/) or read
[Datasets, branches, and admin](docs/features/ui-datasets-and-admin.md).

## Getting started

Building from source requires Git, the [pinned Rust toolchain](rust-toolchain.toml), and
system CA certificates on Linux. To bundle the optional [web UI](#web-ui), follow the
Node.js and pnpm steps in [source build](docs/get-started/install.md#source-build) before
building; [installation](docs/get-started/install.md) also covers Docker, Kubernetes,
Nix, and language bindings.

```sh
git clone https://github.com/kclejeune/sparkles
cd sparkles
cargo build --release -p sparkles-server
export PATH="$PWD/target/release:$PATH"
cd "$(mktemp -d)"
```

### Local store

Load a triple into a persistent local store, verify the count, insert a second triple,
and confirm that the count rises from `1` to `2`:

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

### HTTP query

Start the server against the same store (stop it with Ctrl+C before running another
local command on `./books`):

```sh
sparkles serve --data ./data --loc books=./books
```

In a second terminal, wait for dataset readiness and run the same count query over HTTP:

```sh
curl --retry 5 -fsS 'http://localhost:3030/$/ready/books'
curl -fsS http://localhost:3030/books/sparql -H 'Accept: text/csv' \
  --data-urlencode 'query=SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
```

If a build fails, verify that the Rust toolchain matches
[rust-toolchain.toml](rust-toolchain.toml) and system CA certificates are installed. Stop
any server holding `sparkles.lock` before running a local command on the same directory,
and pass a different `--port` if port `3030` is busy.

Continue with the [quick start](docs/get-started/quick-start.md) to preview a graph change
before committing, or browse [applied use cases](docs/learn/use-cases/README.md).

## Documentation

| Section | Contents |
|---|---|
| [Get started](docs/get-started/README.md) | Product overview, [why Sparkles](docs/get-started/why-sparkles.md), [installation](docs/get-started/install.md), [quick start](docs/get-started/quick-start.md), and [migration guides](docs/get-started/migration/README.md). |
| [Features](docs/features/README.md) | Web workbench, storage, branches, SPARQL, search, reasoning, validation, AI, CLI, and LSP. |
| [Deployment and configuration](docs/deploy/README.md) | Deployment options, configuration, access control, backups, replication, monitoring, and upgrades. |
| [Reference](docs/reference/README.md) | [CLI](docs/reference/cli.md), [HTTP API](docs/reference/http-api.md), [configuration](docs/reference/configuration.md), [libraries](docs/reference/libraries/README.md), [architecture](docs/reference/architecture/overview.md), [standards](docs/CAPABILITIES.md), and [limits](docs/reference/limits.md). |
| [Benchmarks](docs/BENCHMARKS.md) | Headline numbers, [engine comparison](docs/COMPARISON.md), per-workload suites, and [running benchmarks](docs/BENCHMARKING.md). |
| [Learn](docs/learn/README.md) | Six-chapter Semantic Web book covering RDF 1.2, SPARQL, OWL, proofs, SHACL, ShEx, and [use cases](docs/learn/use-cases/README.md). |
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
[GeoRust](https://georust.org/) supports GeoSPARQL. See the
[provenance index](docs/specs/PROVENANCE.md).

Sparkles is licensed under the [Apache License 2.0](LICENSE). Vendored `spargebra`
retains its MIT OR Apache-2.0 license. See third-party licenses for
[Rust](THIRD_PARTY_LICENSES.md) and the [web UI](THIRD_PARTY_LICENSES-UI.md).
