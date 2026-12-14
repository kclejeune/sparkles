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

### Shared cross-binding capabilities

- Batch membership tests quads against one snapshot in order via `contains_all` in Rust and Python, `containsAll` on the JVM, and `hasAll` in Node.js ([USAGE.md](../USAGE.md#python)).
- Rust (`run_mapping_with`, `StoredMappings::run`), JVM (`mappings()`), and Node.js (`mappings`) run R2RML, RML, and YARRRML mappings with cancellation and deadlines, keeping SQLite and Parquet sources off by default.
- Python (`Dataset.ontology`), Node.js (`dataset.ontology`), and JVM (`DatasetGraphSparkles.ontology()`) expose `/$/ontology` JSON ([API.md](../API.md#ontology)) through frozen hashable Python `Axiom` objects, commit-pinned Node.js pages, and transactional JVM `SparklesOnt.model` (`OntModel`). Native Rust and JVM bindings also expose kept-classification selectors ([OWL 2](../reasoning/owl-classification.md#owl-2-ontologies)).
- Python, Node.js, and JVM expose `.evidence` handles for settings, holds, resolution, proposals, reviews, withdrawals, states, identities, and dependents ([spec](../specs/C25-evidence-and-assessments.md#evidence-operations-in-the-bindings)). Calls default to `urn:x-sparkles:principal:local`, single-dataset scope, optional `at` history, open-transaction guards, and typed refusal codes such as `profile-managed-graph`.

### Runtime ownership, locking, and recovery

- Persistent stores and `BranchSet` hold `sparkles.lock` until all handles drop, while in-memory branches take no lock. Shutdown flushes embeddings and unwinds panicking callbacks, and deletes, renames, and swaps require exclusive ownership (`Catalog::defer` queues post-disposal callbacks).
- Managed deletes recover via `delete.json` ([interrupted deletes](../operations/README.md#interrupted-dataset-deletes)), and `Catalog::open` isolates damaged datasets ([API.md](../API.md#startup)). Native libraries and JVM JARs must match versions ([policy](../DEVELOPMENT.md#api-compatibility)).

## Configuration and usage

See [Rust](../USAGE.md#embedding-the-library), [Python](../USAGE.md#python), [JVM](../USAGE.md#jvm-apache-jena), [Node.js](../USAGE.md#javascript-and-typescript), [Rust client](../USAGE.md#rust-client), and [ENVIRONMENT.md](../ENVIRONMENT.md#bindings-web-ui-and-memory-import-adapters).

## Known gaps

### Rust HTTP client

Untyped admin routes (change feeds, clones, merges, search, reasoning, validation, and settings) use `call_json`, and callers pace rate limits themselves.

### Bindings and packaging

- Source builds target Linux x86-64/ARM64 and macOS Apple silicon (the CLI requires host CA certificates), with no JVM musl, PyPy, free-threaded CPython, or WebAssembly database builds.
- Python mappings lack cancellation and timeouts, and `sparkles.aio` omits admin and bulk calls. The JVM binding runs Java functions in ARQ, failed algorithm write-backs can leave partial batches, and stored queries omit list parameters. Node.js and JVM lack views and live queries, Python and JVM lack stored updates, Python and Node.js lack kept-classification selectors, and all three omit durable jobs, query-time reasoning settings, and parameterized plan reuse. [Branch checks](../storage/versioning.md#known-gaps) may miss worker conflicts.

## Roadmap

The [roadmap](../ROADMAP.md) tracks clients and bindings; see [binding benchmarks](../benchmarks/bindings/RESULTS.md).
