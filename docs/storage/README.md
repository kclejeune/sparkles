---
description: Compressed permutation indexes, bulk loading, transactions and durability, compaction, and versioning with time travel, diffs, branches and merges.
---

# Storage and history

Sparkles stores RDF quads in QLever-style sorted, compressed permutation files with an MVCC write-ahead log, durable group commit, online compaction, and git-like versioning with time travel, diffs, change feeds, branches, and merges. The [capability matrix](../FEATURES.md#capability-status) records delivery status for each area.

| Section | Topics |
|---|---|
| [Storage and indexes](#storage-and-indexes) | Permutations, vocabulary codecs, cold-read tuning, bulk loading, transactions, group commit, compaction, and clones. |
| [Versioning and history](#versioning-and-history) | Numbered commits, time travel, diffs, change feeds, history queries, branches, merges, and RDF Patch. |
| [Configuration and usage](#configuration-and-usage) | Links to CLI, tabular import, compaction, diff, and history references. |
| [Known gaps](#known-gaps) | Scale boundaries, format cutoff, memory accounting, and history or replication limits. |

## Storage and indexes

The storage engine combines TDB2-style bulk loads, durable transactions, compaction, and backups with immutable sorted-block index generations.

### Indexes and vocabulary

* **Term encoding.** Every RDF term maps to a 64-bit tagged id. Canonical lexical forms of `xsd:integer`, `xsd:decimal`, `xsd:double`, `xsd:boolean`, `xsd:dateTime`, and `xsd:date` are stored inline; all other terms live in the vocabulary so exact RDF lexical identity is preserved.
* **Seven framed permutations.** Each generation stores seven index orders (SPO, SOP, PSO, POS, OSP, OPS, and GSPO) in compressed blocks of 32,768 rows. Every block column is split into 2,048-row frames with a first-key directory, so point lookups, short range scans, and index joins decode only the frames they touch. Index column frames, bounded point reads, builder run blocks and pattern readers reject overflowing tenth-byte varints as corruption. Each generation records its format version and active block features in `meta.json`.
* **Vocabulary compression.** The base vocabulary is sorted, front-coded, and memory-mapped, with an append-only delta vocabulary for subsequent writes. Passing `--vocab-codec fsst` during a load or compaction compresses key suffixes with FSST, shrinking `vocab.dat` by roughly 30%. FSST is off by default because it slows string-heavy query workloads ([X11](../specs/X11-index-compression-and-predicate-patterns.md#item-108-faster-fsst-reads)).
* **Numeric side column.** `vocab.num` stores the exact 8-byte numeric value of every non-canonical numeric literal (such as `xsd:float` coordinates or `xsd:int`), allowing range filters, sorts, and aggregates to avoid string decoding. Bulk loads and compactions write it automatically; `sparkles vocab-index` builds it for existing datasets ([USAGE.md](../USAGE.md#command-line-tools)).
* **Planner statistics and predicate patterns.** Generations retain predicate, class, and graph statistics plus per-subject predicate patterns for the default graph and the union of named graphs ([X11](../specs/X11-index-compression-and-predicate-patterns.md#outcome)). Corrected against the live delta, predicate patterns accelerate `GROUP BY ?p` with `COUNT(DISTINCT ?s)`, `SELECT DISTINCT ?p`, `spk:hasPredicate` (`ql:has-predicate`), and class profiles. Queries under triple protections, RDFS on read, specific named-graph sets, or large deltas fall back to ordinary permutations.

### Dataset storage quotas

A persistent dataset and its branches share one storage quota. The quota counts the
data in each branch's write-ahead log, delta vocabulary, annotations and change log.
Unused space allocated ahead of these files is excluded, including the open change-log
segment's trailing zeros. Sealed segment indexes count toward the quota. Preallocation
still occupies disk space. See the [storage quota API](../API.md#storage-quotas).

### Dataset index settings

The `index` settings kind controls the codec and pattern tables for future generations
of a dataset. The `vocabCodec` field takes `front` or `fsst`, and `patterns` takes a
boolean. Front coding and enabled patterns are the built-in defaults. With
`serve --settings`, the flags `--vocab-codec` and `--no-patterns` supply server
defaults below the file's `defaults.index` and `datasets.<name>.index` layers.
An administrator can override an unlocked field at runtime.

```sh
sparkles settings get org index
sparkles settings set org index.vocabCodec=fsst index.patterns=false
sparkles settings reset org index.patterns
```

The [settings API](../API.md#index-settings) exposes the same layers and locks.
Rust callers use `Dataset::settings().index()` to read or update the policy.
A persistent dataset keeps its runtime overrides in `index-settings.json`. Standalone
loads and compactions also read this layer. With no configured codec, a rebuild keeps
the current generation's codec. Standalone `sparkles load --loc` and `sparkles compact`
report when a saved setting overrides `--vocab-codec` or `--no-patterns`.

Bulk loads and compactions capture both options when they start writing a generation.
A codec change requires a full compaction. Partial compaction can omit pattern tables
and a full pass builds them when enabled and missing from a prior disabled build.
A branch relink uses main's generation, including its codec and pattern tables.
Existing readers keep their generation across a switch. Use `sparkles stats --loc DIR
--patterns` to see the codec and pattern tables of the current generation.

### Cold reads

Read paths are tuned for queries running against data that is not resident in the block or OS page cache ([X07](../specs/X07-cold-sparse-reads.md), [API.md](../API.md#the-io-profile)).

* **Batched hints and adaptive read-ahead.** Queries prefetch vocabulary groups for all constants in one batch and issue read hints for initial scans at plan time. Each scan maintains its own read-ahead window that grows from 1 MiB to a target of 4 MiB. Warm repeat queries issue no hints.
* **Parallel frame decoding and whole-block switching.** Index joins decode required columns on a dedicated pool while observing cancellation and deadlines. Point lookups decode individual 2,048-row frames, whereas an index join touching more than a quarter of a block's frames reads the whole block on its first cold frame to avoid repeated random reads.
* **Restart prewarming.** `sparkles serve --prewarm` records cached decoded blocks and resident vocabulary/directory pages in `prewarm.json` on shutdown and every `--prewarm-interval` seconds (default 300 s, up to 4 GiB). On restart, the server reloads them in the background at reduced CPU priority once ready, ignoring mismatched generations and refusing unknown versions with a warning. On a 10.5M-triple benchmark dataset, prewarming reduces cold `star-lookup` from 11.4 ms to 3.3 ms and `star-join` from 78 ms to 33 ms after 15 ms and 71 ms of background reading.
* **Startup warm-up.** Before reporting ready, `sparkles serve` runs a zero-data query on a scratch store and maps the executable's code pages in the background (adding about 100 MB of shared file pages to RSS). Disable these steps with `--no-warm-up` and `--no-code-prefault`; embedded library openings run neither ([USAGE.md](../USAGE.md#memory-and-caches)).
* **I/O profiling.** Callers with the `metrics` permission can pass `profile=io` to inspect per-phase timings, decoded columns, requested bytes, and sampled page residency. `/$/metrics` tracks decoded columns, read-ahead bytes, and vocabulary groups read.

### Loading data

* **Parallel bulk loader.** The bulk loader parses Turtle, N-Triples, N-Quads, TriG, RDF/XML, and JSON-LD (raw or compressed with gzip, xz, bzip2, zstd, brotli, or LZ4), choosing streaming or buffered mode automatically and falling back to external sorting when input exceeds the memory budget. `sparkles load` and `Dataset::load_file` also accept TriX, RDF Thrift, RDF Protobuf, and RDF/JSON.
* **Bulk vs. transactional path selection.** Loads, graph replacements, single-operation SPARQL `LOAD` requests, bulk inserts, and RDF Patches share one threshold (250,000 quads by default, estimated at ~80 bytes/quad with up to 20 MB plus one byte of stream lookahead). Writes above the threshold take the bulk path, rebuilding a generation and switching `CURRENT` atomically. Loads into an empty store always take the bulk path unless every input is a stream under 8 MiB, while a small first Graph Store `PUT` or single-operation SPARQL `LOAD` uses a transaction. Graph-restricted writes, multi-operation SPARQL updates, updates inside an open write transaction, writes under triple protections, managed graphs, control records, and patches containing deletions stay transactional.
* **Tabular imports (CSV, TSV, CSVW, Tarql).** `sparkles load`, `sparkles csv`, `POST /{ds}/upload`, and the UI upload form import CSV and TSV streams using default row-key mappings, W3C CSVW metadata, or Tarql-style `CONSTRUCT` templates ([C05](../specs/C05-tabular-imports.md), [USAGE.md](../USAGE.md#loading-csv-and-tsv)). CSVW covers datatypes, formats, nulls, defaults, lists, virtual columns, RFC 6570 URI templates, and standard-mode table/row metadata with cross-table primary and foreign key checks; all 270 RDF tests of the W3C CSVW suite pass. `CONSTRUCT` templates support `tarql:expandPrefix`, `tarql:expandPrefixedName`, and `--lookup` (`lookup=true`) against the dataset head. Invalid cells abort the load with row and column numbers.
* **R2RML, RML, and YARRRML mappings.** `sparkles map render FILE` writes RDF to standard
  output or a file without opening a Sparkles store. `sparkles map apply NAME` runs a
  stored mapping against an explicit local store or server dataset. A local dry run
  reports the generated rows and quads without submitting a write. `sparkles load --mapping`
  and HTTP uploads also run mappings. The engine supports both rml.io RML and RML-Core
  and streams CSV, TSV, JSON, JSON Lines, Parquet, and SQLite sources. Joins within one
  SQLite database run as a single SQL statement, and cross-source joins use budgeted hash
  tables. Function maps call GREL, IDLab, and SPARQL functions. `sparkles map` validates
  mappings, converts YARRRML to RML-Core Turtle, and drafts R2RML from SQLite schemas.
  All W3C R2RML test cases pass on SQLite except three, and all CSV/JSON RML-Core cases
  pass except one. See [F19](../specs/F19-mappings-and-virtual-graphs/README.md) and the
  [usage guide](../USAGE.md#mappings-r2rml-rml-and-yarrrml).
* **Stored mappings.** Mappings can be versioned and stored per dataset ([API.md](../API.md#stored-mappings)), re-run in replace mode to commit only net changes, applied directly to CSV Graph Store bodies, and connected to named SQLite sources via `connections` settings.

### Transactions and durability

A write takes the bulk path or the transactional path by its size and kind. A
transactional commit on a persistent dataset is acknowledged once its WAL fence makes
it durable, and concurrent commits share one fence unless group commit is off.

```mermaid
flowchart TB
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

* **MVCC and write-ahead logging.** Readers observe consistent MVCC snapshots while a single writer serializes commits into a checksummed WAL. Every WAL starts with a header record and every commit carries metadata; torn tails are trimmed on open while mid-log damage is refused as corruption. A WAL commit is acknowledged after its fence makes the WAL records, checksummed delta-vocabulary chunks, and any annotation durable. Recovery drops a torn tail commit whose required annotation is missing. A snapshot shares the delta's predicate statistics and the control keyspace with the writer through a persistent map, so a commit copies the path to each entry it changes, with a neighbouring node at some levels of a removal, rather than the whole map ([X16](../specs/X16-storage-consolidation/SPEC.md#item-1152-outcome)).
* **Exclusive local locking.** Persistent datasets take an advisory process lock on `sparkles.lock` at the dataset root, shared across the main store, branch stores, and branch set until every retained handle is destroyed. Because every open writes `sparkles.lock` and memory-maps index files, data directories must reside on a writable local file system rather than NFS or a read-only mount. To serve a copy, restore a backup or clone into a local directory.
* **Group commit.** Persistent WAL transactions use the same fence for individual and grouped commits. Concurrent writers share a fence by default. Use `--no-group-commit`, `SPARKLES_GROUP_COMMIT=off`, or the Python and Node options `group_commit` and `groupCommit` to give each WAL commit its own fence. Batching covers SPARQL updates, Graph Store writes, uploads, RDF Patch, commit messages and digests, preconditions, graph-restricted writes, SHACL guards, writes during compaction, and datasets with full-text, spatial, or embedding indexes. WAL commits use one commit per fence on ShEx-guarded datasets, during full-text recovery or rebuilding, and while the spatial view is unavailable. Eligible writes of up to 64 KiB within preallocated space use write-through handles to avoid device cache flushes on FUA drives. The fallback uses buffered I/O with `fdatasync`. See the [group-commit design](../specs/X09-group-commit-by-default.md) and [write-through measurements](../benchmarks/writes/RESULTS.md#written-through-annotation-records). Each persistent dataset queues up to 64 commits or 4 MiB of staged log/full-text data plus in-flight snapshots (raising peak RSS by 15 to 21 MiB under 16 concurrent writers on a 10.5M-triple indexed dataset). Metrics appear in `/$/metrics` and `/$/stats/{ds}`.
* **Control keyspace for durable jobs.** Datasets with durable jobs maintain an in-memory control keyspace checkpointed to `control.bin` ([C26 §7](../specs/C26-durable-jobs-and-delivery.md#7-persistence-recovery-and-compatibility)). Quad-mutating job transitions embed control records inside WAL version 3 records, while quad-free transitions append to `control.log` under the same writer lock and frame sequence, refusing gaps or lost commits on open. Control state memory is capped at 256 MiB by default. The cap counts each key and value once and leaves out the copies of keys that the map's branches keep for routing ([X16](../specs/X16-storage-consolidation/SPEC.md#item-1152-outcome)).

### Compaction, clones and integrity

* **Online compaction.** Compaction builds a new generation (`gen-NNNN`) from a snapshot while writes continue, replays concurrent commits into the new WAL, and holds the writer lock only for the atomic `CURRENT` swap. Deltas adding no new vocabulary terms run partial compaction, rewriting only modified blocks. On recovery after power loss, opening deletes incomplete build directories, renames stray generations above `CURRENT`, and refuses directories with generations but no `CURRENT`.
* **Automatic compaction.** Servers compact datasets automatically when delta size, share of base index, WAL size, oldest change age, or idle thresholds trigger ([C13](../specs/C13-automatic-compaction.md), [API.md](../API.md#automatic-compaction)). Override server flags per dataset via `compaction.json`, `/$/compaction/{ds}`, or `sparkles compaction`, or disable with `--no-auto-compact`. Auto-compaction defers to bulk loads, backups, restores, retention windows, free disk space, and task slots, running with reduced threads and lower priority.
* **Clones.** `POST /$/datasets/{ds}/clone` and `sparkles clone` fork a consistent snapshot into a new independent dataset with identical quads and blank-node ids, a fresh dataset UUID, and `forkedFrom` provenance. Unmodified compacted generations share index files via reflink (where supported), file copy, or explicit hard links. Clones support graph subsets, in-memory targets, and concurrency caps (`--max-clones`). Clones of datasets with activated configuration history establish a fresh destination configuration-history root with source provenance under `evidence-history/imports/` and remain independent of later source writes.
* **Dumps and integrity checks.** `/$/backup` and `sparkles dump` export N-Quads compressed with zstd by default (or gzip, xz, bzip2, brotli, LZ4); see [Operations](../operations/README.md#backups) for incremental backup repositories. `sparkles check` and `sparkles::check` perform a read-only integrity audit safe to run beside a live server, verifying layout, all seven permutations, vocabulary ordering and id bounds, WAL checksums, commit continuity, catalog state, full-text segments, and spatial index files ([USAGE.md](../USAGE.md#checking-a-database)). In-memory datasets run the same engine backed by a temporary directory.

## Versioning and history

Every committed write advances a gap-free commit sequence, keeping historical states, diffs, change feeds, and branches accessible.

### Commits

* **Commit receipts and metadata.** Each dataset has a durable UUID and monotonically numbered commits with timestamps and net counts, exposed in receipts, `Sparkles-Commit` headers, `/$/commits`, and `sparkles log`. Attach messages with `Sparkles-Commit-Message` or `--message`, and enable chained SHA-256 change digests with `--commit-digests`.
* **Optimistic concurrency and minimal `PUT` diffs.** Graph Store `GET` and `HEAD` return commit-based ETags. `If-None-Match` returns `304`, and `If-Match` on `PUT`, `POST`, and `DELETE` checks the head under the writer lock and answers `412` on mismatch. Transactional Graph Store `PUT` logs only net changed quads.
* **Dry-run write previews.** Setting `dryRun=true` or `Sparkles-Dry-Run: true` executes an update, Graph Store write, or upload up to commit and rolls it back without consuming a commit number ([API.md](../API.md#write-previews)). The response reports projected commit number, per-graph net counts, optional changed quads (JSON or RDF Patch), validation results, quota impact, and `If-Match` outcome.
* **Catalog pruning.** Setting a `catalog` horizon via `PUT /$/history/{ds}` or `sparkles snapshot catalog` prunes commit catalog entries, messages, and digests older than both readable history and the horizon.

### Time travel

* **Point-in-time reads.** Query, explain, Graph Store `GET`, SHACL validation, stats, and schema discovery accept `?at=commit:N`, `time:…`, or `snapshot:NAME`, with Memento headers and `Accept-Datetime` negotiation on Graph Store routes. The CLI supports `--at` on `query`, `dump`, and `clone`.
* **Snapshots and retention.** Named snapshots pin commits across compaction, supporting expiry, schedules, and optional materialization for fast reads. Retention windows keep recent commits readable within a disk cap, managed via `/$/snapshots`, `/$/history`, and `sparkles snapshot`. Historical states reconstruct by replaying forward or undoing backward from the nearest WAL anchor indexed sparsely; in-memory datasets keep states held by snapshots and the retention window.
* **Branch-time inheritance.** Reading a branch by timestamp inherits parent branch history only strictly before the fork timestamp. If pruning removed required resolution metadata, reads return `HistoryGone` with the original selector rather than inventing a commit number.
* **Bounded Rust history preparation.** `Store::snapshot_at_limited`, `Store::snapshot_at_with_branch_limited`, and `Dataset::history()` prepare historical snapshots under a memory cap (up to the store's history capacity), cancellation, and deadline while preserving exact inherited origins without mutating cold origin stores. These handles return raw snapshots without preparing access masks or query guards; guarded Dataset, C25, and U02 adoption is tracked in roadmap [item 395](../ROADMAP.md).

### Diffs, change feed and history queries

* **Commit and branch diffs.** `GET /{ds}/diff`, `sparkles diff`, and `Store::diff` compare any two readable commits (across branches via `fromBranch` and `toBranch`) as JSON counts/quads, `+`/`-` N-Quads, or text/Thrift RDF Patch ([API.md](../API.md#diffs-between-commits)). Retained WAL ranges read only intervening changes, while cross-bulk diffs merge the two states. Filters accept up to 1,000 `term` values (including nested RDF 1.2 triple terms with numeric objects, preserving lexical form and datatype) and `group=class` summarizes up to 5,000 subject-class/predicate/object-class groups.
* **Timelines and query diffs.** `GET /$/commits/{ds}/timeline` buckets commit activity by change size. `POST /{ds}/sparql/diff` runs a `SELECT` query against two states and returns differing rows using 128-bit row hashes to stay within query memory budgets ([API.md](../API.md#comparing-a-query-between-two-states)).
* **Change feed.** `GET /{ds}/changes` and `Store::changes` stream commits after a starting sequence as JSON or per-commit RDF Patch in bounded pages, supporting long-polling (`wait=`) and SSE resume via `Last-Event-ID`.
* **History queries.** `SERVICE hist:changes`, `GET /{ds}/history`, `sparkles history`, and `Store::history_changes` search quad additions and removals across commits with commit number, timestamp, kind, author, and message, matching triple patterns written as RDF 1.2 reifiers ([API.md](../API.md#history-queries)). Terms and commit ranges can be driven by join inputs, and unrecorded gaps inside a requested window are reported explicitly. HTTP history filters accept nested RDF 1.2 triple terms with numeric objects and return `400` on malformed terms. History queries read an off-commit-path per-dataset change log indexed by S, P, O, and G that survives compaction, recovers from the WAL, trims by count/age/size, and enforces graph and triple protections. Streamed history queries without `hist:limit` or join input page whole commits under the query memory budget and temporarily pin retention until closed.

![The diff graph of one commit, drawing a new employee, a new job title and a move to Los Angeles in green and the removed job title, home city and acquaintance as dashed red ghosts](../images/diff-graph.png)

### Branches and merges

Branches provide git-like isolated workspaces over the quad store ([F09](../specs/F09-branches-and-merges.md), [API.md](../API.md#branches-and-merges)).

* **Lightweight creation and isolation.** Persistent branches fork from any readable commit and share base index files until compacted, writing only a few kilobytes. In-memory branches share immutable base state with separate deltas and validation states. Every branch has its own commits, history, snapshots, write guard, and writer lock, selected via `?branch=`, `/{ds}@{branch}/…`, or `--branch`. Blank-node labels remain stable across branches.
* **Three-way merges, squashes, and replays.** Merges compute the merge base and either fast-forward or perform a three-way quad merge, reporting cell- or subject-level conflicts with base, ours, and theirs values. Callers supply per-graph, per-subject, per-cell, or fallback resolutions plus expected heads. Merges also support squashing, commit-by-commit replay, cancellable tasks, exempt predicates that retain both sides' edits, dry-run previews, and target write-time validation. Reverts and cherry-picks run as single-commit merges.
* **Administration and concurrency.** Manage branches through `/$/branches`, `/$/merge`, `/$/revert`, `/$/cherry-pick`, `sparkles branch|merge|revert|cherry-pick`, and the web UI. Branches support protection rules, renaming, deletion (re-parenting child branches), grant restrictions, and independent backup restores. Direct Rust `Store` and `Dataset` calls to delete, rename, inspect, or edit notes on a branch return `conflict` without mutating state when the calling thread holds a conflicting write transaction, while other threads wait normally. Deleting an unrelated branch can defer old-generation cleanup on an open transaction's store until the next compaction or reopen. Python `branches.update` clears a branch note when passed explicit `note=None` and leaves the existing note unchanged when `note` is omitted. Further worker-mediated branch ownership checks remain in roadmap [item 754](../ROADMAP.md).
* **Required gate suites.** A protected branch can require gate suites of SHACL, ShEx, diagnostic and query checks on its merges. A merge that fails them is refused with each failed check unless an administrator overrides it for the exact branches and heads, and each gated merge records its run in the merge commit ([API.md](../API.md#required-gate-suites)).
* **Change requests.** A governed vocabulary puts a protected release branch under editor, reviewer and approver roles, and the branch then takes merges only through change requests that enough approvers approved at the source's current head. Every merge surface refuses other merges, and a change-request merge meets the branch's gate suites ([API.md](../API.md#change-requests)). Governance metadata lives in `governance.json` in the data directory as format 1 for plain files and format 2 when carrying `pendingForgets` entries or slot-bound (`targetBound`) merge intents. Each change request records its branch identities so visibility and mutations resolve current and deleted branch names from core's branch table and tombstones, each slot-bound merge intent records the admitted release branch head under `target` with `targetBound` and baseline reachability under `baseline` so crash reconciliation matches direct merge records for commit `target + 1` while retaining upgrade-compatible recovery for earlier un-bound intents without misattributing another request's merge, and `pendingForgets` journals identity-replacing restores so startup replays cleanup only for confirmed retired dataset identities.

![The merge page previewing a merge of one branch into main, with two conflicts and a choice of which side to take for each](../images/merge.png)

### RDF Patch

Text and binary (Thrift) RDF Patches apply atomically as a single `patch` commit through `POST`/`PATCH /{ds}/patch`, `POST /{ds}`, `sparkles patch`, `Store::apply_patch`, and Python `Dataset.apply_patch` ([F10](../specs/F10-replication.md), [API.md](../API.md#applying-rdf-patch)). `TA` aborts the entire patch, `PA` and `PD` update prefixes, and a `prev` header enforces optimistic head checking. Write guards, quotas, graph grants, dry runs, and receipts apply identically to other writes.

### Git serialization and export

Datasets serialize to a versioned canonical directory layout (`format_version = 1`, profile `sparkles-git-v1`) through `sparkles::git` and `sparkles git write-tree`, writing `.sparkles-git/manifest.json` and one sorted, subject-grouped Turtle or sorted N-Quads file per non-empty graph with stable prefixes and dataset-wide RDFC-1.0 blank-node labels ([F25](../specs/F25-git-sync-and-remotes/SPEC.md)). Serialized output is byte-identical across build feature sets and preserves cross-graph blank-node links, including blank nodes referenced inside `cdt:List` and `cdt:Map` composite literals. RDFC-1.0 does not standardize RDF 1.2 triple terms, so blank nodes nested inside triple terms carry oxrdf's own labeling. Dataset-wide canonicalization holds the snapshot's quads in memory and enforces configurable quad, blank-node, ambiguous-neighborhood, and output byte limits (`WriteOptions`) matching the default read ceilings. Writes reject root and managed-path symlinks, unmanaged destination collisions, and corrupt or unsupported prior manifests before modifying the tree.

`sparkles::git::verify_git_tree` and `sparkles git verify` stream-verify manifest version and schema (rejecting duplicate JSON keys and unknown versions), canonical graph ordering and filenames, canonical `c14n<N>` blank-node labels, non-symlink regular files, absence of unlisted files under `graphs/`, bounded file and quad limits, SHA-256 digests, deduplicated quad counts, and RDF syntax; streaming verification does not re-run RDFC-1.0 canonicalization or re-check serializer line ordering. `sparkles::git::read_git_tree` and `sparkles::git::import_git_tree` load a verified tree into a dataset in one additive write transaction, publishing quads and prefixes jointly so dry runs, refused writes, and prefix persistence errors abort before quads become visible.

`Dataset::export_git` and `sparkles git export` (including `--branch`) export a branch to a standalone non-bare Git repository commit-by-commit or squashed, writing UTC timestamps, messages, RFC 822 commit trailers (including inherited origin, merge, and replay provenance), and a bounded versioned per-branch bidirectional Sparkles-commit to Git-SHA mapping (`format_version = 1`, stored by default under `<git-dir>/sparkles/mappings/`). Exports refuse bare repositories, linked worktrees, dirty indexes, and in-progress Git merge or rebase states; stage commits through an isolated temporary index and `commit-tree`; synchronize the working tree from raw blob objects without attribute filters; and record a crash-recoverable pending publication journal around compare-and-swap ref updates. Exports use the branch's live prefix table, pin the target branch by UUID, require retained commit history for per-commit replay, and fail before publishing if a retained change-log segment is corrupt or unreadable.

`Dataset::import_git_ref` and `sparkles git import` import a Git ref from a local or fetched repository onto a `git/<remote>/<ref>` tracking branch as a net-change commit without touching the repository's working tree or index. The tracking branch starts at the target branch's empty genesis commit, so a first merge into a populated target adds data and deletes none, except where `onConflict: theirs` settles a conflicting cell. The import starts a tracking branch only from a first commit that it can read and that holds no quads, so a clone refuses with `tracking-base-not-empty`, a dataset whose first commit history can no longer reconstruct refuses with `history-unavailable`, and a restore, which keeps its commit sequence, starts one only when its first commit is still readable and empty, as roadmap item 1604 tracks. A branch backup of a `git/` tracking branch writes manifest format 2, which older releases refuse by its version. An import can stop at the tracking branch or merge into a target branch with an F09 fast-forward or three-way merge policy. An import holds the tracking branch's quads and the repository's tree in memory to compute the net change, which takes about three copies of the larger of the two, and item 1602 makes it stream. The fast-forward check compares quad counts first, so a target of another size is refused before any of its quads is read. Otherwise it holds both branches' changes as stored keys, about the largest state each has had, added together. Where the change log supplies part of that history, the comparison keeps one entry per logged change of that part, so its memory follows the churn there, which item 1602 also tracks. The server's `/$/git-sync` routes, described in the [Git sync API](../API.md#git-sync), configure remotes under the operator's `--git-sync-root` and run imports from webhooks and manual triggers as durable jobs. Server-to-server remotes with fetch, push and pull over RDF Patch change feeds are Phase 4 of [item 460](../ROADMAP.md). Items 1600–1604 track remaining route, storage-root, lease, memory and webhook limits. General merge proposals and semantic checks remain in items 1139 and 1730.

Checkout flushes the pending journal and its parent directories before moving the branch ref or changing the worktree. The version 5 journal records the deepest mapping directory that existed before export. When checkout moves a tracked file aside, it keeps the file in a private directory until the destination directory has been synced. Recovery checks the directory's ownership receipt before restoring or retiring that file. If a displaced edit and its destination both exist, each retry reports the saved edit's path until the conflict is resolved. If a receipt name is occupied by another file, export stops and leaves the occupant in place. Checkout makes newly created worktree directories durable before publishing the index. Before clearing the journal, recovery flushes the mapping directory and the parents of newly created mapping directories, even when the mapping already matches. Export accepts only version 5. It refuses versions 1 through 4 and unknown versions before replay and leaves their journals in place for inspection.

Export refuses pre-existing dirty tracked files and leaves those edits in place. During checkout and recovery, processes running as the repository owner must leave the worktree directory structure, private move-out directories and `.git` metadata under the exporter’s control. A writer that keeps a writable file descriptor open or edits a tracked file after its final check can change the file while the exporter publishes the index. The recovery guarantee assumes those writes do not race checkout.

Moving a tracked entry requires atomic no-replace rename on Linux, macOS or Windows. The move-out filesystem must support hard links for ownership receipts. Windows checkout also requires the filesystem to accept a directory flush through a writable directory handle. Export reports an error when the required operation is unavailable.

## Configuration and usage

| Topic | Reference |
|---|---|
| CLI commands, `git`, `vocab-index`, and database integrity checks | [Command-line tools](../USAGE.md#command-line-tools), [Checking a database](../USAGE.md#checking-a-database) |
| Memory caches, warm-up, and I/O profiling | [Memory and caches](../USAGE.md#memory-and-caches), [The I/O profile](../API.md#the-io-profile) |
| Bulk loading and mapping optimizations | [Bulk loading and mapping optimizations](../internals/OPTIMIZATIONS.md#bulk-loading-and-mapping-optimizations) |
| Tabular CSV/TSV and R2RML/RML/YARRRML imports | [Loading CSV and TSV](../USAGE.md#loading-csv-and-tsv), [Mappings](../USAGE.md#mappings-r2rml-rml-and-yarrrml), [Stored mappings](../API.md#stored-mappings) |
| Automatic compaction and write previews | [Automatic compaction](../API.md#automatic-compaction), [Write previews](../API.md#write-previews) |
| Diffs, query diffs, history queries, branches, and RDF Patch | [Diffs](../API.md#diffs-between-commits), [Query diffs](../API.md#comparing-a-query-between-two-states), [History queries](../API.md#history-queries), [Branches](../API.md#branches-and-merges), [RDF Patch](../API.md#applying-rdf-patch) |

## Known gaps

Each limit below cites the [central roadmap](../ROADMAP.md) item tracking it.

### Storage and execution

* **Scale and format cutoff.** The largest measured dataset is English DBpedia (1.24 billion input triples on one machine); larger graphs such as Wikidata have not been benchmarked (roadmap [item 1](../ROADMAP.md)). Databases and backups written before the first-release format cutoff are refused with a message directing `sparkles dump` and `sparkles load`, and `sparkles migrate --check` identifies obsolete files ([X16](../specs/X16-storage-consolidation/SPEC.md#phase-1-first-release-format-cutoff-item-479)).
* **Codec settings and read-path costs.** FSST vocabulary compression stays off by default because string-heavy queries run 4% to 12% slower and DBpedia exports take 1.05× longer; single-term lookup optimization is roadmap [item 160](../ROADMAP.md). The first query arriving roughly 2 seconds after startup pays idle thread/core wakeup overhead (roadmap [item 572](../ROADMAP.md)), cold `export-1m` at 1.01B takes 1,293 ms with framed columns (4% above unframed, and 17× slower with `SPARKLES_IO_HINTS=off`; roadmap [item 573](../ROADMAP.md)), and warm point lookups run 1.6% to 2.5% more instructions for cold-segment checks (roadmap [item 516](../ROADMAP.md)). Prewarming restores blocks and file pages up to 4 GiB, not the result cache, and may read blocks future queries do not touch.
* **Caller-owned snapshot retention.** Caller-owned snapshot getters intentionally hand out unbudgeted views that pin their referenced generation and delta storage until dropped (`Store::snapshot`, `Dataset::snapshot`, `QuadIter::snapshot`, `Embedder::snapshot`, `WriteTxn::view`, `WriteTxn::base`, `WriteTxn::read_view`, `Snapshot::without_cache_fill`, `Snapshot::with_overlay`, `sparql::with_union_default`, `Opened::snapshot`, `ReportOutcome::snapshot`, context structs carrying an `Arc<Snapshot>`, and clones of `Snapshot::generation` or `Snapshot::delta`). An uncommitted `WriteTxn::view` or `WriteTxn::read_view` must not be retained past `WriteTxn::discard_terms` or a dry-run drop. Checked transaction reads use `WriteTxn::prepare_read_view`, which reserves transaction snapshot storage up front and returns a `PreparedTxnView` borrowed from the writer so neither the view nor its `ScopedQueryResult` can outlive the transaction or survive vocabulary rollback. Incremental view snapshots retain their credit while readers hold them. See [X14's accounting outcome](../specs/X14-unified-executor/SPEC.md#outcome). `Store::managed_snapshot` returns registry metadata.
* **Write-path edges.** The [native serial writes benchmark](../benchmarks/writes/RESULTS.md#serial-latency-of-the-unified-wal-path) records Intel latency for the unified WAL path. Item 1490 tracks the measured costs for commits without messages. [Item 448](../ROADMAP.md#performance-follow-ups) tracks Intel verification of serial spatial inserts and deletes at 10.5M and spatial readers under mixed load at 1.05M. On benchmark drives that alternate between fast (~0.2 ms) and slow (~1.5 ms) write-through states, write-through fences remain faster than flushing fences with a smaller margin in the slow state ([results](../benchmarks/writes/RESULTS.md#fences-in-each-drive-state)). A small first `POST` or `sparkles load` into an empty dataset incurs a ~20 to 25 ms index rebuild compared to 0.7 to 8.5 ms for a transactional first `PUT` (roadmap [item 1097](../ROADMAP.md)).
* **Streaming, spill, and memory accounting.** Remaining eager execution fallbacks, MCP and collected Python result buffering, non-spilling `DISTINCT` above `ORDER BY` or rankings, single-group spill bounds, extra merge passes on order-dependent spilled joins, and partly ordered `DISTINCT` admission are tracked in roadmap [items 7, 496, 497, and 498](../ROADMAP.md). Graph views, commit-time view maintenance, and live query profiling remain in roadmap [items 17 and 27](../ROADMAP.md). Queries nesting past 4,000 plan levels (over 1,998 triple patterns in one BGP) are refused, quadratic BGP planning takes ~3 s at 1,998 patterns, and `/{ds}/sparql/explain` caps plan depth at 256 (roadmap [item 84](../ROADMAP.md)). Self-`SERVICE` runs in-process only from SPARQL endpoints, validation/diff/stats endpoints hold an outer admission slot while running inner queries, and eager `CONSTRUCT`/`DESCRIBE` retains peak pool credit until dropped (roadmap [item 7](../ROADMAP.md)). Server caches count value bytes rather than allocator overhead (~1.2× heap for the result cache; ten datasets at `--cache-mb 32` use 1.157× predicted anonymous memory; roadmap [item 88](../ROADMAP.md)).

### Versioning and history

* **Historical retention and search.** Point-in-time reads require a retained generation even if the change log still holds the diffs. Full-text search at an older generation requires a named snapshot created with `text: true`. RDF reads at an indexed pin open no text files. Backups and clones omit derived snapshot text files. Pin rebasing and derived index restoration are tracked in [item 52](../ROADMAP.md). Remote and archive clones remain planned.
* **Large bulk commits in the change log.** Bulk commits loading or dropping more than 1,000,000 quads into a non-empty dataset record counts only in the change log, and a crash immediately after a bulk commit can omit its change-log entry (roadmap [item 52](../ROADMAP.md)).
* **RDF Patch and replication.** Multi-transaction (`TX … TC`) patches commit as one transaction, patches from other datasets cannot target existing blank nodes, and neither rotating patch logs nor streaming replicas exist (roadmap [items 66 and 74](../ROADMAP.md)).

## Roadmap

Core design specifications for this area are [C05](../specs/C05-tabular-imports.md), [C13](../specs/C13-automatic-compaction.md), [C26](../specs/C26-durable-jobs-and-delivery.md), [F09](../specs/F09-branches-and-merges.md), [F10](../specs/F10-replication.md), [F19](../specs/F19-mappings-and-virtual-graphs/README.md), [X07](../specs/X07-cold-sparse-reads.md), [X09](../specs/X09-group-commit-by-default.md), [X11](../specs/X11-index-compression-and-predicate-patterns.md), and [X16](../specs/X16-storage-consolidation/SPEC.md). Write measurements live in [docs/benchmarks/writes/RESULTS.md](../benchmarks/writes/RESULTS.md).

The central [roadmap](../ROADMAP.md) owns priorities and dependencies, and its [completion paths](../ROADMAP.md#completion-paths-for-partially-complete-specs) cover items 1, 7, 17, 27, 52, 66, 74, 84, 88, 160, 343, 395, 448, 496–498, 516, 572, 573, 754, 1097, and 1490.
