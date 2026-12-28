---
description: Packaging, layered configuration, notifications, memory pools and quotas, observability, encrypted backups, integrity checks and format migrations.
---

# Deployment and operations

Sparkles runs as one process that owns its data directory. Verify [readiness](#startup-and-shutdown)
before routing traffic and [test a restore](#test-a-restore) before relying on backups or
upgrading. On-disk formats can change without a migration path, so retain source data,
rebuild steps and the writer build. Settings and declared prefixes are complete; backups
and operations are partial, with optional encryption and asynchronous single-dataset
`main`-branch replicas that require manual promotion. Step-by-step setup starts in the
[Deploy guides](../deploy/README.md).

| Task | Section |
|---|---|
| Choose packaging | [Deployment](#deployment) |
| Check traffic readiness | [Startup and shutdown](#startup-and-shutdown) |
| Diagnose `503` or `507` | [Memory and resource limits](#memory-and-resource-limits) |
| Back up and restore | [Backups](#backups), [Test a restore](#test-a-restore), [Recovery limits](#recovery-limits) |
| Follow or promote a replica | [Replication](#replication) |
| Move to a new build | [Upgrades and on-disk formats](#upgrades-and-on-disk-formats) |

```mermaid
flowchart TD
    primary["Primary server"]
    primary -->|"incremental backups"| backups["Backup repo (disk or S3, optional encryption)"]
    primary -->|"commit stream (grant or mTLS)"| replicas["Read replicas"]
    primary -->|"metrics, traces, logs"| obs["Prometheus and OpenTelemetry"]
    primary -->|"webhooks, ntfy, email"| notify["Notifications"]
```

## Operations

### Deployment

- [NixOS](../USAGE.md#deploying-on-nixos) configures `services.sparkles` under systemd; [Home Manager](../USAGE.md#home-manager) configures `programs.sparkles` for CLI and agent hooks.
- [Server distributions](../DEVELOPMENT.md#server-artifact-candidates) include the CLI, embedded UI, man pages, completions, OpenAPI and license notices. Signed release files carry a separate Sigstore bundle.
- [Docker and Compose](../USAGE.md#docker) ship an unprivileged image where the `Dockerfile` binds `0.0.0.0` inside the container while Compose publishes on host loopback by default.
- [Kubernetes Helm](../USAGE.md#kubernetes-helm) deploys a single-replica StatefulSet once image and auth values are supplied.
- [Source builds](../DEVELOPMENT.md#building-from-source) compile the single binary with selected Cargo features.

### Startup and shutdown

`/$/ping` responds as soon as the listener binds (liveness); `/$/ready` returns `200` once
traffic can route (readiness). Authenticated servers require dataset access to query
`/$/ready/{ds}`.

```sh
curl -sS 'http://127.0.0.1:3030/$/ping'
curl -sS -i 'http://127.0.0.1:3030/$/ready/books'
```

- **HTTP `200`:** ready; `books` is open or idle (opens on first request).
- **HTTP `503`:** server or `books` is not ready; body gives `status` and `state`.
- **HTTP `404`:** dataset is unknown or caller lacks a grant.

A `503` on `/$/ready/books` can have a cause outside that dataset: incomplete startup,
shutdown, or another dataset that failed to open.

Both `/$/ready` and `/$/ready/{ds}` return `503` while a dataset is opening, after it
failed to open, or while a replica is paused, has not reached its primary, or exceeds its
lag limit.

A failed dataset still leaves other datasets serving traffic. To ignore failed datasets
in server-wide readiness while keeping their own routes at `503`, pass
`--ready-ignore-failed`. To abort startup when any dataset fails instead, pass
`--require-all-datasets`.

During startup, [readiness](../API.md#startup) reports scanned write-ahead log bytes per
dataset. Datasets with an unavailable full-text, vector or spatial index report `degraded`
and continue serving RDF; check `degradedIndexes` as server admin before routing index
queries.

To shut down, drain traffic, send SIGTERM or SIGINT and wait for exit. After
`--shutdown-grace` seconds, in-flight requests cancel, though committing writes may still
finish. Inspect commit history before retrying interrupted writes. See
[startup](../API.md#startup) and [shutdown](../API.md#shutdown).

### Settings and notifications

`serve --settings FILE` sets defaults for every dataset and can lock them against dataset
edits. Dataset [settings](../API.md#settings) update at `/$/settings/{ds}/{kind}` with
`If-Match`, and the [settings history](../API.md#settings-history) lists who changed which
field. Declared prefixes supply completion across CLI, language server and web UI,
and data loads cannot overwrite them ([declared prefixes](../USAGE.md#declared-prefixes)).

Global model providers and budgets are managed through the CLI or Server Models UI.

```sh
sparkles settings --global show
```

Runtime secrets seal under a key from `--secrets-key`, a systemd credential or the data
directory. Keep an independent copy of that key:

- Startup fails when sealed secrets exist without the key.
- Dataset backups omit both sealed secrets and the key.
- Whole-server backups include sealed secrets without the key.

Sealing does not cover RDF or log files, which rely on disk encryption.

[Notifications](../USAGE.md#sending-notifications) report backup and GC failures, overdue
policies, stale reviews and exhausted token budgets through webhook, ntfy and email
[retry queues](../API.md#notifications). [Watches](../API.md#watches) email digests of
entity or subtree changes to verified addresses.

A backup policy without a success counts as overdue from when it was enabled. The dataset
setting `backup.refresh.notifyAfterFailures` also reports a [backup repository](#backups)
that the server repeatedly fails to read, which is off by default.

### Memory and resource limits

Dry-run `serve` to print computed [limits](../USAGE.md#deployment-limits). On a live
server, `/$/server/memory` reports startup estimates and headroom, while Prometheus tracks
query pool use. [Memory profiles](../USAGE.md#memory-and-caches) set cache and budget
defaults without capping total RSS. See [sizing and scale](../deploy/sizing.md) for
measured profiles.

```mermaid
flowchart TD
    ram["Available RAM or cgroup cap"] --> caches["Block, result, history, and derived caches"]
    ram --> pool["Shared query and update pool"]
    pool --> overflow{"Exceeds query budget?"}
    overflow -->|"yes"| spill["Encrypted or plain disk spill (or 507)"]
    overflow -->|"no"| exec["In-memory execution"]
```

Memory profiles divide available memory between caches and the shared query pool, with
queries spilling to disk or returning `507` once they exceed their budget.

| Symptom | Check |
|---|---|
| `503` with `Retry-After` after wait | [Query pool](../API.md#query-memory-pool) full; inspect size and admission wait. |
| `503 write-backpressure` | Write feed full or overlapping update; wait for `Retry-After`, then resend. |
| `507` on a query | Body names exhausted [budget](../API.md#budgets): rows, response bytes, memory or spill. |
| `507` on a write | Free disk space and [storage quota](../API.md#storage-quotas) via `sparkles quota`. |

Spill mode encrypts temporary files with in-memory keys or disables spill entirely
([memory and caches](../USAGE.md#memory-and-caches)). Spill files, staged uploads, local
backups, restores and storage writes share per-filesystem disk reservations, keeping room
for active writes and the highest free-space reserve. Other processes still consume disk
outside those reservations.

Uploads, tabular conversions and N-Quads backups reserve 64 MiB at a time (or more for
larger writes). Bulk loads reserve compressed batches and blank-node spills upfront,
including temporary storage for in-memory datasets, subtracting output already on disk
when space is tight.

Embedded datasets and catalogs share `QueryPool::with_retained_capacity` via
`DatasetOptions::pool`, separating retained caches and generations from query work
(explicit `MemoryOptions::pool_bytes` assigns a separate catalog work pool).
`ServiceCache::get` returns a shared handle that retains its reservation through eviction
until the last reader drops.

### Observability

Every response carries `X-Request-Id` matching the access log. Administrative actions log
under `sparkles::audit`. Clients never read the cause of an [internal
error](../API.md#internal-errors), so an operator finds it by the `requestId` or task id
in the log events of `sparkles::error`.

- `/$/metrics` serves Prometheus metrics; `--metrics-addr` isolates the listener and
  `--metrics-fuseki-names` adds Fuseki metric names.
- The `otel` feature exports [OpenTelemetry](../ENVIRONMENT.md#logging-and-opentelemetry)
  traces, metrics and logs, propagating trace context to outbound `SERVICE` and `LOAD`.

### Backups

Local or S3 repositories store deduplicated, commit-pinned backups pairing a manifest with
referenced blobs; manifests alone cannot restore.
[Repository encryption](../USAGE.md#encrypted-repositories) is optional and requires an
independent recovery key; keep a separate copy and test it. A
[recovery identity](../USAGE.md#recovery-identities-and-key-policies) keeps the private half
of that key offline and supports post-quantum key wrapping. A
[write-only repository](../USAGE.md#write-only-repositories) keeps the backing-up host from
reading the backups it creates.

Before running garbage collection, upgrade all writers and collectors together
and let earlier requests finish. Existing backups need no conversion. Keep
both `gc/retired/` and `gc/publishing/` with the repository. Exclude both
prefixes from lifecycle expiration. Configure proxies and custom stores
to forward each public manifest PUT at most once. A gateway retry can
recreate a pruned backup after its blobs have been collected.

Each marker reserves a blob address permanently so a delayed delete cannot
remove a new backup of the same content. Restoring a backup that reuses
retired content requires a reader that supports `blob-generation/1`.

A pending publication keeps a copy of the encoded manifest under
`gc/publishing/`. A crash or storage timeout can leave a claim there after
the lease ends. It protects the blobs and any encryption epoch needed by
a delayed write. Verification can still count those blobs as orphans.
Sparkles never expires an unresolved claim. Removing it while the request
can still complete risks losing the backup.

| Task | Command or route |
|---|---|
| Live single-dataset backup | UI **Backups**, or `POST /$/backups/{ds}` returning `202` ([task](../API.md#backup-routes)). |
| Multi-dataset or server run | `POST /$/repositories/{repo}/backups` or `POST /$/server/backups` ([runs](../API.md#backup-runs)). |
| Offline or CLI backup | [`sparkles backup create`](../USAGE.md#backup-repositories); add `--server URL` for live servers. |
| Copy verified backups | `sparkles repo copy` or `POST /$/repositories/{repo}/copy`. |
| Scheduled capture and retention | Configure a [lifecycle policy](../API.md#lifecycle-policies). |
| Fuseki-style N-Quads dump | `POST /$/backups/{ds}` with an empty body. |

Repositories can enforce FastCDC vocabulary chunking, S3 storage classes and Object Lock.
With Object Lock, keep the [protected version inventory](../USAGE.md#recover-protected-s3-versions)
outside the repository for shadowed-key recovery ([API](../API.md#protected-s3-versions)).

### Test a restore

Run this offline drill in an empty directory with the `backup` feature and `jq` installed.
Never run offline backup creation on a directory held by a live server.

1. Load one title and confirm `ASK` prints `yes`:
   ```sh
   printf '%s\n' '<https://example.org/book> <https://example.org/title> "First edition" .' > books.nt
   sparkles load --create --loc books books.nt
   query='ASK { <https://example.org/book> <https://example.org/title> "First edition" }'
   sparkles query --loc books "$query"
   ```
2. Capture a backup, save its commit ref and verify restoration:
   ```sh
   repo="file://$(pwd -P)/backups"
   sparkles backup create --loc books --repo "$repo" --name first --json > first.json
   ref=$(jq -er '.commit.ref' first.json)
   sparkles backup verify --repo "$repo" first --level restore
   ```
3. Delete the title so the query prints `no`:
   ```sh
   sparkles update --loc books 'DELETE DATA { <https://example.org/book> <https://example.org/title> "First edition" }'
   sparkles query --loc books "$query"
   ```
4. Restore into a fresh directory, check integrity and history, and confirm `yes` at `$ref`:
   ```sh
   sparkles backup restore --repo "$repo" first --to restored --identity new --check full
   sparkles check --loc restored
   sparkles log --loc restored
   sparkles query --loc restored --at "$ref" "$query"
   ```

In production recoveries, run application queries and required historical reads before
switching traffic. Account for writes made after the capture when choosing a rollback
point, and leave the original dataset in place if any check fails
([backups](../USAGE.md#backup-repositories), [integrity](../USAGE.md#checking-a-database)).
The [catalog recovery check](../benchmarks/recovery/README.md#catalog-recovery) covers
stopped catalogs with pinned history, changed grants, search indexes and paused jobs.

### Recovery limits

A dataset backup covers one branch (default `main`). Whole-server backups
[omit other branches](../specs/F09-branches-and-merges.md#branch-aware-backups) even with
history enabled; capture each branch with `backup create --branch NAME` and verify with
`--level restore` before deleting its source. Restoring a non-`main` branch creates a
dataset without the job settings, queue or deliveries of the main branch.

Backups keep the current generation and omit older generations, snapshots and retention
policies unless `--include-history` (`includeHistory`) is set for a persistent `main`
branch. Restores verify each generation and resume retention on first open.

Offline server-wide restores require an absent or empty data directory:

```sh
sparkles backup restore-server --repo "$repo" server-backup --data /var/lib/sparkles
```

Policies, repository registrations, notifications, watches, connections, `models.json` and
embedding settings land under `restore-paused/` until moved back. In-memory datasets
restore as persistent stores starting at the captured head; full-text indexes rebuild on
open and incremental views resume separately.

Repository backups omit `secrets.key`, operator files (`auth.toml`, backup config and
settings), external credentials, repository keys and source data; back those up elsewhere
([backup contents](../API.md#backup-repositories)).

### Replication

Asynchronous replicas follow one dataset's `main` branch, keep primary commit numbers and
reject local writes with `403`. Readers send `minCommit=N` to wait for a write or
`at=commit:N` for an exact state.

```mermaid
sequenceDiagram
    participant P as Primary
    participant R as Replica
    participant C as Reader
    R->>P: Bootstrap from verified capture
    P-->>R: Generation, history, identity
    loop Follow
        R->>P: Long-poll commits
        P-->>R: Commits (original numbers)
        R->>R: Apply or adopt generation
    end
    C->>R: Read (minCommit=N)
    alt Has N
        R-->>C: Answer
    else Timeout
        R-->>C: 503 commit-not-visible
    end
    Note over P,R: Promotion mints new UUID and lineage
```

Replicas bootstrap from verified captures or backups and require either a whole-dataset
`replication` [grant](../server/README.md#replication-grants) or an mTLS peer entry. Both
sides use the same [TLS profile](../USAGE.md#tls-profiles) options, TLS 1.3 by default, and
[CRLs and key size limits](../USAGE.md#client-certificates) apply to peer certificates.
[Replication status](../API.md#replication) reports lag and last contact, and
`/$/health/replica` succeeds when any replica is ready. **Admin > Replication** exposes
pause, resume, reseed, promote and demote; retargeting a primary uses
[`sparkles replication follow`](../USAGE.md#replication) or
[`POST /$/replication/{ds}/follow`](../API.md#replication).

Failover is manual; promoting a lagging replica can drop recent writes:

1. Stop writes on the primary.
2. Compare primary and replica heads.
3. [Promote the replica](../USAGE.md#replication).

Promotion mints a new ID and records the prior one in `forkedFrom`. Clients sending the
original `Sparkles-Dataset-Id` with `minCommit` detect commits absent from the fork.

### Upgrades and on-disk formats

```mermaid
flowchart TD
    check["Test restore on current build"] --> compat["migrate --check (new build)"]
    compat -->|"supported"| migrate["sparkles migrate --keep-old"]
    compat -->|"unsupported"| reload["Dump (compatible build) and reload"]
    migrate --> verify{"Checks and readiness pass?"}
    verify -->|"yes"| serve["Resume writes"]
    verify -->|"no"| rollback["Preserve previous copy and roll back"]
```

Upgrades verify a restore on the current build, test compatibility with the new build,
migrate with a preserved copy, and fall back to dumping or rolling back on the compatible
build when needed.

1. Inspect `formats` in `GET /$/server` and [test a restore](#test-a-restore) on the current build, keeping the build and its data together.
2. Stop all database processes and check migration compatibility on the new build. Unsupported formats require dumping with the compatible build and reloading into a fresh database.

   ```sh
   sparkles migrate --loc db --check
   ```

3. Migrate while preserving the previous directory copy, keeping writes paused until integrity, readiness and application checks pass.

   ```sh
   sparkles migrate --loc db --keep-old
   ```

4. If verification fails, preserve both copies and roll back using the compatible build with a verified pre-upgrade copy. Resolve interrupted migrations via [migration recovery](../USAGE.md#upgrading-databases) before restoring or moving directories.

### Interrupted dataset deletes

Restart the server after an interrupted delete or in-place restore so startup
[reconciles the catalog](../API.md#startup) from `delete.json` and `config.json`. Keep any
unclear `databases/.kept-*` or `.replaced-*` copy and stop all processes before manual
recovery.

### API compatibility

The [compatibility policy](../DEVELOPMENT.md#api-compatibility) covers HTTP routes, CLI
and libraries. Pin a build when scripts depend on exact JSON or exit codes.

## Configuration and usage

See [server flags](../USAGE.md#serve-options),
[runtime variables](../ENVIRONMENT.md#server-cli-and-http-runtime),
[backup commands](../USAGE.md#backup-repositories) and
[replication commands](../USAGE.md#replication).
