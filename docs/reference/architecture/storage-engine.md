---
description: "Internals of the Sparkles storage engine: 64-bit tagged term IDs, Format 5/6/7 layouts, WAL v3, group commit, load planning, cold-read prefetching, compaction, and branches."
---

# Storage engine

Sparkles stores RDF quads in immutable, compressed columnar generations layered beneath a
WAL-backed delta overlay. Concurrent reads scan lock-free snapshots published via
`ArcSwap`, while writes append to a checksummed write-ahead log and compact asynchronously
into replacement generations. For everyday load commands, see
[Storage, loading, and mappings](../../features/storage-and-loading.md).

![Storage and write path with WAL, delta overlay, ArcSwap publication, and background compaction](../../images/storage-write-path.svg)

## 64-bit tagged term IDs and vocabularies

Every RDF term maps to a 64-bit `Id` with a 4-bit type tag and a 60-bit payload
(`UNDEF = 0` sorts first). Canonical, losslessly representable integers, decimals, doubles,
booleans, dates, and dateTimes encode directly inline so range comparisons and arithmetic
skip dictionary lookups. Non-canonical lexical spellings (such as `"01"^^xsd:integer`) and
out-of-range values remain in the vocabulary so numeric equality holds without collapsing
exact RDF lexical identity.

| Vocabulary domain | Ordering and lifecycle | Role |
|---|---|---|
| Base vocabulary | Immutable, key-ordered per generation, memory-mapped with sparse in-memory index. | Enables prefix and lexical range lookups via raw ID ranges (`Vocab::prefix_range`). |
| Delta vocabulary | Append-only, insertion-ordered for live commits. | Records newly introduced terms without rewriting base files. |
| Local vocabulary | Ephemeral per query execution. | Holds dynamically constructed or computed terms. |

Because delta IDs follow insertion order and raw ID order differs from full SPARQL value
ordering, the query executor resolves ordering explicitly across domains. A persisted
8-byte `vocab.num` side column stores pre-parsed numeric representations for vocabulary
literals so repeated numeric comparisons avoid lexical re-parsing.

Two base-vocabulary codecs are supported via `--vocab-codec` or dataset `index` settings:
front-coded LZ4 (default) and FSST (`fsst`). FSST shrinks vocabulary files by roughly 30%
at the cost of 4% to 12% slower string-heavy queries. Changing codecs requires a full
compaction.

## Columnar permutations and index formats

Sparkles exposes seven logical quad orders: six triple orders carrying a graph column
(`SPO`, `SOP`, `PSO`, `POS`, `OSP`, `OPS`) plus `GSPO`. Each permutation stores 32,768-row
blocks with columns encoded independently using delta coding, zig-zag varints, and LZ4
compression. Every block splits into independent 2,048-row LZ4 frames (restarting deltas
per frame) indexed by `<perm>.seg` metadata.

Point probes, short scans, and boundary counts decode only the touched 2,048-row frame
(16 KiB per column versus 256 KiB for a full block), while full-block scans decode all
frames or reuse cached columns. At 10.5M triples, segmented frames add 3.3% to permutation
files and 3.0% to total generation size (300.6 MB to 309.7 MB). First and last block keys
stay resident in RAM so scans skip irrelevant blocks and compute exact range counts in at
most two block decodes.

Each persistent generation records its layout in `meta.json` as `format_version` 5, 6, or
7, selected at the first index build via `SPARKLES_INDEX_FORMAT` (or
`BuildOptions::index_format` in Rust):

| Format | `SPARKLES_INDEX_FORMAT` | Reader floor | Layout and tradeoffs |
|---|---|---|---|
| Format 5 (`flat`) | `flat` (alias `5`) | Reader 5 (17 with `stats.bin`) | One file set per permutation and one vocabulary. In-memory datasets and empty first generations always use `flat`. |
| Format 6 (`partitioned`, default) | `partitioned` (alias `6`) | Reader 15 (17 with `stats.bin`, 18 with BP128, 19 with virtual GSPO) | Splits vocabulary and permutations into immutable partitions so partial compaction appends new terms and hard-links unchanged ranges. |
| Format 7 (`lsm`, Unix only) | `lsm` (alias `7`, legacy `SPARKLES_FORMAT7_LSM=1`) | Reader 20 (`delta-runs-v1`) | Adds linked immutable delta runs and mutable canonical deltas over a partitioned base; applies process-wide. |

### Format 6 writer switches and tradeoffs

- **Virtual GSPO (`SPARKLES_FORMAT6_DEFAULT_GSPO`, Reader 19):** enabled by default on the
  first partitioned build of a new dataset without named graphs, omitting physical GSPO
  files and projecting GSPO from SPO. On the 10.5M-triple synthetic dataset, virtual GSPO
  takes 254.16 MiB versus 298.50 MiB for `flat` (14.85% smaller). Setting `0` writes
  physical GSPO while preserving already-virtual bases; `1` converts existing bases. A
  virtual base stays virtual across default-only partial compactions; the first
  named-graph write stays in the delta until a full rebuild materializes physical GSPO.
  Datasets whose reader floor already sits between 15 and 18 (converted `flat` datasets or
  older branches) keep physical GSPO so their reader floor does not jump to 19.
- **BP128 column packing (`SPARKLES_FORMAT6_BP128=1`, Reader 18):** opt-in bit-packed
  integer column encoding for new ranges; off by default because it can enlarge sparse
  indexes.
- **Format 6 build-lock and full-compaction costs:** bulk loads into a populated
  `partitioned` dataset hold the writer lock across the rebuild instead of staging beside
  concurrent writers, and full compactions re-sort through the bulk builder rather than
  streaming the prior generation. Deployments requiring staged bulk loads into populated
  stores can select `SPARKLES_INDEX_FORMAT=flat` before the initial load. Existing datasets
  keep their format unless explicitly converted via `CompactOptions::format6`.

### Format 7 LSM delta runs

Under `SPARKLES_INDEX_FORMAT=lsm` on Unix, net delta changes flush into linked immutable
runs and merge the two oldest runs before adding a fifth. Permission masks and metered
overlays copy edited leaves into private storage, and retained snapshots keep old rows
alive until released. Format 7 falls back to a full rebuild on cold, tier-bound, or linked
seeds, run-budget overflows, exhausted vocabulary gaps, or working sets exceeding the
build-memory limit. Generations carrying unmerged runs remain local and cannot offload to
the segment tier; in-memory compactions granted less than 128 MiB are refused under the
`lsm` writer.

## Bulk build pipeline and memory planning

The Rayon bulk builder reserves its working-set budget from the server memory pool before
reading input (up to half the pool, minimum 128 MiB) and reuses that reservation across
parsing, vocabulary construction, external sorting, and statistics collection.

- **Multi-file compressed parsing:** when two or more large compressed N-Triples or
  N-Quads files run sequentially, Sparkles reads up to one-third of build workers' files
  concurrently, starting the largest files first. Each file uses one decompression thread
  slicing line-aligned chunks into shared parser pools. The memory plan reserves worst-case
  decompressor windows for all concurrent files minus one (256 MiB xz, 129 MiB zstd,
  1 MiB gzip), so a 2 GiB plan reads xz and zstd files sequentially. Large Brotli files
  run one at a time because large-window Brotli decoders can request up to 1 GiB (small
  Brotli files run concurrently via `document_window`). Blank-node labels remain file-local
  and errors report the earliest damaged file in input order.
- **Vocabulary merge:** batch-local vocabularies sort at 16 bytes per term and merge in
  parallel across sampled key ranges. One merge pass opens up to 2,048 non-empty partial
  vocabularies when file-descriptor headroom leaves at least 256 free descriptors, falling
  back to multi-pass merges of up to 64 inputs when descriptors or cursor budgets are tight.
- **Sorting and partner permutations:** primary orders (`SPO`, `OSP`, `PSO`) sort into
  compressed external runs and merge in parallel; partner orders (`SOP`, `OPS`, `POS`)
  build from shared streams by re-sorting shared first-column runs. When subjects and
  predicates fit in 31 bits plus a tag on an in-memory default graph, packed 16-byte sort
  rows allow up to three concurrent sort orders (up to two packed copies or one 32-byte
  copy after deduplication) plus up to 768 KiB of sampled link statistics. Builds with
  headroom for two or more orders run statistics collection and block writing on dedicated
  threads, assigning one reader thread per run (about 4 MiB each) when an order has at most
  eight runs and capping concurrent predicate spill queues to three on-disk predicates.

## Segment tiering and cold-read prefetching

With `serve --segment-tier-config`, non-SPO data files of `partitioned` generations offload
to a versioned S3 bucket after each load or compaction. Vocabulary files, `SPO`, statistics,
WAL, and deltas stay local. Reading a tiered range outside the local cache downloads,
verifies, and memory-maps the whole range (ranges larger than the cache cap stay local).
Offline CLI commands cannot open datasets with cold tiered ranges, and the server never
deletes bucket objects.

For cold reads outside the OS page cache, Sparkles disables blind kernel read-ahead and
coordinates explicit prefetching across `flat` and `partitioned` stores:

- **Constant vocabulary prefetch:** `Vocab::prefetch_keys` prefetches sparse-index groups
  for up to 4,096 query constants in one pass, skipping warm entries via a 1,024-entry
  per-vocabulary hash table.
- **Plan-time hints and rolling `ReadAhead`:** scans of at most 64 blocks hint required
  columns when the first block is uncached. Longer scans advance a per-scan `ReadAhead`
  window starting at 1 MiB and doubling at half-consumption up to 4 MiB, bridging gaps up
  to 64 KiB (`profile=io` reports I/O counters).
- **Parallel join decode and dense switching:** index joins decode prefetched columns
  across up to 8 worker threads (capped at one-eighth of the block cache per request,
  parallelizing at least 32 segments). When an uncached index-join lookup spans more than
  25% of a block's 2,048-row segments, Sparkles switches to decoding the whole block once.
- **Restart prewarming (`serve --prewarm`):** records cached columns and resident pages in
  `prewarm.json` (up to 4 GiB) and reloads them asynchronously after readiness. On the
  10.5M-triple dataset, prewarming cut cold `star-lookup` from 11.4 ms to 3.3 ms and
  `star-join` from 78 ms to 33 ms.

## Load planner, WAL v3, and group commit

### Load-plan routing

The load planner (`crates/sparkles-core/src/store/load_plan.rs`) routes each write between
transactional delta staging and bulk generation rebuilds. Multi-operation updates, open
write transactions, graph-restricted loads, and RDF Patches containing any delete row
always stage through the delta overlay.

```mermaid
flowchart TD
    first["Multi-operation or open write transaction?"] -->|"Yes"| txn["Stage in delta overlay"]
    first -->|"No"| checks["Patch delete or per-quad restrictions?"]
    checks -->|"Yes"| txn
    checks -->|"No"| size["Input above rebuild threshold?"]
    size -->|"No"| txn
    size -->|"Yes"| bulk["Build replacement generation"]
    txn --> guard["Run write guards on candidate state"]
    bulk --> guard
    guard -->|"Reject"| stop["Retain prior head"]
    guard -->|"Accept"| publish["Sync WAL or swap CURRENT"]
```

- **Empty store load:** stages in delta up to `min(bulk_threshold, 8192)` estimated quads
  or 8 MiB decompressed; triggers bulk rebuild above those bounds.
- **Populated store, replacement, or standalone `LOAD`:** rebuilds above 250,000 estimated
  quads or 20,000,000 decompressed bytes (default threshold).
- **Staged bulk insert or patch:** rebuilds above 250,000 quads when no triple
  protections, managed-graph permissions, control records, or delete rows apply.

### Commit boundary and WAL v3 durability

```mermaid
sequenceDiagram
    participant C as Caller
    participant W as Writer
    C->>W: Stage write
    alt Dry-run preview
        W->>W: Evaluate guards and quota on candidate
        W-->>C: Return preview report and roll back
    else No net change
        W-->>C: Return current head commit
    else Net change
        W->>W: Evaluate write guards on candidate
        alt Guard rejects
            W-->>C: Refuse write (keep old head)
        else Accepted
            W->>W: Append delta terms and WAL v3 frames
            W->>W: Sync durability fence (group commit)
            W->>W: Publish snapshot via ArcSwap
            W-->>C: Return CommitReceipt
        end
    end
```

Each persistent dataset pairs a durable UUID with a monotonic commit sequence mirrored in
`CommitReceipt` and HTTP ETags. WAL v3 appends checksummed quad records alongside a
checkpointed control keyspace (`control.bin`, default cap 256 MiB, plus `control.log` for
durable jobs and metadata). Readers and the writer share persistent structurally shared
delta and control maps.

Group commit (`SPARKLES_GROUP_COMMIT=on` by default) batches concurrent updates, Graph
Store writes, uploads, and patches behind one durability fsync, queuing up to 64 commits or
4 MiB per dataset (15 to 21 MiB RSS under 16 concurrent writers at 10.5M triples). Bulk
loads, forced commits, and writes during full-text rebuilds take the direct path. Full-text
indexing applies only after the durability fence, and spatial overlays ride speculative
snapshots so no derived file references an unsynced commit. An uncertain sync failure
poisons the writer to prevent sequence-number reuse until restart. On reopen, crash
recovery trims torn WAL tails, deletes incomplete build directories, renames stray
generations above `CURRENT`, repairs the commit catalog from durable storage, and refuses
mid-log corruption or missing `CURRENT`.

## Online compaction, history, branches, and backups

Immutable generations unify read caching, compaction, point-in-time history, zero-copy
branching, and deduplicated backups.

```mermaid
sequenceDiagram
    participant Comp as Compactor
    participant W as Store writer
    participant B as Bulk builder
    participant R as Readers
    Comp->>W: Pin snapshot and begin catch-up log
    Comp->>B: Build gen-NNNN without holding writer lock
    W->>W: Continue accepting concurrent commits
    R->>R: Read retained ArcSwap snapshots
    B-->>Comp: Immutable generation ready
    Comp->>Comp: Translate concurrent delta IDs and replay
    Comp->>W: Acquire writer lock briefly for final catch-up
    Comp->>W: Atomically swap CURRENT and publish snapshot
    Comp-->>W: Release writer lock
    Comp->>Comp: Reclaim unheld old generations
```

- **Online and partial compaction:** `gen-NNNN` builds without blocking writes; concurrent
  commits remap into the new vocabulary and replay under their original commit numbers
  without minting new logical commits. Partial compaction of a `partitioned` dataset
  charges newly added vocabulary, buffers, statistics, predicate patterns, and reifier
  indexes against the build-memory limit, falling back to a spilling full rebuild if the
  working set overflows. Prefix copies cannot spill; compacting with less than 128 MiB
  falls back to Format 5 (`flat`) with a warning. Automatic compaction triggers on delta
  size, WAL size, age, or idle thresholds while deferring to active loads, backups, and
  retention holds.
- **History and sparse WAL anchors:** point-in-time (`--at` / `AS OF`) queries reconstruct
  past commits using a sparse WAL index (replaying forward or undoing backward). Named
  snapshots and retention windows pin generations; expired generations remain readable if
  an unbroken change log reaches the next retained state. Bulk commits exceeding 1,000,000
  quads into populated stores log counts only.
- **Zero-copy linked branches and clones:** branches are full stores linked to an immutable
  upstream generation, sharing read-only base files while isolating branch overlays and
  branch vocabularies. Three-way and replayed merges use recorded commit DAG ancestry,
  virtual merge bases, conflict detection, and write guards. Clones copy or reflink a
  snapshot with a fresh dataset UUID.

![History, branches, and backups converging on immutable generation holds](../../images/generations-branches-backups.svg)

- **Deduplicated backup repositories:** backups acquire a generation lease, record file
  boundaries into content-addressed chunks and appended ranges, and skip unchanged blocks.
  Restores stage and verify checksums before swapping directories. Filesystem and S3 are
  primary backends (GCS and Azure are optional); authenticated encryption, post-quantum
  recovery identities, write-only repositories, retention policies, and lease-checked GC
  share one crate (`sparkles-backup`).

Sources: [`id.rs`](../../../crates/sparkles-core/src/id.rs),
[`vocab.rs`](../../../crates/sparkles-core/src/vocab.rs),
[`index.rs`](../../../crates/sparkles-core/src/index.rs),
[`builder.rs`](../../../crates/sparkles-core/src/builder.rs),
[`store.rs`](../../../crates/sparkles-core/src/store.rs),
[`load_plan.rs`](../../../crates/sparkles-core/src/store/load_plan.rs),
[`group.rs`](../../../crates/sparkles-core/src/store/group.rs),
[`compaction.rs`](../../../crates/sparkles-core/src/store/compaction.rs),
[`link.rs`](../../../crates/sparkles-core/src/store/link.rs), and
[`sparkles-backup`](../../../crates/sparkles-backup/src/lib.rs).
