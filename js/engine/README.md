# @sparkles-rdf/engine

Open a local RDF dataset in Node.js and query it without a server. If another
process owns the database directory, connect to its [HTTP endpoint](../client/README.md)
instead. Both packages use the [same RDF/JS terms](../common/README.md).

## Query a local file

Use Node.js 22.12 or later. The packages are unpublished. From the repository
root, build the workspace and enter the package directory so Node can resolve
the package by name. Start with unused names for `books.ttl` and `books-node`.

```sh
mise run node:build
cd js/engine
printf '%s\n' '<https://example.org/book> <https://example.org/title> "A book" .' > books.ttl
```

Save this as `example.mjs` there and run `node example.mjs`. It prints `A book`
and closes the dataset. The files in `books-node` persist after the process exits.

```js
import { Dataset } from '@sparkles-rdf/engine';

const ds = await Dataset.open('books-node');
try {
  await ds.load({ path: 'books.ttl' });
  const rows = await ds.select('SELECT ?o { ?s ?p ?o }');
  for await (const row of rows) {
    console.log(row.get('o')?.value);
  }
} finally {
  await ds.close();
}
```

## Read and close results

SELECT and graph results expose an async iterator, `plan`, `timing`,
`toArray()`, `toStream()` and `close()`. SELECT also exposes `variables`.
A retained row remains valid after closing the result. Each row holds only
its own term references. Decoding copies term text through a temporary UTF-16
buffer so a single lexical value cannot keep the batch string alive.
`row.detach()` resolves the terms into a plain `Bindings`.

`Dataset.memory({ queryDefaults: { batchSize: 128, batchBytes: 65536 } })`
sets limits for that handle. `Dataset.open` and catalogs accept the same
[query defaults and DESCRIBE options](../common/README.md#share-a-query).
The default is 1,024 rows and 1 MiB. The byte limit counts the binary header,
dictionary, cells and UTF-8 text. A row larger than the limit travels alone.
The iterator requests at most one batch ahead. Ordinary, prepared and stored
queries share the execution policy.

The query memory limit covers native batch storage as well as query execution.
Text and small arrays release their credit after the runtime copies them. Large
arrays keep their native storage and credit until the runtime frees the backing
buffer. A pull can therefore exceed the memory limit while an earlier batch is
still live. If a streaming cursor cannot allocate a batch, `await rows.stats()`
keeps the `failed` status and error after close. The `sentRows` count excludes
the failed batch.

- With the default `execution: 'auto'`, SELECT queries stream in bounded batches (including queries with initial bindings) when operators support streaming.
- Use `execution: 'streaming'` to request a cursor. A streamed result has no `size`, pins its snapshot and can fail during iteration. Read it to completion or release it with `break` or `await rows.close()`.
- Use `execution: 'eager'` to collect the answer before iteration and obtain its `size`.

A cursor holds a query permit while computing a batch. Its `timeout` counts
computation time and excludes pauses between batches. `configure({ maxConcurrentQueries })`
sets the process limit, which defaults to the number of cores. Queries,
updates, loads and transactions accept an abort `signal` and a millisecond
`timeout`.

A call reads its options when it starts, so the caller may reuse or change the object
afterwards. An update or load that has committed returns its result, even if an abort, a
timeout or a close races with completion.

## Query inference

`await ds.reasoning.querySetting()` returns the saved policy or `null`.
The policy omits the file version both before and after reopening a dataset.
`await ds.reasoning.setQuerySetting({ default: 'auto', profile: 'rdfs-simple' })`
replaces it. Passing `null` clears it. By default, queries read a recorded
materialization and any configured RDFS schema.

A query with `includeInferred: false` reads asserted data alone. With
`unionDefaultGraph: true`, the default union excludes the inferred graph and
keeps the other named graphs. Setting `includeInferred` to
`true` selects materialized inference and RDFS on read. Omission follows the
current policy, even for prepared queries and historical snapshots.
Write transactions derive automatic answers from their private changes and
refuse historical snapshots and stored view reads.

## Transactions

A callback reads its own pending changes through `tx`. Returning successfully
commits them together. Throwing an error or timing out rolls them back.
Run this example independently with the same `Dataset` import. It prints
`true` and the new commit number.

```js
const scratch = Dataset.memory();
try {
  const { value, receipt } = await scratch.transaction(async (tx) => {
    await tx.update('INSERT DATA { <urn:book> <urn:title> "A book" }');
    return tx.ask('ASK { <urn:book> <urn:title> "A book" }');
  });
  console.log(value, receipt.commit.seq);
} finally {
  await scratch.close();
}
```

Transaction queries run eagerly. Omit `execution` or set it to `'eager'`.
Explicit `'auto'` and `'streaming'` fail inside a write transaction.
Transactions ignore dataset defaults for `execution`, `allowMaterialization`,
`noWait` and `at`. Other query defaults still apply.
Use the transaction handle until the callback ends. Dataset writes and
administrative calls that capture snapshots reject inside the callback.
An escaped handle rejects further operations after the transaction ends.
A manual transaction also prevents branch administration on its calling thread
from waiting on the target or upstream writer it holds. Branch listings and
deletions check the whole dataset family.

`ds.compact({ onProgress, signal, maxMemoryBytes })` reports the latest available
phase and delivers a final fraction of 1 after publication. A failed or cancelled
compaction discards pending updates. A memory cap selects the full builder.

`tx.addAll`, `tx.addBatch` and `tx.deleteAll` keep their place in the transaction
queue while consuming input. A producer gets a `ConflictError` if it queues work
on the same transaction or requests its dataset’s writer. This also applies to
transactions opened with `beginTransaction()`. If input or encoding fails after
a batch has succeeded, the whole transaction rolls back even when the caller
catches the error.

Ordinary writes accept `message`, `noWait` and `ifHead`. Set `ifHead` when
beginning a transaction. `tx.update` rejects both `ifHead` and `dryRun`.
For a preview without a commit, use `ds.update(text, { dryRun: true })` or
a branch preview. Loads, administration and transactions do not support dry runs.
Stored query writes accept `ifVersion`. An unsupported condition such as
`ifRevision` raises `UnsupportedError` before any change.

## Dataset ownership and durability

`Dataset.memory()` creates an isolated store. `Catalog.open(path)` and
`Catalog.memory()` manage named datasets. Open a branch with `ds.branch(name)`
or `ds.branches.open(name)`. Use property handles for prefixes, snapshots,
history, stored queries, settings, indexes, reasoning, validation, schema
and GraphQL. `ds.backup(directory)` writes a compressed N-Quads archive and
returns its file path. Loading that file imports the quads. For named backups,
`Repository.open(config)` opens a repository and `ds.backups(repository)`
can capture, list, verify or delete its backups.

`Dataset.open` and `Catalog.open` enable group commit by default. Concurrent
persistent commits share a synchronization and each is acknowledged once
durable. The queue holds up to 64 commits or 4 MiB of log records per dataset,
plus speculative snapshots. Set `groupCommit: false` for a separate synchronization
per commit. Opening the same path with a conflicting setting fails. In-memory
datasets ignore the option.

## RDF terms and quad membership

Counts and commit numbers use `bigint`. Integer arguments also accept safe
JavaScript numbers. Terms from other RDF/JS factories work too. External
blank-node labels identify new nodes within each write. To refer to an
existing blank node, reuse a term read from the dataset. Directional literals
round-trip, as do triple terms in object position.

`ds.has(quad)` checks one quad. `ds.hasAll(quads, { signal, timeout })` checks
a synchronous or asynchronous iterable against one snapshot taken at the call.
It returns booleans in input order. An in-memory batch of up to 256 quads runs
on the calling thread. Larger batches and disk reads use the pool.
Probes and bulk writes yield between batches. The input encoder bounds each
request by row count and estimated bytes before term reuse. Each probe stream
owns a separate term cache. Each cache retains up to 65,536 handles and 4,194,304
UTF-16 code units.

Use `ds.source()` for an RDF/JS Source with native pattern counts for Comunica.
`ds.store()` adds `import`, `remove`, `removeMatches` and `deleteGraph`. Submit
SPARQL directly to execute joins in Sparkles.

## Loading and exporting RDF

Use `load` with a path object, RDF text, bytes, a Node.js Readable, a Web
ReadableStream or an async iterable of byte chunks. `loadFiles` loads several
paths atomically. File extensions select syntax and compression. Supply
`format` for streams. Supported formats include Jena's `trix`, `thrift`,
`protobuf` and `rdf/json` alongside standard RDF syntaxes.

A whole `Uint8Array` is copied before the first wait. With
`await ds.load(bytes, { format: 'nt', transfer: true })`, the caller gives up
the entire private buffer. All its views detach immediately, even if parsing
later fails. Partial views, shared memory and nontransferable buffers cannot
transfer. Large whole inputs cross in chunks and the native loader assembles
them in memory to retain its bulk loading behavior. A stream keeps the input
queue bounded and avoids the extra whole-document copy.

`dump` returns a Web byte stream and `dumpToFile` writes to a path. If a
dump fails after emitting bytes, the error reports partial output and
`details.bytesWritten` gives the byte count. A dump of the whole dataset
requires a dataset syntax such as N-Quads. Triple syntaxes such as Turtle
require `fromGraph: factory.defaultGraph()` or a named node. `dumpToString`
collects up to 64 MiB of uncompressed UTF-8 output by default (`maxBytes`
changes that limit; exceeding it cancels the stream and raises
`BudgetExceededError`). Compressed data, RDF Thrift and RDF Protobuf require
a byte stream or file.

`dump`, `dumpToFile` and `queryToStream` take `signal`, `timeout` and
`maxBytes`, which bounds the encoded output and has no default there. A stream
that would pass `maxBytes` fails with `BudgetExceededError`, whose
`details.bytesWritten` counts the bytes already emitted. `dumpToFile` leaves the
destination as it was. `chunkBytes` sets the size that a stream's chunks grow
to, from 1 KiB to 4 MiB. The default is 256 KiB for `dump` and 64 KiB for
`queryToStream`. The engine holds up to three chunks for each stream, and
those of a query count towards its `maxMemoryBytes`.

`queryToStream` opens the query and returns a byte stream whose `contentType`
names the selected writer. The default is SPARQL JSON for SELECT and ASK,
and Turtle for CONSTRUCT and DESCRIBE. The `accept` option takes a media range
list or a single format name. An explicit `format` overrides that list.
An incompatible format rejects the call. A failure after output starts rejects
the stream, so the consumer must read to completion before using the result.

`parse(input, {format: 'ttl', baseIri, compression, signal, timeout, factory})`
returns an async RDF/JS quad iterator. `serialize(quads, {format, compression,
signal, timeout})` returns a Web byte stream. Both use bounded native queues
without a temporary dataset. Iterator return and stream cancellation release
owned producers and readers, including stalled input. The default format is
N-Quads. A single encoded quad may use at most 16 MiB. RDF parsers and codecs may
also buffer according to their syntax.

### Replacing a file

`dumpToFile` infers compression from the supplied name even with an explicit
`format`. An explicit `compression` overrides the suffix, including `'none'`.
The engine writes a temporary file beside the destination and replaces the
destination only after serialization, compression and file synchronization
succeed. The directory must allow file creation and replacement. Cancellation
is cooperative. Once the rename succeeds, the promise resolves to the count
even if a timeout or abort races with completion.

An existing destination must be a writable regular file. The engine follows
symlinks to existing files and refuses dangling symlinks. Other hard links
keep the previous contents. On Unix, replacement preserves the user ID, group
ID and ordinary read, write and execute bits or fails before publication.
New Unix files request mode `0666` subject to the directory's creation policy
and the process umask. Replacement creates a new inode. It does not copy
special mode bits, extended attributes or per-file access control lists.
Inherited access control lists can therefore change effective access.

## Changes and cancellation

`ds.changes({ after, signal })` yields recorded commits and their RDF/JS
changes. Call `return()` or `close()` to cancel a pending wait. Closing the
dataset also closes its streams and transactions.

History gaps raise an error. If a commit exceeds `maxQuads`, raise the
ceiling and resume from the last complete cursor.

`ds.algorithms.stats(request, { signal, timeout })` carries the same cancellation
token and absolute deadline into computation and algorithm-slot admission. Work stops
at its next cooperative check, and the returned promise waits for native cleanup.
This does not preempt a native operation between checks.

The vector embedding executor accepts
`waitMs` to bound its worker, and does not advertise an AbortSignal control.

## Standalone tools

`buildInfo()` returns the version, commit, target, enabled Cargo features and readable
file formats of the installed addon, with the members that
`sparkles version --format json` prints for the server. It is synchronous.

Standalone `parseQuery` and `parseUpdate` validate with the engine's SPARQL parser
and return normalized documents. Both accept `baseIri` and `prefixes`. `checkData`
checks RDF syntax and returns the first issue (with `bigint` line/column), or
`null`. `checkIri` and `checkLangtag` return errors and normalization warnings.
`convertGeometries` converts geometry literals to CRS84 GeoJSON, preserving numeric
coordinates and reporting invalid literals individually. These helpers run on Rust
threads and do not require a dataset.

`format(text, language, options)` returns formatted text, warnings and a mapped
byte cursor. It exposes the engine formatter options and a millisecond `timeout`.
`lint(text, language, {levels, timeout})` returns source diagnostics and edits.
`levels` overrides each rule's severity, including `off`. Unsupported languages
and invalid options fail explicitly. `previewSchedule(schedule, {timezone,
count, after})` returns up to 1,000 future UTC instants, with a deterministic
`after` value for previews and tests.

## Catalog maintenance

`catalog.repositories.withFixed(configs)` installs immutable operator-defined
repositories in the shared registry. `catalog.runPolicy(policy, {signal, timeout})`
executes an offline manual backup policy, using the dataset writer admission queue
and rejecting capture from a transaction callback. Cancellation can occur after
individual backups have completed. `catalog.applyRetention(policy, {dryRun})`
defaults to a preview. Pass `dryRun: false` to delete the selected backups. Retention
waits for completion and has no cancellation control. Policy receipts, backup byte
counts and durations use `bigint`.

`cloneTo(path, { jobs: true })`, `cloneToMemory(name, { jobs: true })` and
`catalog.clone(source, name, { jobs: true })` also copy the source's
[job records](https://github.com/kclejeune/sparkles/blob/main/docs/API.md#job-records-in-a-clone),
with unfinished work paused in the clone. `cloneTo` resolves to the counts of the copied
records, and the other two return a dataset with them in `clonedJobs`.

For catalog integrations, `await catalog.reserve(name, 'clone' | 'restore', holder)`
resolves to a name claim with `close()` and async disposal. Closing its catalog
releases the claim. `catalog.backupFiles()` lists legacy catalog backup-file paths without
reading file contents.

For graph algorithm statistics, `await ds.algorithms.stats(request, { at })`
selects a retained snapshot. Pin an in-memory commit with `ds.snapshots.create`
before advancing the head. `await tx.algorithmStats(request)` uses the transaction
view and includes uncommitted updates. Both calls support `signal`, `timeout`,
`maxMemoryBytes`, `includeInferred` and `inference`. The memory limit includes
snapshot reconstruction. Finish an open transaction before calling dataset
statistics with `at` on the same handle or the call raises `ConflictError`.

## Platforms and development

The concurrent streaming test runs in a fresh Node process. It consumes every
term in eight SELECT loops and records event-loop delay and sampled process
external memory in bytes. Set `SPARKLES_NODE_STREAM_MS=10000` for a ten-second sample with
`mise run node:test`. The sample covers the test fixture and includes garbage
collection. It does not measure the engine's full memory use.

The package targets Node.js 22.12 or later on Linux with glibc or musl
on x64 and arm64, macOS on x64 and arm64, and Windows on x64 and arm64. Bun and Deno
use their Node-API compatibility layers. Deno needs local `node_modules`
and permission to read the addon and call FFI.

Run `mise run node:build` and `mise run node:test` from the repository root.
The default build uses the release profile. Set `NODE_PROFILE=dev` for a
development build or point `SPARKLES_NODE_NATIVE` at a compiled addon.
Bundlers must keep the native `.node` file external.
