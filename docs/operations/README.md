---
description: Packaging, layered configuration, notifications, memory pools and quotas, observability, encrypted backups, integrity checks and format migrations.
---

# Deployment and operations

Sparkles runs as one server process that owns its data directory. Check [readiness](#startup-and-shutdown)
before routing traffic to it, and [test a restore](#test-a-restore) before relying on a backup or
upgrading. The on-disk format can change without a migration path, so keep the source data, the steps
that regenerate it and a build that can read the current files. For step-by-step setup and
operations workflows, start from the [Deploy guides](../deploy/README.md).

| Task | Section |
|---|---|
| Choose how to run the server | [Deployment](#deployment) |
| Decide when it can take traffic | [Startup and shutdown](#startup-and-shutdown) |
| Find out why a request returned `503` or `507` | [Memory and resource limits](#memory-and-resource-limits) |
| Capture and restore data | [Backups](#backups), [Test a restore](#test-a-restore) and [Recovery limits](#recovery-limits) |
| Follow a primary or fail over to a replica | [Replication](#replication) |
| Move to a new build | [Upgrades and on-disk formats](#upgrades-and-on-disk-formats) |

```mermaid
flowchart TD
    primary["Primary server"]
    primary -->|"incremental backups"| backups["Backup repository on disk or S3 (optional encryption)"]
    primary -->|"commit stream, by grant or mutual TLS"| replicas["Read replicas"]
    primary -->|"metrics, traces, logs"| obs["Prometheus and OpenTelemetry"]
    primary -->|"webhooks, ntfy, email"| notify["Notifications"]
```

## Operations

### Deployment

- [NixOS](../USAGE.md#deploying-on-nixos) configures `services.sparkles` under systemd, and [Home Manager](../USAGE.md#home-manager) configures `programs.sparkles` for the CLI and agent hooks.
- [Server distributions](../DEVELOPMENT.md#server-artifact-candidates) include the CLI, embedded UI, man pages, completions, OpenAPI and license notices. Signed release files carry a separate Sigstore bundle.
- [Docker and Compose](../USAGE.md#docker) ship an unprivileged server and UI image, with Compose binding loopback by default.
- [Kubernetes Helm](../USAGE.md#kubernetes-helm) deploys a single-replica StatefulSet once the image and authentication configuration are supplied.
- [Source builds](../DEVELOPMENT.md#building-from-source) compile the single binary with the required Cargo features.

### Startup and shutdown

`/$/ping` answers as soon as the process listens, so use it for liveness. `/$/ready` answers `200`
once the server is ready for traffic, so use it for routing. On a server with authentication,
asking about one dataset needs access to it.

```sh
curl -sS 'http://127.0.0.1:3030/$/ping'
curl -sS -i 'http://127.0.0.1:3030/$/ready/books'
```

- **HTTP `200`:** the server is ready, and `books` is open or idle. An idle dataset opens on its first request.
- **HTTP `503`:** the server or `books` is not ready. The body reports the server `status` and the dataset `state`.
- **HTTP `404`:** the dataset is unknown, or the caller has no grant on it.

A `503` can have a cause outside `books`. The server is not ready while startup is incomplete, during
shutdown, or when any dataset failed to open. `books` itself is not ready while it is opening, after it
failed to open, or while it is a replica that is paused, has not reached its primary or exceeds its lag limit.
`/$/ready` without a name checks every dataset and replica.

A dataset that fails to open does not stop the others from serving requests. It only makes the
server report that it is not ready. `--ready-ignore-failed` removes that effect, although the failed
dataset still answers `503` on its own readiness route. `--require-all-datasets` stops startup instead
when any dataset fails.

To shut down, drain traffic, send SIGTERM or SIGINT and wait for the process to exit. After
`--shutdown-grace` seconds the server cancels requests still in flight, although a write that is
already committing may finish. Check the commit history before retrying an interrupted write. The API
guide has the full [startup](../API.md#startup) and [shutdown](../API.md#shutdown) rules.

During startup, [readiness](../API.md#startup) reports how many bytes of the
write-ahead log each dataset has scanned. A dataset with an unavailable full-text,
vector or spatial index reports `degraded` and continues serving RDF. Check
`degradedIndexes` with server administrator access for the reason before routing
requests that depend on those indexes.

### Settings and notifications

`serve --settings FILE` sets defaults for every dataset and can lock them against dataset edits.
Read a dataset's [settings](../API.md#settings) at `/$/settings/{ds}/{kind}` and change them with
`If-Match`. A data load cannot overwrite [declared prefixes](../USAGE.md#declared-prefixes).

Global model providers and budgets are managed through the CLI or Server Models UI.

```sh
sparkles settings --global show
```

Secrets entered at runtime are sealed with a key from `--secrets-key`, a systemd credential or the
data directory. Keep an independent copy of that key, for these reasons:

- The server does not start when sealed secrets exist and the key is missing.
- A dataset backup contains neither the sealed secrets nor the key.
- A whole-server backup contains the sealed secrets but not the key.

Sealing does not cover RDF or log files, which rely on the host's disk encryption.

[Notifications](../USAGE.md#sending-notifications) report backup and garbage collection failures, stale
reviews and exhausted token budgets. Webhook, ntfy and email channels each have
[their own retry queue](../API.md#notifications). [Watches](../API.md#watches) send email digests of changes
to an entity or subtree to verified addresses.

### Memory and resource limits

Run a dry run with `serve` to print the [limits](../USAGE.md#deployment-limits) a configuration
produces. On a running server, `/$/server/memory` reports the startup estimate and current
headroom, while Prometheus tracks query pool usage.
[Memory profiles](../USAGE.md#memory-and-caches) set the defaults for each cache and budget. They do not
cap the total resident memory of the process. See [sizing and scale](../deploy/sizing.md) for
published benchmark profiles.

| Symptom | Check |
|---|---|
| `503` with `Retry-After` after a wait | The [query pool](../API.md#query-memory-pool) is full. Check its size and `--query-admission-wait`. |
| `503 write-backpressure` | The write feed is full, or an update overlaps one in progress. Wait for `Retry-After`, then resend the same observation. |
| `507` on a query | The body names the exhausted [budget](../API.md#budgets), such as rows, response bytes, memory or spill. |
| `507` on a write | Check free disk space and the [storage quota](../API.md#storage-quotas) with `sparkles quota`. |

A query that outgrows its memory budget can write temporary files. Spill mode encrypts
temporary spill files on disk with keys kept only in memory, or disables disk spill
completely to keep query data off disk. Location and size limits are set through the
[memory and caches](../USAGE.md#memory-and-caches) server flags.

Spill files, staged uploads, local backups, restores and storage writes in one process share
disk reservations per filesystem. A new reservation must leave room for the writes already
running and for the highest free-space reserve in use. Other processes can still take the
space, and dataset quotas and per-query spill limits apply separately.

Uploads, tabular conversions and N-Quads backups reserve 64 MiB at a time, or more for a larger
single write. A bulk load reserves space for its compressed batches and blank-node spills before
writing them, including on temporary storage for in-memory datasets. When space is tight, the
check subtracts output already on disk from the estimated peak.

Embedded datasets and catalogs can share a `QueryPool::with_retained_capacity` through
`DatasetOptions::pool`. The retained allowance covers cache entries and index generations
separately from query work, while an explicit `MemoryOptions::pool_bytes` selects a
separate work pool for the catalog. In Rust, `ServiceCache::get` returns a shared handle
that dereferences to rows; a full cache hit keeps its reservation through eviction until
the last reader releases it.

### Observability

Every response carries an `X-Request-Id` that also appears in the access log. Administrative actions
are logged under `sparkles::audit`.

- `/$/metrics` serves Prometheus metrics. `--metrics-addr` adds a separate listener, and
  `--metrics-fuseki-names` adds Fuseki's metric names for existing dashboards.
- The `otel` feature exports [OpenTelemetry](../ENVIRONMENT.md#logging-and-opentelemetry) traces, metrics and
  logs, and passes the trace context to outbound `SERVICE` and `LOAD` requests.

### Backups

A backup repository on local disk or S3 holds deduplicated backups, each pinned to a commit. A backup
consists of a manifest and the blobs it names, and the manifest alone cannot restore it.
[Repository encryption](../USAGE.md#encrypted-repositories) is optional. When it is on, keep an
independent recovery key and test it.

| Task | Command or route |
|---|---|
| Back up one dataset on a running server | Use **Backups** in the UI, or `POST /$/backups/{ds}` with repository JSON. The route returns `202` and a [task](../API.md#backup-routes). |
| Back up several datasets or the whole server | `POST /$/repositories/{repo}/backups` and `POST /$/server/backups` publish one atomic [run](../API.md#backup-runs). |
| Back up a stopped database | Use [`sparkles backup create`](../USAGE.md#backup-repositories). `--server URL` sends the same command to a running server. |
| Copy verified backups to another repository | Use `sparkles repo copy` or `POST /$/repositories/{repo}/copy`. |
| Schedule captures and retention | Set a [lifecycle policy](../API.md#lifecycle-policies). |
| Write a Fuseki-style dump | Send `POST /$/backups/{ds}` with an empty body to get N-Quads. |

A repository registration can require FastCDC chunking for vocabularies, an S3 storage class or an
Object Lock policy. With Object Lock, [save the protected version inventory](../USAGE.md#recover-protected-s3-versions)
outside the repository. The CLI and [admin API](../API.md#protected-s3-versions) use it to find
shadowed keys and recover the recorded versions.

### Test a restore

This exercise backs up a one-title dataset, changes it and restores the original title. Run it offline
in an empty directory with a build that has the `backup` feature, and with `jq` installed. Never run
`backup create --loc` on a directory that a server has open.

1. Load the title and check that the query prints `yes`:
   ```sh
   printf '%s\n' '<https://example.org/book> <https://example.org/title> "First edition" .' > books.nt
   sparkles load --create --loc books books.nt
   query='ASK { <https://example.org/book> <https://example.org/title> "First edition" }'
   sparkles query --loc books "$query"
   ```
2. Capture a backup, record its commit reference and verify that it restores:
   ```sh
   repo="file://$(pwd -P)/backups"
   sparkles backup create --loc books --repo "$repo" --name first --json > first.json
   ref=$(jq -er '.commit.ref' first.json)
   sparkles backup verify --repo "$repo" first --level restore
   ```
3. Delete the title from the source, so that the query prints `no`:
   ```sh
   sparkles update --loc books 'DELETE DATA { <https://example.org/book> <https://example.org/title> "First edition" }'
   sparkles query --loc books "$query"
   ```
4. Restore into a new directory, check its integrity and history, and confirm that the query prints `yes` at `$ref`:
   ```sh
   sparkles backup restore --repo "$repo" first --to restored --identity new --check full
   sparkles check --loc restored
   sparkles log --loc restored
   sparkles query --loc restored --at "$ref" "$query"
   ```

In a real recovery, run known application queries and any required historical reads before switching
traffic. Account for writes made after the capture when choosing a rollback point. If a check fails,
leave the original dataset in place and inspect the [backup](../USAGE.md#backup-repositories) and the
[integrity report](../USAGE.md#checking-a-database).

The [multi-dataset restore check](../benchmarks/recovery/README.md#catalog-recovery) covers a stopped
catalog with pinned history, changed grants, search indexes and paused jobs.

### Recovery limits

A dataset backup covers one branch, normally `main`. A whole-server backup
[omits the other branches](../specs/F09-branches-and-merges.md#branch-aware-backups) even with history
enabled. Capture each one with `backup create --branch NAME`, and run `backup verify --level restore` on
the capture before deleting its source. Restoring it creates a new dataset without the job
settings, queued work or deliveries of `main`.

A backup holds the current generation and omits older generations, named snapshots
and the retention policy. `--include-history` (`includeHistory` in the API) adds them for a persistent
`main` branch. The restore verifies each generation, and retention resumes at the first normal open.

Server-wide offline restores require an absent or empty data directory. Run the restore
subcommand before starting the new server.

```sh
sparkles backup restore-server --repo "$repo" server-backup --data /var/lib/sparkles
```

Backup policies, repository registrations, notifications, watches, connections,
`models.json` and embedding settings are placed under `restore-paused/`, so the restored server
contacts nothing until an operator moves them back.

An in-memory dataset restores as a persistent one whose
history starts at the captured head. Full-text indexes rebuild when the dataset opens, and incremental
views resume separately.

Repository backups omit `secrets.key`, files the operator manages (`auth.toml`,
`--backup-config` and `--settings`), external credentials, repository keys and source data. Keep
copies of these elsewhere ([backup contents](../API.md#backup-repositories)).

### Replication

An asynchronous replica follows one dataset's `main` branch and can lag behind the primary. It keeps the
primary's commit numbers and refuses local writes with `403`. A reader that needs a recent write sends
`minCommit=N` to wait for it, and `at=commit:N` reads an exact state.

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

A replica starts from a verified capture or backup. It needs whole-dataset read access on the
`replication` endpoint through a [replication grant](../server/README.md#replication-grants), or a verified
mutual TLS peer in the configured roster. [Replication status](../API.md#replication) reports lag and
the last contact. `/$/health/replica` succeeds when any replica is ready. The web console shows the same
status under **Admin > Replication**, where a server admin can pause, resume, reseed, promote or demote
the dataset. The page does not point a replica at another primary, which takes
[`sparkles replication follow`](../USAGE.md#replication) or
[`POST /$/replication/{ds}/follow`](../API.md#replication).

Failover is manual, and promoting a lagging replica can lose recent writes.

1. Stop writes on the primary.
2. Compare the heads of the primary and the replica.
3. [Promote the replica](../USAGE.md#replication).

The promoted dataset gets a new ID and records the old one in `forkedFrom`. Clients that send the
original `Sparkles-Dataset-Id` with `minCommit` can detect commits that the fork does not have.

### Upgrades and on-disk formats

1. Inspect `formats` in `GET /$/server` and [test a restore](#test-a-restore) with the current build, keeping the build and its data together.
2. Stop all database processes and check migration compatibility on the new build. Unsupported formats require dumping with the compatible build and reloading into a fresh database.

   ```sh
   sparkles migrate --loc db --check
   ```

3. Run the migration while preserving the previous directory copy, and keep writes paused until integrity, readiness, and application checks pass.

   ```sh
   sparkles migrate --loc db --keep-old
   ```

4. If verification fails, preserve both copies and roll back using the compatible build with a verified pre-upgrade copy. If a migration was interrupted, resolve it using [migration recovery](../USAGE.md#upgrading-databases) before attempting a restore or changing directories.

### Interrupted dataset deletes

Restart the server after an interrupted delete or in-place restore. Startup [reconciles the catalog](../API.md#startup)
from `delete.json` and `config.json`. Keep any `databases/.kept-*` or `.replaced-*` copy whose
state is unclear, and stop every process that uses the database before recovering it by hand.

### API compatibility

The [compatibility policy](../DEVELOPMENT.md#api-compatibility) covers HTTP routes, the CLI and the libraries. Pin a build for scripts that depend on exact JSON or exit codes.

## Configuration and usage

See [server flags](../USAGE.md#serve-options), [runtime variables](../ENVIRONMENT.md#server-cli-and-http-runtime), [backup commands](../USAGE.md#backup-repositories), and [replication commands](../USAGE.md#replication).
