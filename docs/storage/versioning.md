---
description: Numbered commits, point-in-time AS OF queries, retention and named snapshots, diffs, change feeds, zero-copy branches, three-way merges, RDF Patch, and Git sync.
---

# Versioning and history

Each committed write advances a gap-free commit sequence. A commit number identifies a revision, but reading that revision requires retained data. See the [storage guide](README.md) for columnar indexes, WAL durability, compaction, and quotas, and the [capability matrix](../CAPABILITIES.md#capability-status) for support by feature.

## Commits

| Capability | Behavior |
|---|---|
| Receipts and metadata | Assigns every dataset a durable UUID and monotonic commits with timestamps, net counts, optional commit messages (`--message`), and chained SHA-256 digests (`--commit-digests`) via `/$/commits` and `sparkles log`. |
| Optimistic concurrency | Graph Store `GET`/`HEAD` return commit-based ETags. `If-None-Match` returns `304`, `If-Match` verifies the head under the writer lock (`412` on mismatch), and transactional `PUT` logs only net changed quads. |
| Dry-run write previews | `dryRun=true` or `Sparkles-Dry-Run: true` runs writes up to commit and rolls back without consuming a commit number, reporting counts, validation, quota impact, and `If-Match` results ([API.md](../API.md#write-previews)). |
| Catalog pruning | Setting a `catalog` horizon via `PUT /$/history/{ds}` or `sparkles snapshot catalog` prunes commit metadata, messages, and digests older than readable history and the horizon. |

## Time travel and snapshots

Query, explain, Graph Store `GET`, SHACL validation, stats, and schema discovery accept point-in-time `AS OF` selectors (`?at=commit:N`, `time:…`, or `snapshot:NAME`), alongside Memento headers and `Accept-Datetime` on Graph Store routes. The CLI supports `--at` on `query`, `dump`, and `clone`.

In a fresh directory, pin the first version before adding a second title. The
historical query returns one triple and the current query returns two.

```sh
sparkles update --loc ./books-history 'INSERT DATA { <urn:a> <urn:title> "A book" }'
sparkles snapshot create --loc ./books-history first
sparkles update --loc ./books-history 'INSERT DATA { <urn:b> <urn:title> "Another" }'
sparkles query --loc ./books-history --at snapshot:first 'SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
sparkles query --loc ./books-history 'SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
```

Named snapshots pin commits across compaction with optional expiry, schedules, and materialization. Retention windows keep recent commits readable within a disk cap via `/$/snapshots`, `/$/history`, and `sparkles snapshot` ([API.md](../API.md#named-snapshots-and-retention)). Historical states reconstruct from sparse WAL anchors (or expiry-ordered in-memory windows), branch timestamp reads inherit parent history strictly before the fork timestamp, and pruned metadata returns `HistoryGone`. In Rust, `Dataset::history()` prepares historical snapshots under memory, cancellation, and deadline limits.

The web UI time slider steps queries across retained commits and highlights added or removed rows in compare mode ([USAGE.md](../USAGE.md#the-time-slider)).

![The query page with the time slider in compare mode, marking one team membership as added and one as removed between two retained commits](../images/time-slider.png)

## Diffs, change feeds and history queries

| Surface | Capabilities |
|---|---|
| Commit and branch diffs | `GET /{ds}/diff`, `sparkles diff`, and `Store::diff` compare any two readable commits (including cross-branch) as JSON, `+`/`-` N-Quads, or text/Thrift RDF Patch ([API.md](../API.md#diffs-between-commits)). |
| Timelines and query diffs | `GET /$/commits/{ds}/timeline` buckets commit activity, and `POST /{ds}/sparql/diff` compares `SELECT` results across two states using 128-bit row hashes within query memory budgets ([API.md](../API.md#comparing-a-query-between-two-states)). |
| Change feed | `GET /{ds}/changes` and `Store::changes` stream commits as JSON or per-commit RDF Patch in bounded pages with long-polling (`wait=`) and SSE resume via `Last-Event-ID`. |
| History queries | `SERVICE hist:changes`, `GET /{ds}/history`, and `sparkles history` query quad additions and removals with commit metadata, matching RDF 1.2 reifiers over an off-commit-path S/P/O/G change log that survives compaction and enforces access grants ([API.md](../API.md#history-queries)). |

![The diff graph of one commit, drawing a new employee, a new job title and a move to Los Angeles in green and the removed job title, home city and acquaintance as dashed red ghosts](../images/diff-graph.png)

Per-entity history views page the commits that touched a resource, expand individual diffs, and offer single-commit revert controls for branch writers.

![The entity history view listing commits that modified Professor with an expanded annotation diff and a button to revert commit 2](../images/entity-history.png)

## Branches and merges

[Branches](../API.md#branches-and-merges) isolate changes until a [merge](../specs/F09-branches-and-merges.md) publishes them on the target branch.

| Capability | Behavior |
|---|---|
| Zero-copy isolation | Persistent branches fork from any readable commit and share base index files until compacted, writing only a few kilobytes. Each branch keeps independent commits, history, snapshots, write guards, and locks (`?branch=`, `/{ds}@{branch}/…`, `--branch`) with stable blank-node labels. |
| Three-way merges and replays | Computes merge bases for fast-forward or three-way quad merges with cell- or subject-level conflict reports (`base`, `ours`, `theirs`), resolution policies, squashes, commit replays, exempt predicates, dry runs, and validation. Reverts and cherry-picks run as single-commit merges. |
| Administration and governance | Managed via `/$/branches`, `/$/merge`, `/$/revert`, `/$/cherry-pick`, `sparkles branch`, `sparkles merge`, and the UI. Protected branches enforce pinned SHACL, ShEx, diagnostic, and query [gate suites](../API.md#required-gate-suites) plus editor/reviewer/approver [change requests](../API.md#change-requests). |

![A dataset page listing its branches above a commit history graph that includes a merge](../images/branches.png)

Direct Rust branch mutations refuse with a conflict if the calling thread holds a conflicting write transaction. Governance metadata in `governance.json` tracks branch identities across renames and deletions and records slot-bound merge intents for crash reconciliation.

![The merge page previewing a merge of one branch into main, with two conflicts and a choice of which side to take for each](../images/merge.png)

## RDF Patch

Text and binary (Thrift) RDF Patches apply atomically as one `patch` commit through `POST`/`PATCH /{ds}/patch`, `sparkles patch`, `Store::apply_patch`, and Python `Dataset.apply_patch` ([replication design](../specs/F10-replication.md), [API.md](../API.md#applying-rdf-patch)). `TA` aborts the patch, `PA`/`PD` update prefixes, `prev` enforces optimistic head checking, and write guards, quotas, grants, and dry runs apply uniformly.

## Git serialization and export

Sparkles serializes datasets to a canonical Git directory layout (`sparkles-git-v1`) and syncs branches with standalone Git repositories ([Git serialization format](../specs/F25-git-sync-and-remotes/SPEC.md)).

| Command or API | Behavior |
|---|---|
| `sparkles git write-tree` / `verify` | Writes `.sparkles-git/manifest.json` and sorted per-graph Turtle or N-Quads with dataset-wide RDFC-1.0 blank-node labels (byte-identical across feature builds); `verify` stream-checks manifests, digests, counts, and syntax. |
| `sparkles git export` / `import` | Exports a branch commit-by-commit or squashed to a non-bare Git repo with provenance trailers and a commit-to-SHA map. Import creates or updates a `git/<remote>/<ref>` tracking branch without touching the working tree. A [merge](#branches-and-merges) is optional. |
| `/$/git-sync` routes | Configures remotes under `--git-sync-root` and executes webhook or manual imports as durable jobs ([API.md](../API.md#git-sync)). |

Canonical serialization preserves cross-graph blank-node links (including inside `cdt:List`/`cdt:Map` literals; RDF 1.2 triple terms keep oxrdf labels). Exports refuse bare repos, linked worktrees, and dirty tracked files, staging through an isolated temporary index and a version 5 publication journal for crash-safe checkout recovery. Tracking branches require a readable empty genesis commit.

## Configuration and usage

CLI workflows for the time slider, branches, and Git sync live in [USAGE.md](../USAGE.md#branches-and-merges). HTTP endpoints for previews, snapshots, diffs, history queries, merges, gate suites, change requests, RDF Patch, and Git sync live in [API.md](../API.md#branches-and-merges).

## Known gaps

| Area | Current limitation |
|---|---|
| Historical reads | Point-in-time reads require a retained generation. Historical full-text search requires a `text: true` snapshot. Backups and clones omit derived snapshot text files, and pins do not rebase automatically. |
| Change log | Bulk commits above 1,000,000 quads into non-empty datasets log counts only. A crash immediately after the load can leave the entry out of the log. |
| Guarded reads | Guarded `Dataset` queries do not share the [preparation limits](../server/README.md#read-view-preparation-limits) used for bounded historical reads. |
| Transaction ownership | Direct Rust branch changes detect conflicting transactions on the calling thread. Operations delegated to a worker may miss a conflict with the caller’s transaction. |
| RDF Patch and replication | Multiple `TX … TC` blocks commit together. Patches lack cross-dataset blank-node targeting, rotating logs and two-way server remotes. [Read replicas](../operations/README.md#replication) cover `main` only. |
| Git imports | Import holds both the tracking branch and the repository tree in memory, using about three times the size of the larger. Clones and restores omit `git-sync.json`. |
| Git sync access | Dataset administrators share one `--git-sync-root`. Webhook submissions have no rate limit. A lease can expire between the final check and publication. |
| Merge reviews | [Change requests](../API.md#change-requests) cover governed vocabularies. Other protected branches have no general merge proposal that records check results before merging. |

## Roadmap

The [roadmap](../ROADMAP.md) covers history retention, replication and Git remotes.
