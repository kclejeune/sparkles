---
description: Packaging, layered configuration, notifications, memory pools and quotas, observability, encrypted backups, integrity checks and format migrations.
---

# Deployment and operations

Before routing traffic, [check readiness](#startup-and-shutdown) for the
dataset the application queries. Before upgrading, [restore a backup](#test-a-restore)
and repeat a known query at the captured commit. A [read replica](#replication) helps serve traffic
but follows unwanted changes too.

Sparkles is experimental. Retain the source data, the steps to regenerate it and
a compatible build. A future build may require a fresh import.

```mermaid
flowchart TD
    primary["Primary Server (Single Binary)"]
    primary -->|"incremental chunks"| backups["Snapshot Backup Repo (Local or S3 + Encryption)"]
    primary -->|"commit stream + mTLS"| replicas["Replication Followers (Read Replicas)"]
    primary -->|"metrics, traces, logs"| obs["Prometheus and OpenTelemetry Observability"]
    primary -->|"webhooks, ntfy, email"| notify["Outbound Notifications"]
```

## Operations

### Deployment

| Target | What runs |
|---|---|
| [NixOS](../USAGE.md#deploying-on-nixos) and [Home Manager](../USAGE.md#home-manager) | `services.sparkles` runs a systemd service. `programs.sparkles` installs the CLI and agent hooks. |
| [Docker and Compose](../USAGE.md#docker) | Build the unprivileged server and UI image locally. Compose publishes the port on loopback by default. |
| [Kubernetes](../USAGE.md#kubernetes-helm) | Supply the image and configure authentication before installing the single-replica StatefulSet. |
| [Server binary](../DEVELOPMENT.md#building-from-source) | Build from source. The GNU x86_64 [artifact candidates](../DEVELOPMENT.md#server-artifact-candidates) are unpublished. |

### Startup and shutdown

For a local server with a dataset named `books` and authentication disabled,
run these checks from a second terminal. An authenticated server requires a
caller with access to the dataset.

```sh
curl -sS 'http://127.0.0.1:3030/$/ping'
curl -sS -i 'http://127.0.0.1:3030/$/ready/books'
```

1. Use `/$/ping` for process liveness. The listener can answer while datasets
   are opening.
2. Wait for HTTP `200` and `"ready": true` on `/$/ready/books`. A `503` can
   mean startup is in progress. Inspect the dataset entry for `opening` or
   `failed`. For `404`, check both the name and the caller's grants.
3. Check `/$/ready` for the whole service. By default a failed dataset makes
   the server unready. `--ready-ignore-failed` permits a degraded server to
   receive traffic. `--require-all-datasets` stops it instead.
4. Before offline work, stop routing new requests, send SIGTERM or SIGINT and
   wait for the process to exit. Readiness returns `503` during shutdown.
   After `--shutdown-grace`, the server cancels outstanding requests. A write
   already committing can finish. Check its history before retrying.

See [startup errors](../API.md#startup) and [shutdown behaviour](../API.md#shutdown)
for recovery states and timing.

### Settings and notifications

Set shared defaults and locks in `serve --settings FILE`. On reload, locked
values take precedence over dataset overrides. Read the effective
[settings](../API.md#settings) at `/$/settings/{ds}/{kind}` and send the
current ETag with `If-Match` when updating them. Loaded data cannot overwrite
[declared prefixes](../USAGE.md#declared-prefixes).

Manage [model providers and budgets](../API.md#server-settings) with
`sparkles settings --global`. The default build seals runtime secrets with
`--secrets-key`, a systemd credential or a key in the data directory. Keep
a recovery copy of the key separate from the sealed values. A missing or
incorrect key prevents startup when sealed values exist. Dataset backups
include neither the secrets nor their key. Sealing secrets leaves live RDF
files and the write-ahead log unencrypted. Use host storage encryption for
those files.

[Configure notifications](../USAGE.md#sending-notifications) for backup or
garbage collection failures, stale reviews and exhausted token budgets.
Check [delivery history](../API.md#notifications) for each webhook, ntfy or
email channel separately. Each has its own retry queue.

![The Notifications section of the Server page showing ntfy and webhook channels, event routes, active conditions and recent deliveries](../images/notifications-settings.png)

Entity and subtree watches monitor ontology edits and batch verified email digests through `watchers` channels alongside the in-app Watches feed ([API.md](../API.md#watches)).

![The Watches page with a subtree watch on Professor expanded to list the commits that modified watched terms](../images/watches.png)

### Memory and resource limits

Start with the resolved limits in the startup log. Read `GET /$/server/memory`
and the `sparkles_query_pool_*` metrics while running the application workload.
The [memory profile](../USAGE.md#memory-and-caches) sets cache and query
defaults. Explicit flags override them. These budgets cover specific consumers
and do not cap the process's resident memory.

| Symptom | What to check |
|---|---|
| Requests queue, then return `503` with `Retry-After` | Check [query pool](../API.md#query-memory-pool) saturation and `--query-admission-wait` before raising concurrency. |
| A query returns `507` | Read the named [budget](../API.md#budgets). Check intermediate rows, bytes, memory and spill space separately. |
| A write returns `507` | Check free disk space and the dataset's [storage quota](../API.md#storage-quotas) with `sparkles quota`. |

### Observability

Use `X-Request-Id` to find a request in the access log. Administrative actions
record the caller, operation and failure code under `sparkles::audit`.
`/$/metrics` exports Prometheus series. Use `--metrics-fuseki-names` for
Fuseki dashboards or `--metrics-addr` for another listener.

With the `otel` feature, [configure OpenTelemetry](../ENVIRONMENT.md#logging-and-opentelemetry)
to export traces, metrics and optional logs. Trace context propagates to
outbound `SERVICE` and `LOAD` calls.

### Backups

A repository holds backups of individual datasets on a filesystem or in
S3-compatible storage. Each backup names a commit. Later captures reuse
unchanged chunks, so keep the repository intact. A manifest alone cannot
restore the data. [Repository encryption](../USAGE.md#encrypted-repositories)
is optional. Keep an independent recovery key or passphrase and test it.

For a running server, use the **Backups** page or send JSON naming the
repository to [`POST /$/backups/{ds}`](../API.md#backup-routes). An empty
request creates a Fuseki N-Quads dump instead. A `202` means the task has
started or queued. Wait for completion and record the backup name and commit.
Use [lifecycle policies](../API.md#lifecycle-policies) to schedule captures
and retention.

### Test a restore

This offline exercise needs the default `backup` feature, `jq` and an empty
working directory. It creates a disposable database, an unencrypted local
repository and a separate restore directory. Run the blocks in order in one
shell and stop on any error. Never open a server's active directory with
`backup create --loc`.

1. Load one title and confirm the query prints `yes`.

   ```sh
   printf '%s\n' '<https://example.org/book> <https://example.org/title> "First edition" .' > books.nt
   sparkles load --loc books books.nt
   query='ASK { <https://example.org/book> <https://example.org/title> "First edition" }'
   sparkles query --loc books "$query"
   ```

2. Capture the database and save the exact commit reference. Verification at
   level `restore` reconstructs the files in a temporary directory, checks
   integrity and compares the head and quad count with the manifest.

   ```sh
   repo="file://$(pwd -P)/backups"
   sparkles backup create --loc books --repo "$repo" --name first --json > first.json
   ref=$(jq -er '.commit.ref' first.json)
   printf 'Captured %s\n' "$ref"
   sparkles backup verify --repo "$repo" first --level restore
   ```

3. Change only the disposable source. Its current answer should now be `no`.

   ```sh
   sparkles update --loc books 'DELETE DATA { <https://example.org/book> <https://example.org/title> "First edition" }'
   sparkles query --loc books "$query"
   ```

4. Restore with a fresh identity into an unused directory. Check for a clean
   report, a head matching the saved commit number and `yes` at that commit.

   ```sh
   sparkles backup restore --repo "$repo" first --to restored --identity new --check full
   sparkles check --loc restored
   sparkles log --loc restored
   sparkles query --loc restored --at "$ref" "$query"
   ```

For a real recovery, repeat a known application query and any required
historical reads before switching traffic. If any check fails, leave the
original in place and investigate the [backup](../USAGE.md#backup-repositories)
and [integrity report](../USAGE.md#checking-a-database). Account for writes
after capture before choosing a rollback point.

### Recovery limits

- A capture covers one branch, normally `main`. A persistent backup includes
  the current generation. It omits older generations, named snapshots and the
  history retention policy. A commit listed in the catalog may no longer be readable.
- An in-memory capture restores as a persistent dataset whose history starts
  at the saved head. The full-text index rebuilds on open. Resume restored
  incremental views separately.
- Keep server configuration, credentials, repository keys and source data
  separately. Check [backup contents](../API.md#backup-repositories) before
  depending on any additional files.

### Replication

An asynchronous replica follows `main` for one dataset and rejects local
writes with `403`. It preserves commit numbers but can lag behind the primary.
A read with `minCommit=N` waits for at least that commit. For the exact state,
request `at=commit:N` while it remains readable.

```mermaid
sequenceDiagram
    participant P as Primary
    participant R as Replica
    participant C as Reader
    R->>P: Bootstrap from a digest-checked capture
    P-->>R: Generation, history, and identity
    loop Continuous follow
        R->>P: Long-poll commits after its head
        P-->>R: Commits with original numbers
        R->>R: Apply, or adopt a new generation
    end
    C->>R: Read with minCommit=N
    alt Replica has commit N
        R-->>C: Answer at or after N
    else Wait times out
        R-->>C: 503 commit-not-visible
    end
    Note over P,R: Promotion mints a new UUID and lineage
```

A replica starts from a verified capture or a backup. Replication data
requires whole-dataset read access on the `replication` endpoint or a
verified mutual TLS peer in the configured roster. Check the dataset's
[replication status](../API.md#replication) for lag and contact age.
`/$/health/replica` succeeds if **any** replica is ready.

Promotion is manual. Stop writes to the old primary and compare heads before
[promoting a replica](../USAGE.md#replication). A lagging replica can lose
recent writes on promotion. The new primary gets a fresh dataset ID and
records the fork point in `forkedFrom`. Send the original `Sparkles-Dataset-Id`
with `minCommit` to detect a commit beyond that fork.

### Upgrades and on-disk formats

1. Inspect `formats` in `GET /$/server` and [test a restore](#test-a-restore)
   with the existing build. Keep the build and its data together.
2. Stop all processes using the database. Run `sparkles migrate --loc db --check`
   with the proposed build. For an unsupported format, dump with the compatible
   build and load into a fresh database.
3. For a supported migration, `sparkles migrate --loc db --keep-old` checks
   an upgraded copy before swapping it into place. Keep writes paused until
   the integrity, readiness and application checks pass.
4. If verification fails, keep both copies. Use the compatible build with
   a verified pre-upgrade copy for rollback. If migration was interrupted,
   follow [migration recovery](../USAGE.md#upgrading-databases) before
   attempting a restore or directory change.

### Interrupted dataset deletes

After an interrupted delete or in-place restore, restart the server to
[reconcile the catalog](../API.md#startup). It checks `delete.json` and
`config.json` against the dataset ID and swap revision under the dataset lock.
Ambiguous copies in `databases/.kept-*` or `.replaced-*` produce warnings with
`path` and `retained_bytes`. Preserve these copies and stop all processes
using the dataset before manual recovery.

### API compatibility

The [compatibility policy](../DEVELOPMENT.md#api-compatibility) covers HTTP
routes, CLI commands and public libraries. Development checks compare OpenAPI
descriptions and the CLI command tree against a baseline. Keep a compatible
build for scripts that depend on specific JSON fields or exit codes.

## Configuration and usage

- [Server flags](../USAGE.md#serve-options) and [runtime variables](../ENVIRONMENT.md#server-cli-and-http-runtime) control the process.
- [Repository commands](../USAGE.md#backup-repositories) cover verification, restore and retention.
- [Replication commands](../USAGE.md#replication) cover status, promotion and reseeding.

## Known gaps

- Replication covers one dataset's `main` branch. Branch families, encrypted
  captures, continuous archiving, synchronous quorum and automatic failover
  remain outside its [current scope](#replication).
- See [backup and encryption limits](../server/README.md#server-access-control-and-operations)
  before selecting a key management system. See [package availability](../integrations/README.md#bindings-and-packaging)
  before planning an installation.
- [Items 60, 66 and 402](../ROADMAP.md) cover remaining compatibility checks,
  replica verification and reporting for degraded indexes and log replay.

## Roadmap

See [planned operations work](../ROADMAP.md#completion-paths-for-partially-complete-specs)
for recovery and deployment priorities and the [capability matrix](../CAPABILITIES.md#capability-status)
for current support.
