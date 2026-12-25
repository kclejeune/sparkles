---
description: Numbered commits, point-in-time AS OF queries, retention and named snapshots, diffs, change feeds, zero-copy branches, three-way merges, RDF Patch, and Git sync.
---

# Versioning and history

Curated graphs and agent memories break silently when edits overwrite past states without a
record. Every committed write in Sparkles advances a gap-free commit sequence so callers
can query prior states, diff revisions, and merge isolated branches. History, snapshots,
and branches are core complete. Git export and import are partial without server-to-server
sync. Expired commit metadata can remain in the catalog, and historical text search needs
`text: true` pins. Clones omit snapshot text indexes and `git-sync.json`. Direct Rust
branch mutations check conflicts only on the calling thread, and change requests cover
governed vocabularies only ([feature index](../FEATURES.md#storage-and-history),
[limits](../architecture-limitations.md#versioning-and-branches)).

See [storage](README.md) for WAL durability and compaction.

## Commits

Sparkles assigns each dataset a durable UUID and monotonic commit numbers:

- **Receipts and digests:** timestamps, net quad counts, `--message`, and chained SHA-256 digests via `/$/commits` and `sparkles log`.
- **Optimistic concurrency:** Graph Store reads return commit ETags; `If-None-Match` returns 304, `If-Match` verifies head under the writer lock (412 on mismatch), and `PUT` logs net changes only.
- **Dry-run previews:** `dryRun=true` or `Sparkles-Dry-Run: true` runs validation, quota, and `If-Match` checks without advancing commits ([API.md](../API.md#write-previews)).
- **Catalog pruning:** `PUT /$/history/{ds}` or `sparkles snapshot catalog` removes metadata older than readable history and the catalog horizon.

## Time travel and snapshots

Query, explain, Graph Store GET, SHACL validation, stats, and schema discovery accept
`?at=commit:N`, `time:…`, or `snapshot:NAME` selectors alongside Memento headers. Only Graph
Store routes implement `Accept-Datetime`. The CLI accepts the same selector on query, dump,
and clone commands.

This two-commit example pins commit 1 before inserting a second triple (`--at snapshot:first`
returns `1`; head returns `2`):

```sh
sparkles update --create --loc ./books-history 'INSERT DATA { <urn:a> <urn:title> "A book" }'
sparkles snapshot create --loc ./books-history first
sparkles update --loc ./books-history 'INSERT DATA { <urn:b> <urn:title> "Another" }'
sparkles query --loc ./books-history --at snapshot:first 'SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
sparkles query --loc ./books-history 'SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
```

Named snapshots pin commits across compaction (with optional expiry, schedules, and
materialization). Retention windows keep recent commits within a disk cap via
`/$/snapshots`, `/$/history`, and `sparkles snapshot`
([API.md](../API.md#named-snapshots-and-retention)):

```sh
sparkles snapshot retain --loc ./books-history --keep-age 7d --max-bytes 20GiB
sparkles snapshot gc --loc ./books-history
```

Writable servers run automatic history upkeep every minute; read-only servers skip it.
States reconstruct from sparse WAL anchors, and `Dataset::history()` enforces memory,
cancellation, and deadline limits. An expired commit is rebuilt from the change log when
the log records every commit up to the next retained state. Other expired commits return
`HistoryGone`, with the unrecorded commit in the message. `reconstructableFromLog` in
`/$/history/{ds}` lists the rebuilt ranges
([API.md](../API.md#point-in-time-reads-and-snapshots)). Indexed snapshots
keep their RDF generation readable while text indexing runs, and backups with history
restore each pin's text configuration.

Rebasing a pin rebuilds it as a base generation and compacts the live dataset as well, so
the disk needs room for both builds. Existing leases and other pins can keep the old
generation on disk:

```sh
sparkles snapshot rebase --loc DB NAME
```

To inspect history, diffs, and branches interactively in a separate browser demo (with the
optional UI build), start the server and open
`http://localhost:3030/ui/datasets?demo=ops-demo` to open the **Load a demo dataset**
dialog, then click **Load demo data** ([time slider](../USAGE.md#the-time-slider),
[UI tour](../visualization/ui-tour.md#history-diffs-and-branches)):

```sh
sparkles serve --data ./ops-demo-data
```

## Diffs, change feeds and history queries

- **Diffs:** `GET /{ds}/diff`, `sparkles diff`, and `Store::diff` compare readable commits (including cross-branch) as JSON, signed N-Quads, or RDF Patch ([API.md](../API.md#diffs-between-commits)).
- **Timelines and query diffs:** commit timelines page up to 512 commits per batch with cancellation between pages; `POST /{ds}/sparql/diff` diffs `SELECT` results via 128-bit row hashes ([API.md](../API.md#comparing-a-query-between-two-states)).
- **Change feed:** `GET /{ds}/changes` and `Store::changes` stream JSON or RDF Patch pages with long-polling and SSE `Last-Event-ID` resume. Oversized commits or memory waits past idle timeout end the stream at the last complete ID. `graph=` and `Store::graph_changes` limit the feed to the commits that touch one graph, found through the change log's index.
- **History queries:** `SERVICE hist:changes`, `GET /{ds}/history`, and `sparkles history` query quad changes and RDF 1.2 reifiers over a compaction-safe log honoring grants ([API.md](../API.md#history-queries)).
- **Periods:** `SERVICE hist:periods`, `GET /{ds}/history?periods=true`, and `sparkles history --periods` list the range of commits during which each quad held, and mark the bounds that unrecorded commits leave unknown.

![Entity history view for Professor with diff and revert button](../images/entity-history.png)

## Branches and merges

[Branches](../API.md#branches-and-merges) isolate edits until a
[merge](../specs/F09-branches-and-merges.md) publishes them. Persistent branches fork
zero-copy from any readable commit, sharing base files until compaction with independent
commits, snapshots, guards, locks, and stable blank-node labels.

```mermaid
flowchart TD
    main["main head"] --> fork["Fork branch (zero-copy base)"]
    fork --> edits["Isolated branch commits"]
    edits --> diverge{"Target diverged?"}
    diverge -->|"no (fast-forward)"| gate["Check protected-branch gates"]
    diverge -->|"yes"| preview["Three-way merge preview (base / ours / theirs)"]
    preview -->|"unresolved conflicts (default)"| conflict["409, keep target head"]
    preview -->|"policy or resolutions"| gate
    preview -->|"clean"| gate
    gate -->|"pass"| publish["Publish merge commit"]
    gate -->|"fail"| abort["Keep target head"]
```

By default, merges use `onConflict: "fail"` and return HTTP 409 leaving the target branch
unchanged when conflicts remain. When the target has not moved since the merge base, the
merge is a fast-forward: its result equals the source, recorded as one merge commit on the
target. Reverts and cherry-picks run as single-commit merges. Protected branches enforce
SHACL, ShEx, diagnostic, and query [gate suites](../API.md#required-gate-suites) plus
[change requests](../API.md#change-requests). `governance.json` tracks branch IDs across
renames and deletions and records merge intents for crash recovery.

![Dataset branches and commit history graph](../images/branches.png)

![Merge preview showing two conflicts](../images/merge.png)

Local clones carry their views paused with reason `cloned`, including clones in
memory. An in-memory clone also validates its writes and runs stored queries as its
source did when it was copied. For [archive transfer](../API.md#archive-transfer), the source and
destination can be on separate hosts. Both servers list a transfer as a task, share
its deadline and stop it when either side cancels or disconnects.

```sh
sparkles export --loc db --at snapshot:first -o first.spkx
sparkles clone --from-archive first.spkx --to sandbox
```

## RDF Patch

Text and Thrift RDF Patches commit atomically via `/{ds}/patch`, `sparkles patch`,
`Store::apply_patch`, and Python `Dataset.apply_patch`
([replication](../specs/F10-replication.md), [API.md](../API.md#applying-rdf-patch)).

Directive `TA` aborts the transaction, `PA` and `PD` update prefixes, and `prev` checks
head under normal guards, quotas, grants, and dry runs.

## Git serialization and export

Sparkles serializes datasets to `sparkles-git-v1` layout and syncs with Git repositories
([spec](../specs/F25-git-sync-and-remotes/SPEC.md)):

- **Write-tree and verify:** `sparkles git write-tree` writes `.sparkles-git/manifest.json` and deterministic per-graph files with dataset-wide RDFC-1.0 blank nodes; `verify` stream-checks manifests, digests, counts, and syntax.
- **Export and import:** exports refuse bare repos, linked worktrees, and dirty tracked files, staging through a temporary index and v5 journal. Imports update `git/<remote>/<ref>` without touching the working tree; the first merge uses an empty base.
- **Server sync:** `/$/git-sync` configures remotes and runs manual or webhook imports as durable jobs ([API.md](../API.md#git-sync)). Clones and backups omit `git-sync.json`.

For tenant isolation, map datasets explicitly to tenant directories (shared
`--git-sync-root` exposes all repositories to every dataset):

```sh
sparkles serve --git-sync-dataset-root vocab=/srv/git/team-a --git-sync-dataset-root terms=/srv/git/team-b
```

See [USAGE.md](../USAGE.md#branches-and-merges) and [API.md](../API.md#branches-and-merges)
for full endpoint and CLI options.
