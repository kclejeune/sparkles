---
description: Numbered commits, point-in-time queries, named snapshots, zero-copy branches, three-way merges, diffs, change feeds, RDF Patch, and Git sync.
---

# Versions and branches

Every committed write in Sparkles advances a gap-free commit number on a durable dataset UUID. Past states stay queryable without locking live readers, changes can be diffed or streamed, and larger edits can run on isolated zero-copy branches before merging to `main`.

To inspect commits, diff graphs, and merge conflicts in the browser, start `sparkles serve` and open `/ui/datasets?demo=ops-demo` to load the operations demo dataset.

## Commits and snapshots

Each dataset maintains a monotonic commit sequence (`1, 2, 3, ...`) with timestamps, net quad counts, optional commit messages, and chained SHA-256 digests. Graph Store reads return commit ETags so clients can send `If-Match` for optimistic concurrency control (HTTP 412 on mismatch), and updates accept a dry-run preview that checks write guards and quotas without advancing head.

```http
POST /{dataset}/update
POST /api/v1/datasets/{dataset}/snapshots
GET  /{dataset}/sparql?at=snapshot:{name}
GET  /api/v1/datasets/{dataset}/commits
PUT  /api/v1/datasets/{dataset}/settings/retention
```

Named snapshots pin a commit so background compaction keeps the data needed to reconstruct it. Write an initial book, pin commit 1 as `v1`, write a second book, and query `snapshot:v1` on a running server:

```sh
curl -X POST http://localhost:3030/catalog/update \
  -H 'content-type: application/sparql-update' \
  -d 'INSERT DATA { <urn:book:1> <urn:title> "Dune" }'

curl -X POST http://localhost:3030/api/v1/datasets/catalog/snapshots \
  -H 'content-type: application/json' -d '{"name":"v1"}'

curl -X POST http://localhost:3030/catalog/update \
  -H 'content-type: application/sparql-update' \
  -d 'INSERT DATA { <urn:book:2> <urn:title> "Hyperion" }'

curl -G http://localhost:3030/catalog/sparql \
  --data-urlencode 'at=snapshot:v1' \
  --data-urlencode 'query=SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }'
```

The query at `snapshot:v1` returns 1 while querying head returns 2.

### Time-travel selectors

Queries, explains, Graph Store reads, SHACL validation, stats, and schema discovery accept an `at` selector over HTTP (and Graph Store routes honor HTTP Memento `Accept-Datetime` headers):

- **Commit number:** `42` or `commit:42` reads that exact commit.
- **Timestamp:** `time:2026-10-01T12:00:00Z` reads the latest commit at or before that RFC 3339 instant.
- **Named snapshot:** `snapshot:v1` reads the commit pinned under `v1`.
- **Head:** `head` reads the current state when omitted.

### History retention

History requires no extra work on the write path: Sparkles reconstructs past states from retained base generations and WAL replay. Configure a rolling retention window and disk cap per dataset, or materialize a frequently queried snapshot as its own base generation:

```sh
curl -X PUT http://localhost:3030/api/v1/datasets/catalog/settings/retention \
  -H 'content-type: application/json' \
  -d '{"keepAge":"7d","maxBytes":21474836480}'
```

Writable servers run history upkeep every minute to drop expired pins, create scheduled snapshots, reclaim unreferenced generations, and prune the commit catalog. Read-only servers skip upkeep. If a requested commit has aged out of every retained generation, reads fail with `HistoryGone`.

## Branches and merges

A branch is a named, writable line of commits forked from any readable commit of another branch. Every dataset starts with `main`. Forking copies no index files: its first generation links directly to the parent base generation and replays only the parent log up to the fork point, building its own index only when compacted. Each branch maintains independent commits, snapshots, write guards, and branch-scoped blank-node IDs.

```mermaid
flowchart TD
    main["main head"] --> fork["Fork branch (zero-copy base)"]
    fork --> edits["Isolated branch commits"]
    edits --> diverge{"Target moved?"}
    diverge -->|"no"| gate["Check protected-branch gates"]
    diverge -->|"yes"| preview["Three-way merge preview"]
    preview -->|"unresolved conflicts"| abort["Stop (HTTP 409)"]
    preview -->|"clean or resolved"| gate
    gate -->|"pass"| commit["Publish merge commit"]
    gate -->|"fail"| abort
```

Target a branch over HTTP using the path suffix (`/{dataset}@{branch}/...`) or the `branch` query parameter. Responses from non-main branches return `Sparkles-Branch` and `Sparkles-Branch-Id` headers.

```http
POST  /api/v1/datasets/{dataset}/branches
PATCH /api/v1/datasets/{dataset}/branches/{name}
POST  /api/v1/datasets/{dataset}/merge
POST  /api/v1/datasets/{dataset}/revert
POST  /api/v1/datasets/{dataset}/cherry-pick
```

Fork `staging`, edit a title without modifying `main`, preview the merge with `dryRun: true`, and publish it:

```sh
curl -X POST http://localhost:3030/api/v1/datasets/catalog/branches \
  -H 'content-type: application/json' -d '{"name":"staging"}'

curl -X POST http://localhost:3030/catalog@staging/update \
  -H 'content-type: application/sparql-update' \
  -d 'DELETE DATA { <urn:book:1> <urn:title> "Dune" }; INSERT DATA { <urn:book:1> <urn:title> "Dune (1965)" }'

curl -X POST http://localhost:3030/api/v1/datasets/catalog/merge \
  -H 'content-type: application/json' -d '{"source":"staging","target":"main","dryRun":true}'

curl -X POST http://localhost:3030/api/v1/datasets/catalog/merge \
  -H 'content-type: application/json' -d '{"source":"staging","target":"main"}'
```

![Dataset branches and commit history graph](../images/branches.png)

### Merge modes and conflicts

When the target branch has not moved since the fork point, merging performs a fast-forward and records one merge commit on the target. When both sides have commits, Sparkles runs a three-way merge against the common base.

By default, Sparkles detects conflicts at the cell level (same graph, subject, and predicate edited by both sides) and stops with HTTP 409 without changing the target. Requests can select an automatic policy (`ours`, `theirs`, or `union`), pass explicit per-cell resolutions in JSON, or exempt multi-valued predicates in branch settings.

The browser merge screen at `/ui/datasets/{name}/merge` groups conflicts by graph and subject, lets reviewers pick a side per conflict, and pins both branch heads so a concurrent write reloads the preview instead of merging unseen changes.

![Merge preview showing two conflicts with side-by-side resolution choices](../images/merge.png)

### Protected branches, reverts, and cherry-picks

Protect `main` by sending `{"protected":true}` to the branch settings route so writes enter only through reviewed merges. Protected branches enforce optional gate suites (SHACL, ShEx, reasoning diagnostics, and pinned stored queries) and governed change requests before committing. Single-commit rollbacks and selective ports run through the same three-way merge engine via the revert and cherry-pick routes.

## Diffs, patches, and sync

```http
GET  /api/v1/datasets/{dataset}/diff?from=snapshot:v1&to=head
GET  /api/v1/datasets/{dataset}/changes?subject={iri}
GET  /api/v1/datasets/{dataset}/change-feed
POST /api/v1/datasets/{dataset}/sparql/diff
POST /{dataset}/patch
GET  /api/v1/datasets/{dataset}/archive?at=snapshot:{name}
POST /api/v1/datasets/{dataset}/git-sync/remotes/{remote}/sync
```

### Diffs, history queries, and change feeds

Compare any two readable commits (including across branches) as signed N-Quads, JSON, or RDF Patch, or query quad-level history over the compaction-safe change log. Downstream consumers stream commits from the change feed as JSON or RDF Patch using long polling (up to 60 seconds) or Server-Sent Events with `Last-Event-ID` resume. Inside SPARQL, `SERVICE hist:changes` queries quad and RDF 1.2 reifier history under the caller's grants, and the SPARQL diff route compares query answers across two states.

![Single-commit diff graph showing additions in green and removals as dashed ghosts](../images/diff-graph.png)

### RDF Patch, archive transfer, and Git sync

Apply text or binary RDF Thrift patches atomically through the patch route, honoring transaction aborts, prefix directives, `prev` head preconditions, write guards, and dry runs.

To copy a pinned snapshot between hosts without syncing raw server directories, download a self-contained `.spkx` archive from the export route (or export offline) and clone from it:

```sh
sparkles dataset archive export --store ./catalog --at snapshot:v1 --output catalog-v1.spkx
sparkles dataset archive import --input catalog-v1.spkx --to ./sandbox
```

For Git-backed review pipelines, `branch git export` serializes snapshots into deterministic per-graph Turtle or N-Quads files with dataset-wide RDFC-1.0 canonical blank nodes, and `branch git import` (or server Git sync webhooks) imports Git refs onto `git/<remote>/<ref>` tracking branches. Map each dataset to its own repository root with `--git-sync-dataset-root` for tenant isolation, because a shared root exposes every repository beneath it to all datasets.

## Tradeoffs and limits

- **Branch and snapshot caps:** datasets default to at most 64 branches (`main` included), 4 chained linked log segments before a new branch builds its own index, and 256 named snapshots.
- **Historical text search:** full-text queries at past commits require retained commits or snapshots pinned with `text: true`; clones and `.spkx` archives omit snapshot text indexes and `git-sync.json`.
- **Git sync scope:** Git export refuses bare repositories, linked worktrees, and dirty tracked files, and server-to-server Git push and pull remotes are unsupported.
- **Embedded concurrency:** direct Rust branch mutations check conflicts only on the calling thread; coordinate multi-client branch writes through the HTTP server.
- **Cloned views:** local clones pause incremental views with reason `cloned` until resumed.

## Reference

- **HTTP endpoints and payloads:** [HTTP and protocol API](../reference/http-api.md) documents commit, snapshot, branch, merge, change-feed, patch, and Git sync routes.
- **CLI flags and exit codes:** [CLI reference](../reference/cli.md) documents offline and `--server` subcommands and exit codes.
- **Browser workflow:** [Datasets, branches, and admin](ui-datasets-and-admin.md) covers the branch graph, merge resolver, and release board in `/ui/`.
- **Internals and full limits:** [Storage engine](../reference/architecture/storage-engine.md) explains WAL anchors and linked generations; [Limits and tradeoffs](../reference/limits.md) lists all remaining caps.
