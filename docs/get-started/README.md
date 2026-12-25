---
description: What Sparkles is, its current experimental status, and starting paths for engineers, AI builders, and curators.
---

# Sparkles overview

Teams and AI agents sharing knowledge need software to agree on what facts mean across
sources. Sparkles stores RDF facts, the ontologies and shapes that constrain them, and the
version history of both in one database. Callers query the graph, trace supporting facts and
rules, and preview changes before merging.

One Rust binary bundles the RDF store, OWL 2 reasoner, SHACL and ShEx validators,
full-text and vector indexes, an MCP server, and a browser workbench. It speaks SPARQL and
Apache Jena Fuseki HTTP protocols and embeds in Rust, Python, JVM, and Node.js.

Sparkles is experimental and built from source. On-disk formats and APIs can change without
a migration path, so keep source data and rebuild steps. See the
[capability matrix](../CAPABILITIES.md) and [known limitations](../guides-limitations.md)
for scope and gaps.

## Starting paths

- **Application and data engineers:** follow the [quick start](../GETTING-STARTED.md), pick a package in [installation](install.md), and read [storage and loading](../storage/README.md) or the [architecture overview](how-it-works.md).
- **AI and agent builders:** work through [Learn the Semantic Web](../learn/README.md), connect cited memory in [MCP, Ask and memory](../ai/README.md), and inspect [use cases](../use-cases/README.md).
- **Ontologists and curators:** tour the [ontology workbench](../visualization/ontology-workbench.md), review [reasoning and rules](../reasoning/README.md), and enforce shapes in [SHACL and ShEx](../reasoning/validation.md).

## Design principles

A shared model stays accurate when changes can be tested before merge. Sparkles versions
schemas beside data and keeps reasoning and validation fast enough to run while an edit is
open. See [design principles](../FEATURES.md#design-principles) and
[engine comparison](../COMPARISON.md) for the tradeoffs.
