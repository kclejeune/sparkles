# F25: Git sync and remotes

> **Status:** in progress. Phases 1 to 3 have shipped, and Phase 4 remains.
>
> **Roadmap:** [item 460](../../ROADMAP-DETAILS.md#tier-3-big-bets) holds this work. Each candidate phase below gets
> its own numbered roadmap item when it is ready to start, and the items already numbered
> are named in their phase.

The design covers a canonical git serialization, export of branches to git, import and sync from git refs, and remotes with fetch, push and pull between Sparkles servers.

## Problem and goal

Ontology-as-code workflows keep vocabularies in git and review them on GitHub, but
Sparkles cannot write or read a git repository. Item 45 covers one-way clones and
archives, and no operation moves divergent history between servers.

The goal is two-way sync with git and with other Sparkles servers.

## Scope

A versioned canonical layout writes one file per graph in sorted, subject-grouped
Turtle or sorted N-Quads with stable prefixes and blank-node labels. Export maps commits
to git commits and records the mapping in both directions. Import brings a git ref onto a
branch as net-change commits and merges it through
[F09](../F09-branches-and-merges.md). Remotes fetch divergent history and push and pull
branches as RDF Patch streams over the change feed, with commit identity preserved.

## Candidate phases

**Git serialization profile.** Define a versioned canonical layout of one file per graph in sorted subject-grouped Turtle or sorted N-Quads with stable prefixes and blank-node labels, refused when unknown. Text that diffs well in git is the base of every git workflow. The formatter already sorts with spill and writes RDFC-1.0.

**Git export of a branch.** Map Sparkles commits to git commits per commit or squashed, with author, message and trailers, and record the SHA mapping in both directions. Ontology-as-code workflows and GitHub review need commits that map to git commits.

**Git import and sync.** Import a git ref onto a git/<remote>/<ref> branch as net-change commits, merge with F09, trigger by inbound webhook and choose fast-forward or merge policy. It keeps vocabularies maintained in GitHub in sync with the dataset. It depends on item 339.

**Two-way server sync with remotes, fetch, push and pull.** Add remotes, fetch of divergent history and push and pull of branches between Sparkles servers as RDF Patch streams over the change feed with commit identity preserved, and merge after fetch. Item 45 covers one-way clone and archive transfer only. It depends on items 45, 66 and 74.

## Dependencies

* Item 66 implements the [F10 replication design](../F10-replication.md#13-replication-and-high-availability-design),
  whose shared `(datasetId, lineage, branchId, seq)` replay position contract
  ([F10 §13.2](../F10-replication.md#132-bootstrap-continuous-archiving-and-shared-replay-contract))
  aligns with F25 remotes even though remotes transfer caller-authorized branch RDF Patch
  streams over the change feed and patch logs rather than F10's internal single-primary
  cluster replication stream (and F10's internal family `streamPos` cursor and
  `SkippedRange` markers remain private to F10).
* Item 45 supplies cross-server cloning, item 74 multi-transaction RDF Patch and patch
  logs, and item 339 the durable jobs that run imports from webhooks.

## Acceptance gates

* Export followed by import reproduces the branch's quads and blank-node structure.
* The canonical layout has a version, and an unknown version is refused.
* A push or pull preserves commit identity and refuses a non-fast-forward update unless a
  merge is requested.

## Non-goals

**Rebase verb.** Moving a branch onto a newer base stays outside scope, because
replayed merges cover most uses. At most, a later phase could squash-replay scratch
branches that were never shared.

## Design constraints

Remotes reuse the change feed and RDF Patch rather than a new wire format.

Git export recovers interrupted publication after a process crash or power loss on filesystems that honor its sync operations. It refuses pre-existing dirty worktree edits and preserves their contents. Checkout and recovery assume that other processes with the repository owner’s privileges respect the index lock, private move-out and index files, and worktree directory structure. Writes through open descriptors during verification and edits between the final worktree check and index publication fall outside this guarantee.

## Provenance

This design derives from Sparkles' existing specs and code. Its phases also draw on the published papers, standards and public documentation of these sources: ROBOT sorted Turtle, rdf-toolkit, TerminusDB, Dolt, ODK, LinkML repositories and Git. No code from another project is copied.

## Outcome

Phases 1 through 3 are implemented in `sparkles::git`, `sparkles git` (`export`, `import`, `write-tree`, and `verify`), and the server's `/$/git-sync` routes.

* **Phase 1 (Git serialization profile).** `sparkles::git::profile` defines a versioned canonical layout (`format_version = 1`, profile `sparkles-git-v1`) writing `.sparkles-git/manifest.json` alongside one file per non-empty graph under `graphs/` in sorted, subject-grouped Turtle or sorted N-Quads with dataset-wide RDFC-1.0 (`SHA-256`) blank-node labels, feature-independent canonical formatting, collision-free composite-literal (`cdt:List`/`cdt:Map`) blank-node link preservation, aligned write and read byte limits, and stable prefixes. Writes reject symlinks across the root (including trailing-slash and dot aliases), `.sparkles-git`, `graphs`, and manifest paths, refuse unmanaged destination collisions and invalid or unsupported prior manifests, prune only checksum-verified prior profile files, and stage through exclusively created temporary files. The streaming verifier (`verify_git_tree`), reader (`read_git_tree`), and additive dataset importer (`import_git_tree`, publishing quads and prefixes jointly inside one guarded write transaction) preserve exact quads and cross-graph blank-node isomorphism while refusing unknown format versions with `GitError::UnsupportedFormatVersion`, duplicate JSON keys, traversal/symlink/non-regular paths with `GitError::UnsafePath`, unlisted graph files, noncanonical blank-node labels, oversized inputs or excessive blank-node canonicalization ambiguity (including RDF 1.2 triple terms and composite literal expansion), duplicate quads, and checksum or count mismatches. Streaming verification checks structural layout, canonical labels, checksums, and RDF syntax without re-running RDFC-1.0 or checking serializer line ordering.
* **Phase 2 (Git export of a branch).** `sparkles::git::export` exports a Sparkles branch (pinned by UUID from either the owning dataset or a live branch handle, and via `sparkles --branch ... git export`) to a standalone non-bare Git repository either commit-by-commit or squashed, preserving recorded authors (failing before publication if a retained change-log segment is corrupt or unreadable), UTC timestamps, messages, and RFC 822 commit trailers (`Sparkles-Dataset-Id`, `Sparkles-Branch`, `Sparkles-Branch-Id`, `Sparkles-Commit`, `Sparkles-Commit-Kind`, `Sparkles-Timestamp`, `Sparkles-Format-Version`, and `Sparkles-Export-Mode`, plus origin, merge, replay, digest, author, and squash trailers). Exports scrub inherited Git environment overrides, refuse bare repositories, linked worktrees, dirty indexes, in-progress Git merge/rebase states, reserved `HEAD` branch names, and ancestor-repository hijacking; stage verified profile trees through isolated temporary indexes and `commit-tree`; synchronize the working tree from raw blob objects without attribute filters; enforce monotonic squash continuations and preserve mapped empty roots on default incremental continuation; and persist bounded versioned per-branch bidirectional Sparkles-commit to Git-SHA mappings (`format_version = 1`, profile `sparkles-git-mapping-v1`, stored under `<git-dir>/sparkles/mappings/` by default) with crash-recoverable pending publication journals around compare-and-swap ref updates, full single-parent lineage verification, and unknown-version refusal.
  Checkout reserves a receipt-backed move-out for every tracked replacement and removal. Recovery validates the receipt and rechecks stale-path absence even when the index is already installed. Version 5 records the deepest existing mapping directory before creating any missing directories. Export flushes the journal hierarchy before changing the ref or worktree. Recovery flushes the ancestors of added or changed target entries and the mapping directory chain through the recorded ancestor before retiring the journal. Readers accept only version 5. They refuse versions 1 through 4 and unknown versions before replay and leave the journal in place for inspection. Unix checkout builds and publishes the index through the verified Git directory and verifies the worktree after index construction. Windows checkout requires native no-replace moves and flushes the ancestors of added or changed target entries before publishing the index. Linux retries a cross-mount install from a temporary file in the target directory even when the two mounts report the same device number.
* **Phase 3 (Git import and sync).** `sparkles::git::import` implements `Dataset::import_git_ref` and `sparkles git import`. An import resolves a short ref as `refs/heads/<name>` and reads only `refs/heads/` and `refs/tags/` refs or a commit SHA. It extracts `.sparkles-git/` and `graphs/` through `git ls-tree` and `git cat-file` without touching the working tree or index, and it refuses non-directory roots, symlinks, submodules, path traversal, oversized trees, too many entries and unknown manifest versions. A fetch writes a private ref for its own import. Every Git command runs in its own process group with a deadline and bounded output, so a transport helper that keeps its output open is stopped with it. On Unix the output is read without blocking in the calling thread, and a process outside the group that still holds it after a grace period finds it closed, so nothing of a command outlives its return. On other platforms the readers of such an output are left to that process. The repository must be its own top level. A fetch from a configured remote streams the relevant configuration once, resolves the primary URL against `url.<base>.insteadOf` in raw bytes, and fetches through a private remote defined only via `GIT_CONFIG_COUNT` environment variables with a per-fetch random `insteadOf` pin, so a relative URL is never read as the name of another remote, Sparkles omits the primary URL, proxy settings and secondary URLs from its `git fetch` process arguments, and a later change of the repository or `insteadOf` configuration cannot redirect the fetch. A failed fetch keeps git's exit status and withholds its standard error, which can name the configured URL.
  The tracking branch `git/<remote>/<ref>` starts with an empty Git base.
  When the target has no readable empty genesis, the importer forks its head
  and clears inherited quads in a private tracking commit. F09 expresses an
  occupied fork as an empty virtual merge base until the first tracking commit
  becomes a common ancestor. The first merge preserves local data except for
  conflicts resolved explicitly in the repository's favour. Fast-forward still
  requires an unchanged target. Backups and clones omit the deployment's
  `git-sync.json` and its secret references (1604). A fast-forward checks the
  local quad count before allocating fork keys. The first three-way merge
  against a virtual empty base holds the occupied fork's keys as well as the
  two sides' changes. Its memory use can therefore grow with the entire fork,
  even for a small incoming change.

  The importer checks the complete tree listing and manifest, then compares
  graphs individually (1602). A process caches verified descriptors and Git
  object IDs against the exact tracking snapshot. Changed graphs and linked
  blank-node partitions are reconciled together. A cold read, eviction or
  outside write invalidates reuse. Ground comparisons hold one graph at a time,
  alongside the net changes and affected blank nodes. Canonicalization matches
  disconnected components with multiplicity, including triple terms and
  composite literals. New components must fit the canonicalization budget
  even on the first import, so a cold comparison can still remove them.
  Before applying raw deletions or clearing a private branch, the writer
  checks both the commit and the generation. Compaction forces a retry even
  if the commit stayed fixed. Change-log staging charges the peak live key
  payload and slot count. Cancelling a key frees that capacity for reuse.

  Distinct refs map to distinct names, with `refs/tags/<name>` as `tags/<name>`. Names under `git/` are reserved for the importer, hold at most 64 bytes, and make `branches.json` format 5 while one is live, retired or deleted, and a branch backup of one writes manifest format 2. Each import commits the net change bound to the tracking head it read, replaces the prefix table, and is idempotent, so an import interrupted between its tracking commit and its merge finishes on retry. The `fast-forward` policy merges whenever the target has no change of its own since the merge base. F09 records each fast-forward as a merge commit, so a later one is not an F09 fast-forward, and the importer merges with F09's `MergeOptions::require_unchanged_target` instead of `ff_only`. F09 then checks that the target holds exactly the merge base's quads by stored identity, so a target that replaced a blank node with an isomorphic copy has changed and refuses with `not-fast-forward`. It computes this proof against the commits of the heads it read, before it takes the target's writer, and under the writer it checks that the target's head has not moved and runs the merge again when it has. The check also gates an up-to-date answer, so a repeat sync of an unchanged ref is up to date only while the target still holds the merge base's quads, and every sync pays for the comparison. A target with several merge bases refuses with `not-fast-forward` before F09 builds a virtual base. F09 compares the quad counts of the two commits first, so a target of another size is refused before any of its quads is read. Otherwise it reads both branches' changes since the target's first commit as stored keys and never decodes quads, which holds about the keys of the largest state each branch has had, added together. A mirror that never shrank therefore holds about two copies of the tracking branch's keys. The change-log scan folds opposite changes by stored key and discards that provisional result on a history gap. The `merge` policy runs an F09 three-way merge with the configured conflict scope and rule.
  On the server, `/$/git-sync/{ds}/config` stores `git-sync.json` (`formatVersion = 1`), which is registered with the other settings files, refuses unknown versions and inline secrets, and is never replaced when it holds a version this release cannot read. Configuring remotes needs admin on every branch and graph. Remotes read repositories under a shared `serve --git-sync-root` or an exclusive set of `--git-sync-dataset-root DATASET=DIR` mappings and fetch only from remotes configured in those repositories (1601). The server accepts 30 new signed deliveries per dataset and remote in a rolling minute per process. It cancels superseded queued deliveries of the same ref, including during recovery, while preserving replay receipts, manual runs and active attempts (1603). The webhook route verifies GitHub or Standard Webhooks HMAC-SHA256 signatures in constant time, answers every unauthenticated delivery with the same `401`, and deduplicates deliveries by a key derived from the signed content. A GitHub delivery makes a run only as a push whose body names its ref. The manual sync route needs unrestricted write and F09's merge grants, which the run checks again before it imports, and its requester reads the run through `/$/git-sync/{ds}/remotes/{remote}/runs/{id}`. Runs use the `git-import` job kind, whose definition is fixed, which no schedule stages, and which the generic jobs routes refuse. The worker runs only runs that Git sync submitted. A dispatcher started with the server runs queued runs, retries that come due and runs accepted before a restart. While the import probes the repository, fetches, extracts and reads the tree, a second thread renews the lease whenever a minute passes without a renewal, and a failed renewal stops the running git command. The worker also renews the lease between git phases, before it creates a tracking branch and before each dataset change, and stops when a renewal fails. Right before the tracking commit and the merge publish, it checks the live attempt again without writing, since with target `main` the commit holds the writer that a renewal needs. Each prefix operation of the tracking branch publishes on its own, so a rebind is two, and the same check runs before each one, so a stop between two of them leaves the rest for the next import. Item 1600 (`2da17d795`) closed the pre-publication lease expiry window by fencing the tracking commit, merge and prefix operations against the run's live lease under the writer so an expired attempt cannot mutate the dataset.
  At the limit, only a matching durable replay can return a receipt. A
  different job definition gives the delivery a separate operation scope.
  Coalescing walks the queue index and skips completed history. A `429`
  schedules no run. If the last push in a burst is refused, a prior run
  might already have fetched an older tip. Retry the delivery when the
  window allows it or start a manual sync.
* **Remaining work.** Phase 4 (server remotes with fetch, push, and pull over RDF Patch change feeds, which depends on items 45, 66, and 74) remains tracked under [item 460](../../ROADMAP-DETAILS.md#tier-3-big-bets).
