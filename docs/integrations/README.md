---
description: Embedding Sparkles in Rust, Python, JVM and Node.js applications, the Rust and TypeScript HTTP clients, GraphQL, and tabular and RML mappings.
---

# Libraries and integrations

Embed a binding when your process owns the dataset directory; use an HTTP client when `sparkles serve` holds the lock.

```mermaid
flowchart TD
    web["UI or HTTP client"] -->|"HTTP"| server["Sparkles server"]
    tools["MCP host"] -->|"Streamable HTTP"| server
    server -->|"In process"| engine["Rust engine"]
    app["Embedded app"] -->|"In process"| engine
    engine --> store["Dataset & lock"]
```

When `sparkles serve` owns `books`, clients [query it over HTTP](../GETTING-STARTED.md#first-dataset-over-http-and-the-web-ui) and MCP hosts connect to `/$/mcp` via `--mcp` ([USAGE.md](../USAGE.md#over-http)). A standalone `sparkles mcp --loc` process opens the store directly over stdio ([USAGE.md](../USAGE.md#mcp-server-llm-agents)).

## Libraries and bindings

Sparkles ships embedded Rust, Python, JVM, and Node.js bindings plus Rust and TypeScript HTTP clients ([capability matrix](../CAPABILITIES.md#capability-status), [library boundaries](../ARCHITECTURE.md#library-boundaries-and-entry-points)).

### Language APIs

| Caller | Embedded library | HTTP client |
|---|---|---|
| Rust | [`sparkles`](../USAGE.md#embedding-the-library): `Dataset` / `Catalog` | [`sparkles-client`](../USAGE.md#rust-client): Tokio & blocking |
| Python | [`sparkles`](../USAGE.md#python): CPython 3.10+ abi3 (sync, `sparkles.aio`, rdflib) | Any SPARQL client |
| Java / Kotlin | [`sparkles-jena`](../USAGE.md#jvm-apache-jena): Jena `DatasetGraph`, Java 17+ (`sparkles-ffi`, UniFFI/JNA) | Jena remote client |
| JS / TS | [`@sparkles-rdf/engine`](../USAGE.md#javascript-and-typescript): Node-API, Node 22.12+ (RDF/JS, Comunica) | [`@sparkles-rdf/client`](../../js/client/README.md): Fetch + Web Streams |

Python releases the GIL during engine calls, Node.js streams rows lazily, and the JVM binding falls back to ARQ for Java-only functions. The Rust and TypeScript HTTP clients work with standard SPARQL and Graph Store endpoints and add typed Sparkles admin calls, with `sparkles-client` honoring cancellation, deadlines, and `Retry-After` without retrying uncertain writes.

The CLI and Rust client share [streaming writes](../USAGE.md#graph-store-uploads-and-the-admin-api).
Each request carries one RDF document, one multipart upload or one RDF Patch
transaction. A reader or term stream makes the request single-use unless
the caller sets a replay staging budget.

### Shared cross-binding capabilities

- Batch membership tests quads against one snapshot in order via `contains_all` in Rust and Python, `containsAll` on the JVM, and `hasAll` in Node.js ([USAGE.md](../USAGE.md#python)).
- Python and Node.js accept an `at` selector on `dataset.algorithms.stats`. Python `tx.algorithm_stats`, Node.js `tx.algorithmStats` and JVM transaction statistics include uncommitted changes and share the same native snapshot implementation.
- [Async Python (`sparkles.aio`)](../USAGE.md#async-datasets-and-cursors) exposes all 26 `Dataset` handles, `TxnWorker`-backed transactions, bulk loads, patches, clones, and backups on a dataset worker. [Release builds](../DEVELOPMENT.md#releases) package x64 and arm64 libraries for Linux, macOS and Windows. Python and Node.js also target Alpine Linux.
- Python (`run_mapping`, `mappings.run`), Rust (`run_mapping_with`, `StoredMappings::run`), JVM (`mappings()`), and Node.js (`mappings`) run R2RML, RML, and YARRRML mappings with cancellation and deadlines, keeping SQLite and Parquet sources off by default.
- Python (`Dataset.ontology`), Node.js (`dataset.ontology`), and JVM (`DatasetGraphSparkles.ontology()`) expose `/$/ontology` JSON ([API.md](../API.md#ontology)) through frozen hashable Python `Axiom` objects, commit-pinned Node.js pages, and transactional JVM `SparklesOnt.model` (`OntModel`). Native Rust, Python, Node.js, and JVM bindings all expose kept-classification selectors ([OWL 2](../reasoning/owl-classification.md#owl-2-ontologies)).
- Embedded agent memory runs through transport-free `sparkles::agent_memory::AgentMemory` in the `sparkles` crate so Python and Node.js bindings do not depend on `sparkles-mcp`, and all bindings map engine errors through canonical `sparkles::error_class::ErrorCategory`.
- Python, Node.js, and JVM expose `.evidence` handles for settings, holds, resolution, proposals, reviews, withdrawals, states, identities, [validity projections](../ai/graphrag-and-ingestion.md#valid-time-profile), and dependents ([spec](../specs/C25-evidence-and-assessments.md#evidence-operations-in-the-bindings)). Calls default to `urn:x-sparkles:principal:local`, single-dataset scope, optional `at` history, open-transaction guards, and typed refusal codes such as `profile-managed-graph`.

### Runtime ownership, locking, and recovery

- Persistent stores and `BranchSet` hold `sparkles.lock` until all handles drop, while in-memory branches take no lock. Shutdown flushes embeddings and unwinds panicking callbacks, and deletes, renames, and swaps require exclusive ownership (`Catalog::defer` queues post-disposal callbacks).
- Managed deletes recover via `delete.json` ([interrupted deletes](../operations/README.md#interrupted-dataset-deletes)), and `Catalog::open` isolates damaged datasets ([API.md](../API.md#startup)). Native libraries and JVM JARs must match versions ([policy](../DEVELOPMENT.md#api-compatibility)).

## Configuration and usage

See [Rust](../USAGE.md#embedding-the-library), [Python](../USAGE.md#python), [JVM](../USAGE.md#jvm-apache-jena), [Node.js](../USAGE.md#javascript-and-typescript), [Rust client](../USAGE.md#rust-client), and [ENVIRONMENT.md](../ENVIRONMENT.md#bindings-web-ui-and-memory-import-adapters).
