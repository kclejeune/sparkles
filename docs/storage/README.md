---
description: Compressed columnar permutation indexes, MVCC write-ahead log and group commit, online compaction, encryption at rest, quotas, and bulk loading.
---

# Storage and history

Sparkles stores RDF quads in sorted, compressed permutation files paired with an MVCC write-ahead log, durable group commit, online compaction, and dataset storage quotas. The [capability matrix](../CAPABILITIES.md#capability-status) records delivery status, and [ARCHITECTURE.md](../ARCHITECTURE.md#storage-immutable-indexes-with-transactional-overlays) details the internal design.

Writes enter through transactional WAL commits or bulk generation builds, compact online into immutable permutation files, and feed the change log and WAL anchors that power [versioning, snapshots, and branches](versioning.md).

![Storage and write path: incoming writes pass through write guards, a checksummed WAL, and an in-memory delta overlay before atomic ArcSwap MVCC commit publication to concurrent readers, while online compaction folds deltas into immutable gen-NNNN base generations in the background](../images/storage-write-path.svg)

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
| Bulk loader and threshold | Streams W3C RDF formats (plain or gzip, xz, bzip2, zstd, brotli, LZ4) plus TriX, Thrift, Protobuf, and RDF/JSON in `sparkles load`. Eligible writes above 250,000 quads build a generation and swap `CURRENT` atomically; guarded, multi-op, or deletion writes stay transactional. |
| Tabular and RML mappings | Imports CSV/TSV via default keys, W3C CSVW (270/270 tests pass), or Tarql templates, and runs R2RML, RML-Core, and YARRRML over CSV, JSON, Parquet, and SQLite via `sparkles map` and stored mappings ([USAGE.md](../USAGE.md#loading-csv-and-tsv), [API.md](../API.md#stored-mappings)). |

```sh
sparkles load --loc ./data/org dataset.nq.zst
sparkles map apply org-import --loc ./data/org --dry-run
```

## Transactions and durability

Writes choose the bulk or transactional path by size and eligibility. Transactional commits acknowledge once their WAL fence makes them durable, sharing one fence across concurrent writers by default.

```mermaid
flowchart TD
    write["Load, upload, patch or update"] --> size{"Above 250,000 quads?"}
    size -->|"yes, bulk-eligible"| bulk["Bulk path · build a generation"]
    bulk --> switch["Switch CURRENT atomically"]
    size -->|"no, or must stay transactional"| txn["Transaction · delta and WAL records"]
    txn --> group{"Group commit on?"}
    group -->|"yes, the default"| shared["Concurrent commits share a fence"]
    group -->|"no"| solo["Each commit takes its own fence"]
    shared --> durable["Durable · acknowledge and publish"]
    solo --> durable
```

Readers observe consistent MVCC snapshots sharing persistent delta and control maps with the single serialized writer ([X16](../specs/X16-storage-consolidation/SPEC.md#item-1152-outcome)). The checksummed WAL trims torn tails on open and refuses mid-log corruption. Persistent datasets lock `sparkles.lock` across main and branch handles and require a writable local filesystem rather than NFS or read-only mounts.

Group commit batches updates, Graph Store writes, uploads, patches, SHACL guards, and indexed datasets behind one durability fence ([X09](../specs/X09-group-commit-by-default.md), [write benchmarks](../benchmarks/writes/RESULTS.md#written-through-annotation-records)); disable via `--no-group-commit` or `SPARKLES_GROUP_COMMIT=off`. Writes up to 64 KiB within preallocated space use write-through handles on FUA drives, falling back to `fdatasync`. Each dataset queues up to 64 commits or 4 MiB (15–21 MiB RSS under 16 concurrent writers at 10.5M triples). Durable jobs checkpoint a 256 MiB-capped control keyspace to `control.bin` alongside WAL v3 and `control.log` ([C26](../specs/C26-durable-jobs-and-delivery.md#7-persistence-recovery-and-compatibility)).

## Encryption at rest

Sparkles encrypts temporary query spill files under `--spill encrypted`, encrypts backup repositories with operator-supplied keys or passphrases ([backups](../operations/README.md#backups)), and seals write-only runtime secrets under `--secrets-key` ([settings](../operations/README.md#settings-and-notifications)). Live RDF index, vocabulary, and WAL files on local disk remain unencrypted (roadmap [item 65](../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation), [F11](../specs/F11-encryption-at-rest.md)); deployments needing encrypted live data rely on filesystem or volume encryption.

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
| Scale and format cutoff | Largest measured dataset is 1.24B-triple English DBpedia; pre-cutoff databases require `sparkles dump` and `load` (`sparkles migrate --check` flags obsolete files). | [Item 1](../ROADMAP-DETAILS.md#performance-follow-ups), [X16](../specs/X16-storage-consolidation/SPEC.md#phase-1-first-release-format-cutoff-item-479) |
| Codecs and cold reads | FSST stays off by default (4–12% slower on string-heavy queries). First-query wakeup, framed cold `export-1m`, and warm point-lookup checks carry tracked costs; prewarming caps at 4 GiB. | [Items 160, 516, 572, 573](../ROADMAP-DETAILS.md#performance-follow-ups) |
| Writes and encryption | Live RDF files stay unencrypted; serial message-free WAL latency, spatial write verification, and small first-load rebuilds remain tracked. | [Items 65, 448, 1097, 1490](../ROADMAP-DETAILS.md#contents) |
| Execution and memory | Eager fallbacks, non-spilling order-dependent `DISTINCT`, 4,000-level plan cap, allocator overhead (~1.16–1.2×), and graph views remain open. Caller-owned snapshot getters stay unbudgeted; use `WriteTxn::prepare_read_view` for checked reads. | [Items 7, 17, 27, 84, 88, 496–498](../ROADMAP-DETAILS.md#contents) |

## Roadmap

Core design specs are [C05](../specs/C05-tabular-imports.md), [C13](../specs/C13-automatic-compaction.md), [C26](../specs/C26-durable-jobs-and-delivery.md), [F11](../specs/F11-encryption-at-rest.md), [F19](../specs/F19-mappings-and-virtual-graphs/README.md), [X07](../specs/X07-cold-sparse-reads.md), [X09](../specs/X09-group-commit-by-default.md), [X11](../specs/X11-index-compression-and-predicate-patterns.md), and [X16](../specs/X16-storage-consolidation/SPEC.md), prioritized in the [central roadmap](../ROADMAP.md#completion-paths-for-partially-complete-specs).
