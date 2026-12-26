---
description: Reference for Sparkles embedded libraries and HTTP clients across Rust, Python, JVM (Apache Jena), and JavaScript/TypeScript.
---

# Language bindings and clients

Embed a binding when one application process owns the database directory or runs an
in-memory store. Use an HTTP client when `sparkles serve` holds `sparkles.lock` and
enforces auth, rate limits and multi-client concurrency. Core support is complete across
all four languages, built from source rather than published to public registries.
Transaction boundaries, admin coverage and Jena fallback vary by binding.

| Language | Embedded library | HTTP client | Runtime requirement |
|---|---|---|---|
| Rust | `sparkles` | `sparkles-client` | Rust toolchain (Tokio optional via `blocking`) |
| Python | `sparkles` (`sparkles.aio`, `rdflib` store) | Standard HTTP or MCP | CPython 3.10 or later (abi3 wheel) |
| JVM | `sparkles-jena` (`DatasetGraphSparkles`) | Apache Jena `RDFConnection` | Java 17 or later (Jena 5.6 / 6.2) |
| JavaScript / TypeScript | `@sparkles-rdf/engine` | `@sparkles-rdf/client` | Node.js 22.12+ (Fetch and Streams in browsers) |

```mermaid
flowchart TD
    ui["UI or HTTP client"] -->|"HTTP / SPARQL"| srv["sparkles serve"]
    srv -->|"In process"| core["Rust engine"]
    rust["Rust, Python, JVM, Node.js bindings"] -->|"In process"| core
    core --> lock["Dataset and sparkles.lock"]
```

All four language bindings open the engine in process under `sparkles.lock`, whereas
HTTP clients route requests through `sparkles serve`.

`sparkles.build_info()`, `Sparkles.buildInfo()` on the JVM and `buildInfo()` in Node.js
return the [build report](../USAGE.md#inspect-a-build) of the loaded native library.

Worked tutorials and recipes live in
[Embedded libraries and clients](../USAGE.md#embedded-libraries-and-clients).

## Rust (`sparkles` and `sparkles-client`)

`sparkles` embeds the engine; `sparkles-client` calls Sparkles or any SPARQL 1.1 server
over HTTP without depending on the engine crate.

### Installation and build

```toml
[dependencies]
sparkles = { git = "https://github.com/kclejeune/sparkles" }
sparkles-client = { git = "https://github.com/kclejeune/sparkles" }
```

`sparkles` leaves allocator choice to the caller. `sparkles-client` builds with Tokio
async support and the default `blocking` feature (`sparkles_client::blocking::Client`).

### Entry points and handles

- **Embedded (`sparkles`):** `Dataset::open("mydb")` opens or creates a persistent store;
  `Dataset::memory()` creates an in-memory store; `Catalog` manages multiple named
  datasets.
- **HTTP (`sparkles-client`):** `Client::builder(url).saved_credentials().build()` or
  `Client::from_env()` creates a client; `client.dataset("name")` returns a handle;
  `Endpoint::new(url)` and `Endpoint::fuseki(base, name)` target plain SPARQL 1.1 and
  Fuseki servers.

### Query, update, and transaction API

| Operation | Embedded (`sparkles`) | HTTP (`sparkles-client`) |
|---|---|---|
| SPARQL queries | `ds.query`, `ds.select`, `ds.ask`, `ds.construct`, `ds.query_with` | `ds.query`, `ds.select`, `ds.ask`, `ds.construct`, `ds.query_with` |
| Streaming cursors | `ds.select_cursor`, `ds.select_cursor_with` (default 4,096 rows, 1 MiB IDs) | `QueryResults::Solutions` and `Graph` stream; dropping cancels |
| Updates and batches | `ds.update`, `ds.transaction(\|tx\| ...)` (commits on `Ok`) | `ds.update`, `ds.batch().…commit()` (single HTTP request) |
| Bulk load and Graph Store | `ds.load_file`, `ds.load_str`, `ds.load_bytes`, `ds.dump` | `ds.get_graph`, `put_graph`, `post_graph`, `delete_graph`, `upload` |
| Fluent builders | `sparkles::querybuilder` (`SelectBuilder`, `UpdateBuilder`) | SPARQL strings and `ds.run_stored(name, params)` |

### Cross-binding features

`sparkles` enables no optional Cargo features by default. `Dataset::open` loads
RDFS-on-read settings, stored queries and reasoning records automatically; persisted
write-time validation guards (`validation.json`) and GraphQL schemas need matching Cargo
features (`shacl`, `shex`, `graphql` or `full`). A missing guard or disabled feature
blocks writes with `Error::GuardMissing` (`guard-missing`). Override dataset defaults per
query from `ds.query_options()`. The crate also exposes custom scalar, aggregate and
property functions, transport-free `sparkles::agent_memory::AgentMemory`,
`ds.reasoning().run` (`reasoning` feature), `sparkles_shacl::validate` and
`sparkles_shex::validate`. `sparkles-client` supports `At::Commit(n)`, ETag
preconditions (`WriteOptions::new().if_match`) and `client.wait_for_task`. Its `Dataset`
has typed calls for [administration](../USAGE.md#graph-store-uploads-and-the-admin-api),
and `client.call_json` reaches the routes without one.

### Ownership, locking, and errors

Persistent stores acquire `sparkles.lock`. Fallible calls return `sparkles::Error` with
a kebab-case `Error::code()` and canonical `sparkles::error_class::ErrorCategory`
shared across bindings (`locked`, `sparql-syntax`, `rdf-parse`, `timeout`, `cancelled`,
`budget-exceeded`, `rejected`, `guard-missing`, `history-gone`, `precondition-failed`,
`storage-full`, `poisoned`, `writer-busy`). `sparkles-client` retries connection errors,
`429` and `503` with `Retry-After` three times by default, paces itself to the server's
[rate limits](../USAGE.md#rate-limits) with `ClientBuilder::rate_limit`, and refuses
credentials over plain non-loopback HTTP unless `allow_insecure_http()` is set. See
[Library errors](../USAGE.md#library-errors) and [Rust client](../USAGE.md#rust-client).

## Python (`sparkles`, `sparkles.aio`, and `rdflib`)

PyO3 and maturin expose synchronous and `asyncio` APIs plus an `rdflib` store plugin.

### Installation and build

```sh
mise run py:build
pip install target/wheels/sparkles_rdf-*.whl
# Or build with Nix: nix build .#sparkles-py
```

Type stubs live in `crates/sparkles-py/python/sparkles/_sparkles.pyi` and
`crates/sparkles-py/python/sparkles/aio.pyi`.

### Entry points and handles

- **Synchronous:** `sparkles.Dataset()` creates an in-memory store;
  `sparkles.Dataset("mydb")` opens a persistent directory (`union_default_graph`,
  `group_commit`).
- **Asynchronous:** `sparkles.aio.Dataset("mydb")` opens lazily on first awaited call or
  `async with`, running native work on one worker bound to the event loop.
- **rdflib:** registers Sparkles as an `rdflib` backend for `Graph` and `Dataset` while
  delegating SPARQL to the Sparkles engine.

### Query, update, and transaction API

| Operation | Synchronous (`sparkles`) | Asynchronous (`sparkles.aio`) |
|---|---|---|
| Queries | `ds.query(q)`, `ds.select(q)`, `ds.ask(q)` | `await ds.query(q)`, `select(q)`, `ask(q)` |
| Bounded cursors | Iterator rows (`row["name"]`, `row[0]`, `row.as_dict()`) | `async with (await ds.select_cursor(q, batch_rows=256, batch_bytes=1 << 20)) as cursor:` and `graph_cursor` |
| [Arrow export](../USAGE.md#arrow-export) | `pl.DataFrame(ds.select(q))`, `ds.select(q).arrow("ntriples")` | The same calls on the result of `await ds.select(q)` |
| [Projection export](../USAGE.md#projection-export) | `ds.algorithms.export_projection("people")`, then `.nodes` and `.edges` | `await ds.algorithms.export_projection("people")` |
| Updates and transactions | `ds.update(u)`, `with ds.transaction() as tx:` | `await ds.update(u)`, `async with ds.transaction(timeout=5) as tx:` |
| Loading and admin | `ds.load(path=...)`, `ds.dump("dump.rt.gz")` | All 26 `Dataset` handles plus `load_files`, `apply_patch`, `clone_to`, `clone_to_memory`, `backups` |

### Cross-binding features

Exposes native `NamedNode`, `Literal`, `Quad`, `Triple` and `Variable` terms, catalog and
admin handles, point-in-time reads, snapshots, clones, full-text and vector indexes,
write-time guards and the fluent query builder. Async handles cover `graph`, `forms`,
`agent_memory`, `evidence`, `ontology`, `jobs`, `gate`, `views` and `graphql`.

### Ownership, locking, and errors

Persistent directories hold `sparkles.lock`. Close retained async cursors and transactions
with `async with` or `await cursor.aclose()`, and call `await ds.aclose()` before
reopening. Native calls release the GIL; `CancelToken` (`cancel=`) cancels across
threads and Ctrl-C raises `KeyboardInterrupt`.

Exceptions inherit from `sparkles.SparklesError` and standard Python bases:
`SparqlSyntaxError` / `RdfSyntaxError` (`SyntaxError`), `InvalidInputError`
(`ValueError`), `UnsupportedError` (`NotImplementedError`), `QueryTimeoutError`
(`TimeoutError`), `StorageError` / `DatasetLockedError` (`OSError`), `NotFoundError`
(`LookupError`), `ConflictError`, `BudgetExceededError`, `CancelledError`,
`PermissionDeniedError`, `ServiceError` and `WriteRejectedError`. See
[Python](../USAGE.md#python).

## JVM (`sparkles-jena`)

`sparkles-jena` wraps Apache Jena's `DatasetGraph` via `crates/sparkles-ffi`, UniFFI and
JNA.

### Installation and build

Requires Java 17 or later (tested with Jena 5.6 on Java 17 and Jena 6.2 on Java 21):

```sh
mise run jvm:build            # jvm/sparkles-jena/build/libs/sparkles-jena-0.1.0.jar
# Or build with Nix: nix build .#sparkles-jena
```

Depends on `sparkles-jena-natives`, `jena-arq`, JNA, Kotlin stdlib and JSpecify
(`sparkles-jena-all` bundles the SDK, supporting libraries and native libraries for use
in Fuseki). Override native extraction with `-Dsparkles.native.dir` or
`-Dsparkles.native.path`. On Java 24+, pass `--enable-native-access=ALL-UNNAMED`.

### Entry points and handles

`SparklesDatasets.open(Path.of("DB"))` opens a persistent `DatasetGraphSparkles`;
`SparklesDatasets.memory()` creates an in-memory instance; `DatasetFactory.wrap(dsg)`
exposes `Dataset` and `Model`. `SparklesOptions.builder()` configures
`unionDefaultGraph`, `fallback` (`AUTO|NEVER|ALWAYS`), `blankNodeLabels`
(`DATASET|TRANSACTION`), `autocommit`, `readOnly`, `outboundPolicy` (`OPEN|SERVER`) and
`termCacheSize` (default `262,144`).

### Query, update, and transaction API

- **Transactions:** Jena `begin`, `commit`, `abort`, `end`, `READ_PROMOTE` and
  `READ_COMMITTED_PROMOTE`. Writes buffer `add`/`delete` in batches of 4,096 and flush
  before reads and on commit. Writes outside a transaction throw
  `JenaTransactionException` unless `autocommit(true)` is set.
- **Queries and updates:** `QueryExecution` and `UpdateExecution` run in Sparkles and
  fall back to ARQ for Java-only functions unless `fallback(NEVER)` is set.
  `dsg.loadFiles(paths)` runs one bulk commit, `dsg.containsAll(quads)` batches checks,
  and `dsg.lastReceipt()` returns the thread's last `CommitReceipt`.

### Cross-binding features

Includes catalog, history, snapshot, Fuseki assembler, TDB2 import (with `jena-tdb2` on
classpath) and ontology classification via `dsg.ontology().keptClassification()`,
`keptAxioms`, `keptEntity` and `classify`. Unlike TDB2, Sparkles preserves literal
lexical forms, skips empty write commits and aborts the enclosing transaction on a failed
SPARQL Update.

### Ownership, locking, and errors

Multiple opens of one path in one JVM share one handle and release `sparkles.lock` when
the last closes. Cross-process contention throws `SparklesDatasetLockedException`. Close
or exhaust `find` iterators so they do not pin old commits. Native query memory sits
outside `-Xmx` and is bounded by `Sparkles.MAX_MEMORY_BYTES`.

Exceptions extend Jena classes and implement `SparklesError`:
`SparklesQueryParseException` (`QueryParseException`), `SparklesRiotException`
(`RiotException`), `QueryCancelledException`, `SparklesBudgetExceededException` /
`SparklesUnsupportedException` (`QueryExecException`), `SparklesTransactionException`
(`JenaTransactionException`) and `SparklesStorageException` /
`SparklesDatasetLockedException` (`JenaException`). See
[JVM (Apache Jena)](../USAGE.md#jvm-apache-jena).

## JavaScript and TypeScript (`@sparkles-rdf/engine` and `@sparkles-rdf/client`)

Three ES modules cover embedded Node.js (`@sparkles-rdf/engine`), HTTP from Node.js or
browsers (`@sparkles-rdf/client`), and shared types (`@sparkles-rdf/common`).

### Installation and build

Requires Node.js 22.12 or later (Fetch and Web Streams in browsers for the client):

```sh
mise run node:build
# Or build npm archives with Nix: nix build .#sparkles-node
```

Set `SPARKLES_NODE_NATIVE` to override the `.node` addon loaded by
`@sparkles-rdf/engine`.

### Entry points and handles

- **Embedded (`@sparkles-rdf/engine`):** `Dataset.memory()` creates an in-memory store;
  `await Dataset.open(path)` opens a persistent store (`groupCommit: false` disables
  group commit).
- **HTTP (`@sparkles-rdf/client`):** `new SparklesClient('http://127.0.0.1:3030')`
  creates a client; `client.dataset('books')` or `client.dataset('books', 'branch')`
  selects dataset and optional branch.

### Query, update, and transaction API

| Operation | Embedded (`@sparkles-rdf/engine`) | HTTP (`@sparkles-rdf/client`) |
|---|---|---|
| Queries | `await ds.select(q)` (async iterable; `row.get('var')?.value`) | `await books.select(q)` (streams body; closes on end or `break`) |
| Updates | `await ds.update(u)` | `await books.update(u)` |
| Transactions and batches | Read pending changes; roll back on error or timeout | Combine writes into one request; no pending-read callbacks |
| Bulk loads | `await ds.load({ path })` | Graph Store and upload helpers |

### Cross-binding features

Both packages re-export `@sparkles-rdf/common` (`SparqlDataset`, `factory`, `Bindings`,
`CommitReceipt`, using `bigint` for commit numbers and quad counts). Code written
against `SparqlDataset` runs unchanged on local `Dataset` and remote `RemoteDataset`:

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

`@sparkles-rdf/engine` integrates with RDF/JS models, standalone parsing, search indexes
and backup policies. `@sparkles-rdf/client` adds Graph Store helpers, auth, generated
admin methods and plain SPARQL 1.1 support.

### Ownership, locking, and errors

The Node.js addon uses mimalloc for its own allocations by default. Close datasets with
`await ds.close()` (in `finally`) and close iterators stopped early to release native
handles and `sparkles.lock`. After a disconnected HTTP write, inspect commit history
before retrying. See [JavaScript and TypeScript](../USAGE.md#javascript-and-typescript).

## C (`libsparkles_ffi`)

The native library of the JVM bindings exports a C interface for the merge gates of an
existing database. It opens no new databases and runs no queries or updates. The header is
[`crates/sparkles-ffi/include/sparkles.h`](../../crates/sparkles-ffi/include/sparkles.h),
and [Merge gates from C](../USAGE.md#merge-gates-from-c) shows how to build against it.

| Functions | Purpose |
|---|---|
| `sparkles_abi_version` | Compare the loaded library with `SPARKLES_C_ABI_VERSION`, which rises only when a compiled caller would break. |
| `sparkles_dataset_open`, `sparkles_dataset_close` | Hold an existing directory and its lock. `SPARKLES_OPEN_READ_ONLY` refuses every write through the handle. |
| `sparkles_operation_new`, `_cancel`, `_free` | Cancel calls from another thread and bound their time with a deadline. |
| `sparkles_gate_get`, `_set`, `_runs`, `_merge` | Read and set required suites, page through run records and merge with an override. Results are JSON. |
| `sparkles_error_status`, `_code`, `_message`, `_details` | Read an error. Codes match the other bindings, and the details of `gate-failed` hold the verdict. |

The caller frees each returned string, error and handle with the library's own function.
Null and non-UTF-8 arguments are refused, and a panic becomes the status `SPARKLES_PANIC`.
