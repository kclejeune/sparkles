---
description: Choose a short Sparkles exercise or follow a change from a draft graph to a query result and its supporting evidence.
---

# Choose a learning path

Start with the question you need to answer. If Sparkles is new to you,
[build the CLI and run a first query](GETTING-STARTED.md) before trying
an exercise. Each exercise below uses a small local dataset.

## What are RDF, SPARQL and OWL?

[Introduction to the Semantic Web](learn/README.md) introduces
[RDF graphs](learn/rdf-graphs.md), [SPARQL](learn/sparql.md) and
[ontologies and reasoning](learn/ontologies-and-reasoning.md) through an engineering
operations assistant whose service catalog and live telemetry feed hide a policy conflict.
It assumes a general math or computer science background and no prior experience with RDF.

## How does a query read the graph?

[Create a dataset and query it over HTTP](GETTING-STARTED.md#first-dataset-over-http-and-the-web-ui)
through the Graph Store Protocol and SPARQL endpoints. The [query guide](querying/README.md) explains
how to select facts and combine patterns in SPARQL.

## What can the model tell me?

Follow [Ontologies and reasoning](learn/ontologies-and-reasoning.md) to derive deployment
policy consequences across graphs, inspect proofs, catch a contradiction, and validate
completeness with SHACL. [Biomedical ontology curation](use-cases/biomedical-ontology.md)
runs OWL 2 classification and release gates, and
[Ontology workbench](visualization/ontology-workbench.md) edits hierarchies and tests DL
queries in the browser. [Reasoning](reasoning/README.md) finds consequences of the model,
and [Validation](reasoning/validation.md) checks whether a proposed change meets a
constraint.

## How do I explain a changed answer?

[Software operations](use-cases/software-operations.md) stages dependency patches on a
branch and compares query results against a pre-patch snapshot, while
[Cited agent memory](use-cases/agent-memory.md) supersedes drifted claims in per-source
named graphs without losing earlier provenance. See
[Versions and branches](storage/versioning.md) for commit history, diffs, and merges.

## Where do I look up an option?

Use the [command reference](USAGE.md) for flags and configuration or the
[HTTP API](API.md) for requests and responses. The [environment variable
reference](ENVIRONMENT.md) lists runtime overrides. For an overview of how
datasets, graphs and versions fit together, read [Core concepts](CONCEPTS.md).
