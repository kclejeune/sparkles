---
description: Compressed columnar permutation indexes, MVCC write-ahead log and group commit, online compaction, optional encryption, quotas, and bulk loading.
---

# Storage and history

RDF workloads mix large analytical scans with small transactional edits that must stay
durable on crash. Sparkles keeps immutable, compressed base generations beneath a WAL-backed
delta overlay so reads stay lock-free and writes acknowledge only after durability sync.
Durable commits are complete. Storage, loading, and compaction are core complete. New
persistent datasets build Format 6, Format 5 stays selectable, Unix-only Format 7 is
opt-in, and server tiering remains open. NFS and read-only mounts are unsupported. FSST is off by default, and live indexes,
vocabulary, and WAL stay unencrypted on disk
([feature index](../FEATURES.md#storage-and-history),
[limits](../architecture-limitations.md#storage-and-durability)).

One process holds `sparkles.lock` across a dataset and its branches; other processes access
a server-owned directory over [HTTP](../integrations/README.md). On open, Sparkles trims
torn WAL tails and refuses mid-log corruption.

![Write path and background compaction](../images/storage-write-path.svg)

## Storage and indexes

Sparkles exposes seven logical quad orders with a front-coded vocabulary and per-generation
statistics. The first index build of a new persistent dataset writes Format 6 on every
platform. The other layouts are selected explicitly.

| Format | Setting | Reader floor | Layout and tradeoff |
|---|---|---|---|
| Format 6 (default) | None, or `SPARKLES_INDEX_FORMAT=6` | Reader 15, or 17 with `stats.bin` | Splits the vocabulary and all seven physical quad orders into partitions, so a partial compaction can add new terms. |
| Format 5 | `SPARKLES_INDEX_FORMAT=5` | Reader 5, or 17 with `stats.bin` | Stores one file set per quad order and one vocabulary. In-memory datasets and empty first generations always use it. |
| Format 6 with virtual GSPO (experimental) | `SPARKLES_FORMAT6_DEFAULT_GSPO=1` | Reader 19 (`default-gspo-v1`) | Omits physical GSPO on default-graph-only bases by projecting SPO, cutting disk use. |
| Format 7 (Unix only) | `SPARKLES_FORMAT7_LSM=1` | Reader 20 (`delta-runs-v1`) | Uses partitioned builds, mutable canonical deltas, and linked immutable runs. |

The setting applies when a dataset builds its first index, by a bulk load, a compaction,
an archive import or a rebuilt clone of an in-memory dataset. Library callers set the same
choice for one store with `BuildOptions::index_format`. A dataset that already holds an
index keeps its format, so existing Format 5 datasets are not converted, and a rebuilt
clone keeps the format of its source. `CompactOptions::format6` converts a Format 5
dataset explicitly. A compaction limited to less than 128 MiB writes Format 5, because a
partitioned build needs at least that much. An older build that does not know Reader 15
refuses a dataset once its first Format 6 generation is published.

Format 6 has three costs that Format 5 does not have. A compaction under a build-memory
limit rebuilds the whole index, and a server applies such a limit by default through its
memory pool. A bulk load into a dataset with data holds the writer lock for the whole
rebuild instead of staging the build beside other writers. A full compaction sorts through
the bulk builder instead of streaming the previous generation. Deployments that depend on
these paths can select Format 5 before the first load.
[Item 1774](../ROADMAP-DETAILS.md#performance-follow-ups) tracks them.

Format 7 is not the Unix default, for these reasons, which
[item 1773](../ROADMAP-DETAILS.md#performance-follow-ups) tracks.

- A build-memory limit disables its run flushes, so a server with a memory pool rebuilds the whole index at each compaction.
- `SPARKLES_FORMAT7_LSM` changes the writer and the delta representation of the whole process, including Format 5 and in-memory datasets, so one dataset cannot select Format 7.
- In-memory compactions with a grant below 128 MiB are refused under the Format 7 writer.
- Staged bulk loads do not apply, and generations with runs cannot move to a segment tier.
- Continuous integration covers the writer through dedicated tests only, and no quiet Intel timing has been recorded.

A virtual Format 6 base stays virtual across default-only partial compaction; the first
named-graph write stays in the delta until a full rebuild writes physical GSPO. Format 7
writes net changes into linked immutable runs and merges the two oldest runs before adding
a fifth. Generations with runs stay local, and the pre-compaction history check assumes
independent copies of all members, so it can defer a flush that would fit with hard links.
Permission masks and metered overlays copy edited leaves into private storage, and old
snapshots keep their rows alive until released, so requests can use more memory. Format 7
falls back to a full build on cold, tier-bound, or linked seeds, run-budget overflows,
exhausted vocabulary gaps, or a binding build-memory limit. Partitioned full builds need at
least 128 MiB in the builder plan. Disabling either opt-in writer keeps the reader floor
required by retained generations, and readers open existing Format 6 or 7 datasets without
the setting.

With a server memory pool, a bulk builder reserves its working set before reading sources
(usually at most half the pool, minimum 128 MiB), reusing that reservation across parsing,
vocabulary construction, sorting, and statistics.

### Indexes and vocabulary

- **Term encoding:** 64-bit tagged IDs store canonical integers, decimals, doubles, booleans, dates, and dateTimes inline; other terms stay in the vocabulary to keep lexical identity.
- **Seven permutations:** SPO, SOP, PSO, POS, OSP, OPS, and GSPO in 32,768-row blocks split into 2,048-row frames (`meta.json` tracks versions).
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
[Point lookups](../internals/OPTIMIZATIONS.md#cold-reads) decode 2,048-row frames; wider
joins decode full blocks.

Cache prewarming saves up to 4 GiB of blocks and resident pages in `prewarm.json` for
reload after restart (`serve --prewarm`). At 10.5M triples, cold `star-lookup` improved
from 11.4 ms to 3.3 ms and `star-join` from 78 ms to 33 ms. See
[startup warm-up](../USAGE.md#memory-and-caches) and
[`profile=io`](../API.md#the-io-profile).

### Loading data

- **Bulk loader:** `sparkles load` reads [RDF formats](../querying/formats-and-tooling.md#rdf-12-and-result-formats) and compressed streams, choosing delta staging or bulk rebuild by input size and restrictions.
- **Tabular and RML mappings:** imports CSV/TSV (default keys, W3C CSVW 270/270 passing, Tarql) and R2RML, RML-Core, and YARRRML over CSV, JSON, Parquet, and SQLite via `sparkles map` and stored mappings ([USAGE.md](../USAGE.md#loading-csv-and-tsv), [API.md](../API.md#stored-mappings)). JSON mappings keep exact numeric lexical forms, and long stored writes expose progress and cancellation through [the task API](../API.md#stored-mappings), also to a caller limited to some graphs.

```sh
sparkles load --loc ./data/org dataset.nq.zst
sparkles map apply org-import --loc ./data/org --dry-run
```

Bulk rebuilds verify temporary runs and row counts before swapping generations, leaving the
previous head intact on failure.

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

## Encryption at rest

Sparkles encrypts temporary query spill files (`--spill encrypted`),
[backup repositories](../operations/README.md#backups) with independent recovery keys
([encrypted repositories](../USAGE.md#encrypted-repositories)), and sealed runtime model
secrets (`--secrets-key`). [Encryption at rest](../specs/F11-encryption-at-rest.md) excludes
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
