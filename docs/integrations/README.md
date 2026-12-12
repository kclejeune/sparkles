---
description: Embedding Sparkles in Rust, Python, JVM and Node.js applications, the Rust and TypeScript HTTP clients, GraphQL, and tabular and RML mappings.
---

# Libraries and integrations

Choose the library by **which process owns the dataset**. If a server already
has the directory open, send it a request. A second process that tries to open
the same directory will encounter the store lock. An application that owns its
data can embed the engine and call it directly.

Arrows follow calls. The two paths below are alternatives for a given directory.

```mermaid
flowchart TD
    web["UI or HTTP client"] -->|"HTTP"| server["Sparkles server"]
    tools["MCP host"] -->|"Streamable HTTP"| server
    server -->|"In process"| engine["Rust engine"]
    app["Embedded application"] -->|"In process"| engine
    engine --> store["Dataset and lock"]
```

For example, when `sparkles serve` owns the `books` dataset, a second terminal can
[query it over HTTP](../GETTING-STARTED.md#quickstart). The same server can expose
[MCP over HTTP](../USAGE.md#over-http) at `/$/mcp` with `--mcp`. A standalone
[`sparkles mcp --loc` process](../USAGE.md#mcp-server-llm-agents) uses standard
input and output and opens the directory itself.

## Libraries and bindings

Build the packages from source. The [capability matrix](../CAPABILITIES.md#capability-status)
tracks support and the [architecture guide](../ARCHITECTURE.md#library-boundaries-and-entry-points)
explains how the bindings reach the engine.

### Language APIs

| Caller | Embedded library | HTTP client |
|---|---|---|
| Rust | [`sparkles`](../USAGE.md#embedding-the-library) opens one `Dataset` or a `Catalog` of named datasets. | [`sparkles-client`](../USAGE.md#rust-client) supports Tokio and blocking calls. |
| Python | [`sparkles`](../USAGE.md#python) builds an abi3 wheel for CPython 3.10+ with sync, async and rdflib interfaces. | Use a SPARQL protocol client. |
| Java or Kotlin | [`sparkles-jena`](../USAGE.md#jvm-apache-jena) implements Jena’s `DatasetGraph` on Java 17+. | Use Jena’s remote SPARQL client. |
| JavaScript or TypeScript | [`@sparkles-rdf/engine`](../USAGE.md#javascript-and-typescript) uses Node-API on Node.js 22.12+ and supports RDF/JS and Comunica. | [`@sparkles-rdf/client`](../../js/client/README.md) uses Fetch and Web Streams in Node.js or a browser. |

The JVM binding calls the native `sparkles-ffi` library through UniFFI and JNA.
That crate is the JVM bridge. A query that needs a function registered only in
Java falls back to ARQ. Python releases the GIL for engine work and offers
asynchronous cursors and transactions through `sparkles.aio`. Node.js decodes
rows lazily from bounded streams.

The Rust and TypeScript clients send SPARQL and Graph Store requests to compatible
endpoints. Their typed administration methods require a Sparkles server. The Rust
client handles cancellation, deadlines and `Retry-After` without retrying writes
whose outcome is uncertain.

### Shared cross-binding capabilities

| Capability | Cross-binding contract |
|---|---|
| Batch quad membership | Tests many quads against one snapshot in input order via `contains_all` (Rust/Python), `containsAll` (JVM), and `hasAll` (Node.js) ([USAGE.md](../USAGE.md#python)). |
| R2RML, RML, and YARRRML mappings | Rust (`run_mapping_with`, `StoredMappings::run`), JVM (`mappings()`), and Node.js (`mappings`) run stored and inline mappings with cancellation and deadlines (excluding SQLite/Parquet by default). |
| OWL 2 ontology handles | Python (`Dataset.ontology`), Node.js (`dataset.ontology`), and JVM (`DatasetGraphSparkles.ontology()`) expose summaries, axioms, profile checks, edits, and commit diffs in `/$/ontology` JSON ([API.md](../API.md#ontology)). |
| Evidence settings and typed writes | Python, Node.js, and JVM expose `.evidence` handles for settings, holds, resolution, proposals, reviews, withdrawals, claim states, identity resolution, and dependent lookups ([C25](../specs/C25-evidence-and-assessments.md#evidence-operations-in-the-bindings)). |

Python wraps axioms in frozen hashable `Axiom` objects, Node.js streams paged axioms pinned to the first page's commit, and JVM `SparklesOnt.model` bridges into a Jena `OntModel` committing atomically inside the thread's Sparkles write transaction. Native and JVM bindings also expose kept-classification selectors ([OWL 2 ontologies](../reasoning/owl-classification.md#owl-2-ontologies)).

Embedded evidence callers default to `urn:x-sparkles:principal:local`, operate on one dataset without cross-dataset catalog resolution, support optional `at` historical reads when configuration history is active, and raise typed exceptions carrying stable refusal codes (such as `profile-managed-graph`) while enforcing open-transaction guards.

### Runtime ownership, locking, and recovery

| Concern | Behaviour |
|---|---|
| Process lock and handles | Persistent stores and their `BranchSet` share `sparkles.lock` until every handle drops; callers release handles before reopening. In-memory branches need no file lock. |
| Shutdown and catalog disposal | Shutdown flushes pending embedding output and unwinds panicking validation callbacks cleanly. Deletions, renames, and backup swaps require exclusive ownership; `Catalog::defer` queues post-disposal callbacks. |
| Failure recovery and compatibility | Managed deletes recover via `delete.json` under the process lock ([interrupted deletes](../operations/README.md#interrupted-dataset-deletes)), and `Catalog::open` isolates damaged datasets ([API.md](../API.md#startup)). Native libraries and JVM JARs must match versions ([compatibility policy](../DEVELOPMENT.md#api-compatibility)). |

## Configuration and usage

| Topic | Reference |
|---|---|
| Embedded Rust, Python, JVM, and Node.js guides | [Rust](../USAGE.md#embedding-the-library), [Python](../USAGE.md#python), [JVM](../USAGE.md#jvm-apache-jena), [Node.js](../USAGE.md#javascript-and-typescript) |
| Rust HTTP client and environment variables | [Rust client](../USAGE.md#rust-client), [ENVIRONMENT.md](../ENVIRONMENT.md#bindings-web-ui-and-memory-import-adapters) |

## Known gaps

Each limit below cites the [central roadmap](../ROADMAP.md) item tracking it.

### Rust HTTP client

Admin routes without typed methods still use `call_json`. Typed change feeds, clones, merges, search, reasoning, validation, settings, proactive rate-limit pacing, and isolated credential tests remain tracked under roadmap [item 47](../ROADMAP.md).

### Bindings and packaging

| Area | Current limitation | Roadmap |
|---|---|---|
| Publication and platforms | Packages are unpublished on public registries. Builds target Linux (`x86_64`, `arm64`) and Apple silicon macOS only, omitting Windows, Intel macOS, JVM musl, PyPy, free-threaded Python, and WebAssembly; CLI binaries require host `ca-certificates`. | [Items 44, 58, 59, 60](../ROADMAP.md) |
| Python and JVM limits | Python mapping runs omit cancellation/timeouts and async admin/bulk ops remain open. Jena Java functions execute in ARQ rather than natively, and JVM algorithm write-backs can leave partial batches on failure. | [Items 8, 25, 58, 404](../ROADMAP.md) |
| Cross-binding parity | Node.js/JVM omit view and live-query APIs; Python/Node.js/JVM omit durable job handles and query-time reasoning settings; Python/Node.js omit kept-classification selectors; Python/JVM omit stored updates (JVM also omits list params). | [Items 425, 901, 913, 1339, 1355](../ROADMAP.md) |
| Ownership, plans, and controls | Worker-mediated branch ownership checks, reusable parameterized plans, per-call binding overhead, Node.js query/export controls, and unified control-phase test hooks remain open. | [Items 32, 33, 329, 405, 754](../ROADMAP.md) |

## Roadmap

Core design specifications for this area are [P01](../specs/P01-python-bindings.md), [P02](../specs/P02-rust-client.md), [P03](../specs/P03-query-extensions.md), [P04](../specs/P04-jvm-bindings/SPEC.md), [P05](../specs/P05-node-bindings.md), and [P06](../specs/P06-library-admin-api.md). The central [roadmap](../ROADMAP.md#completion-paths-for-partially-complete-specs) owns priorities and dependencies, and binding measurements live in [docs/benchmarks/bindings/RESULTS.md](../benchmarks/bindings/RESULTS.md).
