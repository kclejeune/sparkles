---
description: Compressed columnar permutation indexes, MVCC write-ahead log and group commit, online compaction, optional backup and spill encryption, quotas, and bulk loading.
---

# Storage and history

Persistent datasets require a writable local filesystem (NFS and read-only mounts are unsupported). One process holds `sparkles.lock` across the main store and its branches; other processes access a server-owned dataset over [HTTP](../integrations/README.md). One writer serializes commits while concurrent readers hold consistent snapshots.

Ordinary writes append to a WAL-backed delta overlay on an immutable base. On open, Sparkles trims torn WAL tails and refuses mid-log corruption. Compaction folds deltas into a new base generation; [snapshots and branches](versioning.md) retain older versions.

![Write path and background compaction](../images/storage-write-path.svg)

See [capability status](../CAPABILITIES.md#capability-status) and [Architecture](../ARCHITECTURE.md#storage-immutable-indexes-with-transactional-overlays).

## Storage and indexes

Sparkles stores quads across seven compressed columnar permutations with a front-coded vocabulary and per-generation statistics.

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

```sh
sparkles load --loc ./data/org dataset.nq.zst
sparkles map apply org-import --loc ./data/org --dry-run
```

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
| Empty store load | Rebuilds unless all sources are streams totaling ≤ 8 MiB decompressed. |
| Populated store, replacement, standalone `LOAD` | File estimate exceeds 250,000 quads or streams exceed 20,000,000 decompressed bytes at the default configurable threshold. |
| Staged bulk insert or patch | Batch exceeds 250,000 quads at the default threshold with no triple protections, permission to change managed graphs, control records, or delete rows. |

A source load restricted to particular graphs requires per-quad checks in a transaction, whereas a staged batch has already checked graph membership. Permission to change managed graphs prevents bulk rebuilding even when the batch contains no managed-graph edits, and a patch stays transactional once it encounters any delete row, even if the triple was absent.

Write guards inspect either candidate before publication; rejections keep the prior head. Rebuilds swap `CURRENT` atomically; ordinary commits sync WAL and new terms before publishing ([commit sequence](../ARCHITECTURE.md#the-commit-boundary-durability-validation-and-previews)). Readers and the writer share [persistent delta and control maps](../specs/X16-storage-consolidation/SPEC.md#item-1152-outcome).

[Group commit](../specs/X09-group-commit-by-default.md) shares one durability fence across updates, Graph Store writes, uploads, and patches, including datasets with SHACL guards or secondary indexes (disable with `--no-group-commit` or `SPARKLES_GROUP_COMMIT=off`). Preallocated writes ≤ 64 KiB use FUA write-through handles with `fdatasync` fallback. Each dataset queues up to 64 commits or 4 MiB ([write benchmarks](../benchmarks/writes/RESULTS.md#durable-commit-latency): 15–21 MiB RSS with 16 writers at 10.5M triples).

[Durable jobs](../specs/C26-durable-jobs-and-delivery.md#7-persistence-recovery-and-compatibility) checkpoint a control keyspace (default cap 256 MiB) to `control.bin` alongside WAL v3 and `control.log`.

## Encryption at rest

Sparkles encrypts query spill files (`--spill encrypted`), [backup repositories](../operations/README.md#backups), and [runtime secrets](../operations/README.md#settings-and-notifications) (`--secrets-key`). [Encryption at rest](../specs/F11-encryption-at-rest.md) excludes live indexes, vocabulary, and WAL; use host volume encryption.

## Compaction, clones and integrity

Sparkles compacts generations online and supports copy-on-write cloning and read-only auditing:

- **Online and auto compaction:** Builds `gen-NNNN` while writes continue, rewriting only changed blocks when no new vocabulary terms arrive and swapping `CURRENT` atomically. Auto compaction triggers on delta, WAL, age, or idle thresholds while deferring to loads and backups ([API.md](../API.md#automatic-compaction)).
- **Clones, dumps, audits:** `sparkles clone` and `POST /$/datasets/{ds}/clone` fork snapshots with fresh UUIDs via reflink or copy. `sparkles dump` exports compressed N-Quads ([backups](../operations/README.md#backups)); `sparkles check` audits indexes, vocabulary, WAL, and derived indexes read-only ([USAGE.md](../USAGE.md#checking-a-database)).

Crash recovery removes incomplete build directories, renames stray generations above `CURRENT`, and refuses directories missing `CURRENT`.

## Versioning and history

Monotonic commits power `AS OF` queries, snapshots, retention, diffs, change feeds, branches, merges, RDF Patch, and Git sync ([versioning.md](versioning.md)).

## Configuration and usage

See [USAGE.md](../USAGE.md#command-line-tools), [API.md](../API.md#index-settings), [ENVIRONMENT.md](../ENVIRONMENT.md#storage-query-execution-search-and-reasoning), and [ARCHITECTURE.md](../ARCHITECTURE.md#storage-immutable-indexes-with-transactional-overlays).

## Known gaps

Versioning gaps live in [versioning.md](versioning.md#known-gaps).

### Storage and execution

- **Scale and format:** Largest measured dataset is English DBpedia (1.24B triples). Run `sparkles migrate --check` before upgrading; stores outside the [format cutoff](../specs/X16-storage-consolidation/SPEC.md#phase-1-first-release-format-cutoff-item-479) need dump/reload.
- **Codecs and prewarm:** FSST is off by default (4–12% slower on string-heavy queries). Prewarm caps at 4 GiB.
- **Latency:** Idle starts can delay first queries ([dense exports](../specs/X07-cold-sparse-reads.md#dense-reads-at-101b), [warm lookups](../specs/X07-cold-sparse-reads.md#phase-4-and-the-join-read)).
- **Writes and encryption:** Small initial loads can rebuild indexes ([WAL latency](../benchmarks/writes/RESULTS.md#serial-latency-of-the-unified-wal-path), [spatial commits](../benchmarks/writes/RESULTS.md#spatial-index-commit-cost)). Live files are unencrypted.
- **Execution:** Plans [nest ≤ 4,000 levels](../API.md#nesting-limits), some order-dependent `DISTINCT` queries [cannot spill](../API.md#disk-spill), and public incremental views support tables only.
- **Memory:** Allocator overhead is ~1.16–1.2× counted bytes. Caller-owned snapshot getters bypass budgets; use `WriteTxn::prepare_read_view`.

## Roadmap

Designs: [tabular imports](../specs/C05-tabular-imports.md), [mappings](../specs/F19-mappings-and-virtual-graphs/README.md), [auto compaction](../specs/C13-automatic-compaction.md), [storage consolidation](../specs/X16-storage-consolidation/SPEC.md), [cold reads](../specs/X07-cold-sparse-reads.md), [compression/patterns](../specs/X11-index-compression-and-predicate-patterns.md), [group commit](../specs/X09-group-commit-by-default.md), [durable jobs](../specs/C26-durable-jobs-and-delivery.md), [encryption](../specs/F11-encryption-at-rest.md).
