# Documentation

Sparkles stores an RDF graph together with what the graph means, so that people and agents
can query it, reason over it, and check a change before it lands. It ships as one binary
with a database, an OWL 2 reasoner, and an ontology workbench. The same pages are
[published on the site](https://sparkles.kclj.io/).

> **Sparkles is experimental.** Formats and APIs can change without a migration path. Keep
> the original data, the rebuild steps, and a compatible build.

## Documentation sections

### Get started

[Overview](get-started/README.md), [why Sparkles](get-started/why-sparkles.md), [installation](get-started/install.md),
[quick start](get-started/quick-start.md), and [migration guides](get-started/migration/README.md).

### Features

[Capability guides](features/README.md) covering the web workbench, storage, branches,
SPARQL, search, graph algorithms, OWL 2 reasoning, validation, AI agents, CLI, and LSP.

### Deployment and configuration

[Server operations](deploy/README.md) covering deployment options, configuration, access
control, backups, replication, monitoring, and upgrades.

### Reference

[Lookup manuals](reference/README.md) for the CLI, HTTP API, configuration, language
libraries, system architecture, feature index, standards, and limits.

### Benchmarks

[Headline results](BENCHMARKS.md), [engine comparison](COMPARISON.md), and per-workload
reports.

### Learn

[The Semantic Web book](learn/README.md) across six sequential chapters plus
[applied use cases](learn/use-cases/README.md).

## Contributing

- [Contributor guide](../CONTRIBUTING.md) and [development setup](DEVELOPMENT.md)
- [Documentation style guide](contributing/style-guide.md) and
  [documentation map](contributing/documentation-map.md)
- [Design specifications](specs/README.md), [provenance](specs/PROVENANCE.md), and
  [source audit](AUDIT.md)
- [Benchmark method](BENCHMARKING.md) and
  [reverted experiments](PERFORMANCE-EXPERIMENTS.md)
