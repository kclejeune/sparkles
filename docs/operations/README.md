---
description: Packaging, layered configuration, notifications, memory pools and quotas, observability, encrypted backups, integrity checks and format migrations.
---

# Deployment and operations

Verify [readiness](#startup-and-shutdown) before routing traffic and [test a restore](#test-a-restore) before upgrading. Retain source data, regeneration steps, and a compatible build in case a future release requires a fresh import.

```mermaid
flowchart TD
    primary["Primary Server (Single Binary)"]
    primary -->|"incremental chunks"| backups["Backup Repo (Local/S3 + Encryption)"]
    primary -->|"commit stream + mTLS"| replicas["Read Replicas"]
    primary -->|"metrics, traces, logs"| obs["Prometheus & OpenTelemetry"]
    primary -->|"webhooks, ntfy, email"| notify["Notifications"]
```

## Operations

Sparkles bundles deployment targets, readiness probes, layered settings, memory pools, observability, encrypted backups, replication, and format migrations in one binary.

### Deployment

- [NixOS](../USAGE.md#deploying-on-nixos) configures `services.sparkles` under systemd, and [Home Manager](../USAGE.md#home-manager) configures `programs.sparkles` for the CLI and agent hooks.
- [Server distributions](../DEVELOPMENT.md#server-artifact-candidates) include the CLI, embedded UI, man pages, completions, OpenAPI and license notices. Signed release files carry a separate Sigstore bundle.
- [Docker and Compose](../USAGE.md#docker) ship an unprivileged server and UI image, with Compose binding loopback by default.
- [Kubernetes Helm](../USAGE.md#kubernetes-helm) deploys a single-replica StatefulSet once the image and authentication configuration are supplied.
- [Source builds](../DEVELOPMENT.md#building-from-source) compile the single binary with the required Cargo features.

### Startup and shutdown

Check liveness and readiness (authenticated servers require dataset access):

```sh
curl -sS 'http://127.0.0.1:3030/$/ping'
curl -sS -i 'http://127.0.0.1:3030/$/ready/books'
```

1. `/$/ping` checks process liveness while datasets open.
2. Wait for `200` + `"ready": true` on `/$/ready/books` (`503` = `opening`/`failed`; `404` = unknown or no grant).
3. `/$/ready` checks all datasets; failed datasets mark unready unless `--ready-ignore-failed` is set (`--require-all-datasets` aborts startup).
4. Drain traffic, send SIGTERM/SIGINT, and wait for exit. Readiness returns `503` during shutdown; after `--shutdown-grace`, in-flight requests cancel while committing writes may finish (check history before retrying; [startup](../API.md#startup), [shutdown](../API.md#shutdown)).

During startup, [readiness](../API.md#startup) reports how many bytes of the
write-ahead log each dataset has scanned. A dataset with an unavailable full-text,
vector or spatial index reports `degraded` and continues serving RDF. Check
`degradedIndexes` with server administrator access for the reason before routing
requests that depend on those indexes.

### Settings and notifications

Set defaults and locks via `serve --settings FILE` (locked values override dataset edits). Read [settings](../API.md#settings) at `/$/settings/{ds}/{kind}` and update with `If-Match`; loads cannot overwrite [declared prefixes](../USAGE.md#declared-prefixes).

Manage [model providers and budgets](../API.md#server-settings) with `sparkles settings --global`. Runtime secrets seal via `--secrets-key`, systemd credential, or data-dir key. Keep an independent copy of the sealing key because missing keys block startup, dataset backups exclude sealed secrets and keys, server runs include sealed secrets without the sealing key, and live RDF and WAL files rely on host disk encryption.

[Notifications](../USAGE.md#sending-notifications) alert on backup/GC failures, stale reviews, and token exhaustion across independent webhook, ntfy, and email retry queues ([API.md](../API.md#notifications)). Entity/subtree watches batch verified email digests through `watchers` channels ([API.md](../API.md#watches)).

### Memory and resource limits

Check the [deployment limits](../USAGE.md#deployment-limits) with `serve --dry-run`.
On `/$/server/memory`, `sizingMemoryBytes` gives the startup estimate and
`headroomBytes` gives the current allowance. After `503 write-backpressure`,
wait for the interval in `Retry-After` before retrying the same observation.

Inspect startup limits, `GET /$/server/memory`, and `sparkles_query_pool_*`. [Memory profiles](../USAGE.md#memory-and-caches) set per-consumer defaults (overridable by flags) rather than capping total RSS.

| Symptom | Check |
|---|---|
| Queued `503` + `Retry-After` | [Query pool](../API.md#query-memory-pool) saturation and `--query-admission-wait` |
| Query `507` | Named [budget](../API.md#budgets) (rows, bytes, memory, spill) |
| Write `507` | Free disk space and [storage quota](../API.md#storage-quotas) (`sparkles quota`) |

Within one process, spill, staged uploads, local backup writes, restores and
storage writers share reservations by filesystem. A new reservation must leave
room for outstanding writes and the highest active free-space reserve, including
when the new writer has no floor of its own. Uploads, tabular conversions and
N-Quads backups reserve 64 MiB at a time or enough for a larger single write.
Buffered writers flush before renewing a reservation. Restore downloads
release credit as blobs land.

Bulk loads reserve space for compressed batches and blank-node spills before
writing them, including on temporary storage for in-memory datasets. When
space is tight, the check subtracts generation output already on disk from
the estimated peak. For anonymous spill files it counts only allocated blocks.
Separate processes and unrelated filesystem users can still consume space.
Dataset quotas and per-query spill limits apply independently.

Embedded datasets and catalogs can share a `QueryPool::with_retained_capacity`
through `DatasetOptions::pool`. The retained allowance covers cache entries and
index generations separately from query work. An explicit `MemoryOptions::pool_bytes`
selects a separate work pool for the catalog. In Rust, `ServiceCache::get`
returns an `Arc<CachedRows>` that dereferences to `Rows`. A full cache hit keeps
its reservation through eviction until the last reader releases it.

Control temporary query spill files with `--spill on|encrypted|off`, `--spill-dir DIR`, `--query-spill-mb`, and `--spill-max-mb`. `--spill encrypted` encrypts spill files under in-memory keys, while `--spill off` keeps intermediate query state off disk ([memory and caches](../USAGE.md#memory-and-caches)).

### Observability

Trace requests with `X-Request-Id` in access logs and `sparkles::audit` for admin actions. `/$/metrics` exports Prometheus (`--metrics-fuseki-names`, `--metrics-addr`). The `otel` feature exports [OpenTelemetry](../ENVIRONMENT.md#logging-and-opentelemetry) traces, metrics, and logs, propagating trace context on outbound `SERVICE`/`LOAD`.

### Backups

For S3 Object Lock, [save a protected version inventory](../USAGE.md#recover-protected-s3-versions)
outside the repository. The CLI and [admin API](../API.md#protected-s3-versions)
check which keys have been shadowed and recover the recorded versions.

Repositories hold commit-pinned, deduplicated backups on local disk or S3, and manifests alone cannot restore without their blobs. [Repository encryption](../USAGE.md#encrypted-repositories) is optional, so keep and test an independent recovery key. On a running server, **Backups** and `POST /$/backups/{ds}` with repository JSON queue a `202` single-dataset backup task ([API.md](../API.md#backup-routes)), while an empty body on that path writes a Fuseki N-Quads dump. `POST /$/repositories/{repo}/backups` and `POST /$/server/backups` publish multi-dataset and whole-server state as one atomic run ([backup runs](../API.md#backup-runs)), `POST /$/repositories/{repo}/copy` and `sparkles repo copy` transfer verified backups between repositories, and `--server URL` drives the same routes remotely. Repository registrations can require FastCDC vocabulary chunking and S3 storage-class or Object Lock policies, and [lifecycle policies](../API.md#lifecycle-policies) schedule recurring captures and retention.

### Test a restore

The [multi-dataset restore check](../benchmarks/recovery/README.md#catalog-recovery)
exercises a stopped catalog, pinned history, changed grants, search and job
quarantine. Keep the access file and the server key separately. A whole-server
backup [omits non-main branches](../specs/F09-branches-and-merges.md#branch-aware-backups)
even with history enabled. Capture each branch separately with
`backup create --branch NAME`. Restoring it creates a new dataset without
main's job settings, queued work or deliveries. Run `backup verify` with
`--level restore` on each capture before retiring its source.

Run offline with `backup` feature and `jq` in an empty directory (never run `backup create --loc` on a live server directory):

1. Load and verify `yes`:
   ```sh
   printf '%s\n' '<https://example.org/book> <https://example.org/title> "First edition" .' > books.nt
   sparkles load --create --loc books books.nt
   query='ASK { <https://example.org/book> <https://example.org/title> "First edition" }'
   sparkles query --loc books "$query"
   ```
2. Capture, record commit ref, and verify (`--level restore`):
   ```sh
   repo="file://$(pwd -P)/backups"
   sparkles backup create --loc books --repo "$repo" --name first --json > first.json
   ref=$(jq -er '.commit.ref' first.json)
   sparkles backup verify --repo "$repo" first --level restore
   ```
3. Mutate disposable source (query prints `no`):
   ```sh
   sparkles update --loc books 'DELETE DATA { <https://example.org/book> <https://example.org/title> "First edition" }'
   sparkles query --loc books "$query"
   ```
4. Restore to a fresh directory (leaving the original dataset untouched) and verify integrity, head, and `yes` at `$ref`:
   ```sh
   sparkles backup restore --repo "$repo" first --to restored --identity new --check full
   sparkles check --loc restored
   sparkles log --loc restored
   sparkles query --loc restored --at "$ref" "$query"
   ```

For real recoveries, repeat known application queries and required historical reads before switching traffic, and account for writes that occurred after capture before choosing a rollback point. If any check fails, leave the original dataset in place and inspect the [backup](../USAGE.md#backup-repositories) and [integrity report](../USAGE.md#checking-a-database).

### Recovery limits

- By default, a dataset capture covers one branch, normally `main`, and the current generation, omitting older generations, named snapshots and the history retention policy. Enabling `includeHistory` (`--include-history`) on persistent `main` datasets captures retained generations, named snapshot pins and `history.json`, verifies each generation on restore and resumes retention expiry at the first normal open.
- Whole-server and multi-dataset runs restore offline with `sparkles backup restore-server` into an absent or empty data directory. Restore quarantines backup policies, repository registrations with their storage requirements, notifications, watches, connections, `models.json` and dataset embedding configurations under `restore-paused/` so startup initiates no external work until an operator reinstates them.
- In-memory captures restore as persistent datasets whose history starts at the saved head. Full-text indexes rebuild on open, and restored incremental views resume separately.
- Keep an independent copy of `secrets.key` alongside operator-managed configuration (`auth.toml`, `--backup-config` and `--settings` files), external credentials, repository keys and source data separately from repository backups ([backup contents](../API.md#backup-repositories)).

### Replication

An asynchronous replica follows one dataset's `main` branch, rejects local writes (`403`), and preserves commit numbers (`minCommit=N` waits; `at=commit:N` reads exact state).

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

Replicas bootstrap from a verified capture or backup, requiring whole-dataset read access on the `replication` endpoint ([replication grants](../server/README.md#replication-grants)) or a verified mutual TLS peer in the configured roster. Check lag and contact age in [replication status](../API.md#replication); `/$/health/replica` succeeds if any replica is ready. Promotion is manual: stop primary writes, compare heads, and [promote](../USAGE.md#replication) (a lagging replica can lose recent writes). Promotion mints a new dataset ID (`forkedFrom`), and callers pass the original `Sparkles-Dataset-Id` with `minCommit` to detect commits beyond that fork.

### Upgrades and on-disk formats

1. Inspect `formats` in `GET /$/server` and [test a restore](#test-a-restore) with the current build, keeping the build and its data together.
2. Stop all database processes and run `sparkles migrate --loc db --check` on the new build. Unsupported formats require dumping with the compatible build and reloading into a fresh database.
3. Run `sparkles migrate --loc db --keep-old` and keep writes paused until integrity, readiness, and application checks pass.
4. If verification fails, preserve both copies and roll back using the compatible build with a verified pre-upgrade copy. If a migration was interrupted, resolve it using [migration recovery](../USAGE.md#upgrading-databases) before attempting a restore or changing directories.

### Interrupted dataset deletes

Restart the server after an interrupted delete or in-place restore to [reconcile the catalog](../API.md#startup) via `delete.json` and `config.json` under lock. Preserve ambiguous `databases/.kept-*` or `.replaced-*` copies (`path`, `retained_bytes`) and stop all processes before manual recovery.

### API compatibility

The [compatibility policy](../DEVELOPMENT.md#api-compatibility) governs HTTP routes, CLI, and libraries; pin a compatible build for scripts depending on exact JSON or exit codes.

## Configuration and usage

See [server flags](../USAGE.md#serve-options), [runtime variables](../ENVIRONMENT.md#server-cli-and-http-runtime), [backup commands](../USAGE.md#backup-repositories), and [replication commands](../USAGE.md#replication).
