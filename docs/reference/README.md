---
description: Lookup reference for the Sparkles CLI, HTTP API, configuration, environment variables, language libraries, architecture, standards, and limits.
---

# Reference

Reference pages specify options, defaults, endpoints, bindings, internal architecture, and
system limits for the current source build. Task guides live in [Features](../features/README.md)
and operational procedures live in [Deployment and configuration](../deploy/README.md).

## CLI, HTTP, and configuration

- **[CLI reference](cli.md):** subcommands, standalone versus server targeting, global store flags, progress output, and exit codes.
- **[HTTP and protocol API](http-api.md):** route groups, permissions, headers, media types, OpenAPI 3.1, and error status codes.
- **[Config, flags, and environment](configuration.md):** `sparkles serve` options, configuration schemas, environment variables, and packaging options for Docker, Helm, NixOS, and Home Manager.

## Libraries and bindings

- **[Libraries overview](libraries/README.md):** runtime ownership, embedded versus HTTP feature parity, and concurrency rules across languages.
- **[Rust](libraries/rust.md):** embedded `sparkles` crate, feature flags, and the `sparkles-client` HTTP crate.
- **[Python](libraries/python.md):** native PyO3 bindings and `sparkles.aio` async interface.
- **[Node.js and TypeScript](libraries/node.md):** `@sparkles-rdf/engine` N-API addon, RDF/JS compatibility, and `@sparkles-rdf/client`.
- **[JVM and Apache Jena](libraries/jvm.md):** JNI `DatasetGraph` bridge and ARQ integration.

## Architecture and internals

- **[System architecture](architecture/overview.md):** workspace crate layering, single-writer MVCC concurrency, and access views.
- **[Storage engine](architecture/storage-engine.md):** 64-bit term IDs, Format 5, 6, and 7 layouts, WAL v3, compaction, and branches.
- **[Query planner and executor](architecture/query-engine.md):** characteristic sets, DPccp join ordering, Leapfrog, streaming cursors, and disk spill.
- **[Reasoning and validation engine](architecture/reasoning-engine.md):** parallel semi-naive evaluation, OWL 2 EL and DL classification, and SHACL or ShEx compilation.
- **[Correctness and verification](architecture/correctness.md):** conformance suites, differential testing, crash testing, and formal verification.

## Standards, limits, and full specifications

- **[Feature index](../FEATURES.md):** capability matrix linking every feature area to its guide.
- **[Standards and compatibility](../CAPABILITIES.md):** W3C conformance status and Apache Jena parity boundaries.
- **[Limits and tradeoffs](limits.md):** hard caps, unsupported modes, and subsystem boundaries.
- **[Complete CLI and usage manual](../USAGE.md)** and **[Complete HTTP API specification](../API.md):** exhaustive option and payload manuals.
