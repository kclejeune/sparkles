---
description: What Sparkles is, its 0.1.x release status, and fast paths for Fuseki migrators, AI builders, ontologists, and self-hosting engineers.
---

# Get started

Sparkles is an Apache-2.0 Rust RDF database that bundles a columnar quad store, SPARQL 1.2 and read-only openCypher engines, OWL 2 reasoning, SHACL and ShEx validation, versioned branches, embedded search, an MCP server, and a browser workbench in one binary. It speaks Apache Jena Fuseki HTTP protocols and embeds as a library in Rust, Python, JVM, and Node.js applications.

Sparkles is preparing its `0.1.0` release with a versioned on-disk format and versioned HTTP, CLI, and language-binding interfaces. Readers verify format versions and refuse unknown versions cleanly, and operators should back up existing stores before upgrading across minor `0.x` versions. Start with [Why Sparkles](why-sparkles.md), [Installation](install.md), and the [Quick start](quick-start.md), or inspect the [Feature index](../FEATURES.md) and [Limits and tradeoffs](../reference/limits.md).

## Entry points

- **Apache Jena and Fuseki migrators:** inspect existing server configs in [Apache Jena and Fuseki](migration/fuseki-and-jena.md), check endpoint coverage in [HTTP and protocol API](../reference/http-api.md), or embed directly with the [JVM library](../reference/libraries/jvm.md).
- **AI, agent, and GraphRAG builders:** connect coding and research agents through [MCP server and grounded Ask](../features/mcp-and-ask.md), store cited facts with [Agent memory, GraphRAG, and ingestion](../features/agent-memory-and-graphrag.md), and call the store from [Python](../reference/libraries/python.md) or [Node.js](../reference/libraries/node.md).
- **Ontology and knowledge engineers:** curate classes and shapes in the [Ontology and schema workbench](../features/ui-ontology-workbench.md), compare inference modes in [Reasoning and rules](../features/reasoning-and-rules.md) and [OWL 2 classification](../features/owl-classification.md), and enforce write contracts in [SHACL, ShEx, and write guards](../features/validation-and-guards.md).
- **Self-hosting and operations engineers:** select a packaging target in [Choose a deployment](../deploy/choose-a-deployment.md), lock down network listeners in [Access control and security](../deploy/access-control.md), and set up recovery drills in [Backup, restore, and replication](../deploy/backup-and-replication.md).
