---
description: Numbered commits, point-in-time AS OF queries, retention and named snapshots, diffs, change feeds, zero-copy branches, three-way merges, RDF Patch, and Git sync.
---

# Versioning and history

Every committed write advances a gap-free commit sequence; reading older revisions requires retained data. See [storage](README.md) and [capability status](../CAPABILITIES.md#capability-status).

## Commits

Sparkles assigns each dataset a durable UUID and monotonic commit numbers:

- **Receipts and metadata:** Timestamps, net quad counts, `--message`, and chained SHA-256 digests (`--commit-digests`) via `/$/commits` and `sparkles log`.
- **Optimistic concurrency:** Graph Store `GET`/`HEAD` return commit ETags; `If-None-Match` returns `304`, `If-Match` checks head under the writer lock (`412` on mismatch), and `PUT` logs net changes only.
- **Dry-run previews:** `dryRun=true` or `Sparkles-Dry-Run: true` runs validation, quota, and `If-Match` checks, then rolls back without advancing commits ([API.md](../API.md#write-previews)).
- **Catalog pruning:** `PUT /$/history/{ds}` or `sparkles snapshot catalog` prunes metadata older than readable history and the `catalog` horizon.

## Time travel and snapshots

Query, explain, Graph Store `GET`, SHACL validation, stats, and schema discovery accept `?at=commit:N`, `time:…`, or `snapshot:NAME` selectors alongside Memento headers. Only Graph Store Protocol routes implement `Accept-Datetime`. The CLI supports `--at` on `query`, `dump`, and `clone`.

Pin commit 1 before inserting a second triple (`--at snapshot:first` returns `1`, head returns `2`):

```sh
sparkles update --create --loc ./books-history 'INSERT DATA { <urn:a> <urn:title> "A book" }'
sparkles snapshot create --loc ./books-history first
sparkles update --loc ./books-history 'INSERT DATA { <urn:b> <urn:title> "Another" }'
sparkles query --loc ./books-history --at snapshot:first 'SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
sparkles query --loc ./books-history 'SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
```

Named snapshots pin commits across compaction (optional expiry, schedules, materialization); retention windows keep recent commits within a disk cap via `/$/snapshots`, `/$/history`, and `sparkles snapshot` ([API.md](../API.md#named-snapshots-and-retention)). Configure history expiry and collect expired revisions with:

```sh
sparkles snapshot retain --loc ./books-history --keep-age 7d --max-bytes 20GiB
sparkles snapshot gc --loc ./books-history
```

A running writable server runs automatic threshold-based history upkeep (`history_tick`) every minute, while read-only servers skip upkeep; `sparkles snapshot gc` runs immediate collection and also forces eligible catalog pruning. States reconstruct from sparse WAL anchors (or in-memory windows), branch timestamp reads inherit parent history strictly before fork time, and commits that expire outside both the retention window and any named snapshot return `HistoryGone`. `Dataset::history()` enforces memory, cancellation, and deadline limits.

The web UI time slider steps queries across commits and diffs rows ([USAGE.md](../USAGE.md#the-time-slider), [comparison example](../visualization/ui-tour.md#history-diffs-and-branches)).

An indexed snapshot keeps its RDF generation readable while the text index
builds. Writes can continue during indexing. Backups with retained history
carry each pin's text configuration and rebuild the index on restore.

The command `sparkles snapshot rebase --loc DB NAME` rebuilds a pin as a base
generation. It compacts the live dataset as well, so the disk needs room for
both builds. Existing leases and other pins can keep the old generation.
A backup with history records each indexed pin's text configuration. Restore
rebuilds those indexes even if the live dataset has disabled text search.

## Diffs, change feeds and history queries

Sparkles exposes commit deltas via diffs, change feeds, and SPARQL history queries:

- **Diffs:** `GET /{ds}/diff`, `sparkles diff`, and `Store::diff` compare two readable commits (including cross-branch) as JSON, `+`/`-` N-Quads, or text/Thrift RDF Patch ([API.md](../API.md#diffs-between-commits)).
- **Timelines and query diffs:** `GET /$/commits/{ds}/timeline` buckets activity; `POST /{ds}/sparql/diff` diffs `SELECT` results via 128-bit row hashes within query budgets ([API.md](../API.md#comparing-a-query-between-two-states)).
- **Change feed:** `GET /{ds}/changes` and `Store::changes` stream JSON or RDF Patch pages with `wait=` long-polling and SSE `Last-Event-ID` resume.
- **History queries:** `SERVICE hist:changes`, `GET /{ds}/history`, and `sparkles history` query quad changes and RDF 1.2 reifiers over a compaction-safe S/P/O/G log honoring grants ([API.md](../API.md#history-queries)).

A timeline reads up to 512 commit numbers at a time and checks cancellation
between pages. Buckets span page boundaries. The request pays for the page,
bucket estimates and snapshot counts. The work limit still covers the full
requested range up to the head, including gaps in the metadata.

Change feed subscribers share the response memory reserved for each encoded
event. The reservation lasts until the cache and all readers release the
frame. If a commit cannot fit or the wait for space exceeds the idle timeout,
the stream ends with an error. The last complete event ID remains the resume
point.

Per-entity history views page commits, expand diffs, and support single-commit revert.

![Entity history view for Professor with diff and revert button](../images/entity-history.png)

## Branches and merges

[Branches](../API.md#branches-and-merges) isolate writes until a [merge](../specs/F09-branches-and-merges.md) publishes them:

- **Zero-copy isolation:** Persistent branches fork from any readable commit, sharing base files until compacted (a few KB overhead), with independent commits, history, snapshots, guards, locks (`?branch=`, `/{ds}@{branch}/…`, `--branch`), and stable blank-node labels.
- **Three-way merges:** Fast-forward or three-way quad merges with cell/subject conflicts (`base`, `ours`, `theirs`), resolution policies, squashes, replays, exempt predicates, dry runs, and validation. Reverts and cherry-picks run as single-commit merges.
- **Governance:** Managed via `/$/branches`, `/$/merge`, `/$/revert`, `/$/cherry-pick`, `sparkles branch`, `sparkles merge`, and `/ui/`. Protected branches enforce SHACL, ShEx, diagnostic, and query [gate suites](../API.md#required-gate-suites) plus [change requests](../API.md#change-requests).

![Dataset branches and commit history graph](../images/branches.png)

Direct Rust branch mutations reject if the calling thread holds a conflicting write transaction. `governance.json` tracks branch IDs across renames/deletions and records slot-bound merge intents for crash recovery.

![Merge preview showing two conflicts](../images/merge.png)

Local clones carry their views paused with reason `cloned`, including clones in
memory. For [archive transfer](../API.md#archive-transfer), the source and
destination can be on separate hosts.

```sh
sparkles export --loc db --at snapshot:first -o first.spkx
sparkles clone --from-archive first.spkx --to sandbox
```

## RDF Patch

Text and Thrift RDF Patches commit atomically via `POST`/`PATCH /{ds}/patch`, `sparkles patch`, `Store::apply_patch`, and Python `Dataset.apply_patch` ([replication](../specs/F10-replication.md), [API.md](../API.md#applying-rdf-patch)). `TA` aborts, `PA`/`PD` update prefixes, `prev` checks head, and guards, quotas, grants, and dry runs apply.

## Git serialization and export

Sparkles serializes datasets to `sparkles-git-v1` layout and syncs with Git repositories ([spec](../specs/F25-git-sync-and-remotes/SPEC.md)):

- **`sparkles git write-tree` / `verify`:** Writes `.sparkles-git/manifest.json` and sorted per-graph Turtle/N-Quads with dataset-wide RDFC-1.0 blank nodes (byte-identical across builds); `verify` stream-checks manifests, digests, counts, and syntax.
- **`sparkles git export` / `import`:** Exports commits individually or squashed to a non-bare repo with provenance trailers and commit-to-SHA map. Import updates `git/<remote>/<ref>` without modifying the working tree; [merging](#branches-and-merges) is optional.
- **`/$/git-sync`:** Configures remotes under shared or dataset-specific roots and runs webhook and manual imports as durable jobs ([API.md](../API.md#git-sync)).

Serialization preserves cross-graph blank nodes (including `cdt:List`/`cdt:Map`; RDF 1.2 triple terms keep oxrdf labels). Exports refuse bare repos, linked worktrees, and dirty tracked files, staging via a temporary index and v5 journal.
Imports validate the whole listing and compare graphs against the last verified
tracking snapshot. A changed file can also affect graphs linked by blank nodes.
The first merge uses an empty Git base even when a clone or restore already
contains local data. Clones and backups omit `git-sync.json`, so the destination
operator controls which repositories and webhook secrets are available.

For separate tenants, start the server with
`--git-sync-dataset-root vocab=/srv/git/team-a --git-sync-dataset-root terms=/srv/git/team-b`.
Only mapped datasets can sync. Several datasets can share a tenant directory.
The shared `--git-sync-root` mode gives every dataset access to the same set
of repositories.

## Configuration and usage

See [USAGE.md](../USAGE.md#branches-and-merges) and [API.md](../API.md#branches-and-merges).
