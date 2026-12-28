---
description: Feature parity, runtime ownership, locking rules, and embedded versus HTTP client selection across Rust, Python, Node.js, and JVM libraries.
---

# Libraries and bindings

Embed a native library when one application process owns a local dataset directory or runs
an in-memory store. Use an HTTP client when `sparkles serve` holds `sparkles.lock` and
manages authentication, rate limits, and concurrent clients.

```mermaid
flowchart TD
    app["Application using HTTP client"] -->|"HTTP / SPARQL"| srv["sparkles serve"]
    srv -->|"In process"| core["Rust engine"]
    emb["Rust, Python, Node.js, or JVM embedded app"] -->|"In process"| core
    core --> lock["Dataset directory and sparkles.lock"]
```

All four native bindings embed the Rust engine directly under `sparkles.lock`. Browser
WebAssembly database builds are not supported; browser code connects to `sparkles serve`
through `@sparkles-rdf/client`.

## Language packages and runtimes

| Language | Embedded library | HTTP client | Runtime requirement |
|---|---|---|---|
| [Rust](rust.md) | `sparkles` | `sparkles-client` | Rust toolchain (Tokio optional via `blocking`) |
| [Python](python.md) | `sparkles` (`sparkles.aio`, `rdflib` store) | Standard SPARQL HTTP or MCP | CPython 3.10 or later (`abi3` wheel) |
| [Node.js and TypeScript](node.md) | `@sparkles-rdf/engine` | `@sparkles-rdf/client` | Node.js 22.12 or later (Fetch and Streams in browsers) |
| [JVM and Apache Jena](jvm.md) | `sparkles-jena` (`DatasetGraphSparkles`) | Apache Jena `RDFConnection` | Java 17 or later (Jena 5.6 or 6.2) |

All libraries are currently built from source rather than published to public package
registries. Inspect the loaded native library build at runtime with `sparkles.build_info()`
(Python), `Sparkles.buildInfo()` (JVM), or `buildInfo()` (Node.js). The native JVM library
also exports a C ABI (`libsparkles_ffi`) for merge gates on existing stores; see
[JVM and Apache Jena](jvm.md#c-merge-gate-interface).

## Feature parity matrix

| Capability | Rust (`sparkles`) | Python (`sparkles`) | Node.js (`@sparkles-rdf/engine`) | JVM (`sparkles-jena`) |
|---|---|---|---|---|
| Persistent (`--loc`) and in-memory stores | Yes | Yes | Yes | Yes |
| Async API | Native + Tokio client | `sparkles.aio` (all 26 handles) | Native async/await | Sync Jena + async tasks |
| Streaming SELECT cursors | `select_cursor` | `select_cursor` + Arrow streams | Async iterable rows | Jena `ResultSet` iteration |
| Transactions with uncommitted reads | Yes | Yes | Yes | Yes (`READ_PROMOTE`) |
| History, snapshots, branches, gates | Yes | Yes | Yes | Yes |
| Reasoning, OWL classification, ontology | Feature-gated | Yes (`Axiom` objects) | Yes (JSON pages) | Yes (`OntModel` + kept views) |
| SHACL, ShEx, and write guards | Feature-gated | Yes | Yes | Yes |
| Full-text, vector, and GeoSPARQL | Feature-gated | Yes | Yes | Yes |
| Graph algorithms and projections | Yes | Yes (+ Arrow export) | Projections, run, stats | Stats and write-back |
| Incremental views and live queries | Yes (position resume) | Yes (`reset` resume) | Yes (`reset` resume) | Yes (`reset` resume) |
| R2RML, RML, and YARRRML mappings | Yes | Yes | Yes | Yes |
| Agent memory and evidence handles | `AgentMemory`, evidence | `agent_memory`, `evidence` | `agentMemory`, `evidence` | `evidence()` |
| Custom scalar and aggregate functions | Scalar, aggregate, property | No | No | Scalar and aggregate via ARQ |
| Arrow SELECT and projection export | Core crates | Yes (`pyarrow` required) | No | No |

## Ownership, locking, and error taxonomy

- **Single-writer lock:** opening a persistent store or `BranchSet` acquires `sparkles.lock`
  until every handle closes. Attempting to open a directory held by `sparkles serve` or
  another process fails with the `locked` error category.
- **Explicit disposal:** always close datasets, transactions, and partially consumed
  cursors (`close()` or `aclose()`) so old snapshot generations and `sparkles.lock` release
  promptly.
- **Shared error categories:** every binding maps engine failures from
  `sparkles::error_class::ErrorCategory` (`locked`, `sparql-syntax`, `rdf-parse`, `timeout`,
  `cancelled`, `budget-exceeded`, `rejected`, `guard-missing`, `history-gone`,
  `precondition-failed`, `storage-full`, `poisoned`, `writer-busy`) onto idiomatic
  language exceptions.
- **Version matching:** native libraries (`.so`, `.dylib`, `.dll`, `.node`) and wrapper
  packages must come from the same Sparkles build.
- **Limits:** binding-specific omissions (such as worker leases, parameterized plan reuse,
  and direct Rust multi-thread branch locking) are listed in [Limits and tradeoffs](../limits.md#libraries-server-and-deployment).
