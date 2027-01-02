# Sparkles ✨

Sparkles is an RDF database, OWL 2 reasoner, and ontology workbench written in Rust and
shipped as a single binary. It combines columnar quad storage, SHACL and ShEx validation,
hybrid search, Git-like graph versioning, and ontology authoring in one engine.

[Get started](#getting-started) · [Documentation](https://sparkles.kclj.io/) · [Benchmarks](docs/BENCHMARKS.md) · [Web UI gallery](https://sparkles.kclj.io/features/ui-tour/)

> [!NOTE]
> **Sparkles is new and under active development.** Much of the code, tests, and
> documentation was written with AI assistance under the maintainer's direction and
> review; W3C conformance suites and differential tests guard behavior, but expect bugs.
> The on-disk format is still subject to change, but it is versioned along with the HTTP,
> CLI, and language-binding interfaces and follows semantic versioning compatibility rules.
> Readers verify format versions and refuse unknown versions cleanly; take a backup or
> snapshot before upgrading across minor `0.x` versions.

![A CONSTRUCT query's results drawn as a graph of people, who they know and where they work, with one person's neighborhood highlighted](docs/images/graph.png)

## Starting paths

Start with the path that matches the task, or follow the [quick start](docs/get-started/quick-start.md) and [Learn the Semantic Web](docs/learn/README.md) to combine queries, reasoning, proofs, and validation on one dataset.

| Reader | First task | Next step |
|---|---|---|
| Ontology curators | Open the [ontology workbench](docs/features/ui-ontology-workbench.md) and [UI tour](docs/features/ui-tour.md) to edit OWL 2 classes, SKOS vocabularies, and SHACL shapes on branches. | Run [OWL 2 reasoning](docs/features/reasoning-and-rules.md) and gate merges with [SHACL and ShEx](docs/features/validation-and-guards.md). |
| Application developers | Follow the [quick start](docs/get-started/quick-start.md) or run the [local and HTTP quickstart](#getting-started) below, then check [installation options](docs/get-started/install.md). | Configure production servers in [Deploy](docs/deploy/README.md) or embed a library from [language libraries](docs/reference/libraries/README.md). |
| AI developers | Connect cited memory and scoped MCP tools in [MCP server and grounded Ask](docs/features/mcp-and-ask.md) and read the [agent memory use case](docs/learn/use-cases/agent-memory.md). | Review [document QA and GraphRAG](docs/learn/use-cases/document-qa-graphrag.md) and check memory grants before enabling writes. |

## Design principles

Sparkles implements W3C Semantic Web standards on a single Rust engine:

- **Shared core across CLI, server, and bindings:** storage, queries, reasoning,
  validation, search, and versioning share one Rust core. The CLI,
  [Fuseki-compatible HTTP server](docs/get-started/migration/fuseki-and-jena.md), MCP
  server, and [Jena, rdflib, and RDF/JS libraries](docs/reference/libraries/README.md)
  call the same engine. The JVM binding uses configurable ARQ fallback (`AUTO`,
  `NEVER`, or `ALWAYS`) for Java-only functions.
- **Columnar storage and streaming execution:** compressed quad indexes, streaming
  execution with disk spill, and native Rust classification keep queries, reasoning,
  diffs, and search fast enough for interactive editing.
- **Data and schemas versioned together:** named branches, pinned commits, and graph
  diffs version ontologies, validation shapes, and RDF data as one unit. Teams inspect
  inferred effects and test queries before merging.
- **Bundled developer and curator tools:** the formatter, linter,
  [language server](docs/features/editor-integration.md), and browser workbench ship in
  the same binary as the database, keeping ontology authors and application engineers on
  the same live graph.

## Capabilities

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
  synchronized visual Pattern pane, query plan overlays, ontology and SKOS editors, SHACL
  forms, and a [release board](docs/features/ui-datasets-and-admin.md) for merge impact
  previews.
- **Embedded and client bindings:** runs in-process from Rust, Python (`sparkles.aio` and
  `rdflib`), Node.js (`RDF/JS` and Comunica), and the JVM (`DatasetGraph` with
  configurable ARQ fallback), or over standard SPARQL and Graph Store endpoints
  ([libraries overview](docs/reference/libraries/README.md)).

## Architecture

The server, CLI, and language bindings share one synchronous Rust core over seven
compressed quad orderings with MVCC snapshots so readers stay isolated while writers
commit. Read the [system architecture](docs/reference/architecture/overview.md) and
[storage engine](docs/reference/architecture/storage-engine.md) references for crate
layering, storage layout, and execution internals.

![Sparkles architecture: CLI, Fuseki HTTP and SPARQL, Web UI, MCP, and Python, JVM, and Node bindings call Sparkles Core for planning, reasoning, and search over the columnar MVCC store](docs/images/architecture-overview.svg)

## Performance

The results below come from [the reference Intel Core i5-13500 host](docs/benchmarks/reference/README.md)
(16 GiB RAM, NVMe SSD). The [benchmark reports](docs/BENCHMARKS.md) label runs on other
hosts.

| Workload | Sparkles | Peer comparison (geomean or wall speedup) |
|---|---|---|
| [SPARQL over HTTP (WatDiv)](docs/benchmarks/watdiv/RESULTS.md#watdiv) | **4.46 ms** warm geomean (20 templates, 10.97M triples) | **1.6×** faster than Fluree, **3.0×** vs Jena Fuseki, **3.6×** vs Oxigraph, **4.0×** vs QLever (all 5 agreed on all 88 instances). |
| [Bulk load (DBpedia & 10M–24M)](docs/benchmarks/loading/RESULTS.md#bulk-loading) | **439 s** on [1.24B lines](docs/benchmarks/dbpedia/RESULTS.md#dbpedia-at-124-billion-triples) (5,723 MiB RSS) | **3.8×** faster than QLever and **6.6×** faster than Fluree on DBpedia with about half the RAM. **9.9–15.2×** faster than Jena `tdb2.tdbloader` on 10M–24M suites. |
| [OWL 2 EL (GO, ChEBI lite, `ore_ont_868`)](docs/benchmarks/owl-el.md#biomedical-and-large-ore-ontologies) | **77 ms** GO, **393 ms** ChEBI lite, **599 ms** `ore_ont_868` (8T, post-parse) | **6.6–9.2×** faster than ELK and **10.6–20.4×** faster than Konclude across the three ontologies, using a fraction of the peak RSS. |
| [OWL 2 DL (ORE 2015, 591 ontologies)](docs/benchmarks/owl-dl.md#ore-2015-dl-corpus-on-forge) | **591/591** under 120 s at 4T (**590/591** at 1T) | **2.79×** geomean (**4.91×** wall, 552/580 wins) vs Konclude at 4T on 580 common strict completions. **25.73×** geomean (458/458 wins) vs HermiT at 1T on 458 common strict completions (30 s cap). |
| [OWL 2 RL materialization](docs/benchmarks/owl-rl-ql.md#owl-2-rl-materialization-against-nemo-0101) | **0.92 s** OWL2Bench(1), **1.84 s** LUBM(10), **21.08 s** LUBM(100) (20T) | **14.5–21.3×** faster than single-threaded Nemo total wall (**9.7×** vs Nemo reasoning on LUBM(100), 27% less RAM) with identical closures. |
| [OWL 2 QL query rewriting](docs/benchmarks/owl-rl-ql.md#owl-2-ql-query-answering-against-ontop-550) | **0.90 s** LUBM (14/14), **1.72 s** NPD (26/31 exact) | **33.44×** geomean faster than Ontop on LUBM, **69.91×** on NPD exact matches, and **20.46–39.21×** on OWL2Bench(1) and (5) (excluding `q20`). |

Memory and cache sizing are [measured tradeoffs](docs/BENCHMARKS.md#known-tradeoffs).
Review [engine comparisons](docs/COMPARISON.md) and
[limits and tradeoffs](docs/reference/limits.md) before migrating an existing Fuseki
deployment.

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

See the full screenshot gallery in the
[Web UI tour](https://sparkles.kclj.io/features/ui-tour/) or read
[Datasets, branches, and admin](docs/features/ui-datasets-and-admin.md).

## Getting started

Homebrew installs the server and CLI on Apple Silicon macOS and Linux.

```sh
brew install kclejeune/tap/sparkles
```

The optional Homebrew service listens on port `3030`. Skip this step for the walkthrough
below, which starts its own server.

```sh
brew services start sparkles
```

On Apple Silicon macOS, the cask installs the desktop app.

```sh
brew install --cask kclejeune/tap/sparkles
```

Alternatively, install the server and CLI globally with mise.

```sh
mise use -g github:kclejeune/sparkles
```

[Installation](docs/get-started/install.md) covers the
[source build](docs/get-started/install.md#source-build), Docker, Kubernetes, Nix,
and language bindings.

### Local store

Start in an empty directory. Load a triple into a persistent local store, insert a
second triple, and confirm that the count rises from `1` to `2`.

```sh
cat > books.ttl <<'EOF'
<https://example.org/book> <https://example.org/title> "A book" .
EOF
sparkles load --create --store ./books books.ttl
sparkles query --store ./books --format csv 'SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
sparkles update --store ./books \
  'INSERT DATA { <https://example.org/book> <https://example.org/author> "M. Vale" }'
sparkles query --store ./books --format csv 'SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
```

### HTTP query

Start the server against the same store. If the Homebrew service is running, stop it
first with `brew services stop sparkles` to free port `3030`.

```sh
sparkles serve --data-dir ./data --mount books=./books
```

In a second terminal, wait for dataset readiness and run the same count query over HTTP.

```sh
curl --retry 5 -fsS 'http://localhost:3030/api/v1/datasets/books/ready'
curl -fsS http://localhost:3030/books/sparql -H 'Accept: text/csv' \
  --data-urlencode 'query=SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
```

The query returns `2`. Stop the server with Ctrl+C before running another local
command on `./books`.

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
| [Learn](docs/learn/README.md) | Bottom-up Semantic Web book covering RDF 1.2, SPARQL, OWL, logic foundations, proofs, SHACL, ShEx, alignment, and [use cases](docs/learn/use-cases/README.md). |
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
[Tantivy](https://github.com/quickwit-oss/tantivy) backs text search and
[GeoRust](https://georust.org/) supports GeoSPARQL. See the
[provenance index](docs/specs/PROVENANCE.md).

Sparkles is licensed under the [Apache License 2.0](LICENSE). Vendored `spargebra`
retains its MIT OR Apache-2.0 license. See third-party licenses for
[Rust](THIRD_PARTY_LICENSES.md) and the [web UI](THIRD_PARTY_LICENSES-UI.md).
