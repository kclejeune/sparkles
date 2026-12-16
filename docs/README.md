# Documentation

Sparkles brings RDF storage, SPARQL queries and ontology editing into one
engine. [Getting started](GETTING-STARTED.md) explains how they fit together
and walks through a first query. The [published guides](https://sparkles.kclj.io/)
cover the same material.

> **Sparkles is experimental.** Build the server and bindings from source.
> There are no releases or published binding packages. Formats and APIs can change
> without a migration path. Keep the original data, rebuild steps and a compatible build.

[Learning](#learning) · [How-to guides](#how-to-guides) · [Explanation](#explanation) · [Reference](#reference)

## Learning

Choose a short exercise below to try one part of Sparkles. For a longer
walkthrough, the [museum tutorial](examples/museum/README.md) connects queries,
reasoning and validation to the changes they help check.

| Audience | First exercise | Next step |
|---|---|---|
| Ontology curators | Follow the [museum ontology and validation tutorial](examples/museum/ontology-and-validation.md) to trace attributions, preview `owl:sameAs` on a branch, and check SHACL baselines. | [Explore the ontology workbench](visualization/ontology-workbench.md), then [review and merge a branch](USAGE.md#branches-and-merges) in the web UI. |
| Application developers | [Create and query a dataset over HTTP](GETTING-STARTED.md#first-dataset-over-http-and-the-web-ui). Upload RDF via Graph Store Protocol and query it at `/sparql`. | Follow the [museum tutorial](examples/museum/README.md) and [pin a snapshot](storage/versioning.md#time-travel-and-snapshots) to compare original and corrected answers. |
| AI developers | Follow the [museum memory and evidence tutorial](examples/museum/memory-and-evidence.md) without a model to review, recall, correct, and withdraw cited claims. | [Connect an MCP client](USAGE.md#mcp-server-llm-agents) and check [memory grants](USAGE.md#agent-memory-grants) before enabling writes. |

## How-to guides

### Getting started and operating

* Follow the [setup walkthrough](GETTING-STARTED.md) to [build from source](GETTING-STARTED.md#build-from-source) or deploy with
  [Docker](USAGE.md#docker), [NixOS](USAGE.md#deploying-on-nixos) or [Kubernetes](USAGE.md#kubernetes-helm).
* [Secure the server](server/README.md) before exposing it beyond loopback.
  [Plan a restore](operations/README.md). Backup and spill encryption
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
| [Web UI tour](visualization/ui-tour.md) | Explore results, edit OWL classes, SKOS concepts and SHACL shapes, and browse the screenshot gallery. |
| [Libraries and integrations](integrations/README.md) | Compare bindings or map tabular data to RDF. |
| [Server and security](server/README.md) | Set access grants, query budgets and telemetry. |
| [Operations](operations/README.md) | Verify backups, check integrity or diagnose startup failures. |

## Explanation

* [How do datasets and graphs relate?](CONCEPTS.md)
* [Why can an old answer become unavailable after compaction?](CONCEPTS.md#history-and-branches)
* [When does a classification cover only part of an ontology?](reasoning/owl-classification.md#completeness-partial-results-and-benchmarks)
* [What happens when a source no longer supports a claim?](ai/graphrag-and-ingestion.md#evidence-profile)

### Internals and design specs

[Architecture](ARCHITECTURE.md) explains storage and execution.
The [query optimization guide](internals/OPTIMIZATIONS.md) records local measurements.
The [design specifications](specs/README.md) describe how the components work.
The [provenance index](specs/PROVENANCE.md) and [source audit](AUDIT.md)
trace design influences. See the [roadmap](ROADMAP.md) for planned features.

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
  from [coverage and agreement on the ORE sample](benchmarks/el-classification/RESULTS.md#ore-2015-dl-held-out-and-final-set).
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

The [contributor guide](../CONTRIBUTING.md) covers [documentation updates](../CONTRIBUTING.md#keeping-product-documentation-useful).
See [development setup](DEVELOPMENT.md) for building and testing Sparkles.
