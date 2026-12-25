# Sparkles

Semantic web standards give teams and AI agents global identifiers, machine-checkable logic,
and provable answers across evolving sources. Sparkles unifies a billion-triple RDF database,
an OWL 2 reasoner, SHACL and ShEx validators, hybrid search, versioned branches, and a
browser workbench in one Rust binary.

[Getting started](#getting-started) · [Documentation](https://sparkles.kclj.io/) · [Benchmarks](docs/BENCHMARKS.md) · [Web UI gallery](https://sparkles.kclj.io/visualization/ui-tour/)

> **Experimental software:** There are no released packages yet, and on-disk formats, CLI
> flags, HTTP routes, and library APIs can change without a migration path. Keep source
> data and rebuild steps. Much of the code, tests, and documentation was written with AI
> models under the maintainer's direction and review; W3C conformance suites and
> differential tests guard behavior, and bugs still occur.

![The Ask workspace answering a question about the payments team with a checked SPARQL query, commit-pinned rows, inline citations, and quoted agent memory sources](docs/images/ask-answer.png)

## Starting paths

- **Application and data engineers:** follow the [quick start](docs/GETTING-STARTED.md), choose a package in [installation](docs/get-started/install.md), and configure production servers in [deploy](docs/deploy/README.md) or embed a library from [language bindings](docs/reference/bindings.md).
- **AI and agent builders:** work through the operations and policy scenario in [Learn the Semantic Web](docs/learn/README.md), connect cited memory and scoped MCP tools in [AI and agents](docs/ai/README.md), and browse [use cases](docs/use-cases/README.md).
- **Ontologists and curators:** tour the [ontology workbench](docs/visualization/ontology-workbench.md) and [UI gallery](docs/visualization/ui-tour.md), run [OWL 2 reasoning](docs/reasoning/README.md), and gate merges with [SHACL and ShEx](docs/reasoning/validation.md).

## Engineering philosophy

- **Shared core across CLI, server, and bindings:** storage, querying, reasoning, validation, search, and versioning run in one Rust core, giving the CLI, [Fuseki-compatible HTTP server](docs/COMPARISON.md#fuseki-migration-checklist), MCP server, and [language bindings](docs/integrations/README.md#libraries-and-bindings) identical semantics.
- **Interactive speed at graph scale:** compressed columnar storage, streaming execution with disk spill, and native Rust classification keep queries, reasoning, diffs, and search fast enough to run during an edit.
- **Versioned schemas and data:** named branches, pinned commits, and graph diffs treat class axioms, validation shapes, and RDF data as one unit so teams inspect inferred effects before merging.
- **Unified developer and curator tools:** the formatter, linter, [language server](docs/editors.md), and browser workbench ship in the same binary as the database, keeping ontology authors and application engineers on the same live graph.

Read the [feature index](docs/FEATURES.md), [architecture guide](docs/ARCHITECTURE.md),
[benchmark reports](docs/BENCHMARKS.md), and [engine comparison](docs/COMPARISON.md) for
scope, tradeoffs, and measured performance.

## Getting started

Building from source requires Git, the [pinned Rust toolchain](rust-toolchain.toml), and
system CA certificates on Linux. The optional web UI requires Node.js and pnpm; see
[source build](docs/get-started/install.md#source-build) for full instructions.

```sh
git clone https://github.com/kclejeune/sparkles
cd sparkles
cargo build --release -p sparkles-server
export PATH="$PWD/target/release:$PATH"
cd "$(mktemp -d)"
```

### Local store

Write a sample Turtle file, load it into a persistent local store, query the triple count,
insert a second triple, and confirm that the count rises from `1` to `2`.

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

Start the HTTP server against the same store (stop it with Ctrl+C before running another
local command on `./books`).

```sh
sparkles serve --data ./data --loc books=./books
```

In a second terminal, wait for dataset readiness and run the same count query over HTTP.

```sh
curl --retry 5 -fsS 'http://localhost:3030/$/ready/books'
curl -fsS http://localhost:3030/books/sparql -H 'Accept: text/csv' \
  --data-urlencode 'query=SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
```

Follow the [quick start](docs/GETTING-STARTED.md) for a walkthrough that derives deployment
policy consequences and explains them with proofs, or see
[installation](docs/get-started/install.md) for Docker, Kubernetes, Nix, and language
bindings.

## Documentation and license

- **[Sparkles overview](docs/get-started/README.md):** product overview, [quick start](docs/GETTING-STARTED.md), [installation](docs/get-started/install.md), and [architecture overview](docs/get-started/how-it-works.md).
- **[Learn and use cases](docs/learn/README.md):** RDF 1.2, SPARQL, OWL reasoning, and [use cases](docs/use-cases/README.md).
- **[Guides](docs/guides/README.md):** querying, reasoning, validation, search, versioning, AI, and the web workbench.
- **[Deploy](docs/deploy/README.md):** server setup, access control, backups, replication, and monitoring.
- **[Reference](docs/reference/README.md):** [CLI](docs/reference/cli.md), [HTTP API](docs/reference/http-api.md), [environment variables](docs/ENVIRONMENT.md), [capabilities](docs/CAPABILITIES.md), and [development](docs/DEVELOPMENT.md).
- **[Benchmarks and comparisons](docs/BENCHMARKS.md):** workload methodology, [engine comparison](docs/COMPARISON.md), and [known tradeoffs](docs/BENCHMARKS.md#known-tradeoffs).

Sparkles uses [Oxigraph](https://github.com/oxigraph/oxigraph) libraries for RDF and SPARQL,
targets [Jena and Fuseki](https://jena.apache.org/) protocols, draws on
[QLever](https://github.com/ad-freiburg/qlever) for indexing, and takes clean-room
inspiration for history and branching from public [Fluree](https://github.com/fluree/db)
documentation. [ELK](https://github.com/liveontologies/elk-reasoner), Sequoia,
[ROBOT](https://robot.obolibrary.org/), [HermiT](http://www.hermit-reasoner.com/), and
[Nemo](https://github.com/knowsys/nemo) inform ontology workflows and benchmarks;
[Tantivy](https://github.com/quickwit-oss/tantivy) provides text search and
[GeoRust](https://georust.org/) supports GeoSPARQL. See the
[provenance index](docs/specs/PROVENANCE.md).

Sparkles is licensed under the [Apache License 2.0](LICENSE). Vendored `spargebra` retains
its MIT OR Apache-2.0 license. See third-party licenses for
[Rust](THIRD_PARTY_LICENSES.md) and the [web UI](THIRD_PARTY_LICENSES-UI.md).
