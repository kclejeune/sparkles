# X17: Tiered segments

> **Status:** The library tier and server lifecycle are opt-in. The production object backend and acceptance gates remain open.
>
> **Roadmap:** [item 455](../../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation) holds this work. Each candidate phase below gets
> its own numbered roadmap item when it is ready to start, and the items already numbered
> are named in their phase.

The design covers immutable generations uploaded to S3-compatible storage after compaction, fetched as whole segments into a local disk cache and memory-mapped from there, with lazy dataset open and idle unload.

## Problem and goal

S3-compatible storage holds backups only, so a dataset must fit on local disk and
cannot share a base generation with other servers. By default, opened datasets and branches stay
resident until the server stops.

The goal is a cold tier for immutable generations that keeps the existing read path,
together with lazy opening and idle unloading for servers with many datasets.

## Scope

After compaction, a generation's segments are uploaded to object storage. A cold
generation is fetched as whole segments into a local disk cache and memory-mapped from
there, so reads after the fetch use the existing memory-mapped path. The WAL, the delta
and the vocabulary stay local. Lazy opening and idle unloading reopen
[P06 open question 2](../P06-library-admin-api.md), which found no need at the scale then
measured, for many-dataset and serverless deployments.

## Candidate phases

**Tiered storage with object-store-backed cold generations.** Upload immutable generations to S3-compatible storage after compaction, fetch a cold generation as whole segments into a local disk cache and memory-map it from there, and keep WAL, delta and vocabulary local. There are no range reads and no second block cache beside memory mapping. S3 serves backups only, item 4 covers cold local reads and item 237 covers Parquet sources. Datasets larger than local disk and shared bases need it. It depends on items 4 and 61.

**Scale-to-zero with lazy dataset open and idle unload.** Open datasets on first use, unload idle datasets and idle branch stores and reopen them lazily, and start cold from object storage for a serverless shape. P06 open question 2 measured lazy opening and found no justification at current scale, so this reopens that question for many-dataset and serverless deployments. It builds on C01's delivered startup states.

## Dependencies

* The consolidated layout of [X16](../X16-storage-consolidation/README.md) and
  [item 455](../../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation).
* Item 4 for cold local reads and item 61 for the object-store backends that backups use.
* [C01](../C01-observability-and-budgets.md#outcome) for delivered startup states, which lazy opening extends.

## Acceptance gates

* A query over a fetched generation meets the cold-read targets of
  [X07](../X07-cold-sparse-reads.md) once its segments are local.
* An interrupted fetch leaves no partial segment in use, and a crash during upload loses
  no committed data.
* The cache directory records a format version and refuses one it does not know.

## Non-goals

* Range reads from object storage.
* A second block cache beside memory mapping.

## Design constraints

Fetching whole segments to a local disk cache, with memory mapping kept, is the
chosen design. It keeps one read path and avoids a second cache whose sizing and eviction
would compete with the page cache.

## Provenance

This design derives from Sparkles' existing specs and code. Its phases also draw on the published papers, standards and public documentation of these sources: Neon, Stardog cloud, ClickHouse and DuckDB object-store tables and serverless databases. No code from another project is copied.

## Outcome

The `partitioned` library path accepts a `SegmentTier` through
`StoreOptions::segment_tier`. The caller supplies a private cache directory, a
byte limit and a `SegmentBackend` that provides conditional creation, immutable
object versions and retention. `partitioned` is the default index format of new datasets. A
successful `partitioned` compaction attempts transfer after publishing the local generation and
releasing its writer and publication guards. A failed transfer leaves the affected
range local. `Store::tier_current` retries the durable head, including after a
restart. Opening the store does not contact the backend.

The backend stores a whole permutation data file under `v1/objects/<sha256>`.
A read of that exact version must match the manifest length and SHA-256 before
the writer creates the physical receipt under
`v1/receipts/<backend>/<dataset>/<build>/<permutation>/<slot>.json`. The slot is
eight lowercase hexadecimal digits. The version 1 JSON receipt contains
`format`, `backend`, `owner`, `permutation`, `dat`, `meta`, `seg` and `version`.
The owner and three file descriptors come from the physical range. The version
identifies the data object. The store verifies the remote receipt and syncs its
exact bytes beside the range under the same stem with the `.tier` suffix before
unlinking the data file. The family and referencing dataset require reader 16.
A partial build copies the receipt for each unchanged cold range into the new
generation before publication. No remote deletion runs.

SPO, block and segment directories, dictionaries, statistics and mutable data
stay local. A cold read verifies the whole object in a staging file, syncs it,
publishes it by rename and maps it through the existing mapping pool. The cache
holds an exclusive directory lock and checks its version and backend identity
before cleanup. An eviction unlinks the cache name. Existing mappings retain the
inode until their last reader releases it, so disk usage can temporarily exceed
the cache's limit on named files.

SPARQL pattern updates, dataset transactions and form checks and saves pin
the non-SPO range mappings before taking the writer lock. A store with a
write guard also pins them for data-only updates and bulk writes. Admission
retries if compaction changes the base or a guard becomes active while a
writer waits. Pinning can fetch unused ranges and retain mapped inodes
after cache eviction. Unguarded data-only SPARQL updates use local SPO.

Under the writer lock, scans, index top-k reads, parallel decodes and SHACL
and ShEx validation use only live mappings and verified local cache entries.
An infallible low-level writer can still start if pinning fails. A missing
range then fails the read locally. Spatial index recovery scans SPO when
PSO is cold.

The server keeps eager startup and disables idle unload by default. With
`--lazy-open`, startup checks local metadata and leaves eligible registrations
idle. The first authorized dataset request shares recovery with other callers.
Each waiter can time out or disconnect independently. Publication checks the
registration epoch or branch UUID and the live parent. A failed open remains
registered and can retry after a short backoff. Cold startup still requires
the local mutable state and metadata or a verified backup restore.

With `--idle-unload`, the server releases idle branches before their parents.
Requests hold leases through response streaming. Library handles, query cursors,
history captures and active workers can veto close. Query contexts hold an
extra shared reference so that a cursor over a previous head still pins its
store. Quad iterators hold the same lease. Before a catalog rename,
replacement or deletion moves the storage root, independently retained
snapshots pin their remaining local ranges. Cold ranges retain the
verified receipts and cache they need for later reads.

There is no durable transfer of deadlines to a separate scheduler. Startup
opens owners of scheduled work and the idle sweep leaves them resident. This
includes recurring jobs, C27 outbox deliveries and retries, expiring history
pins and Ask history retention. Even an inactive configuration can keep
a store resident.

[Item 455](../../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation)
still covers the production S3 adapter, server backend configuration and transfer
scheduling. Crash images for interrupted transfers and lifecycle changes, Intel
query comparisons, the X07 cold-read gate and measurements at scale remain open.
