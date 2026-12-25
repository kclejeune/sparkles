---
description: Look up commands, HTTP endpoints, settings, environment variables, libraries, vocabulary, conformance, limits, architecture and status.
---

# Reference

Reference pages state options, defaults and limits. The [guides](../guides/README.md) show
how to use them.

## Interfaces

### CLI

The [command index](cli.md) lists each command. The [usage manual](../USAGE.md) has every
flag with examples.

### HTTP API

The [endpoint index](http-api.md) groups routes by task. The
[API specification](../API.md) defines requests, responses and
[errors](../API.md#errors), and a server publishes the same contract as
[OpenAPI](../API.md#openapi-description).

### Libraries

[Bindings and clients](bindings.md) cover Rust, Python, the JVM and JavaScript. The
[integrations guide](../integrations/README.md) compares them.

### Vocabulary

Sparkles terms use IRIs under `urn:x-sparkles:`. The specification describes them with
[search](../API.md#vector-similarity), [paths](../API.md#path-search) and
[graph algorithms](../API.md#graph-algorithms).

## Settings

### Configuration

The [server and deployment reference](deployment.md) covers `sparkles serve`, Docker, Helm
and Nix options.

### Environment

[Environment variables](../ENVIRONMENT.md) override settings at run time.

## Guarantees and limits

### Conformance

- [SPARQL](../querying/README.md#standards-conformance)
- [SHACL and ShEx](../reasoning/validation.md)
- [OWL 2](../reasoning/owl-classification.md#completeness-partial-results-and-benchmarks)

### Limits

- [Queries, reasoning, search, server and workbench](../guides-limitations.md)
- [Storage, history and execution](../architecture-limitations.md)

## Project

### Architecture

[System design](../ARCHITECTURE.md) covers the crates, storage and executor. The
[query](../internals/OPTIMIZATIONS.md) and [reasoning](../reasoning/optimizations.md) pages
describe individual optimizations.

### Status and roadmap

- [Features](../FEATURES.md) by area, with links to the guides
- [Status of each capability](../CAPABILITIES.md)
- [Roadmap](../ROADMAP.md)
