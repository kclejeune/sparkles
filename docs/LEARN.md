---
description: Choose a short Sparkles exercise or follow a change from a draft graph to a query result and its supporting evidence.
---

# Choose a learning path

Start with the question you need to answer. If Sparkles is new to you,
[build the CLI and run a first query](GETTING-STARTED.md) before trying
an exercise. Each exercise below uses a small local dataset.

## What are RDF, SPARQL and OWL?

[Learn the Semantic Web with Sparkles](learn/README.md) introduces
[RDF graphs](learn/rdf-graphs.md), [SPARQL](learn/sparql.md) and
[ontologies and reasoning](learn/ontologies-and-reasoning.md) through an engineering
operations assistant whose service catalog and live telemetry feed hide a policy conflict.
It assumes a general math or computer science background and no prior experience with RDF.

## How does a query read the graph?

[Create a dataset and query it over HTTP](GETTING-STARTED.md#first-dataset-over-http-and-the-web-ui)
through the Graph Store Protocol and SPARQL endpoints. The [query guide](querying/README.md) explains
how to select facts and combine patterns in SPARQL.

## What can the model tell me?

Follow the [museum ontology and validation tutorial](examples/museum/ontology-and-validation.md)
to trace attributions to their graph, preview `owl:sameAs` on a branch, catch an
unintended inference, and compare `warn`, `--grandfather`, and `reject` validation
baselines. [Curate an ontology in the workbench](visualization/ontology-workbench.md)
to classify hierarchies and test DL queries. [Reasoning](reasoning/README.md) finds
consequences of the model, and [Validation](reasoning/validation.md) checks whether
a proposed change meets a constraint.

## How do I explain a changed answer?

The [museum tutorial](examples/museum/README.md) combines SPARQL, validation
and version history. Linking two names changes which works appear in a catalog.
Test the link on a branch, correct an engraving credit and use snapshots to recover
the evidence behind both answers. Continue with the
[museum memory and evidence tutorial](examples/museum/memory-and-evidence.md) to
review, recall, correct, and withdraw claims while checking citations, valid time,
last support, grants, privacy, and costs without a model.

## Where do I look up an option?

Use the [command reference](USAGE.md) for flags and configuration or the
[HTTP API](API.md) for requests and responses. The [environment variable
reference](ENVIRONMENT.md) lists runtime overrides. For an overview of how
datasets, graphs and versions fit together, read [Core concepts](CONCEPTS.md).
