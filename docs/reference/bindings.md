---
description: Reference for Sparkles embedded libraries and HTTP clients across Rust, Python, JVM (Apache Jena), and JavaScript/TypeScript.
---

# Language bindings and clients

Sparkles exposes the storage and SPARQL engine both in-process and over HTTP. Choose an
embedded library when one application process owns the database directory or runs an
in-memory store. Choose an HTTP client when a `sparkles serve` process owns the directory
and enforces authentication, rate limits, and multi-client concurrency.

| Language | Embedded library | HTTP client | Runtime requirement |
|---|---|---|---|
| Rust | `sparkles` | `sparkles-client` | Rust toolchain (Tokio optional via `blocking` feature) |
| Python | `sparkles` (`sparkles.aio`, `rdflib` store) | Standard HTTP or MCP | CPython 3.10 or later (abi3 wheel) |
| JVM | `sparkles-jena` (`DatasetGraphSparkles`) | Apache Jena `RDFConnection` | Java 17 or later (Jena 5.6 / 6.2) |
| JavaScript / TypeScript | `@sparkles-rdf/engine` | `@sparkles-rdf/client` | Node.js 22.12 or later (or browser Fetch/Streams for client) |

All packages are built from this repository rather than published to public package
registries. For worked tutorials and advanced recipes, see
[Embedded libraries and clients](../USAGE.md#embedded-libraries-and-clients).

## Rust (`sparkles` and `sparkles-client`)

The `sparkles` crate embeds the engine directly, while `sparkles-client` talks to
Sparkles or any standard SPARQL 1.1 server over HTTP without depending on the engine
crate.

### Installation and build

Add `sparkles` for embedded storage or `sparkles-client` for remote access from the
repository workspace or Git URL:

```toml
[dependencies]
sparkles = { git = "https://github.com/kclejeune/sparkles" }
sparkles-client = { git = "https://github.com/kclejeune/sparkles" }
```

The `sparkles` library leaves allocator choice to the caller. `sparkles-client` builds
with Tokio async support and the default `blocking` feature (`sparkles_client::blocking::Client`).

### Entry points and handles

- **Embedded (`sparkles`):** `Dataset::open("mydb")` opens or creates a persistent store;
  `Dataset::memory()` creates an in-memory store; `Catalog` manages multiple named
  datasets in the server directory layout.
- **HTTP (`sparkles-client`):** `Client::builder(url).saved_credentials().build()` (or
  `Client::from_env()`) creates a client; `client.dataset("name")` returns a dataset
  handle; `Endpoint::new(url)` and `Endpoint::fuseki(base, name)` target plain SPARQL 1.1
  and Fuseki servers.

### Query, update, and transaction API

| Operation | Embedded (`sparkles`) | HTTP (`sparkles-client`) |
|---|---|---|
| SPARQL queries | `ds.query`, `ds.select`, `ds.ask`, `ds.construct`, `ds.query_with` | `ds.query`, `ds.select`, `ds.ask`, `ds.construct`, `ds.query_with` |
| Streaming cursors | `ds.select_cursor`, `ds.select_cursor_with` (batched, default 4,096 rows / 1 MiB IDs) | `QueryResults::Solutions` and `QueryResults::Graph` stream over HTTP; dropping cancels the query |
| Updates and batches | `ds.update`, `ds.transaction(\|tx\| ...)` (commits on `Ok`, rolls back on `Err`) | `ds.update`, `ds.batch().…commit()` (single atomic HTTP request) |
| Bulk load and Graph Store | `ds.load_file`, `ds.load_str`, `ds.load_bytes`, `ds.dump` | `ds.get_graph`, `ds.put_graph`, `ds.post_graph`, `ds.delete_graph`, `ds.upload` |
| Fluent builders | `sparkles::querybuilder` (`SelectBuilder`, `UpdateBuilder`) | Standard SPARQL strings and `ds.run_stored(name, params)` |

### Cross-binding features

The `sparkles` crate enables no optional Cargo features by default. Embedded
`Dataset::open` automatically loads RDFS-on-read settings, stored queries, and reasoning
records; loading persisted write-time validation guards (`validation.json`) or GraphQL
schemas requires enabling the matching Cargo features (`shacl`, `shex`, `graphql`, or
`full`). If a database configures a validation guard whose feature is not enabled (or
whose guard is missing), writes are blocked with `Error::GuardMissing` (`guard-missing`).
Start from `ds.query_options()` to override dataset defaults for a single query.
`sparkles` also supports custom scalar functions, aggregates, and property functions,
transport-free `sparkles::agent_memory::AgentMemory`, `ds.reasoning().run` (with the
`reasoning` feature), `sparkles_shacl::validate`, and `sparkles_shex::validate`.
`sparkles-client` supports `At::Commit(n)` point-in-time reads, ETag preconditions
(`WriteOptions::new().if_match`), `client.wait_for_task`, and `client.call_json` for any
admin route.

### Ownership, locking, and errors

Opening a persistent directory acquires `sparkles.lock`. Every fallible embedded call
returns `sparkles::Error` with a stable kebab-case `Error::code()` and a canonical
`sparkles::error_class::ErrorCategory` shared across the Python, JVM, and Node.js bindings
(`locked`, `sparql-syntax`, `rdf-parse`, `timeout`, `cancelled`, `budget-exceeded`,
`rejected`, `guard-missing`, `history-gone`, `precondition-failed`, `storage-full`,
`poisoned`, `writer-busy`). `sparkles-client` retries connection errors, `429`, and `503` with
`Retry-After` three times by default and refuses to send credentials over plain HTTP to
non-loopback hosts unless `allow_insecure_http()` is set. See
[Library errors](../USAGE.md#library-errors) and [Rust client](../USAGE.md#rust-client).

## Python (`sparkles`, `sparkles.aio`, and `rdflib`)

The Python package embeds the native engine through PyO3 and maturin, exposing both
synchronous and `asyncio` APIs plus an `rdflib` store plugin.

### Installation and build

Build and install the abi3 wheel for CPython 3.10 or later from the repository:

```sh
mise run py:build
pip install target/wheels/sparkles_rdf-*.whl
# Or build with Nix: nix build .#sparkles-py
```

Type stubs live in `crates/sparkles-py/python/sparkles/_sparkles.pyi` and
`crates/sparkles-py/python/sparkles/aio.pyi`.

### Entry points and handles

- **Synchronous:** `sparkles.Dataset()` creates an in-memory store;
  `sparkles.Dataset("mydb")` opens a persistent directory. Options include
  `union_default_graph` and `group_commit`.
- **Asynchronous:** `sparkles.aio.Dataset("mydb")` opens lazily on its first awaited call
  or `async with` entry. Each async dataset runs native submissions on one worker bound to
  its event loop.
- **rdflib:** Register and open Sparkles as an `rdflib` store backend for standard
  `Graph` and `Dataset` operations while delegating SPARQL queries to the Sparkles engine.

### Query, update, and transaction API

| Operation | Synchronous (`sparkles`) | Asynchronous (`sparkles.aio`) |
|---|---|---|
| Queries | `ds.query(q)`, `ds.select(q)`, `ds.ask(q)` | `await ds.query(q)`, `await ds.select(q)`, `await ds.ask(q)` |
| Bounded cursors | Iterator results and term access (`row["name"]`, `row[0]`, `row.as_dict()`) | `async with (await ds.select_cursor(q, batch_rows=256, batch_bytes=1 << 20)) as cursor:` and `graph_cursor` |
| Updates and transactions | `ds.update(u)`, `with ds.transaction() as tx:` | `await ds.update(u)`, `async with ds.transaction(timeout=5) as tx:` |
| Loading and administration | `ds.load(path="data.ttl.gz")`, `ds.load(path="people.csv", base_iri=..., key=...)`, `ds.dump("dump.rt.gz")` | Full 26-handle `Dataset` parity (`graph`, `forms`, `agent_memory`, `evidence`, `ontology`, `jobs`, `gate`, `views`, `graphql`, and more) plus async `load_files`, `apply_patch`, `clone_to`, `clone_to_memory`, and `backups` |

### Cross-binding features

The Python binding exposes native `NamedNode`, `Literal`, `Quad`, `Triple`, and
`Variable` terms, catalog and administration handles, point-in-time reads, named
snapshots, clones, full-text and vector search indexes, write-time validation guards, and
the fluent query builder.

### Ownership, locking, and errors

Persistent directories hold `sparkles.lock` while open. Close retained async cursors and
transactions with `async with` or `await cursor.aclose()`, and call `await ds.aclose()`
before reopening a persistent directory. Native calls release the GIL so multiple Python
threads can query concurrently; `CancelToken` (`cancel=`) cancels work from another thread
and Ctrl-C raises `KeyboardInterrupt`.

All engine exceptions inherit from `sparkles.SparklesError` and standard Python bases:
`SparqlSyntaxError` and `RdfSyntaxError` (`SyntaxError`), `InvalidInputError`
(`ValueError`), `UnsupportedError` (`NotImplementedError`), `QueryTimeoutError`
(`TimeoutError`), `StorageError` and `DatasetLockedError` (`OSError`), `NotFoundError`
(`LookupError`), `ConflictError`, `BudgetExceededError`, `CancelledError`,
`PermissionDeniedError`, `ServiceError`, and `WriteRejectedError`. See
[Python](../USAGE.md#python).

## JVM (`sparkles-jena`)

`sparkles-jena` embeds the engine behind Apache Jena's `DatasetGraph` interface via
`crates/sparkles-ffi`, UniFFI, and JNA so existing Jena and Fuseki applications can adopt
Sparkles with minimal changes.

### Installation and build

Requires Java 17 or later (tested with Jena 5.6 on Java 17 and Jena 6.2 on Java 21):

```sh
mise run jvm:build            # jvm/sparkles-jena/build/libs/sparkles-jena-0.1.0.jar
# Or build with Nix: nix build .#sparkles-jena
```

The SDK depends on `sparkles-jena-natives`, `jena-arq`, JNA, the Kotlin standard library,
and JSpecify (`sparkles-jena-all` bundles dependencies for Fuseki). Override native
extraction with `-Dsparkles.native.dir` or `-Dsparkles.native.path`. On Java 24 and later,
pass `--enable-native-access=ALL-UNNAMED`.

### Entry points and handles

`SparklesDatasets.open(Path.of("DB"))` opens or creates a persistent
`DatasetGraphSparkles`, and `SparklesDatasets.memory()` creates an in-memory instance.
Wrap it with `DatasetFactory.wrap(dsg)` for standard Jena `Dataset` and `Model` APIs.
Configure behaviour with `SparklesOptions.builder()` (`unionDefaultGraph`, `fallback`
`AUTO|NEVER|ALWAYS`, `blankNodeLabels` `DATASET|TRANSACTION`, `autocommit`, `readOnly`,
`outboundPolicy` `OPEN|SERVER`, and `termCacheSize` defaulting to `262,144`).

### Query, update, and transaction API

- **Transactions:** Supports Jena `begin`, `commit`, `abort`, `end`, `READ_PROMOTE`, and
  `READ_COMMITTED_PROMOTE`. Write transactions buffer `add` and `delete` operations in
  batches of 4,096 and flush before reads and on commit. Calling `add` or `delete` outside
  a transaction throws `JenaTransactionException` unless `autocommit(true)` is configured.
- **Queries and updates:** `QueryExecution` and `UpdateExecution` run inside Sparkles'
  planner and executor, falling back to ARQ automatically when a query uses a Java-only
  extension function (unless `fallback(NEVER)` is set). `dsg.loadFiles(paths)` runs a
  single bulk commit, `dsg.containsAll(quads)` batches membership checks, and
  `dsg.lastReceipt()` returns the calling thread's last `CommitReceipt`.

### Cross-binding features

`DatasetGraphSparkles` provides catalog, history, snapshot, and Fuseki assembler support,
TDB2 import (requiring `jena-tdb2` on the classpath), and ontology classification reads
via `dsg.ontology().keptClassification()`, `keptAxioms`, `keptEntity`, and `classify`.
Unlike TDB2, Sparkles preserves original literal lexical forms, skips empty write commits,
and aborts the enclosing transaction on a failed SPARQL Update.

### Ownership, locking, and errors

Multiple opens of the same path inside one JVM share one native dataset handle and release
`sparkles.lock` when the last handle closes. Opening a directory held by another process
throws `SparklesDatasetLockedException`. Always close or exhaust `find` iterators so they
do not pin old commits. Native query memory sits outside the JVM heap (`-Xmx`) and is
bounded by `Sparkles.MAX_MEMORY_BYTES`.

Exceptions extend standard Jena classes and implement `SparklesError`:
`SparklesQueryParseException` (`QueryParseException`), `SparklesRiotException`
(`RiotException`), `QueryCancelledException`, `SparklesBudgetExceededException` and
`SparklesUnsupportedException` (`QueryExecException`), `SparklesTransactionException`
(`JenaTransactionException`), and `SparklesStorageException` and
`SparklesDatasetLockedException` (`JenaException`). See
[JVM (Apache Jena)](../USAGE.md#jvm-apache-jena).

## JavaScript and TypeScript (`@sparkles-rdf/engine` and `@sparkles-rdf/client`)

Sparkles provides three ES modules: `@sparkles-rdf/engine` for embedded Node.js access,
`@sparkles-rdf/client` for HTTP access from Node.js or browsers, and `@sparkles-rdf/common`
for shared types and the `SparqlDataset` interface.

### Installation and build

Requires Node.js 22.12 or later (or a browser with Fetch and Web Streams for the client):

```sh
mise run node:build
# Or build npm archives with Nix: nix build .#sparkles-node
```

Set `SPARKLES_NODE_NATIVE` to override the compiled `.node` addon loaded by
`@sparkles-rdf/engine`.

### Entry points and handles

- **Embedded (`@sparkles-rdf/engine`):** `Dataset.memory()` creates an in-memory store;
  `await Dataset.open(path)` opens a persistent store (accepting `groupCommit: false` to
  disable group commit).
- **HTTP (`@sparkles-rdf/client`):** `new SparklesClient('http://127.0.0.1:3030')` creates
  a client; `client.dataset('books')` or `client.dataset('books', 'branch')` selects a
  dataset and optional branch.

### Query, update, and transaction API

| Operation | Embedded (`@sparkles-rdf/engine`) | HTTP (`@sparkles-rdf/client`) |
|---|---|---|
| Queries | `await ds.select(q)` (async iterable rows with `row.get('var')?.value`) | `await books.select(q)` (streams HTTP body; closes on iteration end or `break`) |
| Updates | `await ds.update(u)` | `await books.update(u)` |
| Transactions and batches | Embedded transactions read pending changes and roll back on error or timeout | Remote batches combine writes into one HTTP request; callbacks cannot query pending changes |
| Bulk loads | `await ds.load({ path })` | Graph Store and upload methods on dataset handle |

### Cross-binding features

Both packages re-export `@sparkles-rdf/common`, sharing the `SparqlDataset` interface, `factory`, `Bindings`, and `CommitReceipt` types, and using `bigint` for commit numbers and quad counts in typed receipts. Code written against `SparqlDataset` runs unchanged against either an embedded `Dataset` or a `RemoteDataset` returned by `SparklesClient.dataset()`:

```ts
import { factory, type SparqlDataset } from '@sparkles-rdf/common';
import { Dataset } from '@sparkles-rdf/engine';
import { SparklesClient } from '@sparkles-rdf/client';

async function countBooks(ds: SparqlDataset): Promise<string | undefined> {
  const rows = await ds.select('SELECT (COUNT(*) AS ?n) { ?s <https://example.org/title> ?o }');
  try {
    const [row] = await rows.toArray();
    return row?.get('n')?.value;
  } finally {
    await rows.close();
  }
}

const title = factory.literal('A book');
const local = Dataset.memory();
await local.update(`INSERT DATA { <https://example.org/book> <https://example.org/title> ${title} }`);
console.log(await countBooks(local));
await local.close();

const remote = new SparklesClient('http://127.0.0.1:3030').dataset('books');
console.log(await countBooks(remote));
```

`@sparkles-rdf/engine` integrates with RDF/JS data models, standalone parsing, search indexes, and backup policies. `@sparkles-rdf/client` provides Graph Store helpers, authentication, generated administration methods, and support for plain SPARQL 1.1 endpoints.

### Ownership, locking, and errors

The Node.js native addon uses the system allocator rather than mimalloc. Always close
embedded datasets with `await ds.close()` (for example in a `finally` block) and close
result iterators when stopping early so native handles and `sparkles.lock` are released
promptly. On HTTP writes whose response is lost due to a disconnect, inspect commit
history before retrying. See [JavaScript and TypeScript](../USAGE.md#javascript-and-typescript).
