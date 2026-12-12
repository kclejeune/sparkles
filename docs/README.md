# Documentation

**[Load one book and count its triples](../README.md#getting-started).** A local
SPARQL query should return `1`. See the [project overview](../README.md) or
[browse the published guides](https://sparkles.kclj.io/).

> **Sparkles is experimental.** Build the server and bindings from source.
> There are no releases or published binding packages. Formats and APIs can change
> without a migration path. Keep the original data, rebuild steps and a compatible build.

[Learning](#learning) · [How-to guides](#how-to-guides) · [Explanation](#explanation) · [Reference](#reference)

## Learning

**[Who engraved Salt Marsh?](examples/museum/README.md)** A museum discovers
an engraving credited to an artist who died before it was made. Follow one
correction from the [curator’s review](examples/museum/README.md#review-the-identity-link)
through a [catalog query](examples/museum/README.md#test-the-catalog-query)
to a [cited answer](examples/museum/README.md#cite-a-retained-attribution).
The exercise runs offline without a model or API key.

For a shorter introduction, choose one exercise below.

| Audience | First exercise | Next step |
|---|---|---|
| Ontology curators | [Classify a university ontology](GETTING-STARTED.md#browse-and-curate-an-ontology). Check that `Professor` inherits from `Person` through `Staff`. | [Test a SHACL guard](GETTING-STARTED.md#optional-write-guard), then [review a label on a branch](GETTING-STARTED.md#review-and-merge-a-label) in the web UI. |
| Application developers | [Update the books dataset over HTTP](GETTING-STARTED.md#quickstart). Repeat the query after adding a title and check that the count changes from `1` to `2`. | [Pin a snapshot](storage/versioning.md#time-travel-and-snapshots) and compare the original answer with the current one. |
| AI developers | [Recall a cited fact](ai/README.md#agent-memory) without a model or API key. Find the commit and the quote “Title: A book” from `urn:catalog`. | [Connect an MCP client](USAGE.md#mcp-server-llm-agents) and check [memory grants](USAGE.md#agent-memory-grants) before enabling writes. |

## How-to guides

### Getting started and operating

* Follow the [setup walkthrough](GETTING-STARTED.md) to [build from source](GETTING-STARTED.md#build-from-source) or deploy with
  [Docker](USAGE.md#docker), [NixOS](USAGE.md#deploying-on-nixos) or [Kubernetes](USAGE.md#kubernetes-helm).
* [Secure the server](GETTING-STARTED.md#secure-a-server) before exposing it beyond loopback.
  [Plan a restore](GETTING-STARTED.md#protect-and-recover-data). Backup and spill encryption
  are optional. Live indexes, vocabulary and write-ahead logs rely on host encryption.
* [Configure an editor](editors.md) for SPARQL formatting and the language server.
* [Import agent memory](USAGE.md#agent-memory) or [ask questions with a model](USAGE.md#asking-questions-with-a-model).

### Feature guides

| Guide | What to do |
|---|---|
| [Querying](querying/README.md) | Write SPARQL, check standards coverage or maintain an incremental view. |
| [Storage and history](storage/README.md) | Load data, compare commits or merge branches. |
| [Search and graph analysis](search/README.md) | Combine text and vector results, run a spatial query or find a path. |
| [Reasoning and validation](reasoning/README.md) | Choose an OWL profile or validate an edit with SHACL or ShEx. |
| [AI and agents](ai/README.md) | Configure MCP, ingest documents or generate GraphRAG community reports. |
| [Visualization and editing](visualization/README.md) | Explore results or edit OWL classes, SKOS concepts and SHACL shapes. |
| [Libraries and integrations](integrations/README.md) | Compare bindings or map tabular data to RDF. |
| [Server and security](server/README.md) | Set access grants, query budgets and telemetry. |
| [Operations](operations/README.md) | Verify backups, check integrity or diagnose startup failures. |

The [Web UI tour](visualization/README.md#web-ui-tour) shows how to
[edit a query pattern](images/pattern.png), [explore a graph](images/graph.png),
[review a diff](images/diff-graph.png) and [validate a form](images/forms.png).
It also covers [maps](images/map-arcs.png) and [GraphRAG communities](images/explore-communities.png).

## Explanation

* [How do datasets and graphs relate?](CONCEPTS.md)
* [Why can an old answer become unavailable after compaction?](CONCEPTS.md#history-and-branches)
* [When does a classification cover only part of an ontology?](reasoning/owl-classification.md#completeness-partial-results-and-benchmarks)
* [What happens when a source no longer supports a claim?](ai/graphrag-and-ingestion.md#evidence-profile)

### Internals and design specs

[Architecture](ARCHITECTURE.md) explains storage and execution.
The [query optimization guide](internals/OPTIMIZATIONS.md) records local measurements.
The [roadmap](ROADMAP.md) orders remaining work. [Design specs](specs/README.md)
record decisions and outcomes. The [provenance index](specs/PROVENANCE.md)
and [historical source audit](AUDIT.md) trace design influences.

### Evaluating Sparkles

Start with [features](FEATURES.md). Check the [capability matrix](CAPABILITIES.md)
and [known gaps](CAPABILITIES.md#known-gaps) against the workload.
The [engine comparison](COMPARISON.md) covers Jena, QLever, Fluree and Oxigraph.
Use the [Fuseki migration checklist](COMPARISON.md#fuseki-migration-checklist)
to identify configuration changes and data conversion steps.

### Benchmarks

* Read the [summary](BENCHMARKS.md) and [measured tradeoffs](BENCHMARKS.md#known-tradeoffs).
  The [workload index](benchmarks/README.md) links to methods, results and run records.
* Check [bulk loading](benchmarks/loading/RESULTS.md) and [server memory](benchmarks/memory/RESULTS.md)
  when sizing a deployment. For query latency, see [WatDiv](benchmarks/watdiv/RESULTS.md),
  [synthetic queries](benchmarks/synthetic/RESULTS.md) and [DBpedia](benchmarks/dbpedia/RESULTS.md).
* For [OWL classification](benchmarks/el-classification/RESULTS.md), distinguish
  [Horn reasoning timings](benchmarks/el-classification/RESULTS.md#the-horn-rules-with-individuals-against-konclude)
  from [coverage and agreement on the ORE sample](benchmarks/el-classification/RESULTS.md#ore-2015-dl-held-out-and-final-set-item-603-phase-8).
* [Run the benchmarks](BENCHMARKING.md) or review [reverted experiments](PERFORMANCE-EXPERIMENTS.md).

## Reference

### Command and API reference

* Look up [command-line tools](USAGE.md#command-line-tools) and configuration in
  [Usage](USAGE.md).
* The [HTTP API](API.md) defines requests, responses and errors. The
  [OpenAPI specification](openapi.json) provides the machine-readable contract.

### Libraries and clients

| Who opens the store? | Build from source |
|---|---|
| The application embeds Sparkles. | [Rust](USAGE.md#embedding-the-library), [Python](USAGE.md#python), [Java or Kotlin through Jena](USAGE.md#jvm-apache-jena) and [Node.js](USAGE.md#javascript-and-typescript) |
| The server owns the store and the application uses HTTP. | [Rust client](USAGE.md#rust-client) and [TypeScript client](../js/client/README.md) |

Check [transactions, result lifetimes and JVM fallback to ARQ](integrations/README.md#libraries-and-bindings)
when choosing a binding.

## Contributing

Follow the [contributor guide](../CONTRIBUTING.md) and
[development setup](DEVELOPMENT.md) for Boxington builds and tests.
See [UI development](../ui/README.md), [website authoring](../website/AGENT.md)
and [remote executors](REMOTE-EXECUTORS.md) for specialized workflows.

## Maintaining documentation

1. Keep examples in [Usage](USAGE.md), HTTP contracts in [API](API.md) and design in
   [Architecture](ARCHITECTURE.md). Update the relevant [feature guide](#feature-guides),
   [status matrix](CAPABILITIES.md), roadmap and spec outcome when behavior changes.
   Keep benchmark methods, manual reports, generated tables and immutable runs separate.
2. Use plain Markdown, relative links, a YAML `description` and one H1 for each public
   page. Preserve heading anchors. Register its route and sidebar label in
   [`docs-manifest.ts`](../website/src/lib/docs-manifest.ts). The site joins each workload's
   `README.md` and `RESULTS.md`. Images come from `images/` or `benchmarks/synthetic/figures/`.
3. Check links in HTML and Markdown exports. Published pages link to site routes.
   Approved repository references such as specs, setup guides and run records link to
   GitHub. Other unpublished Markdown links become plain text.
4. Run `mise run lint:doc-paths` for source paths and entry links, `mise run test:quickstart`
   for the README example and `mise run website:check` for the site, exports and publication rules.
