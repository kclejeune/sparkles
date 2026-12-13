# @sparkles-rdf/engine

Sparkles embedded in Node.js, with typed RDF/JS terms, persistent datasets and no server. Node-API engine work runs on Rust threads. SELECT and quad results are pulled in bounded batches; loading and dumping support Node.js and Web streams with backpressure.

```ts
import { Dataset, factory } from '@sparkles-rdf/engine';

const ds = await Dataset.open('./example');
try {
  await ds.load('<urn:s> <urn:p> "hello" .', { format: 'nt' });
  const rows = await ds.select('SELECT ?o WHERE { <urn:s> <urn:p> ?o }');
  for await (const row of rows) console.log(row.get('o')?.value);
  const { receipt } = await ds.transaction(
    async (tx) => {
      await tx.add(
        factory.quad(
          factory.namedNode('urn:a'),
          factory.namedNode('urn:p'),
          factory.literal('value'),
        ),
      );
    },
    { timeout: 1000, message: 'add value' },
  );
  console.log(receipt.commit.seq); // bigint
} finally {
  await ds.close();
}
```

`Dataset.memory()` makes an isolated in-memory dataset. `Catalog.open(path)` and `Catalog.memory()` manage named datasets; branches live under each dataset, accessed with `ds.branch(name)` or `ds.branches.open(name)`. Prefixes, snapshots, history, stored queries, settings, indexes, reasoning, validation, schema and GraphQL are property handles. `Repository.open(config)` opens a backup repository; `ds.backups(repository)` captures, lists, verifies and deletes this dataset's backups.

`Dataset.open` and `Catalog.open` take `groupCommit`, which is `true` by default. With it, concurrent commits of a persistent dataset share one synchronization, and each is still acknowledged only once it is durable. `groupCommit: false` gives every commit its own synchronization. A persistent dataset holds up to 64 commits or 4 MiB of log records in its group's queue, plus the speculative snapshots of the commits in flight, which is the memory this speed costs. In-memory datasets ignore the option. Opening a path that is already open with a different `groupCommit` is refused.

Query results expose `plan`, `timing`, `variables` and an async iterator with `toArray()`, `toStream()` and `close()`. A retained row remains valid after closing its result. Stop early with `break`, or call `close()` explicitly. Queries outside a transaction run in automatic mode by default (`execution: 'auto'`). It streams every query, as `execution: 'streaming'` does, and `execution: 'eager'` collects the whole result first and gives its `size`. A streamed result has no `size`, can fail while it is read, and keeps its snapshot until it is drained, closed or garbage-collected, so close one you stop reading. A `timeout` counts the time spent computing batches, not the time the caller takes before or between them. `execution: 'streaming'` streams every query. It holds one of the process's query permits only while a batch is being computed, so idle cursors do not block other queries. `configure({ maxConcurrentQueries })` sets how many queries run at once, and defaults to the number of cores. `ds.has(quad)` tests one quad. `ds.hasAll(quads)` tests any iterable of quads in one call into the engine and resolves to an array of booleans in the order given, read from the dataset's state at the call. A batch of up to 256 quads on a dataset in memory is answered on the calling thread, and a longer one, or one on a dataset on disk, on the pool. `ds.source()` implements RDF/JS Source with native pattern counts for Comunica. `ds.store()` additionally implements import/remove/removeMatches/deleteGraph. Use Sparkles SPARQL directly for joins executed in the native engine.

Counts and commit numbers use `bigint`; integer arguments also accept safe JavaScript numbers. RDF terms from other factories are accepted. Blank-node labels created externally identify new nodes within each write; use terms read from the dataset to refer to existing stored nodes. Directional literals and triple terms round-trip, with triple terms allowed in object position.

Queries, updates, loads and transactions accept `signal` and millisecond `timeout`; writes accept `message`, `ifHead` and `noWait`. A transaction callback sees pending changes through its `tx` parameter. Dataset writes and snapshot-capturing administration inside that callback reject instead of waiting on the callback's writer lock. A timeout rolls back even if the callback never settles. Escaped transactions reject after ending. `update(text, { dryRun: true })` reports the intended changes without creating a commit.

`ds.algorithms.stats(request, { signal, timeout })` carries the same cancellation
token and absolute deadline into computation and algorithm-slot admission. Work stops
at its next cooperative check, and the returned promise waits for native cleanup.
This does not preempt a native operation between checks.

`format` names any W3C RDF syntax or Jena's `trix`, `thrift`, `protobuf` and `rdf/json`, and applies to `load`, `dump`, `parse` and `serialize`. `load` accepts a string, bytes, a Node.js Readable, a Web ReadableStream, an async iterable of byte chunks, or `{ path }`. `loadFiles` loads several paths atomically. Paths infer RDF format/compression from their extension. Streams require an explicit format. `dump` returns a Web ReadableStream; `dumpToFile` and `dumpToString` are convenience methods. `queryToStream` serializes results on a Rust thread; pass `accept` for TSV, SPARQL JSON or an RDF result format.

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

`ds.changes({ after, signal })` yields recorded commits and their RDF/JS changes, waiting for engine notifications between commits. Its `return()` and `close()` cancel a pending wait; closing the dataset closes its streams and transactions. History gaps fail explicitly. If a commit exceeds the configured `maxQuads`, increase that ceiling before resuming from the last complete cursor.

The package targets Node.js 22.12 and later, Linux glibc/musl on x64/arm64, macOS x64/arm64 and Windows x64. Bun and Deno use their Node-API compatibility layers; Deno needs local `node_modules` and permission to read the addon and call FFI. CI builds and installs archives on those platforms. Builds are not published until the npm environment and gated release workflow are enabled.

For development, run `mise run node:build` and `mise run node:test`. The local build defaults to release; set `NODE_PROFILE=dev` for a faster smoke build. `SPARKLES_NODE_NATIVE` may point to a compiled addon for development. Bundlers must preserve the native `.node` package as an external file.

`parse(input, {format: 'ttl', baseIri, compression, signal, timeout, factory})`
returns an async RDF/JS quad iterator. `serialize(quads, {format, compression,
signal, timeout})` returns a Web byte stream. Both use bounded native queues
without a temporary dataset; iterator return and stream cancellation release
owned producers and readers, including stalled input. The default format is
N-Quads. A single encoded quad may use at most 16 MiB; RDF parsers and codecs may
also buffer according to their syntax. The vector embedding executor accepts
`waitMs` to bound its worker, and does not advertise an AbortSignal control.

Administration dry runs, transaction dry runs and load dry runs are unsupported;
use `update(..., {dryRun: ...})` or explicit branch preview methods. Conditional
`ifHead` applies to ordinary writes and patches; administration operations reject
it when their engine facade cannot honor it. Set `ifHead` when beginning a
transaction; `tx.update` rejects `dryRun` and `ifHead` before mutation.

Standalone `parseQuery` and `parseUpdate` validate with the engine's SPARQL parser
and return normalized documents; both accept `baseIri` and `prefixes`. `checkData`
checks RDF syntax and returns the first issue (with `bigint` line/column), or
`null`. `checkIri` and `checkLangtag` return errors and normalization warnings.
`convertGeometries` converts geometry literals to CRS84 GeoJSON, preserving numeric
coordinates and reporting invalid literals individually. These helpers run on Rust
threads and do not require a dataset.

`format(text, language, options)` returns formatted text, warnings and a mapped
byte cursor. It exposes the engine formatter options and a millisecond `timeout`.
`lint(text, language, {levels, timeout})` returns source diagnostics and edits;
`levels` overrides each rule's severity, including `off`. Unsupported languages
and invalid options fail explicitly. `previewSchedule(schedule, {timezone,
count, after})` returns up to 1,000 future UTC instants, with a deterministic
`after` value for previews and tests.

`catalog.repositories.withFixed(configs)` installs immutable operator-defined
repositories in the shared registry. `catalog.runPolicy(policy, {signal, timeout})`
executes an offline manual backup policy, using the dataset writer admission queue
and rejecting capture from a transaction callback. Cancellation can occur after
individual backups have completed. `catalog.applyRetention(policy, {dryRun})`
defaults to a preview; pass `dryRun: false` to delete the selected backups. Retention
waits for completion and has no cancellation control. Policy receipts, backup byte
counts and durations use `bigint`.

For catalog integrations, `await catalog.reserve(name, 'clone' | 'restore', holder)`
resolves to a name claim with `close()` and async disposal. Closing its catalog
releases the claim. `catalog.backupFiles()` lists legacy catalog backup-file paths without
reading file contents.
