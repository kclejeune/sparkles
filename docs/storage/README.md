---
description: Compressed columnar permutation indexes, MVCC write-ahead log and group commit, online compaction, optional backup and spill encryption, quotas, and bulk loading.
---

# Storage and history

Persistent datasets require a writable local filesystem (NFS and read-only mounts are unsupported). One process holds `sparkles.lock` across the main store and its branches; other processes access a server-owned dataset over [HTTP](../integrations/README.md). One writer serializes commits while concurrent readers hold consistent snapshots.

Ordinary writes append to a WAL-backed delta overlay on an immutable base. On open, Sparkles trims torn WAL tails and refuses mid-log corruption. Compaction folds deltas into a new base generation; [snapshots and branches](versioning.md) retain older versions.

![Write path and background compaction](../images/storage-write-path.svg)

See [capability status](../CAPABILITIES.md#capability-status) and [Architecture](../ARCHITECTURE.md#storage-immutable-indexes-with-transactional-overlays).

## Storage and indexes

Sparkles exposes seven logical quad orders with a front-coded vocabulary and per-generation statistics.
By default the writer stores all seven orders as compressed columns.

The experimental setting `SPARKLES_FORMAT6_DEFAULT_GSPO=1` selects Format 6
for persistent bulk builds, compaction and archive import. When every base
quad belongs to the default graph, the writer sets `default-gspo-v1`, leaves
the GSPO range list empty and requires dataset reader 19. GSPO reads the
graph column first from the SPO frames. A separate directory of logical
block boundaries and separate decoded cache entries use memory, while the
two orders share the physical files.

Opening a dataset or appending a transaction preserves its layout. A virtual
base keeps the projection through default-only partial compaction. The first
named graph write remains visible in the delta. Folding a mixed base requires
one full rebuild to store GSPO physically, even with partial compaction
requested. The dataset reader requirement remains high enough for retained
generations. Bulk rebuilds of virtual bases use the locked builder so each
new member records its final generation number.

On Unix, `SPARKLES_FORMAT7_LSM=1` opts into Format 7 for partitioned
builds and compaction. The setting also selects a mutable delta with one
canonical quad per edit and contiguous 32-bit row numbers in each order.
Scans project rows in batches. Borrowing a key slice can retain a projected
copy of that leaf. Old snapshots keep their rows alive until their last
reference disappears. Permission masks and metered overlays copy the
leaves they edit into private storage. This can use more memory during a
request and lets the snapshot release the temporary storage with the request.

Format 7 requires dataset reader 20 and the `delta-runs-v1` feature, even
when the seed has no runs. A partial compaction links the local seed and
writes the net changes in a new immutable run. Each insertion must add an
absent quad and each deletion must remove a present one. Before adding a
fifth run the writer merges the two oldest runs and cancels opposite edits
of the same quad. History charges linked files once and excludes files
already held by the current generation. Before an automatic compaction,
the history check assumes the candidate may need independent copies of
all members. This can defer a flush that would fit with hard links.

The first named write to a virtual base stays in the delta until a full
compaction builds physical GSPO. A cold, tier-bound or linked seed also
takes the full build path. Generations with runs stay local. A run budget overflow,
an exhausted vocabulary gap or a binding build memory limit selects a full
build. A partitioned full build needs at least 128 MiB for its builder
plan. The reader opens existing Format 7 datasets without the setting.
Disabling the writer keeps the dataset reader floor in place.

Every stored permutation requires a segment directory, even when it has no
rows. A read with too little memory to retain the sparse vocabulary keys
still validates `vocab.idx` and searches the mapped block offsets.

With a server memory pool, a bulk builder reserves its working set before
reading sources. Parsing, vocabulary construction, sorting and statistics
reuse that reservation in successive phases. The plan accounts for the host
and cgroup limits and normally uses at most half of the pool. Each builder
needs at least 128 MiB. A staged load reserves additional space for its rows
and term keys. With a shared pool, the admitted builder writes the generation
even when staging succeeds. This avoids a separate compaction budget and
a remap of the entire base vocabulary. If the stage cannot fit, the builder
reads the input directly. The generation metadata records why optional predicate patterns were skipped.

### Indexes and vocabulary

- **Term encoding:** 64-bit tagged IDs; canonical integers, decimals, doubles, booleans, dates, and dateTimes store inline, while other terms stay in the vocabulary to preserve lexical identity.
- **Seven permutations:** SPO, SOP, PSO, POS, OSP, OPS, and GSPO in 32,768-row blocks split into 2,048-row frames (`meta.json` tracks versions). Overflowing tenth-byte varints fail as corruption.
- **Vocabulary and numeric column:** Memory-mapped front-coded base with append-only delta, optional FSST (`--vocab-codec fsst`, ~30% smaller, off by default), and 8-byte `vocab.num` side column for numeric filters and aggregates.
- **Statistics and patterns:** Tracks predicate, class, and graph counts plus [predicate patterns](../specs/X11-index-compression-and-predicate-patterns.md#outcome) for default/union graphs (`GROUP BY ?p`, `spk:hasPredicate`), falling back under triple protections, RDFS on read, specific named graphs, or large deltas.

### Dataset index settings

`index` settings select `vocabCodec` (`front` or `fsst`) and `patterns` (`true` or `false`) for future generations, merging server flags, `serve --settings` locks, and `index-settings.json` ([API.md](../API.md#index-settings)):

```sh
sparkles settings get org index
sparkles settings set org index.vocabCodec=fsst index.patterns=false
```

Bulk loads and compactions capture active settings. Codec changes require full compaction; partial compaction can omit pattern tables. Inspect via `sparkles stats --loc DIR --patterns`.

### Dataset storage quotas

A dataset and its branches share one pre-commit quota counting live WAL, delta vocabulary, annotation, change-log, and sealed-index bytes (excluding unused preallocated space), set via `--max-dataset-mb`, `sparkles quota`, or [storage quotas](../API.md#storage-quotas).

### Cold reads

For [cold reads](../specs/X07-cold-sparse-reads.md), Sparkles batches constant vocabulary prefetches, grows read-ahead from 1 MiB to 4 MiB, and decodes join columns in parallel. [Point lookups](../internals/OPTIMIZATIONS.md#cold-reads) decode 2,048-row frames; wider joins decode full blocks.

`serve --prewarm` saves up to 4 GiB of cached blocks and resident pages in `prewarm.json` for reload after restart (at 10.5M triples: cold `star-lookup` 11.4 ms → 3.3 ms, `star-join` 78 ms → 33 ms). [Startup warm-up](../USAGE.md#memory-and-caches) maps executable pages before readiness; [`profile=io`](../API.md#the-io-profile) reports per-phase I/O counters.

### Loading data

- **Bulk loader:** `sparkles load` reads [RDF formats](../querying/formats-and-tooling.md#rdf-12-and-result-formats) and compressed streams, choosing delta or bulk rebuild by input size and restrictions.
- **Tabular and RML mappings:** Imports CSV/TSV (default keys, W3C CSVW with 270/270 tests passing, Tarql) and runs R2RML, RML-Core, and YARRRML over CSV, JSON, Parquet, and SQLite via `sparkles map` and stored mappings ([USAGE.md](../USAGE.md#loading-csv-and-tsv), [API.md](../API.md#stored-mappings)).

JSON and JSON Lines mappings keep each numeric token as written. For example,
`1`, `1.00` and `1E+0` produce an integer, a decimal and a double with those
lexical forms. Long stored writes expose progress and cancellation through
[the task API](../API.md#stored-mappings).

```sh
sparkles load --loc ./data/org dataset.nq.zst
sparkles map apply org-import --loc ./data/org --dry-run
```

A bulk rebuild checks its temporary runs and row counts before publishing the new
generation. If encoding or writing the final run fails, the previous generation
stays current. When the change log cannot retain a complete set of changes within its
limits, it records a summary with the commit metadata.

## Transactions and durability

The [load planner](../../crates/sparkles-core/src/store/load_plan.rs) routes between transactional delta staging and bulk generation rebuilds. Multi-operation updates, open write transactions, source loads restricted to particular graphs, and patches containing any delete row stay transactional.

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

| Input | Rebuild condition |
|---|---|
| Empty store load | Stages through a delta transaction for file or buffered bodies up to `min(bulk_threshold, 8192)` estimated quads or streams totaling ≤ 8 MiB decompressed; rebuilds above those thresholds. |
| Populated store, replacement, standalone `LOAD` | File estimate exceeds 250,000 quads or streams exceed 20,000,000 decompressed bytes at the default configurable threshold. |
| Staged bulk insert or patch | Batch exceeds 250,000 quads at the default threshold with no triple protections, permission to change managed graphs, control records, or delete rows. |

A source load restricted to particular graphs requires per-quad checks in a transaction, whereas a staged batch has already checked graph membership. Permission to change managed graphs prevents bulk rebuilding even when the batch contains no managed-graph edits, and a patch stays transactional once it encounters any delete row, even if the triple was absent.

Write guards inspect either candidate before publication; rejections keep the prior head. Rebuilds swap `CURRENT` atomically; ordinary commits sync WAL and new terms before publishing ([commit sequence](../ARCHITECTURE.md#the-commit-boundary-durability-validation-and-previews)). Readers and the writer share [persistent delta and control maps](../specs/X16-storage-consolidation/SPEC.md#item-1152-outcome).

[Group commit](../specs/X09-group-commit-by-default.md) shares one durability fence across updates, Graph Store writes, uploads, and patches, including datasets with SHACL guards or secondary indexes (disable with `SPARKLES_GROUP_COMMIT=off`). Preallocated writes ≤ 64 KiB use FUA write-through handles with `fdatasync` fallback. Each dataset queues up to 64 commits or 4 MiB ([write benchmarks](../benchmarks/writes/RESULTS.md#durable-commit-latency): 15–21 MiB RSS with 16 writers at 10.5M triples).

[Durable jobs](../specs/C26-durable-jobs-and-delivery.md#7-persistence-recovery-and-compatibility) checkpoint a control keyspace (default cap 256 MiB) to `control.bin` alongside WAL v3 and `control.log`.

## Encryption at rest

Sparkles provides optional encryption for temporary query spill files (`sparkles serve --spill encrypted`), [backup repositories](../operations/README.md#backups) (configured with independent recovery keys via [encrypted repositories](../USAGE.md#encrypted-repositories)), and sealed [runtime model secrets](../operations/README.md#settings-and-notifications) (`--secrets-key`). [Encryption at rest](../specs/F11-encryption-at-rest.md) excludes live indexes, vocabulary, and WAL; protect the data directory with host volume encryption.

## Compaction, clones and integrity

Sparkles compacts generations online and supports copy-on-write cloning and read-only auditing:

- **Online and auto compaction:** Builds `gen-NNNN` while writes continue, rewriting only changed blocks when no new vocabulary terms arrive and swapping `CURRENT` atomically. Server and opt-in embedded workers adapt to deletions and write pressure, respect WAL, age and idle limits and defer to loads and backups ([API.md](../API.md#automatic-compaction)).
- **Clones, dumps, audits:** `sparkles clone` and `POST /$/datasets/{ds}/clone` fork snapshots with fresh UUIDs via reflink or copy. `sparkles dump` exports compressed N-Quads ([backups](../operations/README.md#backups)); `sparkles check` audits indexes, vocabulary, WAL, and derived indexes read-only ([USAGE.md](../USAGE.md#checking-a-database)).

Crash recovery removes incomplete build directories, renames stray generations above `CURRENT`, and refuses directories missing `CURRENT`.

## Versioning and history

Monotonic commits power `AS OF` queries, snapshots, retention, diffs, change feeds, branches, merges, RDF Patch, and Git sync ([versioning.md](versioning.md)).

## Configuration and usage

See [USAGE.md](../USAGE.md#command-line-tools), [API.md](../API.md#index-settings), [ENVIRONMENT.md](../ENVIRONMENT.md#storage-query-execution-search-and-reasoning), and [ARCHITECTURE.md](../ARCHITECTURE.md#storage-immutable-indexes-with-transactional-overlays).
