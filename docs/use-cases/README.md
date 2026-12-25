---
description: Problems that suit a graph with a shared model, with the guides and examples behind each one.
---

# Use cases

A graph with an ontology helps when several sources describe the same things, when a
definition changes the answers, or when someone must be able to check where an answer came
from. Each case below starts from the problem and links to what applies.

## Agents and documents

### Agent memory

An agent that remembers a wrong fact repeats it. Sparkles keeps each remembered claim with
its source, so a person can review, correct or withdraw it.
[Agent memory](../ai/README.md#agent-memory) covers the workflow.

### Questions over documents

Some answers are spread over many documents.
[Ingestion and GraphRAG](../ai/graphrag-and-ingestion.md) turn the documents into cited
claims and community summaries.

## Linked systems and models

### Software and security operations

An incident asks which services depend on a component and who owns them.
[Paths and graph algorithms](../guides/analyze.md) follow the dependencies, and
[time travel](../storage/versioning.md#time-travel-and-snapshots) shows what was true at an
earlier commit.

### Biomedical ontologies

An edit to one class can move many others.
[Classification](../reasoning/owl-classification.md) recomputes the hierarchy, and
[ontology review](../visualization/ontology-workbench.md#ontology-review) shows the effect
before a release.

### Geospatial networks

Routes and sites need both distance and meaning. [GeoSPARQL](../search/README.md#geosparql)
queries locations, and [maps](../visualization/explore-and-query.md#maps) display them.

## Archived example

The [museum catalog](../examples/museum/README.md) corrects a disputed attribution on a
branch and keeps both answers explainable. It still runs from start to finish on a local
store.
