---
description: Compressed columnar permutation indexes, MVCC write-ahead log and group commit, online compaction, optional encryption, quotas, and bulk loading.
---

# Storage and history

RDF workloads mix large analytical scans with small transactional edits that must stay
durable on crash. Sparkles keeps immutable, compressed base generations beneath a WAL-backed
delta overlay so reads stay lock-free and writes acknowledge only after durability sync.
Durable commits are complete. Storage, loading, and compaction are core complete. New
persistent datasets build the `partitioned` index format, `flat` stays selectable, the
Unix-only `lsm` format is opt-in, and so is the [segment tier](#segment-tier) in S3. NFS and read-only mounts
are unsupported. FSST is off by default, and live indexes, vocabulary, and WAL stay
unencrypted on disk
([feature index](../FEATURES.md#storage-and-history),
[limits](../architecture-limitations.md#storage-and-durability)).

One process holds `sparkles.lock` across a dataset and its branches; other processes access
a server-owned directory over [HTTP](../integrations/README.md). On open, Sparkles trims
torn WAL tails and refuses mid-log corruption.

![Write path and background compaction](../images/storage-write-path.svg)

## Storage and indexes

Sparkles exposes seven logical quad orders with a front-coded vocabulary and per-generation
statistics. An index has one of three formats. The first index build of a new persistent
dataset writes `partitioned` on every platform.

| Format | Setting | Reader floor | Layout and tradeoff |
|---|---|---|---|
| `partitioned` (default) | None, or `SPARKLES_INDEX_FORMAT=partitioned` | Reader 19 with virtual GSPO, else 15, or 17 with `stats.bin` | Splits the vocabulary and the seven quad orders into immutable partitions, so a partial compaction can add new terms and link unchanged files. |
| `flat` | `SPARKLES_INDEX_FORMAT=flat` | Reader 5, or 17 with `stats.bin` | Stores one file set per quad order and one vocabulary. In-memory datasets and empty first generations always use it. |
| `lsm` (Unix only) | `SPARKLES_INDEX_FORMAT=lsm` | Reader 20 (`delta-runs-v1`) | Adds linked immutable runs and mutable canonical deltas to a partitioned base. The setting applies to every dataset in the process. |

On disk and in the wire protocols, `meta.json` records `flat`, `partitioned` and `lsm` as
`format_version` 5, 6 and 7. The setting also accepts those numbers as aliases, and
`SPARKLES_FORMAT7_LSM=1` is an older spelling of `lsm`.

Two writer settings change a `partitioned` base.

| Setting | Reader floor | Effect |
|---|---|---|
| `SPARKLES_FORMAT6_BP128=1` | Reader 18 (`bp128-columns`) | Packs the columns of new ranges with BP128 where that applies. It is off by default and can enlarge an index. |
| `SPARKLES_FORMAT6_DEFAULT_GSPO` | Reader 19 (`default-gspo-v1`) | Controls virtual GSPO, which omits that order on bases that hold only the default graph and projects it from SPO. It is on for new datasets. `0` writes GSPO but keeps bases that omit it already, and `1` also converts existing bases. |

Virtual GSPO applies to the first partitioned build of a new dataset, by a bulk load, a
compaction or an archive import. Later builds keep the choice of the base they replace, so a
dataset with physical GSPO keeps it. A dataset whose reader floor is already between 15 and
18, such as a converted `flat` dataset or a branch of an older one, also gets physical GSPO,
so its floor does not rise to 19. The 10.5M-triple synthetic dataset takes 254.16 MiB with
virtual GSPO and 298.50 MiB as `flat`, which is 14.85% less.

The format is chosen when a dataset builds its first index, by a bulk load, a compaction,
an archive import or a rebuilt clone of an in-memory dataset. Library callers choose
`flat` or `partitioned` for one store with `BuildOptions::index_format`. Selecting `lsm`
there is an error unless the process selects it as well. A dataset that already holds an
index keeps its format, so existing `flat` datasets are not converted, and a rebuilt clone
keeps the format of its source. A `partitioned` dataset stays `partitioned` after its last
quad is deleted, and keeps its vocabulary codec for the next build.
`CompactOptions::format6` converts a `flat` dataset explicitly. An older
build that does not know Reader 15 refuses a dataset once its first `partitioned`
generation is published.

During a bulk build, vocabulary merge workers share one open file per nonempty
partial vocabulary. A single pass can use up to 2,048 such files when the descriptor
limit leaves room for another 256. The builder also checks the space for cursors,
restart samples and range maps. If those checks fail, it merges in groups of up to
64 inputs over multiple passes.

A bulk load reads several compressed N-Triples or N-Quads files at a time when two or
more large ones follow each other and hold most of the bytes of their run. One thread
decompresses a file and cuts it into chunks, so a single file cannot keep a large
parser pool busy. The number of files read at a time is at most a third of the build
workers. It also depends on the memory plan, which must hold the input chunks of every
file and the decompressors of all files but one. Each decompressor counts with the most
memory that its format can ask for, which is 256 MiB for xz, 129 MiB for zstd and 1 MiB
for gzip. A plan of 2 GiB therefore reads xz and zstd files one at a time. Large Brotli
files are excluded from multi-reader large-file runs and read one at a time, because
Brotli's default large-window decoder has no tight memory bound and can ask for a window
of up to 1 GiB, while small Brotli files can still run concurrently through
`document_window`. All files
parse on the same workers and fill the same batches, so the batches need no more memory
than those of one file. Large files start first. Blank node labels stay local to their
file and are freed when it ends, and prefixes are taken in the order of the input. The
error reported for damaged files is that of the first one in the order of the input, so
the files before a damaged one are read before the load fails. Sorting the terms of a
batch holds 16 bytes per term until the sort ends.

A build with memory for at least two sort orders at once also collects statistics and
writes blocks on separate threads, and gives each sorted run its own reader thread when
an order has at most eight runs. These readers hold up to about 4 MiB per run. While a
large predicate is written in object order, the rows of the next predicates are already
collected. All of them share the same row allowance, which also counts the queue of
waiting predicates. Temporary runs of up to three predicates that exceeded it can be on
disk at a time, which are the one being written, one that waits and the one being
collected. A 62M-quad DBpedia sample with a budget of 7,000 MiB peaked at about 2.5 GiB
of resident memory on `atlas` instead of 2.0 GiB, in a test build that cut its sorts into
chunks of 16.5M rows.

For a default graph that fits in memory, the builder can sort and write up to three
orders at once. When the subject and predicate fit in 31 bits each plus a tag, a
16-byte sort row can hold even a full-width object. The builder allows up to two
copies of these packed rows or one copy of 32-byte rows after deduplication. It
runs fewer orders together when the copies and writer buffers would exceed the
build budget. An in-memory
sort can also keep up to 768 KiB of sampled links to avoid reading those rows back
from the index.

A build-memory limit, which a server applies through its memory pool, also bounds the
partial compaction of a `partitioned` dataset. The compaction charges the vocabulary it
adds, its buffers as they grow, the statistics, the predicate patterns and the reifier index against
the limit. When that working set does not fit, it removes what it wrote and runs a full
build, which spills to disk, and the compaction report gives the reason. Both builds also
charge their copy of the dataset's prefixes. A full build cannot spill that copy, so the
compaction fails with a memory error when the copy alone exceeds the limit. A caller that
passes `CompactOptions::max_memory_bytes` always gets a full build. Below 128 MiB that
build writes `flat`, also for a dataset that is `partitioned`, because a partitioned build
needs at least 128 MiB. A warning is logged when a dataset changes format this way.

The `partitioned` format has two costs that `flat` does not have. A bulk load into a
dataset with data holds the writer lock for the whole rebuild instead of staging the build
beside other writers. A full compaction sorts through the bulk builder instead of
streaming the previous generation. Deployments that depend on these paths can select
`flat` before the first load.
[Item 1781](../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation) tracks them, and
[item 1772](../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation) tracks the timing of the default
on quiet Intel hardware.

The `lsm` format is not the Unix default, for these reasons, which
[item 1780](../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation) tracks.

- The setting changes the writer and the delta representation of the whole process, including `flat` and in-memory datasets, so one dataset cannot select it.
- In-memory compactions with a grant below 128 MiB are refused under the `lsm` writer.
- Staged bulk loads do not apply, and generations with runs cannot move to a segment tier.
- Continuous integration covers the writer through dedicated tests only, and no quiet Intel timing has been recorded.

A base with virtual GSPO stays virtual across default-only partial compaction. The first
named-graph write stays in the delta until a full rebuild writes physical GSPO, so the
next compaction of a large default-graph dataset after that write takes as long as a full
one. The disk space reserved for a rebuild includes that order. The `lsm`
writer puts net changes into linked immutable runs and merges the two oldest runs before
adding a fifth. Generations with runs stay local, and the pre-compaction history check
assumes independent copies of all members, so it can defer a flush that would fit with
hard links. Permission masks and metered overlays copy edited leaves into private storage,
and old snapshots keep their rows alive until released, so requests can use more memory.
An `lsm` dataset falls back to a full build on cold, tier-bound, or linked seeds,
run-budget overflows, exhausted vocabulary gaps, or a working set above the build-memory
limit. Disabling an opt-in writer keeps the reader floor required by retained generations,
and readers open existing datasets of every format without the setting.

With a server memory pool, a bulk builder reserves its working set before reading sources
(usually at most half the pool, minimum 128 MiB), reusing that reservation across parsing,
vocabulary construction, sorting, and statistics.

### Indexes and vocabulary

- **Term encoding:** 64-bit tagged IDs store canonical integers, decimals, doubles, booleans, dates, and dateTimes inline; other terms stay in the vocabulary to keep lexical identity.
- **Seven permutations:** SPO, SOP, PSO, POS, OSP, OPS, and GSPO in 32,768-row blocks split into 2,048-row frames (`meta.json` tracks versions). New `partitioned` datasets without named graphs read GSPO from the SPO files.
- **Vocabulary and numeric column:** memory-mapped front-coded base with append-only delta, optional FSST (`--vocab-codec fsst`, ~30% smaller, 4–12% slower on string-heavy queries), and 8-byte `vocab.num` side column.
- **Statistics and patterns:** predicate, class, and graph counts plus [predicate patterns](../specs/X11-index-compression-and-predicate-patterns.md#outcome) for default/union graphs, falling back under triple protections, RDFS on read, specific named graphs, or large deltas.

### Dataset index settings

Index settings select `vocabCodec` (front or fsst) and `patterns` (boolean) for future
generations, merging server flags, locked settings, and `index-settings.json`
([API.md](../API.md#index-settings)):

```sh
sparkles settings get org index
sparkles settings set org index.vocabCodec=fsst index.patterns=false
sparkles stats --loc ./data/org --patterns
```

Codec changes require full compaction; partial compaction can omit pattern tables.

### Dataset storage quotas

A dataset and its branches share one pre-commit quota counting live WAL, delta vocabulary,
annotation, change-log, and sealed-index bytes (excluding unused preallocated space),
configured via `--max-dataset-mb`, `sparkles quota`, or
[storage quotas](../API.md#storage-quotas).

### Cold reads

For [cold reads](../specs/X07-cold-sparse-reads.md), Sparkles batches vocabulary
prefetches, grows read-ahead from 1 MiB to 4 MiB, and decodes join columns in parallel.
The hints apply to `flat` and `partitioned` stores alike. `sparkles serve` checks the
checksum of the planner statistics in the background once it is ready, and an embedded
dataset checks them in its first query that plans a join.
[Point lookups](../internals/OPTIMIZATIONS.md#cold-reads) decode 2,048-row frames; wider
joins decode full blocks.

Cache prewarming saves up to 4 GiB of blocks and resident pages in `prewarm.json` for
reload after restart (`serve --prewarm`). At 10.5M triples, cold `star-lookup` improved
from 11.4 ms to 3.3 ms and `star-join` from 78 ms to 33 ms. See
[startup warm-up](../USAGE.md#memory-and-caches) and
[`profile=io`](../API.md#the-io-profile).

### Loading data

- **Bulk loader:** `sparkles load` reads [RDF formats](../querying/formats-and-tooling.md#rdf-12-and-result-formats) and compressed streams, choosing delta staging or bulk rebuild by input size and restrictions.
- **Tabular and RML mappings:** imports CSV/TSV (default keys, W3C CSVW 270/270 passing, Tarql) and R2RML, RML-Core, and YARRRML over CSV, JSON, Parquet, and SQLite via `sparkles map` and stored mappings ([USAGE.md](../USAGE.md#loading-csv-and-tsv), [API.md](../API.md#stored-mappings)). JSON mappings keep exact numeric lexical forms, and long stored writes expose progress and cancellation through [the task API](../API.md#stored-mappings), also to a caller limited to some graphs. The web UI's [Mappings page](../visualization/ontology-workbench.md#stored-mappings) edits and runs stored mappings.

```sh
sparkles load --loc ./data/org dataset.nq.zst
sparkles map apply org-import --loc ./data/org --dry-run
```

Bulk rebuilds verify temporary runs and row counts before swapping generations, leaving the
previous head intact on failure.

## Segment tier

`serve --segment-tier-config` moves the data files of `partitioned` generations to an S3
bucket after each compaction or load, except for the SPO order that updates read. The
vocabulary, SPO, the statistics, the log and the delta stay local. A query that needs a
range outside the local cache downloads the whole range, verifies it and maps it, so its
first use waits for the download. The cache has a fixed limit, and a range larger than
that limit stays local. Each running transfer holds one range in memory. The bucket must
keep object versions, and the server never deletes from it. The [usage
guide](../USAGE.md#segment-tier) describes the file, the bucket and how a dataset leaves
the tier, and [`/$/tiering/{ds}`](../API.md#segment-tier) reports the transfers.

Offline commands cannot read a dataset with cold ranges, which
[item 1800](../ROADMAP-DETAILS.md#tier-5-backlog) tracks. In-memory datasets, `flat`
indexes, `lsm` generations with unmerged runs and replicas keep every file local. No
timing on quiet hardware has been recorded for cold reads
([item 455](../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation)).

## Transactions and durability

The [load planner](../../crates/sparkles-core/src/store/load_plan.rs) routes each write
between transactional delta staging and bulk generation rebuilds. Multi-operation updates,
open write transactions, source loads restricted to particular graphs, and patches
containing any delete row (even for an absent triple) always stay transactional.

```mermaid
flowchart TD
    first["Multi-operation or nested LOAD?"] -->|Yes| txn["Stage in delta"]
    first -->|No| checks["Patch delete or per-quad checks?"]
    checks -->|Yes| txn
    checks -->|No| size["Input qualifies for rebuild?"]
    size -->|No| txn
    size -->|Yes| bulk["Build generation"]
    txn --> guard["Check write guards on changes"]
    bulk --> guard
    guard -->|Reject| stop["Keep old head"]
    guard -->|Allow| publish["Commit change"]
```

- **Empty store load:** stages in delta up to `min(bulk_threshold, 8192)` estimated quads or 8 MiB decompressed; rebuilds above those limits.
- **Populated store, replacement, or standalone `LOAD`:** rebuilds above 250,000 estimated quads or 20,000,000 decompressed bytes (default threshold).
- **Staged bulk insert or patch:** rebuilds above 250,000 quads with no triple protections, managed-graph write permissions, control records, or delete rows.

Write guards inspect either candidate before publication; rejections keep the prior head.
Rebuilds swap `CURRENT` atomically, while ordinary commits sync WAL and new terms first
([commit sequence](../ARCHITECTURE.md#the-commit-boundary-durability-validation-and-previews)).
Readers and the writer share
[persistent delta and control maps](../specs/X16-storage-consolidation/SPEC.md#item-1152-outcome).

[Group commit](../specs/X09-group-commit-by-default.md) shares one durability fence across
updates, Graph Store writes, uploads, and patches (disable with `SPARKLES_GROUP_COMMIT=off`),
queuing up to 64 commits or 4 MiB per dataset (15–21 MiB RSS with 16 writers at 10.5M
triples; [benchmarks](../benchmarks/writes/RESULTS.md#durable-commit-latency)).
[Durable jobs](../specs/C26-durable-jobs-and-delivery.md#7-persistence-recovery-and-compatibility)
checkpoint a control keyspace (default cap 256 MiB) to `control.bin` alongside WAL v3 and
`control.log`.

The [commit recovery model](../../formal/README.md) checks acknowledgement
and recovery across four write attempts with up to two commits per fence.
The Rust test reopens six crash images from buffered writes and checks the
quads, catalog and digest chain. A [second model](../../formal/README.md#overlapping-group-commits)
checks four tickets with overlapping publication and synchronization. Its
tests reopen images after short writes and failed syncs. Both models treat
recovery as one step.

## Encryption at rest

Sparkles encrypts temporary query spill files (`--spill encrypted`),
[backup repositories](../operations/README.md#backups) with independent recovery keys
([encrypted repositories](../USAGE.md#encrypted-repositories), optionally
[write-only](../USAGE.md#write-only-repositories)), and sealed runtime model secrets (`--secrets-key`). [Encryption at rest](../specs/F11-encryption-at-rest.md) excludes
live indexes, vocabulary, and WAL; use host volume encryption for the data directory.

## Compaction, clones and integrity

- **Online and auto compaction:** builds `gen-NNNN` while writes continue, swapping `CURRENT` atomically and adapting to deletions, WAL size, age, and idle limits while deferring to loads and backups ([API.md](../API.md#automatic-compaction)).
- **Clones, dumps, and audits:** `sparkles clone` and HTTP clone fork snapshots with fresh UUIDs via reflink or copy. `sparkles dump` exports compressed N-Quads; `sparkles check` audits indexes, vocabulary, WAL, and derived indexes read-only ([USAGE.md](../USAGE.md#checking-a-database)).

Crash recovery removes incomplete build directories, renames stray generations above
`CURRENT`, and refuses directories missing `CURRENT`.

## Versioning and history

Monotonic commits power `AS OF` queries, snapshots, retention, diffs, change feeds,
branches, merges, RDF Patch, and Git sync ([versioning.md](versioning.md)). See
[USAGE.md](../USAGE.md#command-line-tools),
[ENVIRONMENT.md](../ENVIRONMENT.md#storage-query-execution-search-and-reasoning), and
[ARCHITECTURE.md](../ARCHITECTURE.md#storage-immutable-indexes-with-transactional-overlays).
