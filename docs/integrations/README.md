---
description: Embedding Sparkles in Rust, Python, JVM and Node.js applications, the Rust and TypeScript HTTP clients, GraphQL, and tabular and RML mappings.
---

# Libraries and integrations

Sparkles embeds directly inside Rust, Python, JVM (Apache Jena), and Node.js applications without a separate server, alongside native Rust (`sparkles-client`) and TypeScript (`@sparkles-rdf/client`) HTTP clients for remote endpoints. The [capability matrix](../CAPABILITIES.md#capability-status) records delivery status for each area, and [ARCHITECTURE.md](../ARCHITECTURE.md#library-boundaries-and-entry-points) outlines the crate boundaries.

```mermaid
flowchart TD
    core["Embedded Rust Core (sparkles)"]
    core --> py["Python (sparkles, rdflib, aio)"]
    core --> jvm["JVM and Apache Jena (sparkles-jena)"]
    core --> node["Node.js (Node-API, RDF/JS, Comunica)"]
    core --> ffi["C FFI (sparkles-ffi)"]
    core --> maps["Tabular and RML Mappings (R2RML, RML, CSVW)"]
    core --> git["Git Sync and Durable Imports"]
    http["Remote Sparkles or Fuseki Server"] --> rclient["Rust HTTP Client (sparkles-client)"]
    http --> tclient["TypeScript HTTP Client (@sparkles-rdf/client)"]
```

| Surface | Package or crate | Highlights |
|---|---|---|
| Rust embedded | `sparkles` | Full engine, query builder, catalog, typed handles, and `Control` cancellation. |
| Rust HTTP client | `sparkles-client` | Async (Tokio) and blocking SPARQL, Graph Store, and typed Sparkles admin APIs. |
| Python | `sparkles` (`crates/sparkles-py`) | GIL-releasing sync and `sparkles.aio` async APIs, `rdflib` store plugin, and abi3 wheels. |
| JVM (Apache Jena) | `sparkles-jena` | Jena `DatasetGraph`, transactions, Fuseki assembler, TDB2 import, and `jena-ontapi` bridge. |
| Node.js and TypeScript | `@sparkles-rdf/engine`, `@sparkles-rdf/client` | Node-API native addon with RDF/JS terms, Comunica source, and Fetch HTTP client. |

## Libraries and bindings

All embedded bindings run the same Rust storage and query engine in process. Thread teardown preserves query callback family checks and the visibility limits of captured callback views.

### Language APIs

* **Rust embedded (`sparkles`):** `sparkles::Dataset` exposes the full engine and `sparkles::querybuilder`, automatically installing dataset write guards, RDFS on read, stored queries, and GraphQL schemas on open ([USAGE.md](../USAGE.md#embedding-the-library), [P06](../specs/P06-library-admin-api.md)). Sub-handles manage snapshots, history, indexes, settings, reasoning, validation, GraphQL, and backups under one `Control`, while `Catalog` coordinates multiple datasets. Optional crates enable via Cargo features or `full`.
* **Python (`sparkles`, `crates/sparkles-py`):** Ships abi3 wheels for CPython 3.10+ on Linux and macOS covering streaming file-object bulk loads, SPARQL, transactions, history, search, reasoning, validation, an `rdflib` plugin, and query builder ([USAGE.md](../USAGE.md#python), [P01](../specs/P01-python-bindings.md)). Calls release the GIL and honor `Ctrl-C`, while `sparkles.aio` adds async queries, cursors, and transactions. Branch administration refuses with a conflict when the calling thread holds an open write transaction on that branch.
* **JVM and Apache Jena (`sparkles-jena`):** Implements Jena's `DatasetGraph` with native query and update execution (falling back to ARQ when needed), bulk loads, history, typed admin, Fuseki assembler, TDB2 import, and `algorithms()` handles ([USAGE.md](../USAGE.md#jvm-apache-jena), [P04](../specs/P04-jvm-bindings/SPEC.md)). Passes Jena's contract tests for datasets, graphs, transactions, updates, and prefixes.
* **Node.js and TypeScript (`@sparkles-rdf/*`):** `@sparkles-rdf/engine` embeds Sparkles via Node-API with cached RDF/JS term handles, lazy row decoding, bounded async streams, transactions, and a Comunica source ([USAGE.md](../USAGE.md#javascript-and-typescript), [P05](../specs/P05-node-bindings.md)). `@sparkles-rdf/client` provides streaming SPARQL, Graph Store, and typed HTTP admin over Fetch via `@sparkles-rdf/common`.
* **Rust HTTP client (`crates/sparkles-client`):** Async (Tokio) and blocking clients speaking SPARQL 1.1 and Graph Store protocols to Sparkles, Fuseki, QLever, Oxigraph, or Wikidata, streaming `oxrdf` terms with cancellation, deadlines, and `Retry-After` handling without retrying uncertain writes ([USAGE.md](../USAGE.md#rust-client), [P02](../specs/P02-rust-client.md)). Typed Sparkles admin methods return forward-compatible generated models preserving unknown fields in `extra`, alongside legacy untyped JSON helpers.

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

Admin routes without typed methods still use `call_json`. Typed change feeds, clones, merges, search, reasoning, validation, settings, proactive rate-limit pacing, and isolated credential tests remain tracked under roadmap [item 47](../ROADMAP-DETAILS.md#tier-5-backlog).

### Bindings and packaging

| Area | Current limitation | Roadmap |
|---|---|---|
| Publication and platforms | Packages are unpublished on public registries. Builds target Linux (`x86_64`, `arm64`) and Apple silicon macOS only, omitting Windows, Intel macOS, JVM musl, PyPy, free-threaded Python, and WebAssembly; CLI binaries require host `ca-certificates`. | [Items 44, 58, 59, 60](../ROADMAP-DETAILS.md#contents) |
| Python and JVM limits | Python mapping runs omit cancellation/timeouts and async admin/bulk ops remain open. Jena Java functions execute in ARQ rather than natively, and JVM algorithm write-backs can leave partial batches on failure. | [Items 8, 25, 58, 404](../ROADMAP-DETAILS.md#contents) |
| Cross-binding parity | Node.js/JVM omit view and live-query APIs; Python/Node.js/JVM omit durable job handles and query-time reasoning settings; Python/Node.js omit kept-classification selectors; Python/JVM omit stored updates (JVM also omits list params). | [Items 425, 901, 913, 1339, 1355](../ROADMAP-DETAILS.md#contents) |
| Ownership, plans, and controls | Worker-mediated branch ownership checks, reusable parameterized plans, per-call binding overhead, Node.js query/export controls, and unified control-phase test hooks remain open. | [Items 32, 33, 329, 405, 754](../ROADMAP-DETAILS.md#contents) |

## Roadmap

Core design specifications for this area are [P01](../specs/P01-python-bindings.md), [P02](../specs/P02-rust-client.md), [P03](../specs/P03-query-extensions.md), [P04](../specs/P04-jvm-bindings/SPEC.md), [P05](../specs/P05-node-bindings.md), and [P06](../specs/P06-library-admin-api.md). The central [roadmap](../ROADMAP.md#completion-paths-for-partially-complete-specs) owns priorities and dependencies, and binding measurements live in [docs/benchmarks/bindings/RESULTS.md](../benchmarks/bindings/RESULTS.md).
