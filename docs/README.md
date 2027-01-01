# Documentation

Sparkles stores an RDF graph alongside its schema and rules, letting people and agents
query data, run inference, and validate changes before commit. It ships as one binary
with a database, an OWL 2 reasoner, and an ontology workbench. The same pages are
[published on the site](https://sparkles.kclj.io/).

Sparkles 0.1.1-rc.2 ships a versioned on-disk format and versioned HTTP, CLI, and language-binding interfaces.
Readers verify format versions and refuse unknown versions cleanly. Take a backup or
snapshot before upgrading across minor `0.x` versions. Run `sparkles tools version`
to inspect the installed build.

## Sections

### Get started

Start with the [overview](get-started/README.md), [why Sparkles](get-started/why-sparkles.md),
[installation](get-started/install.md), [quick start](get-started/quick-start.md), and
[migration guides](get-started/migration/README.md).

### Features

Browse the [capability guides](features/README.md) for the web workbench, storage,
branches, SPARQL, search, graph algorithms, OWL 2 reasoning, validation, AI agents, CLI,
and LSP.

### Deployment and configuration

Read the [server operations guides](deploy/README.md) for deployment options,
configuration, access control, backups, replication, monitoring, and upgrades.

### Reference

Look up exact behavior in the [reference manuals](reference/README.md) for the CLI, HTTP
API, configuration, language libraries, system architecture, feature index, standards, and
limits.

### Benchmarks

Review [headline results](BENCHMARKS.md), the [engine comparison](COMPARISON.md), and
per-workload reports.

### Learn

Work through [the Semantic Web book](learn/README.md), with guides covering RDF,
provenance, SPARQL, ontologies, logic foundations, reasoning, validation, alignment, and
[applied use cases](learn/use-cases/README.md).

## Contributing

- [Contributor guide](../CONTRIBUTING.md) and [development setup](DEVELOPMENT.md)
- [Documentation style guide](contributing/style-guide.md) and
  [documentation map](contributing/documentation-map.md)
- [Design specifications](specs/README.md), [provenance](specs/PROVENANCE.md), and
  [source audit](AUDIT.md)
- [Benchmark method](BENCHMARKING.md) and
  [reverted experiments](PERFORMANCE-EXPERIMENTS.md)
