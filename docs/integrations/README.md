---
description: Embedding Sparkles in Rust, Python, JVM and Node.js applications, the Rust and TypeScript HTTP clients, GraphQL, and tabular and RML mappings.
---

# Libraries and integrations

Choose an embedded binding when one application process owns the dataset directory, and an
HTTP client when `sparkles serve` holds the lock. Core support is complete across Rust,
Python, JVM and Node.js bindings plus Rust and TypeScript HTTP clients, all built from
source. Transaction boundaries, admin coverage and Jena fallback vary by binding, and
browser WebAssembly is not supported.

```mermaid
flowchart TD
    web["UI or HTTP client"] -->|"HTTP"| server["Sparkles server"]
    tools["MCP host"] -->|"Streamable HTTP"| server
    server -->|"In process"| engine["Rust engine"]
    app["Embedded app"] -->|"In process"| engine
    engine --> store["Dataset and sparkles.lock"]
```

Once a server owns `books`, HTTP clients query it over the network
([getting started](../GETTING-STARTED.md#first-dataset-over-http-and-the-web-ui)) and MCP
hosts connect over Streamable HTTP when MCP is enabled ([over HTTP](../USAGE.md#over-http)).
A standalone stdio MCP process opens the store directly
([MCP server](../USAGE.md#mcp-server-llm-agents)).

## Libraries and bindings

Sparkles separates in-process bindings from remote HTTP clients
([library boundaries](../ARCHITECTURE.md#library-boundaries-and-entry-points),
[API reference](../reference/bindings.md)).

### Language APIs

| Caller | Embedded library | HTTP client |
|---|---|---|
| Rust | [`sparkles`](../USAGE.md#embedding-the-library): `Dataset`, `Catalog` | [`sparkles-client`](../USAGE.md#rust-client): Tokio and blocking |
| Python | [`sparkles`](../USAGE.md#python): CPython 3.10+ abi3, `sparkles.aio`, rdflib | Any SPARQL client |
| Java / Kotlin | [`sparkles-jena`](../USAGE.md#jvm-apache-jena): Jena `DatasetGraph`, Java 17+ | Jena remote client |
| JS / TS | [`@sparkles-rdf/engine`](../USAGE.md#javascript-and-typescript): Node-API, Node 22.12+ | [`@sparkles-rdf/client`](../../js/client/README.md): Fetch and Streams |

Python releases the GIL during engine calls, Node.js streams rows lazily, and the JVM
binding falls back to ARQ for functions that only Jena knows. Both HTTP clients support standard
SPARQL and Graph Store endpoints plus typed Sparkles admin calls. The Rust client honors
cancellation, deadlines and `Retry-After` without retrying uncertain writes.

The Rust library, the TypeScript client and the OpenAPI description define one [read receipt](../API.md#read-receipts) type, which records the commit, reasoning, completeness and limits of an answer. SPARQL queries and Graph Store reads return one with `receipt=true`, and [item 1771](../ROADMAP-DETAILS.md#tier-5-backlog) tracks the other read routes.

The CLI and Rust client share [streaming writes](../USAGE.md#graph-store-uploads-and-the-admin-api).
Each request carries one RDF document, one multipart upload or one RDF Patch transaction.
Readers and term streams are single-use unless a replay staging budget is configured.

### Shared cross-binding capabilities

- **Batch membership:** `contains_all` (Rust, Python), `containsAll` (JVM) and `hasAll`
  (Node.js) test quads against one snapshot in order ([Python](../USAGE.md#python)).
- **Query functions (Rust and JVM):** applications register scalar functions and aggregates
  that the engine calls with batches of rows ([Rust](../USAGE.md#registered-scalar-functions),
  [Java](../USAGE.md#java-query-functions)). Python and Node.js have no such registry, and
  the JVM has none for property functions.
- **Dump controls:** a dump in Python, the JVM and Node.js can be cancelled while it is
  written. Node.js dumps and query byte streams also take a deadline, `maxBytes` and
  `chunkBytes` ([Node.js](../../js/engine/README.md#loading-and-exporting-rdf)).
- **Algorithm statistics:** Python and Node.js accept an `at` selector on snapshot stats;
  Python, Node.js and JVM transaction handles include uncommitted writes via the same
  native snapshot path.
- **Async Python and platforms:** [`sparkles.aio`](../USAGE.md#async-datasets-and-cursors)
  covers all 26 `Dataset` handles, `TxnWorker` transactions, bulk loads, patches, clones
  and backups. [Release builds](../DEVELOPMENT.md#releases) target x64 and arm64 on Linux,
  macOS and Windows, plus Alpine for Python and Node.js.
- **Mappings (Python and Rust):** `run_mapping` / `mappings.run` in Python and
  `run_mapping_with` / `StoredMappings::run` in Rust execute R2RML, RML and YARRRML
  mappings.
- **Mappings (JVM and Node.js):** `mappings()` on the JVM and `mappings` in Node.js run
  the same mapping formats. All four bindings support cancellation and deadlines, with
  SQLite and Parquet sources off by default.
- **Ontology (Python and Node.js):** Python `Dataset.ontology` returns frozen hashable
  `Axiom` objects, and Node.js `dataset.ontology` returns commit-pinned pages of ontology
  JSON ([API.md](../API.md#ontology)).
- **Ontology (JVM and classification):** `DatasetGraphSparkles.ontology()` returns
  transactional `SparklesOnt.model` (`OntModel`) views. All four native bindings expose
  kept-classification selectors ([OWL 2](../reasoning/owl-classification.md#owl-2-ontologies)).
- **Agent memory and errors:** Embedded agent memory runs through transport-free
  `AgentMemory` in the `sparkles` crate so Python and Node.js avoid depending on
  `sparkles-mcp`. Every binding maps errors through `ErrorCategory`.
- **Evidence handles:** Python, Node.js and JVM expose `.evidence` for settings, holds,
  resolution, proposals, reviews, withdrawals, states, identities,
  [validity projections](../ai/graphrag-and-ingestion.md#valid-time-profile) and
  dependents ([evidence spec](../specs/C25-evidence-and-assessments.md#evidence-operations-in-the-bindings)).
  Calls default to local single-dataset scope with optional `at` history, open-transaction
  guards and typed refusal codes such as `profile-managed-graph`.
- **Arrow export (Python):** Python SELECT results are [typed Arrow streams](../USAGE.md#arrow-export) that pyarrow, Polars and DuckDB read, with native columns where they are exact, dictionary-encoded IRIs and terms, and an N-Triples text mode. The export needs `pyarrow`, and the other bindings have none.
- **Projection export (Python):** [`export_projection`](../USAGE.md#projection-export) gives the nodes and edges of a graph projection as Arrow tables, and `sparkles.projections` registers them in DuckDB or writes Parquet files.

### Runtime ownership, locking, and recovery

- **Exclusive lock:** Persistent stores and `BranchSet` hold `sparkles.lock` until all
  handles drop; in-memory branches take no lock. Shutdown flushes embeddings and unwinds
  panicking callbacks. Deletes, renames and swaps require exclusive ownership
  (`Catalog::defer` queues post-disposal callbacks).
- **Recovery and versions:** Managed deletes reconcile via `delete.json`
  ([interrupted deletes](../operations/README.md#interrupted-dataset-deletes)), and catalog
  open isolates damaged datasets ([startup](../API.md#startup)). Native libraries and JVM
  JARs must match versions ([compatibility](../DEVELOPMENT.md#api-compatibility)).

## Configuration and usage

See [Rust](../USAGE.md#embedding-the-library), [Python](../USAGE.md#python),
[JVM](../USAGE.md#jvm-apache-jena), [Node.js](../USAGE.md#javascript-and-typescript),
[Rust client](../USAGE.md#rust-client) and
[ENVIRONMENT.md](../ENVIRONMENT.md#bindings-web-ui-and-memory-import-adapters).
