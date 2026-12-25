---
description: Look up commands, HTTP endpoints, settings, environment variables, libraries, vocabulary, conformance, limits, architecture and status.
---

# Reference

Reference pages specify options, defaults, routes and limits for the current source build.
Task workflows live in the [guides](../guides/README.md).

## Interfaces

### CLI

The [command index](cli.md) lists subcommands, locks and exit codes. The
[usage manual](../USAGE.md) adds full flags and examples.

### HTTP API

The [endpoint index](http-api.md) groups routes and permissions by task. The
[API specification](../API.md) defines payloads and [errors](../API.md#errors), matching
the server's [OpenAPI document](../API.md#openapi-description).

### Libraries

[Bindings and clients](bindings.md) cover Rust, Python, JVM and JavaScript APIs. The
[integrations guide](../integrations/README.md) compares runtime ownership and limits.

### Vocabulary

Sparkles terms use IRIs under `urn:x-sparkles:`. The API specification defines terms for
[search](../API.md#vector-similarity), [paths](../API.md#path-search) and
[graph algorithms](../API.md#graph-algorithms).

## Settings

### Configuration

The [server and deployment reference](deployment.md) covers `sparkles serve`, Docker, Helm,
NixOS and Home Manager options.

### Environment

[Environment variables](../ENVIRONMENT.md) configure and override runtime defaults.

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

[System design](../ARCHITECTURE.md) covers crates, storage and execution. Optimization
notes cover [queries](../internals/OPTIMIZATIONS.md) and
[reasoning](../reasoning/optimizations.md).

### Status and roadmap

- [Features](../FEATURES.md) by area, with guide links
- [Status of each capability](../CAPABILITIES.md)
- [Roadmap](../ROADMAP.md)
