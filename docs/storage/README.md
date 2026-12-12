---
description: Compressed columnar permutation indexes, MVCC write-ahead log and group commit, online compaction, optional backup and spill encryption, quotas, and bulk loading.
---

# Storage and history

A persistent dataset needs a writable local filesystem. NFS and read-only mounts are unsupported. One process holds
`sparkles.lock` across the main store and its branches. While a server owns the
directory, other processes use [HTTP](../integrations/README.md). Within a store,
one writer serializes changes and concurrent readers keep their snapshots.

Ordinary writes add a delta to an immutable base. The write-ahead log (WAL)
protects that delta across restarts. On open, Sparkles trims a torn tail and
refuses corruption in the middle of the log. Compaction folds the delta into a
new base. [Snapshots and branches](versioning.md) can keep older versions readable.

![An ordinary write publishes a snapshot after the WAL is durable. Compaction builds a replacement base in the background.](../images/storage-write-path.svg)

The [capability matrix](../CAPABILITIES.md#capability-status) tracks storage features.
[Architecture](../ARCHITECTURE.md#storage-immutable-indexes-with-transactional-overlays)
describes the index layout and commit protocol.

## Storage and indexes

### Indexes and vocabulary

| Component | Design and behavior |
|---|---|
| Term encoding | Maps every RDF term to a 64-bit tagged id. Canonical integers, decimals, doubles, booleans, dates, and dateTimes store inline; all other terms stay in the vocabulary to preserve exact lexical identity. |
| Seven framed permutations | Stores SPO, SOP, PSO, POS, OSP, OPS, and GSPO in 32,768-row blocks split into 2,048-row frames so lookups decode only touched frames, with versions tracked in `meta.json`. |
| Vocabulary and numeric column | Memory-maps a front-coded base vocabulary with an append-only delta, optional FSST (`--vocab-codec fsst`, ~30% smaller, off by default), and an 8-byte numeric side column (`vocab.num`) for range filters and aggregates. |
| Statistics and predicate patterns | Keeps predicate, class, and graph counts plus delta-adjusted per-subject predicate patterns for default and union graphs, accelerating `GROUP BY ?p` and `spk:hasPredicate` ([X11](../specs/X11-index-compression-and-predicate-patterns.md#outcome)). |

Readers reject overflowing tenth-byte varints as corruption, and predicate patterns fall back to ordinary permutations under triple protections, RDFS on read, specific named graphs, or large deltas.

### Dataset index settings

The `index` settings kind selects `vocabCodec` (`front` or `fsst`) and `patterns` (`true` or `false`) for future generations, merging server flags, `serve --settings` locks, and runtime overrides in `index-settings.json` ([API.md](../API.md#index-settings)).

```sh
sparkles settings get org index
sparkles settings set org index.vocabCodec=fsst index.patterns=false
```

Bulk loads and compactions capture active settings when starting a generation. Codec changes require full compaction, partial compaction can omit pattern tables, and `sparkles stats --loc DIR --patterns` reports the active generation.

### Dataset storage quotas

A persistent dataset and its branches share one pre-commit storage quota counting live WAL, delta vocabulary, annotation, change-log, and sealed-index data while excluding unused preallocated space. Configure quotas via `--max-dataset-mb`, `sparkles quota`, or the [storage quota API](../API.md#storage-quotas).

### Cold reads

Read paths batch constant vocabulary prefetches, grow scan read-ahead from 1 MiB to 4 MiB, and decode join columns in parallel (reading single 2,048-row frames for point lookups and full blocks for wider joins; [X07](../specs/X07-cold-sparse-reads.md), [optimizations](../internals/OPTIMIZATIONS.md#cold-reads)). `serve --prewarm` snapshots cached blocks and resident pages (up to 4 GiB) into `prewarm.json` for low-priority reload after restart, cutting cold `star-lookup` from 11.4 ms to 3.3 ms and `star-join` from 78 ms to 33 ms at 10.5M triples. Startup warm-up maps executable pages before readiness ([USAGE.md](../USAGE.md#memory-and-caches)), and `profile=io` reports per-phase I/O counters ([API.md](../API.md#the-io-profile)).

### Loading data

| Ingest path | Behavior and reference |
|---|---|
| Bulk loader and threshold | `sparkles load` accepts [RDF files](../querying/formats-and-tooling.md#rdf-12-and-result-formats) and compressed streams. The [write path](#transactions-and-durability) depends on the operation, its restrictions and the input size. |
| Tabular and RML mappings | Imports CSV/TSV via default keys, W3C CSVW (270/270 tests pass), or Tarql templates, and runs R2RML, RML-Core, and YARRRML over CSV, JSON, Parquet, and SQLite via `sparkles map` and stored mappings ([USAGE.md](../USAGE.md#loading-csv-and-tsv), [API.md](../API.md#stored-mappings)). |

```sh
sparkles load --loc ./data/org dataset.nq.zst
sparkles map apply org-import --loc ./data/org --dry-run
```

## Transactions and durability

A large input alone does not guarantee a bulk rebuild. A SPARQL `LOAD` inside a
multi-operation update or an open write transaction stays in that transaction.
For example, a `LOAD` followed by a `DELETE` in one request must succeed or fail
as a unit.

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

The [load planner](../../crates/sparkles-core/src/store/load_plan.rs) distinguishes
three cases for inputs that can take either path.

| Input | When Sparkles rebuilds |
|---|---|
| Ordinary load into an empty store | Sparkles rebuilds unless all sources are streams with at most 8 MiB of decompressed input in total. |
| Load into a populated store, replacement or standalone SPARQL `LOAD` | The file estimate exceeds 250,000 quads or the streams exceed 20,000,000 decompressed bytes at the default threshold. |
| Staged bulk insert or patch | The batch exceeds 250,000 quads by default and has no triple protections, permission to change managed graphs, control records or patch delete row. |

A source load restricted to particular graphs needs per-quad checks in a
transaction. A staged batch has already checked graph membership. A patch stays
transactional once it encounters a delete row, even if the triple was absent.

A validation guard can inspect either candidate, including a newly built generation.
A refusal leaves the old head in place. For a successful rebuild, Sparkles switches
`CURRENT` atomically. For an ordinary persistent change, it synchronizes the WAL and
new terms before publishing the snapshot and acknowledging the commit. Concurrent
writers can share that synchronization. The [commit sequence](../ARCHITECTURE.md#the-commit-boundary-durability-validation-and-previews)
also covers previews and unchanged data. Readers share persistent delta and control
maps with the writer ([X16](../specs/X16-storage-consolidation/SPEC.md#item-1152-outcome)).

Group commit batches updates, Graph Store writes, uploads, patches, SHACL guards, and indexed datasets behind one durability fence ([X09](../specs/X09-group-commit-by-default.md), [write benchmarks](../benchmarks/writes/RESULTS.md#written-through-annotation-records)); disable via `--no-group-commit` or `SPARKLES_GROUP_COMMIT=off`. Writes up to 64 KiB within preallocated space use write-through handles on FUA drives, falling back to `fdatasync`. Each dataset queues up to 64 commits or 4 MiB (15–21 MiB RSS under 16 concurrent writers at 10.5M triples). Durable jobs checkpoint a 256 MiB-capped control keyspace to `control.bin` alongside WAL v3 and `control.log` ([C26](../specs/C26-durable-jobs-and-delivery.md#7-persistence-recovery-and-compatibility)).

## Encryption at rest

Sparkles encrypts temporary query spill files under `--spill encrypted`, encrypts backup repositories with operator-supplied keys or passphrases ([backups](../operations/README.md#backups)), and seals write-only runtime secrets under `--secrets-key` ([settings](../operations/README.md#settings-and-notifications)). Live RDF index, vocabulary, and WAL files on local disk remain unencrypted (roadmap [item 65](../ROADMAP.md), [F11](../specs/F11-encryption-at-rest.md)); deployments needing encrypted live data rely on filesystem or volume encryption.

## Compaction, clones and integrity

| Operation | Behavior and reference |
|---|---|
| Online and auto compaction | Builds `gen-NNNN` from a snapshot while writes continue, running partial block rewrites when no new vocabulary terms arrive and swapping `CURRENT` atomically. Automatic compaction triggers on delta, WAL, age, or idle thresholds while deferring to loads and backups ([API.md](../API.md#automatic-compaction)). |
| Clones, dumps, and audits | `sparkles clone` and `POST /$/datasets/{ds}/clone` fork snapshots with fresh UUIDs sharing base files via reflink or copy. `sparkles dump` exports compressed N-Quads ([backups](../operations/README.md#backups)), and `sparkles check` audits indexes, vocabulary, WAL, and derived indexes read-only ([USAGE.md](../USAGE.md#checking-a-database)). |

After power loss, opening removes incomplete build directories, renames stray generations above `CURRENT`, and refuses directories lacking `CURRENT`.

## Versioning and history

Every committed write advances a gap-free commit sequence powering point-in-time `AS OF` (`?at=`) queries, named snapshots, retention windows, diffs, change feeds, history queries, zero-copy branches, three-way merges, RDF Patch, and canonical Git export and import. See [Versioning, time travel, branches, and Git sync](versioning.md).

## Configuration and usage

CLI loading, tabular imports, mappings, and integrity checks live in [USAGE.md](../USAGE.md#command-line-tools). Index settings, quotas, compaction, and I/O profiling live in [API.md](../API.md#index-settings), environment switches in [ENVIRONMENT.md](../ENVIRONMENT.md#storage-query-execution-search-and-reasoning), and engine internals in [ARCHITECTURE.md](../ARCHITECTURE.md#storage-immutable-indexes-with-transactional-overlays).

## Known gaps

Versioning and history gaps live in [versioning.md](versioning.md#known-gaps).

### Storage and execution

| Area | Current limitation | Roadmap |
|---|---|---|
| Scale and format cutoff | Largest measured dataset is 1.24B-triple English DBpedia; pre-cutoff databases require `sparkles dump` and `load` (`sparkles migrate --check` flags obsolete files). | [Item 1](../ROADMAP.md), [X16](../specs/X16-storage-consolidation/SPEC.md#phase-1-first-release-format-cutoff-item-479) |
| Codecs and cold reads | FSST stays off by default (4–12% slower on string-heavy queries). First-query wakeup, framed cold `export-1m`, and warm point-lookup checks carry tracked costs; prewarming caps at 4 GiB. | [Items 160, 516, 572, 573](../ROADMAP.md) |
| Writes and encryption | Live RDF files stay unencrypted; serial message-free WAL latency, spatial write verification, and small first-load rebuilds remain tracked. | [Items 65, 448, 1097, 1490](../ROADMAP.md) |
| Execution and memory | Eager fallbacks, non-spilling order-dependent `DISTINCT`, 4,000-level plan cap, allocator overhead (~1.16–1.2×), and graph views remain open. Caller-owned snapshot getters stay unbudgeted; use `WriteTxn::prepare_read_view` for checked reads. | [Items 7, 17, 27, 84, 88, 496–498](../ROADMAP.md) |

## Roadmap

Core design specs are [C05](../specs/C05-tabular-imports.md), [C13](../specs/C13-automatic-compaction.md), [C26](../specs/C26-durable-jobs-and-delivery.md), [F11](../specs/F11-encryption-at-rest.md), [F19](../specs/F19-mappings-and-virtual-graphs/README.md), [X07](../specs/X07-cold-sparse-reads.md), [X09](../specs/X09-group-commit-by-default.md), [X11](../specs/X11-index-compression-and-predicate-patterns.md), and [X16](../specs/X16-storage-consolidation/SPEC.md), prioritized in the [central roadmap](../ROADMAP.md#completion-paths-for-partially-complete-specs).
