---
description: Task guides for modelling, querying, reasoning, validation, search, review, agents, analysis and the workbench.
---

# Guides

Each guide covers one task from the common case and links to the reference for remaining
options.

## Data and queries

### Model and load

Review [datasets and graphs](../CONCEPTS.md), then
[load RDF or tables](../storage/README.md#loading-data).

### Query and profile

[Write SPARQL](../querying/README.md), [read a query plan](../querying/README.md#explaining-queries) or
[maintain incremental views](../querying/incremental-views.md).

### Search

[Combine text, entity, vector and spatial search](../search/README.md) in a query.

### Analyze

[Find paths and run graph algorithms](analyze.md) to connect, rank and group resources.

## Meaning and change control

### Reason and explain

[Select a reasoning mode](../reasoning/README.md),
[inspect derivation proofs](../reasoning/README.md#explanations-entailment-diffs-and-justifications)
or [classify an ontology](../reasoning/owl-classification.md).

### Validate

[Enforce SHACL or ShEx rules](../reasoning/validation.md) before commits land.

### Version and review

[Branch, compare and merge](../storage/versioning.md) data and schema changes, or read an
earlier commit.

## Interfaces and tools

### Agents and AI

[Connect an MCP client](../ai/README.md), ask in plain language or
[ingest documents](../ai/graphrag-and-ingestion.md).

### Workbench and console

[Tour the UI screenshots](../visualization/ui-tour.md),
[locate workbench features](workbench.md), [explore and query](../visualization/explore-and-query.md)
or [edit ontologies and shapes](../visualization/ontology-workbench.md).

### CLI and developer tooling

[Query, format, lint and script](developer-tooling.md) from a terminal or
[configure an editor](../editors.md).
