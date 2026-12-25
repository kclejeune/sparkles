---
description: What Sparkles is, the idea behind it, and starting paths for engineers, AI builders, and curators.
---

# Sparkles overview

Teams and AI agents that share knowledge need software to agree on what facts mean across
sources. Sparkles stores a graph of facts, the ontology and shapes that constrain their
terms, and the version history of both in one database. Callers can query the graph, trace
which facts and rules support an answer, and preview what a change implies before merging.

One Rust binary contains the billion-triple RDF database, the OWL 2 reasoner, SHACL and
ShEx validators, full-text and vector search indexes, an MCP server, and a browser
workbench. It speaks SPARQL and Apache Jena Fuseki HTTP protocols, and embeds directly in
Rust, Python, JVM, and Node.js applications.

Sparkles is experimental and built from source. Keep source data and rebuild steps, since
on-disk formats and APIs can change without a migration path.

## Starting paths

- **Application and data engineers:** follow the [quick start](../GETTING-STARTED.md), pick a package in [installation](install.md), and read [storage and loading](../storage/README.md) or the [architecture overview](how-it-works.md).
- **AI and agent builders:** work through [Learn the Semantic Web](../learn/README.md), connect cited memory and scoped tools in [MCP, Ask and memory](../ai/README.md), and inspect [use cases](../use-cases/README.md).
- **Ontologists and curators:** tour the [ontology workbench](../visualization/ontology-workbench.md), review [reasoning and rules](../reasoning/README.md), and enforce shapes in [SHACL and ShEx](../reasoning/validation.md).

## Engineering philosophy

A shared model stays accurate when people and agents can test changes without guessing at
downstream effects. Sparkles versions schemas with data and keeps reasoning and validation
fast enough to run while an edit is open. See the
[design principles](../FEATURES.md#design-principles) and
[engine comparison](../COMPARISON.md) for the tradeoffs behind the engine.
