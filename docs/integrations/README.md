---
description: Embedding Sparkles in Rust, Python, JVM and Node.js applications, the Rust and TypeScript HTTP clients, GraphQL, and tabular and RML mappings.
---

# Libraries and integrations

Sparkles embeds directly inside Rust, Python, JVM (Apache Jena), and Node.js applications without a separate server, alongside native Rust (`sparkles-client`) and TypeScript (`@sparkles-rdf/client`) HTTP clients for remote endpoints. The [capability matrix](../FEATURES.md#capability-status) records delivery status for each area.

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

#### Rust embedded library (`sparkles`)

`sparkles::Dataset` exposes the full engine alongside `sparkles::querybuilder` ([USAGE.md](../USAGE.md#embedding-the-library), [P06](../specs/P06-library-admin-api.md)). Opening a dataset installs its write-time validation, RDFS on read, stored queries, and GraphQL schema automatically just as the server does. Sub-handles manage snapshots, history, indexes, settings, schema reports, stored queries, reasoning, validation, GraphQL, and backups under one `Control` for cancellation and progress. A `Catalog` coordinates multiple datasets, clones, and restores. Optional capabilities (reasoner, validators, backups, GraphQL) are cargo features disabled by default and enabled together via `full`.

#### Python (`sparkles`, `crates/sparkles-py`)

Python bindings ship abi3 wheels for CPython 3.10+ on Linux and macOS ([USAGE.md](../USAGE.md#python), [P01](../specs/P01-python-bindings.md)). The package covers datasets, streaming file-object bulk loads without temporary copies, SPARQL, transactions, history, search indexes, reasoning, validation, an `rdflib` store plugin, and the query builder. Native calls release the GIL and honor `Ctrl-C`, while `sparkles.aio` adds async queries, bounded cursors, and transactions with owned cancellation and explicit async cleanup. Synchronous branch `get`, `update`, and `delete` refuse with a conflict if the calling thread holds a write transaction on that named branch without invalidating the transaction, and `branches.update` clears a note only on explicit `note=None`.

#### JVM and Apache Jena (`sparkles-jena`)

`sparkles-jena` implements Jena's `DatasetGraph` with transactions, native query and update execution (falling back to ARQ when needed), bulk loads, historical reads, dumps, typed administration, a Fuseki assembler, and TDB2 import ([USAGE.md](../USAGE.md#jvm-apache-jena)). The binding passes Jena's contract tests for datasets, graphs, transactions, updates, and prefixes. `DatasetGraphSparkles.algorithms()` manages named graph-algorithm projections, runs queries, returns statistics, and writes results in batched commits; callers close returned query executions, and a mid-write failure can leave earlier batches committed (roadmap [item 8](../ROADMAP.md)).

#### Node.js and TypeScript (`@sparkles-rdf/*`)

`@sparkles-rdf/engine` embeds Sparkles via Node-API with RDF/JS terms, bounded async results, streams, transactions, administration, and a Comunica source ([USAGE.md](../USAGE.md#javascript-and-typescript)). Repeated quad operations reuse cached term handles and result rows decode RDF/JS terms lazily. `@sparkles-rdf/client` provides streaming SPARQL, Graph Store operations, and typed HTTP administration over Fetch, sharing terms, results, and errors with the engine through `@sparkles-rdf/common`.

#### Rust HTTP client (`crates/sparkles-client`)

`sparkles-client` provides async (Tokio) and blocking clients speaking SPARQL 1.1 and Graph Store protocols to Sparkles, Fuseki, QLever, Oxigraph, or Wikidata, streaming results as `oxrdf` terms ([USAGE.md](../USAGE.md#rust-client), [P02](../specs/P02-rust-client.md)). Against Sparkles servers, the client adds point-in-time reads, stored queries, uploads, batches, commits, datasets, tasks, backups, statistics, and schema reports. Calls support cancellation and deadlines, honor `Retry-After` and `RateLimit` headers, and never retry writes with unknown outcomes.

Typed methods such as `dataset.schema_typed(None)`, `dataset.stats_typed(None)`, `put_stored_query_typed`, and typed history, snapshot, branch, and diff operations (including force and reparent branch deletion) return generated models (`SchemaSummary`, `DatasetStats`, `StoredQuery`, `BackupList`). Generated models preserve unknown fields in `extra`, keep enums as strings for forward compatibility, represent JSON integers as `i128`, and omit schema-bound enforcement while legacy untyped JSON methods remain unchanged.

### Shared cross-binding capabilities

| Capability | Cross-binding contract |
|---|---|
| Batch quad membership | Tests many quads against one snapshot in a single call, preserving input order via `Dataset::contains_all` (Rust), `Dataset.contains_all` (Python), `DatasetGraphSparkles.containsAll` (JVM), and `Dataset.hasAll` (Node.js) ([USAGE.md](../USAGE.md#python)). |
| R2RML, RML, and YARRRML mappings | Rust `Dataset::run_mapping_with` and `StoredMappings::run` pass `guard::WriteOptions` across conversion and publication; JVM `mappings()` and Node.js `mappings` support stored and inline runs with cancellation and deadlines (excluding SQLite and Parquet by default). |
| OWL 2 ontology handles | Python (`Dataset.ontology`), Node.js (`dataset.ontology`), and JVM (`DatasetGraphSparkles.ontology()`) expose summaries, axioms, profile checks, edits, removals, and commit diffs in `/$/ontology` JSON with cancellation and timeouts ([API.md](../API.md#ontology)). |
| Evidence settings and typed writes | Python (`Dataset.evidence`), Node.js (`Dataset.evidence`), and JVM (`DatasetGraphSparkles.evidence()`) expose settings, holds, resolution, proposals, reviews, withdrawals, claim states, identity resolution, and dependent lookups ([C25](../specs/C25-evidence-and-assessments.md#evidence-operations-in-the-bindings)). |

#### Mapping and ontology details

Rust `Dataset::run_mapping` and `RunOptions.check` remain conversion-only checks, while Python `Dataset.run_mapping` and `Dataset.mappings.run` do not accept cancellation tokens, timeouts, or `Ctrl-C`.

Python wraps ontology axioms in frozen hashable `Axiom` objects, and Node.js streams paged axioms as an async iterable pinned to the first page's commit. On the JVM, `SparklesOnt.model(dataset, graphIri, spec)` copies a graph in one native call into a Jena `OntModel` when the caller supplies a matching `org.apache.jena:jena-ontapi` dependency, committing writes atomically inside the thread's Sparkles write transaction and rolling back on abort. Like standard Jena in-memory models, `OntModel` instances require external locking across threads and do not observe commits from other handles. Native and JVM bindings provide dedicated kept-classification reads selecting assertion scope and EL mode; typed entity-report and axiom-list selectors in Python and Node.js are tracked in item 1339 ([OWL 2 ontologies](../reasoning/README.md#owl-2-ontologies)).

#### Embedded evidence contract

Embedded callers are trusted, default to principal `urn:x-sparkles:principal:local`, and allow call-level `branch`, `principal`, and `author` arguments to override JSON payload fields. Single-dataset resolution operates without a catalog, so cross-dataset stored-fact references return `evidence-unavailable`. Hold acquisition returns `{ created, hold }` and hold release returns a boolean.

Policy claim-state reads accept an optional `at` selector. Passing `at` opens a bound historical evidence view requiring activated configuration history and failing with `configuration-history-inactive` otherwise; omitting `at` reads a bound live view when history is active or falls back to the live head under current managed settings. Each binding maps managed-boundary and branch refusals to typed exception classes carrying stable refusal codes (`code` in Python and JVM, `details.code` in Node.js), including `profile-managed-graph` on ordinary updates, while enforcing closed-dataset and family-wide open-transaction guards.

### Runtime ownership, locking, and recovery

| Concern | Behaviour |
|---|---|
| Process lock and branch handles | Persistent stores and their `BranchSet` share `sparkles.lock` until every retained, removed, or retired branch handle drops. Callers release all handles before reopening a directory; in-memory branches need no file lock. |
| Shutdown flushing | Store shutdown finishes pending embedding record output even if a caller retains an `Embedder`, and panicking validation callbacks revoke retained writers and flush output before unwinding. |
| Catalog disposal and `Catalog::defer` | Deletions, renames, and backup swaps require exclusive ownership and fail safely if any alias remains, while in-place restores retry within a drain window. Re-entrant calls return `catalog-disposing`, and `Catalog::defer` queues post-disposal callbacks. |
| Failure recovery and UUID resolution | Post-close I/O errors verify the dataset UUID and `CURRENT` before reopening. Managed deletes journal intent in `delete.json` and recover under the process lock on startup ([interrupted deletes](../operations/README.md#interrupted-dataset-deletes)); `Catalog::open` isolates damaged datasets while serving healthy ones ([API.md](../API.md#startup)). |
| API compatibility | Covered package roots follow the [API compatibility policy](../DEVELOPMENT.md#api-compatibility). Native libraries and JVM JARs must match versions; public Rust and binding release checks remain planned (roadmap [item 60](../ROADMAP.md)). |

Built-in workers and cached branches hold revocable links so idle branches close cleanly, and close callbacks run after catalog lookup locks drop. `sparkles::evidence::resolve::Resolution` locates datasets and branches by UUID without opening cold branch stores; callers enforce access checks on current names first, and durable source holds keep referenced commits retained.

## Configuration and usage

| Topic | Reference |
|---|---|
| Embedded Rust library | [Embedding the library](../USAGE.md#embedding-the-library) |
| Python sync and async APIs | [Python](../USAGE.md#python), [Async datasets and cursors](../USAGE.md#async-datasets-and-cursors) |
| JVM and Apache Jena | [JVM (Apache Jena)](../USAGE.md#jvm-apache-jena) |
| JavaScript and TypeScript | [JavaScript and TypeScript](../USAGE.md#javascript-and-typescript) |
| Rust HTTP client | [Rust client](../USAGE.md#rust-client) |

## Known gaps

Each limit below cites the [central roadmap](../ROADMAP.md) item tracking it.

### Rust HTTP client

Administration routes without dedicated typed methods still use `call_json`. Typed change feeds, clones, merges, search, reasoning, validation, and settings methods, proactive rate-limit pacing, and isolated integration tests for environment and saved credentials remain planned (roadmap [item 47](../ROADMAP.md)).

### Bindings and packaging

| Area | Current limitation | Roadmap |
|---|---|---|
| Package publication and platforms | Python, JVM, and Node.js packages are unpublished on public registries. Workflows target Linux (`x86_64`, `arm64`) and Apple silicon macOS only, omitting Windows, Intel macOS, JVM musl, PyPy, free-threaded Python, and WebAssembly. | [Items 44, 58, 60](../ROADMAP.md) |
| System CA certificates | Server and CLI binaries load host system CA certificates on startup even for loopback commands like `sparkles ping`, failing in minimal images lacking `ca-certificates`. | [Item 59](../ROADMAP.md) |
| Python gaps | Mapping runs (`run_mapping`, `mappings.run`) lack cancellation, timeouts, and `Ctrl-C`. Async administration and bulk operations remain open beyond queries, updates, cursors, and transactions. | [Items 58, 404](../ROADMAP.md) |
| JVM and branch ownership | Java functions registered via Jena execute in ARQ rather than natively. Logical caller ownership checks for branch admin remain incomplete across Node.js manual transactions, raw FFI, nested dependencies, Python/Node.js listings, and deletion cleanup. | [Items 25, 754](../ROADMAP.md) |
| Cross-binding API parity | Node.js and JVM omit view and live-query APIs, Python, Node.js, and JVM omit durable job handles and query-time reasoning settings, Python and Node.js omit typed kept-classification selectors, Python omits stored updates, and JVM omits stored updates and list parameters. | [Items 425, 901, 913, 1339, 1355](../ROADMAP.md) |
| Plans, call overhead, and controls | Parameterized reusable plans, per-call binding overhead, Node.js query and export controls, and unified binding control-phase test hooks remain open. | [Items 32, 33, 329, 405](../ROADMAP.md) |

## Roadmap

Core design specifications for this area are [P01](../specs/P01-python-bindings.md), [P02](../specs/P02-rust-client.md), [P03](../specs/P03-query-extensions.md), [P04](../specs/P04-jvm-bindings/SPEC.md), [P05](../specs/P05-node-bindings.md), and [P06](../specs/P06-library-admin-api.md). Binding measurements live in [docs/benchmarks/bindings/RESULTS.md](../benchmarks/bindings/RESULTS.md).

The central [roadmap](../ROADMAP.md) owns priorities and dependencies, and its [completion paths](../ROADMAP.md#completion-paths-for-partially-complete-specs) cover items 8, 25, 32, 33, 44, 47, 58, 59, 60, 329, 404, 405, 425, 754, 901, 913, 1339, and 1355.
