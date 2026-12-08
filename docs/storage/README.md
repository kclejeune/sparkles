---
description: Compressed permutation indexes, bulk loading, transactions and durability, compaction, and versioning with time travel, diffs, branches and merges.
---

# Storage and history

Platform and regulated-data workloads store RDF quads in QLever-style sorted, compressed permutation files backed by an MVCC write-ahead log, durable group commit, and online compaction. Every committed change produces an immutable revision that supports `AS OF` time travel, zero-copy Git-style branches, conflict-checked three-way merges, canonical Git export and import, RDF Patch diffs, and SSE change feeds directly in the database rather than in external audit pipelines. The [capability matrix](../FEATURES.md#capability-status) records delivery status for each area.

| Section | Topics |
|---|---|
| [Storage and indexes](#storage-and-indexes) | Permutations, vocabulary codecs, cold-read tuning, bulk loading, transactions, group commit, compaction, and clones. |
| [Versioning and history](#versioning-and-history) | Numbered commits, time travel, diffs, change feeds, history queries, branches, merges, and RDF Patch. |
| [Configuration and usage](#configuration-and-usage) | Links to CLI, tabular import, compaction, diff, and history references. |
| [Known gaps](#known-gaps) | Scale boundaries, format cutoff, memory accounting, and history or replication limits. |

Writes enter through either transactional WAL commits or bulk generation builds, compact online into immutable permutation files, and feed the change log and WAL anchors that power snapshots, branches, and point-in-time reads.

```mermaid
flowchart LR
    write["Write Txn or Bulk Load"] --> wal["WAL and Group Commit"]
    wal --> perms["Segmented Permutations and Delta"]
    perms -->|"partial or full"| compact["Online Compaction (gen-NNNN)"]
    compact --> current["Atomic CURRENT Switch"]
    wal --> anchors["Change Log and WAL Anchors"]
    current --> history["Point-in-Time Snapshots, Branches, and Retention"]
    anchors --> history
```

## Storage and indexes

The storage engine combines TDB2-style bulk loads, durable transactions, compaction, and backups with immutable sorted-block index generations.

### Indexes and vocabulary

| Component | Design and behavior |
|---|---|
| Term encoding | Maps every RDF term to a 64-bit tagged id. Canonical forms of `xsd:integer`, `xsd:decimal`, `xsd:double`, `xsd:boolean`, `xsd:dateTime`, and `xsd:date` store inline, while all other terms live in the vocabulary to preserve exact lexical identity. |
| Seven framed permutations | Stores SPO, SOP, PSO, POS, OSP, OPS, and GSPO in 32,768-row compressed blocks split into 2,048-row frames with a first-key directory so lookups decode only touched frames. Records format versions and active features in `meta.json`. |
| Vocabulary compression | Memory-maps a sorted, front-coded base vocabulary with an append-only delta for writes. Optional `--vocab-codec fsst` shrinks `vocab.dat` by roughly 30% but stays off by default because it slows string-heavy workloads ([X11](../specs/X11-index-compression-and-predicate-patterns.md#item-108-faster-fsst-reads)). |
| Numeric side column | Stores exact 8-byte values of non-canonical numeric literals (such as `xsd:float` or `xsd:int`) in `vocab.num` so range filters, sorts, and aggregates avoid string decoding. Built automatically or via `sparkles vocab-index` ([USAGE.md](../USAGE.md#command-line-tools)). |
| Statistics and predicate patterns | Retains predicate, class, and graph statistics plus per-subject predicate patterns for the default graph and union of named graphs, accelerating `GROUP BY ?p` with `COUNT(DISTINCT ?s)`, `SELECT DISTINCT ?p`, `spk:hasPredicate` (`ql:has-predicate`), and class profiles ([X11](../specs/X11-index-compression-and-predicate-patterns.md#outcome)). |

Index column frames, bounded point reads, builder run blocks, and pattern readers reject overflowing tenth-byte varints as corruption. Predicate patterns are corrected against the live delta, and queries running under triple protections, RDFS on read, specific named-graph sets, or large deltas fall back to ordinary permutations.

### Dataset storage quotas

A persistent dataset and its branches share one storage quota. The quota counts the data in each branch's write-ahead log, delta vocabulary, annotations, and change log. Unused space allocated ahead of these files is excluded, including the open change-log segment's trailing zeros, while sealed segment indexes count toward the quota. Preallocation still occupies disk space. See the [storage quota API](../API.md#storage-quotas).

### Dataset index settings

The `index` settings kind controls the codec and pattern tables for future generations of a dataset. The `vocabCodec` field accepts `front` or `fsst`, and `patterns` accepts a boolean. Front coding and enabled patterns are the built-in defaults. With `serve --settings`, `--vocab-codec` and `--no-patterns` supply server defaults below the file's `defaults.index` and `datasets.<name>.index` layers, and an administrator can override an unlocked field at runtime.

```sh
sparkles settings get org index
sparkles settings set org index.vocabCodec=fsst index.patterns=false
sparkles settings reset org index.patterns
```

The [settings API](../API.md#index-settings) exposes the same layers and locks, and Rust callers read or update the policy with `Dataset::settings().index()`. Persistent datasets keep runtime overrides in `index-settings.json`, which standalone loads and compactions also read. Without a configured codec, a rebuild preserves the current generation's codec, and standalone `sparkles load --loc` and `sparkles compact` report when a saved setting overrides `--vocab-codec` or `--no-patterns`.

Bulk loads and compactions capture both options when starting a generation. A codec change requires a full compaction. Partial compaction can omit pattern tables, and a full pass builds them when enabled and missing from an earlier disabled build. A branch relink uses main's generation, including its codec and pattern tables, while existing readers keep their generation across a switch. Run `sparkles stats --loc DIR --patterns` to inspect the active generation's codec and pattern tables.

### Cold reads

Read paths are tuned for queries running against data that is not resident in the block or OS page cache ([X07](../specs/X07-cold-sparse-reads.md), [API.md](../API.md#the-io-profile)).

| Optimization | Behavior and measured impact |
|---|---|
| Batched hints and read-ahead | Prefetches vocabulary groups for all constants in one batch and issues initial scan hints at plan time. Each scan grows its read-ahead window from 1 MiB to 4 MiB, while warm repeat queries issue no hints. |
| Parallel frame decoding | Decodes index-join columns on a dedicated pool observing cancellation and deadlines. Point lookups decode single 2,048-row frames, whereas joins touching over one quarter of a block read the whole block on the first cold frame. |
| Restart prewarming | `sparkles serve --prewarm` saves cached decoded blocks and resident vocabulary/directory pages in `prewarm.json` on shutdown and every `--prewarm-interval` seconds (default 300 s, up to 4 GiB), reloading at reduced CPU priority after restart. |
| Startup warm-up | Runs a zero-data scratch query and background executable code-page mapping before reporting ready (adding ~100 MB of shared file pages to RSS). Disable with `--no-warm-up` and `--no-code-prefault`; embedded openings skip both ([USAGE.md](../USAGE.md#memory-and-caches)). |
| I/O profiling | Callers with `metrics` permission can pass `profile=io` for per-phase timings, decoded columns, requested bytes, and sampled page residency, while `/$/metrics` tracks decoded columns, read-ahead bytes, and vocabulary groups read. |

On a 10.5M-triple benchmark dataset, restart prewarming cuts cold `star-lookup` from 11.4 ms to 3.3 ms and `star-join` from 78 ms to 33 ms after 15 ms and 71 ms of background reading. Prewarming ignores mismatched generations and refuses unknown versions with a warning.

### Loading data

| Ingest path | Supported formats and behavior |
|---|---|
| Parallel bulk loader | Parses Turtle, N-Triples, N-Quads, TriG, RDF/XML, and JSON-LD (plain or gzip, xz, bzip2, zstd, brotli, or LZ4 compressed), switching automatically between streaming, buffered, and external-sort modes. `sparkles load` and `Dataset::load_file` also accept TriX, RDF Thrift, RDF Protobuf, and RDF/JSON. |
| Bulk vs. transactional selection | Shares one threshold of 250,000 quads by default (~80 bytes/quad with 20 MB plus 1 byte lookahead) across loads, graph replacements, single-operation SPARQL `LOAD`, bulk inserts, and RDF Patches. Writes above the threshold build a generation and swap `CURRENT` atomically. |
| Tabular imports (CSV, TSV, CSVW, Tarql) | `sparkles load`, `sparkles csv`, `POST /{ds}/upload`, and the UI upload form import CSV and TSV via default row-key mappings, W3C CSVW metadata (all 270 W3C RDF tests pass), or Tarql `CONSTRUCT` templates ([C05](../specs/C05-tabular-imports.md), [USAGE.md](../USAGE.md#loading-csv-and-tsv)). |
| R2RML, RML, and YARRRML mappings | `sparkles map render|apply`, `sparkles load --mapping`, and HTTP uploads run rml.io RML and RML-Core over CSV, TSV, JSON, JSON Lines, Parquet, and SQLite with GREL, IDLab, and SPARQL function maps ([F19](../specs/F19-mappings-and-virtual-graphs/README.md), [USAGE.md](../USAGE.md#mappings-r2rml-rml-and-yarrrml)). |
| Stored mappings | Versions and stores mappings per dataset ([API.md](../API.md#stored-mappings)), supports replace-mode net-change updates, applies directly to CSV Graph Store bodies, and links named SQLite sources via `connections` settings. |

Loads into an empty store take the bulk path unless every input is a stream under 8 MiB, while a small first Graph Store `PUT` or single-operation SPARQL `LOAD` uses a transaction. Graph-restricted writes, multi-operation SPARQL updates, updates inside an open write transaction, writes under triple protections, managed graphs, control records, and patches containing deletions stay transactional.

CSVW imports cover datatypes, formats, nulls, defaults, lists, virtual columns, RFC 6570 URI templates, and standard-mode table and row metadata with cross-table primary and foreign key checks. Tarql `CONSTRUCT` templates support `tarql:expandPrefix`, `tarql:expandPrefixedName`, and `--lookup` (`lookup=true`) against the dataset head, aborting with row and column numbers on invalid cells.

In the mapping engine, `sparkles map render FILE` writes RDF without opening a store, and `sparkles map apply NAME` writes to a local store or server dataset with local dry-run row and quad reporting. Joins inside one SQLite database run as a single SQL statement, cross-source joins use budgeted hash tables, and `sparkles map` validates mappings, converts YARRRML to RML-Core Turtle, and drafts R2RML from SQLite schemas. All W3C R2RML test cases pass on SQLite except three, and all CSV and JSON RML-Core cases pass except one.

```sh
sparkles load --loc ./data/org dataset.nq.zst
sparkles map render mapping.yarrrml > output.nq
sparkles map apply org-import --loc ./data/org --dry-run
```

### Transactions and durability

A write takes the bulk path or the transactional path by its size and kind. A transactional commit on a persistent dataset is acknowledged once its WAL fence makes it durable, and concurrent commits share one fence unless group commit is off.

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

Readers observe consistent MVCC snapshots while a single writer serializes commits into a checksummed WAL. Every WAL starts with a header record and every commit carries metadata; torn tails are trimmed on open while mid-log damage is refused as corruption. A WAL commit is acknowledged after its fence makes WAL records, checksummed delta-vocabulary chunks, and required annotations durable, and recovery drops any torn tail commit whose required annotation is missing. Each snapshot shares delta predicate statistics and the control keyspace with the writer through a persistent map, copying only the path to modified entries (plus a neighbouring node at some levels of a removal) rather than cloning the whole map ([X16](../specs/X16-storage-consolidation/SPEC.md#item-1152-outcome)).

Persistent datasets acquire an advisory process lock on `sparkles.lock` at the dataset root, shared across the main store, branch stores, and branch set until every retained handle drops. Because every open writes `sparkles.lock` and memory-maps index files, data directories require a writable local filesystem rather than NFS or a read-only mount. Serving a copy requires restoring a backup or cloning into a local directory.

Persistent WAL transactions use the same fence for individual and grouped commits, sharing a fence across concurrent writers by default ([group-commit design](../specs/X09-group-commit-by-default.md), [write-through measurements](../benchmarks/writes/RESULTS.md#written-through-annotation-records)). Disable batching with `--no-group-commit`, `SPARKLES_GROUP_COMMIT=off`, Python `group_commit`, or Node `groupCommit`. Batching covers SPARQL updates, Graph Store writes, uploads, RDF Patch, commit messages and digests, preconditions, graph-restricted writes, SHACL guards, writes during compaction, and datasets with full-text, spatial, or embedding indexes. Solo fences apply on ShEx-guarded datasets, during full-text recovery or rebuilding, and while the spatial view is unavailable. Eligible writes up to 64 KiB within preallocated space use write-through handles to avoid device cache flushes on FUA drives, falling back to buffered I/O with `fdatasync`. Each persistent dataset queues up to 64 commits or 4 MiB of staged log and full-text data plus in-flight snapshots (raising peak RSS by 15 to 21 MiB under 16 concurrent writers on a 10.5M-triple indexed dataset), with metrics in `/$/metrics` and `/$/stats/{ds}`.

Datasets with durable jobs maintain an in-memory control keyspace checkpointed to `control.bin` ([C26 §7](../specs/C26-durable-jobs-and-delivery.md#7-persistence-recovery-and-compatibility)). Quad-mutating job transitions embed control records in WAL version 3 records, while quad-free transitions append to `control.log` under the same writer lock and frame sequence, refusing gaps or lost commits on open. Control state memory defaults to a 256 MiB cap counting each key and value once and excluding routing key copies kept in map branches ([X16](../specs/X16-storage-consolidation/SPEC.md#item-1152-outcome)).

### Compaction, clones and integrity

| Operation | Behavior and operational controls |
|---|---|
| Online compaction | Builds `gen-NNNN` from a snapshot while writes proceed, replays concurrent commits into the new WAL, and locks only for the atomic `CURRENT` swap. Deltas adding no new vocabulary terms run partial compaction, rewriting only modified blocks. |
| Automatic compaction | Triggers on delta size, share of base index, WAL size, oldest change age, or idle thresholds ([C13](../specs/C13-automatic-compaction.md), [API.md](../API.md#automatic-compaction)). Configured via `compaction.json`, `/$/compaction/{ds}`, `sparkles compaction`, or disabled with `--no-auto-compact`. |
| Clones | `POST /$/datasets/{ds}/clone` and `sparkles clone` fork a consistent snapshot with identical quads and blank-node ids, a fresh UUID, and `forkedFrom` provenance, sharing unmodified generations via reflink, copy, or explicit hard links. |
| Dumps and integrity checks | `/$/backup` and `sparkles dump` export zstd-compressed N-Quads by default (or gzip, xz, bzip2, brotli, LZ4; see [backups](../operations/README.md#backups)). `sparkles check` and `sparkles::check` audit live databases read-only ([USAGE.md](../USAGE.md#checking-a-database)). |

After power loss, opening deletes incomplete build directories, renames stray generations above `CURRENT`, and refuses directories containing generations without `CURRENT`. Auto-compaction defers to bulk loads, backups, restores, retention windows, free disk space, and task slots, running with reduced threads and lower priority. Clones support graph subsets, in-memory targets, and concurrency caps (`--max-clones`); clones of datasets with activated configuration history establish a fresh destination root with source provenance under `evidence-history/imports/` and remain independent of later source writes. Integrity checks verify layout, all seven permutations, vocabulary ordering and id bounds, WAL checksums, commit continuity, catalog state, full-text segments, and spatial index files. In-memory datasets run the same engine over a temporary directory.

## Versioning and history

Every committed write advances a gap-free commit sequence, keeping historical states, diffs, change feeds, and branches accessible.

### Commits

| Capability | Behavior |
|---|---|
| Receipts and metadata | Assigns every dataset a durable UUID and monotonically numbered commits with timestamps and net counts via receipts, `Sparkles-Commit`, `/$/commits`, and `sparkles log`. Supports `Sparkles-Commit-Message` (`--message`) and chained SHA-256 digests (`--commit-digests`). |
| Optimistic concurrency | Graph Store `GET` and `HEAD` return commit-based ETags. `If-None-Match` returns `304`, `If-Match` on `PUT`, `POST`, and `DELETE` checks the head under the writer lock and returns `412` on mismatch, and transactional `PUT` logs only net changed quads. |
| Dry-run write previews | `dryRun=true` or `Sparkles-Dry-Run: true` runs updates, Graph Store writes, or uploads up to commit and rolls back without consuming a commit number, reporting counts, optional changed quads, validation, quota impact, and `If-Match` outcome ([API.md](../API.md#write-previews)). |
| Catalog pruning | Setting a `catalog` horizon via `PUT /$/history/{ds}` or `sparkles snapshot catalog` prunes commit catalog entries, messages, and digests older than both readable history and the horizon. |

### Time travel

Query, explain, Graph Store `GET`, SHACL validation, stats, and schema discovery accept `?at=commit:N`, `time:…`, or `snapshot:NAME`, with Memento headers and `Accept-Datetime` negotiation on Graph Store routes. The CLI supports `--at` on `query`, `dump`, and `clone`.

```sh
sparkles query --loc ./data/org --at commit:42 'SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }'
sparkles snapshot create --loc ./data/org release-2026
```

Named snapshots pin commits across compaction with optional expiry, schedules, and materialization for fast reads. Retention windows keep recent commits readable within a disk cap through `/$/snapshots`, `/$/history`, and `sparkles snapshot`. Historical states reconstruct by replaying forward or undoing backward from the nearest sparsely indexed WAL anchor, while in-memory datasets retain states held by snapshots and the retention window. In-memory age-based and combined count-and-age retention trims expired window states from an expiry-ordered index rather than scanning the full window on every commit, skipping already-expired states at the memory cost of two ordered-map entries per age-retained state while age retention is active.

Reading a branch by timestamp inherits parent branch history strictly before the fork timestamp. When pruning has removed required resolution metadata, reads return `HistoryGone` with the original selector rather than inventing a commit number.

In Rust, `Store::snapshot_at_limited`, `Store::snapshot_at_with_branch_limited`, and `Dataset::history()` prepare historical snapshots under a memory cap (up to the store history capacity), cancellation, and deadline while preserving exact inherited origins without mutating cold origin stores. These handles return raw snapshots without preparing access masks or query guards; guarded `Dataset` query and U02 reader adoption is tracked in roadmap [item 395](../ROADMAP.md).

The web UI time slider steps queries and views across retained commits and highlights added or removed rows in compare mode ([The time slider](../USAGE.md#the-time-slider)).

![The query page with the time slider in compare mode, marking one team membership as added and one as removed between two retained commits](../images/time-slider.png)

### Diffs, change feed and history queries

| Surface | Capabilities |
|---|---|
| Commit and branch diffs | `GET /{ds}/diff`, `sparkles diff`, and `Store::diff` compare any two readable commits (across branches via `fromBranch` and `toBranch`) as JSON counts or quads, `+`/`-` N-Quads, or text/Thrift RDF Patch ([API.md](../API.md#diffs-between-commits)). |
| Timelines and query diffs | `GET /$/commits/{ds}/timeline` buckets commit activity by change size. `POST /{ds}/sparql/diff` runs a `SELECT` query against two states and returns differing rows using 128-bit row hashes within query memory budgets ([API.md](../API.md#comparing-a-query-between-two-states)). |
| Change feed | `GET /{ds}/changes` and `Store::changes` stream commits after a starting sequence as JSON or per-commit RDF Patch in bounded pages with long-polling (`wait=`) and SSE resume via `Last-Event-ID`. |
| History queries | `SERVICE hist:changes`, `GET /{ds}/history`, `sparkles history`, and `Store::history_changes` search quad additions and removals with commit metadata, matching triple patterns written as RDF 1.2 reifiers ([API.md](../API.md#history-queries)). |

Retained WAL diff ranges read only intervening changes, while cross-bulk diffs merge both states. Diff filters accept up to 1,000 `term` values (including nested RDF 1.2 triple terms with numeric objects preserving lexical form and datatype), and `group=class` summarizes up to 5,000 subject-class, predicate, and object-class groups.

History queries accept join-driven terms and commit ranges, report unrecorded gaps inside a requested window explicitly, accept nested RDF 1.2 triple terms with numeric objects over HTTP (returning `400` on malformed terms), and read an off-commit-path per-dataset change log indexed by S, P, O, and G. That change log survives compaction, recovers from the WAL, trims by count, age, or size, and enforces graph and triple protections. Streamed history queries without `hist:limit` or join input page whole commits under the query memory budget and pin retention until closed.

![The diff graph of one commit, drawing a new employee, a new job title and a move to Los Angeles in green and the removed job title, home city and acquaintance as dashed red ghosts](../images/diff-graph.png)

Per-entity history views page the commits that touched a resource, expand individual diffs, and offer single-commit revert controls for branch writers.

![The entity history view listing commits that modified Professor with an expanded annotation diff and a button to revert commit 2](../images/entity-history.png)

### Branches and merges

Branches provide git-like isolated workspaces over the quad store ([F09](../specs/F09-branches-and-merges.md), [API.md](../API.md#branches-and-merges)).

| Capability | Behavior |
|---|---|
| Creation and isolation | Persistent branches fork from any readable commit and share base index files until compacted, writing only a few kilobytes. Each branch keeps its own commits, history, snapshots, write guard, and writer lock, selected via `?branch=`, `/{ds}@{branch}/…`, or `--branch`, with stable blank-node labels. |
| Three-way merges, squashes, and replays | Computes the merge base for fast-forward or three-way quad merges with cell- or subject-level conflict reports (`base`, `ours`, `theirs`), per-graph/subject/cell/fallback resolutions, squashes, commit-by-commit replay, exempt predicates, dry runs, and write-time validation. Reverts and cherry-picks run as single-commit merges. |
| Administration | Managed via `/$/branches`, `/$/merge`, `/$/revert`, `/$/cherry-pick`, `sparkles branch|merge|revert|cherry-pick`, and the web UI, supporting protection rules, renames, deletions (re-parenting child branches), grant restrictions, and independent restores. |
| Required gate suites | Protected branches can require pinned SHACL, ShEx, diagnostic, and query gate suites on merges, refusing failures unless overridden by an administrator for the exact branches and heads and recording runs in the merge commit ([API.md](../API.md#required-gate-suites)). |
| Change requests | Governed vocabularies place a protected release branch under editor, reviewer, and approver roles so merges happen only through approved change requests that also pass branch gate suites ([API.md](../API.md#change-requests)). |

![A dataset page listing its branches above a commit history graph that includes a merge](../images/branches.png)

In-memory branches share immutable base state with separate deltas and validation states. Direct Rust `Store` and `Dataset` calls to delete, rename, inspect, or edit notes on a branch return `conflict` without mutating state when the calling thread holds a conflicting write transaction, while other threads wait normally. Deleting an unrelated branch can defer old-generation cleanup on an open transaction's store until the next compaction or reopen. Python `branches.update` clears a note on explicit `note=None` and leaves it unchanged when omitted. Further worker-mediated branch ownership checks remain in roadmap [item 754](../ROADMAP.md).

Governance metadata lives in `governance.json` as format 1 for plain files and format 2 when carrying `pendingForgets` entries or slot-bound (`targetBound`) merge intents. Each change request records its branch identities so visibility and mutations resolve current and deleted branch names from core's branch table and tombstones. Each slot-bound merge intent records the admitted release branch head under `target` with `targetBound` and baseline reachability under `baseline`, letting crash reconciliation match direct merge records for commit `target + 1` while keeping upgrade-compatible recovery for earlier unbound intents without misattributing another request's merge. `pendingForgets` journals identity-replacing restores so startup replays cleanup only for confirmed retired dataset identities.

![The merge page previewing a merge of one branch into main, with two conflicts and a choice of which side to take for each](../images/merge.png)

### RDF Patch

Text and binary (Thrift) RDF Patches apply atomically as a single `patch` commit through `POST`/`PATCH /{ds}/patch`, `POST /{ds}`, `sparkles patch`, `Store::apply_patch`, and Python `Dataset.apply_patch` ([F10](../specs/F10-replication.md), [API.md](../API.md#applying-rdf-patch)). `TA` aborts the entire patch, `PA` and `PD` update prefixes, and a `prev` header enforces optimistic head checking. Write guards, quotas, graph grants, dry runs, and receipts apply identically to other writes.

### Git serialization and export

Sparkles serializes datasets to a versioned canonical Git directory layout (`format_version = 1`, profile `sparkles-git-v1`) and synchronizes branches with standalone Git repositories ([F25](../specs/F25-git-sync-and-remotes/SPEC.md)).

| Command or API | Behavior |
|---|---|
| `sparkles git write-tree` / `sparkles::git` | Writes `.sparkles-git/manifest.json` and one sorted, subject-grouped Turtle or sorted N-Quads file per non-empty graph with stable prefixes and dataset-wide RDFC-1.0 blank-node labels, byte-identical across build feature sets. |
| `sparkles git verify` / `verify_git_tree` | Stream-verifies manifest version and schema (rejecting duplicate JSON keys and unknown versions), canonical graph ordering and filenames, `c14n<N>` labels, regular non-symlink files, SHA-256 digests, deduplicated quad counts, and RDF syntax. |
| `sparkles::git::read_git_tree` / `import_git_tree` | Loads a verified tree into a dataset in one additive write transaction, publishing quads and prefixes jointly so dry runs, refused writes, and prefix errors abort before visibility. |
| `sparkles git export` / `Dataset::export_git` | Exports a branch (including `--branch`) commit-by-commit or squashed to a non-bare Git repository with UTC timestamps, RFC 822 provenance trailers, and a versioned bidirectional commit-to-SHA mapping (`format_version = 1`, under `<git-dir>/sparkles/mappings/`). |
| `sparkles git import` / `Dataset::import_git_ref` | Imports a Git ref onto a `git/<remote>/<ref>` tracking branch as a net-change commit without modifying the repository working tree or index, optionally merging into a target branch with F09 fast-forward or three-way merge policies. |
| `/$/git-sync` routes | Configures remotes under `--git-sync-root` and executes webhook or manual imports as durable jobs ([Git sync API](../API.md#git-sync)). |

Canonical serialization preserves cross-graph blank-node links, including blank nodes inside `cdt:List` and `cdt:Map` composite literals, while blank nodes nested inside RDF 1.2 triple terms carry oxrdf's labeling because RDFC-1.0 does not standardize triple terms. Canonicalization holds the snapshot's quads in memory under `WriteOptions` quad, blank-node, ambiguous-neighborhood, and output byte limits matching default read ceilings, and rejects root or managed-path symlinks, unmanaged destination collisions, and corrupt or unsupported prior manifests before writing. Streaming verification does not re-run RDFC-1.0 canonicalization or re-check serializer line ordering.

Exports refuse bare repositories, linked worktrees, dirty indexes, pre-existing dirty tracked files (leaving edits intact), and in-progress merges or rebases. They stage commits through an isolated temporary index and `commit-tree`, synchronize the working tree from raw blob objects without attribute filters, use the branch's live prefix table, pin the target branch by UUID, require retained history for per-commit replay, and fail before publishing if a retained change-log segment is unreadable.

Tracking branches start at the target branch's empty genesis commit so a first merge adds data and deletes none except where `onConflict: theirs` resolves a conflict. Import starts a tracking branch only from a readable empty first commit, returning `tracking-base-not-empty` on clones and `history-unavailable` when the first commit cannot reconstruct; restores start one only if their preserved first commit remains readable and empty (roadmap item 1604). Branch backups of `git/` tracking branches write manifest format 2, which older releases refuse by version. Import holds the tracking branch quads and repository tree in memory (roughly three copies of the larger, with streaming tracked in item 1602). Fast-forward checks compare quad counts first, refusing differing sizes before reading target quads, and otherwise hold both branches' changed keys (following change-log churn where available, also tracked in item 1602). Server-to-server remotes with fetch, push, and pull over RDF Patch change feeds are Phase 4 of [item 460](../ROADMAP.md); items 1600–1604 track remaining route, storage-root, lease, memory, and webhook limits, and items 1139 and 1730 track general merge proposals and semantic checks.

Checkout flushes the version 5 pending publication journal and its parent directories before moving the branch ref or modifying the worktree, recording the deepest pre-existing mapping directory. Moving a tracked file aside places it in a private directory until the destination directory syncs, and recovery verifies the directory's ownership receipt before restoring or retiring it. If a displaced edit and destination both exist, retries report the saved edit path until resolved, and occupied receipt names halt export without overwriting the occupant. Newly created worktree directories sync before index publication, and recovery flushes the mapping directory and newly created parents before clearing the journal. Export accepts only journal version 5, refusing versions 1 through 4 and unknown versions before replay while leaving them intact for inspection. Recovery assumes no concurrent process edits tracked files, private move-out directories, or `.git` metadata during checkout, and requires atomic no-replace rename on Linux, macOS, or Windows, hard-link support on the move-out filesystem, and writable directory-handle flushes on Windows.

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

The largest measured dataset is English DBpedia (1.24 billion input triples on one machine), and larger graphs such as Wikidata have not been benchmarked (roadmap [item 1](../ROADMAP.md)). Databases and backups written before the first-release format cutoff are refused with a message directing `sparkles dump` and `sparkles load`, and `sparkles migrate --check` identifies obsolete files ([X16](../specs/X16-storage-consolidation/SPEC.md#phase-1-first-release-format-cutoff-item-479)).

FSST vocabulary compression stays off by default because string-heavy queries run 4% to 12% slower and DBpedia exports take 1.05× longer, with single-term lookup optimization in roadmap [item 160](../ROADMAP.md). The first query arriving roughly 2 seconds after startup pays idle thread and core wakeup overhead (roadmap [item 572](../ROADMAP.md)), cold `export-1m` at 1.01B takes 1,293 ms with framed columns (4% above unframed, and 17× slower with `SPARKLES_IO_HINTS=off`; roadmap [item 573](../ROADMAP.md)), and warm point lookups run 1.6% to 2.5% more instructions for cold-segment checks (roadmap [item 516](../ROADMAP.md)). Prewarming restores blocks and file pages up to 4 GiB, not the result cache, and may read blocks future queries do not touch.

Caller-owned snapshot getters intentionally hand out unbudgeted views that pin their referenced generation and delta storage until dropped (`Store::snapshot`, `Dataset::snapshot`, `QuadIter::snapshot`, `Embedder::snapshot`, `WriteTxn::view`, `WriteTxn::base`, `WriteTxn::read_view`, `Snapshot::without_cache_fill`, `Snapshot::with_overlay`, `sparql::with_union_default`, `Opened::snapshot`, `ReportOutcome::snapshot`, context structs carrying an `Arc<Snapshot>`, and clones of `Snapshot::generation` or `Snapshot::delta`). An uncommitted `WriteTxn::view` or `WriteTxn::read_view` must not be retained past `WriteTxn::discard_terms` or a dry-run drop. Checked transaction reads use `WriteTxn::prepare_read_view`, which reserves snapshot storage up front and returns a `PreparedTxnView` borrowed from the writer so neither the view nor its `ScopedQueryResult` can outlive the transaction or survive vocabulary rollback. Incremental view snapshots retain their credit while readers hold them ([X14 accounting outcome](../specs/X14-unified-executor/SPEC.md#outcome)), and `Store::managed_snapshot` returns registry metadata.

The [native serial writes benchmark](../benchmarks/writes/RESULTS.md#serial-latency-of-the-unified-wal-path) records Intel latency for the unified WAL path, with item 1490 tracking measured costs for commits without messages. [Item 448](../ROADMAP.md#performance-follow-ups) tracks Intel verification of serial spatial inserts and deletes at 10.5M and spatial readers under mixed load at 1.05M. On benchmark drives alternating between fast (~0.2 ms) and slow (~1.5 ms) write-through states, write-through fences remain faster than flushing fences with a smaller margin in the slow state ([results](../benchmarks/writes/RESULTS.md#fences-in-each-drive-state)). A small first `POST` or `sparkles load` into an empty dataset incurs a ~20 to 25 ms index rebuild compared to 0.7 to 8.5 ms for a transactional first `PUT` (roadmap [item 1097](../ROADMAP.md)).

Remaining eager execution fallbacks, MCP and collected Python result buffering, non-spilling `DISTINCT` above `ORDER BY` or rankings, single-group spill bounds, extra merge passes on order-dependent spilled joins, and partly ordered `DISTINCT` admission are tracked in roadmap [items 7, 496, 497, and 498](../ROADMAP.md). Graph views, commit-time view maintenance, and live query profiling remain in roadmap [items 17 and 27](../ROADMAP.md). Queries nesting past 4,000 plan levels (over 1,998 triple patterns in one BGP) are refused, quadratic BGP planning takes ~3 s at 1,998 patterns, and `/{ds}/sparql/explain` caps plan depth at 256 (roadmap [item 84](../ROADMAP.md)). Self-`SERVICE` runs in-process only from SPARQL endpoints, validation, diff, and stats endpoints hold an outer admission slot while running inner queries, and eager `CONSTRUCT` and `DESCRIBE` retain peak pool credit until dropped (roadmap [item 7](../ROADMAP.md)). Server caches count value bytes rather than allocator overhead (~1.2× heap for the result cache; ten datasets at `--cache-mb 32` use 1.157× predicted anonymous memory; roadmap [item 88](../ROADMAP.md)).

### Versioning and history

Point-in-time reads require a retained generation even if the change log still holds the diffs. Full-text search at an older generation requires a named snapshot created with `text: true`. RDF reads at an indexed pin open no text files, and backups and clones omit derived snapshot text files. Pin rebasing and derived index restoration are tracked in [item 52](../ROADMAP.md), and remote and archive clones remain planned.

Bulk commits loading or dropping more than 1,000,000 quads into a non-empty dataset record counts only in the change log, and a crash immediately after a bulk commit can omit its change-log entry (roadmap [item 52](../ROADMAP.md)).

Multi-transaction (`TX … TC`) RDF Patches commit as one transaction, and patches from other datasets cannot target existing blank nodes. Rotating patch logs do not exist (roadmap [item 74](../ROADMAP.md)), and [asynchronous read replicas](../operations/README.md#replication) cover single datasets on `main` without branch-family replication, synchronous quorum, or automated failover (roadmap [item 66](../ROADMAP.md)).

## Roadmap

Core design specifications for this area are [C05](../specs/C05-tabular-imports.md), [C13](../specs/C13-automatic-compaction.md), [C26](../specs/C26-durable-jobs-and-delivery.md), [F09](../specs/F09-branches-and-merges.md), [F10](../specs/F10-replication.md), [F19](../specs/F19-mappings-and-virtual-graphs/README.md), [X07](../specs/X07-cold-sparse-reads.md), [X09](../specs/X09-group-commit-by-default.md), [X11](../specs/X11-index-compression-and-predicate-patterns.md), and [X16](../specs/X16-storage-consolidation/SPEC.md). Write measurements live in [docs/benchmarks/writes/RESULTS.md](../benchmarks/writes/RESULTS.md).

The central [roadmap](../ROADMAP.md) owns priorities and dependencies, and its [completion paths](../ROADMAP.md#completion-paths-for-partially-complete-specs) cover items 1, 7, 14, 17, 27, 52, 66, 74, 84, 88, 160, 395, 448, 455, 460, 496–498, 516, 572, 573, 754, 1097, 1139, 1490, 1600–1604, and 1730.
