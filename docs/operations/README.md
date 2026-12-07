---
description: Packaging, layered configuration, notifications, memory pools and quotas, observability, encrypted backups, integrity checks and format migrations.
---

# Deployment and operations

Sparkles runs as a single binary packaged for NixOS, Home Manager, Docker, and Kubernetes (Helm), with layered configuration, outbound notifications, shared memory pools and quotas, Prometheus and OpenTelemetry observability, incremental encrypted backups, asynchronous read replicas, and degraded-safe startup and migration. The [capability matrix](../FEATURES.md#capability-status) records delivery status for each area.

```mermaid
flowchart LR
    primary["Primary Server (Single Binary)"]
    primary -->|"incremental chunks"| backups["Snapshot Backup Repo (Local or S3 + Encryption)"]
    primary -->|"commit stream + mTLS"| replicas["Replication Followers (Read Replicas)"]
    primary -->|"metrics, traces, logs"| obs["Prometheus and OpenTelemetry Observability"]
    primary -->|"webhooks, ntfy, email"| notify["Outbound Notifications"]
```

| Section | Topics |
|---|---|
| [Deployment](#deployment) | NixOS, Home Manager, Docker/OCI images, Helm chart, and server artifact candidates. |
| [Settings and notifications](#settings-and-notifications) | Layered dataset/server settings, sealed secrets, declared prefixes, and outbound notifications. |
| [Memory and resource limits](#memory-and-resource-limits) | Shared caches, derived-table cache, query admission pool, per-query budgets, and storage quotas. |
| [Observability](#observability) | Audit events, structured access logs, Prometheus metrics, and OpenTelemetry traces, metrics, and logs. |
| [Backups](#backups) | Deduplicated file-system and S3 backup repositories, encryption, verification, and lifecycle policies. |
| [Replication](#replication) | Single-dataset asynchronous read replicas on `main`, verified bootstrap, static mTLS, `minCommit` waits, and manual promotion. |
| [Upgrades and on-disk formats](#upgrades-and-on-disk-formats) | Format registry, `sparkles migrate`, parallel degraded startup, health probes, and graceful shutdown. |
| [Interrupted dataset deletes](#interrupted-dataset-deletes) | Recovery decisions, retained copies, and startup warnings. |
| [API compatibility](#api-compatibility) | Compatibility policy and current development-baseline checks. |

## Operations

### Deployment

| Target | Packaging and runtime model | Reference |
|---|---|---|
| NixOS and Home Manager | The Nix flake builds `sparkles` with the embedded UI, `sparkles-fmt-wasm`, shell completions, and man pages. `services.sparkles` runs a hardened systemd service with optional nginx; `programs.sparkles` installs the CLI and Claude Code or Codex hooks. | [NixOS](../USAGE.md#deploying-on-nixos), [Home Manager](../USAGE.md#home-manager) |
| Docker and OCI images | `Dockerfile` builds an unprivileged image with server and UI, and `compose.yaml` binds loopback with a named volume. The `ocr` target adds hash-verified PDFium and ONNX Runtime libraries; the flake builds both as OCI images. | [Docker](../USAGE.md#docker) |
| Kubernetes (Helm) | `deploy/helm/sparkles` runs a single-replica StatefulSet with a read-only root filesystem, Values/Secrets config, three local embedding-model options, and live configuration reloads via `serve`. | [Kubernetes (Helm)](../USAGE.md#kubernetes-helm) |
| Server artifact candidates | An unpublished GNU `x86_64` candidate workflow bundles the binary, man pages, completions, OpenAPI, licences, and detached debug symbols, smoke-tested on Rocky Linux 8 and Debian 11 with host `ca-certificates`. | [DEVELOPMENT.md](../DEVELOPMENT.md#server-artifact-candidates), [item 59](../ROADMAP.md) |

Published release binaries, signed provenance, additional platforms, and published container images remain tracked under roadmap [item 59](../ROADMAP.md).

### Settings and notifications

| Area | Behaviour | Reference |
|---|---|---|
| Layered dataset settings | Assistant, memory, ingest, and prefix settings merge built-in defaults, declarative `serve --settings` rules (with field locks and `SIGHUP` reload), and `/$/settings/{ds}/{kind}` overrides with `If-Match`. Reads report each field's source layer. | [C19](../specs/C19-layered-settings.md), [API.md](../API.md#settings), [USAGE.md](../USAGE.md#declarative-dataset-settings) |
| Server models and secrets | Administrators manage model providers, role lists, and budgets at `/$/server/settings/models`, `sparkles settings --global`, or the UI, and store write-only secrets sealed by `--secrets-key`, `sparkles-secrets-key`, or a generated data-dir key. | [API.md](../API.md#server-settings), [USAGE.md](../USAGE.md#internal-certificates-and-tls-options) |
| Declared prefixes | Built-in prefixes stay active by default and can be extended or locked in settings files, `/$/settings`, the UI Settings tab, or `/{ds}/prefixes`; loaded RDF data never overwrites declared prefixes. | [C20](../specs/C20-declared-prefixes.md), [USAGE.md](../USAGE.md#declared-prefixes) |
| Outbound notifications | Signed Standard Webhooks, ntfy, and email alert on stale memory reviews, backup/GC/verification failures, and exhausted token budgets from independent retry queues tested via `sparkles notify`. | [C21](../specs/C21-outbound-notifications.md), [API.md](../API.md#notifications), [USAGE.md](../USAGE.md#sending-notifications) |

`sparkles settings` inspects, edits, resets, and applies dataset settings from the CLI ([USAGE.md](../USAGE.md#changing-dataset-settings-from-the-command-line)), and the NixOS module validates generated files at build time. HTTPS model providers can trust an internal CA (`tls.caCert`) or disable verification (`tls.insecureSkipVerify`, which is logged and flagged in the UI).

The Server page manages outbound notification channels, event routes, active conditions, and recent deliveries directly in the web UI.

![The Notifications section of the Server page showing ntfy and webhook channels, event routes, active conditions and recent deliveries](../images/notifications-settings.png)

Entity and subtree watches monitor ontology changes and batch verified email digests through `watchers` notification channels alongside the in-app Watches feed ([Watches API](../API.md#watches)).

![The Watches page with a subtree watch on Professor expanded to list the commits that modified watched terms](../images/watches.png)

### Memory and resource limits

| Budget or cache | Controls and accounting | Reference |
|---|---|---|
| Shared server caches | Block, result, `SERVICE`, and history caches enforce server-wide caps while reporting per-dataset usage, hits, and misses. `--memory-profile small` trims RSS by about 70 MiB on a 10.5M-triple dataset. | [X08](../specs/X08-disk-spill-and-server-memory.md#gates) |
| Derived-table cache | `--derived-table-cache-mb` caps demand-reasoning tables (256 MiB default, 64 MiB under `small`, 0 disables), preferring unborrowed eviction while counting retained chunks held by active queries. Visible in `/$/stats` and `/$/server/memory` under `metrics`. | [X08](../specs/X08-disk-spill-and-server-memory.md#gates) |
| Query memory pool | `--total-query-memory-mb` (or `MemoryOptions` in catalogs) bounds estimated memory across active queries and updates. Requests queue in arrival order, return `503` with `Retry-After` if `--query-admission-wait` expires, or fail with `server-memory`. | [X08](../specs/X08-disk-spill-and-server-memory.md#gates) |
| Per-query budgets | Bound intermediate memory, response size, returned rows, and total rows produced; callers may tighten but never raise server caps. Over-budget queries fail with `507`, and client disconnects cancel active work. | [C01](../specs/C01-observability-and-budgets.md) |
| Storage quotas | `--max-dataset-mb` sets a default disk quota for persistent datasets, overridable via `/$/quota/{ds}` or `sparkles quota`. Exceeding quota rejects writes with `507` before commit while keeping reads and deletes available. | [API.md](../API.md#storage-quotas) |

Finished eager `SELECT` and `ASK` queries retain only their result estimate in the pool, and cursor charges release with live state; operators monitor admission through `GET /$/server/memory` and `sparkles_query_pool_*` / `sparkles_query_admission_*` metrics. Per-query accounting covers the decoded value cache (capped at 64 MiB or 1/8 of query budget), computed terms and memos, parsed geometries, dictionary decoding workspaces, `EXISTS` memos, and compiled regex state. Shared process caches hold up to 64 compiled regex programs (16 MiB) and 16 MiB of warm search caches outside individual query budgets.

### Observability

| Signal | Export and coverage |
|---|---|
| Audit events | Dataset and branch administration emit `INFO` records under `sparkles::audit` with actor, operation, and failure codes, never payloads or credentials. Local CLI logs `local:<user>` and idle scratch expiry logs `system:scratch-expiry`. |
| Access logs and Prometheus | HTTP requests log one text or JSON line with `X-Request-Id`. `/$/metrics` exports Prometheus series (plus `?format=json`) for operator rows, query memory histograms, and rebuilds, with `--metrics-fuseki-names` and `--metrics-addr`. |
| OpenTelemetry | Enabled via the `otel` cargo feature and `--otel` or `OTEL_*` variables. Propagates W3C `traceparent` across `SERVICE` and `LOAD`, emits spans for commits, tasks, query phases, and operators, bridges Prometheus metrics, and optionally exports trace-correlated OTLP logs. |

### Backups

`sparkles-backup` (enabled by default via the `backup` cargo feature) manages online backups to local filesystems or S3-compatible stores including AWS S3, MinIO, Cloudflare R2, and Ceph RGW ([F05](../specs/F05-snapshot-repositories/README.md), [API.md](../API.md#backup-repositories), [USAGE.md](../USAGE.md#backup-repositories)).

| Capability | Behaviour |
|---|---|
| Incremental deduplication | Holds the writer lock briefly (in-memory datasets use a temporary generation), deduplicates into content-addressed 32 MiB chunks, and uploads only appended WAL and catalog bytes. |
| Repository encryption | Opt-in local-key or passphrase encryption locks key pages out of dumps on Linux and Android, and disables process core dumps (`RLIMIT_CORE = 0`) with locked pages on macOS CLI runs. |
| Restore and verification | Creates a new dataset or swaps in place (`503` with `Retry-After` during swap), verifies integrity across three levels before publication, and preserves captured view definitions in suspended state until an operator revalidates them. |
| Schedules and shared repos | Cron and `every` policies run in IANA time zones with catch-up, retention pruning, two-phase GC, and storage-server timestamp leases shared across servers and CLIs via `sparkles backup`, `/$/repositories`, `/$/backups/{ds}`, `/$/backup-policies`, and the UI Backups page. |

#### Repository options, copy, and S3 Object Lock

The Rust repository library supports verified copy through `Repository::copy_to`, and `Repository::open_with_options` (or `open_encrypted_with_options`) configures FastCDC vocabulary chunking, S3 blob storage classes, or S3 Object Lock, recording those settings in the repository marker while leaving existing repositories unchanged. Selecting backups by dataset or time stops on an unreadable source manifest so callers supply explicit backup names to copy around damage.

S3 Object Lock requires a versioned bucket with Object Lock enabled. Writers need permission to set and inspect retention and legal holds, garbage collectors need permission to delete expired object versions, unversioned deletes on protected blob and manifest prefixes should be denied to prevent delete markers, and conditional creates prevent newer versions from shadowing protected objects. Control and lease keys stay outside bucket-wide default retention under lifecycle rules for expired noncurrent versions. Protected backups derive retention from the S3 clock at publication, archive classes keep manifests and control files in the default class, copy retries verify blobs with `HEAD`, and archived blobs must be thawed in S3 before restore, outbound copy, or full data verification.

### Replication

Sparkles supports single-dataset asynchronous read replicas on the `main` branch ([F10](../specs/F10-replication.md), [API.md](../API.md#replication), [USAGE.md](../USAGE.md#replication)). Replicas preserve primary commit numbers, timestamps, blank-node identities, annotations, and optional change digests while refusing local data writes and followed-settings mutations with `403`.

A replica bootstraps once, then follows the primary's commit stream under the primary's own commit numbers. A reader requiring its own write passes `minCommit`, and manual promotion starts a new lineage that followers at or before the fork adopt automatically.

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

#### Bootstrap, authentication, and promotion

Empty replicas bootstrap from a primary capture verified piece by piece with RFC 9530 digests, or from an identity-verified F05 backup repository. Online generation adoption absorbs bulk commits and history gaps without lowering visible commit numbers for active readers, and followed settings reload live.

Replication routes require whole-dataset read access on the `replication` endpoint in C12 policies, or a static mutual TLS peer certificate verified against `--tls-client-ca` whose leaf SPKI SHA-256 matches `--peer-roster-file` or `[[peers]]`. Peer allowlists stay enforced even when general auth is off, bearer token files re-read per request, and peer rosters reload on `SIGHUP` and file changes.

Read routes honor `minCommit` or `Sparkles-Min-Commit` with lineage checks across promotions. Manual promotion mints a new dataset UUID, records predecessor lineage in `dataset.json`, returns `forkedFrom`, and allows non-diverged followers to adopt the lineage while diverged replicas require an operator reseed that retains the replaced directory. `/$/ready`, `/$/health/primary`, `/$/health/replica`, `/$/health/read`, and `sparkles_replication_*` Prometheus metrics expose lag and monotonic `CLOCK_BOOTTIME` primary contact age.

### Upgrades and on-disk formats

| Mechanism | Behaviour | Reference |
|---|---|---|
| Format registry and migration | `sparkles-core` exposes file read and write versions at `GET /$/server`, refusing unreadable newer formats cleanly. `sparkles migrate` upgrades stopped databases on a verified copy preserving UUIDs and history. | [X12](../specs/X12-release-engineering.md), [USAGE.md](../USAGE.md#upgrading-databases) |
| Ontology classification sidecar | Persistent ontology results reload from an optional version 1 `SPKCLSF` sidecar, falling back to normal classification when cache data is unavailable. | [Automatic classification](../API.md#automatic-classification) |
| Parallel startup and probes | The server binds its socket first and opens datasets in parallel. `/$/ping` checks liveness, and `/$/ready` reports `open`, `opening`, or `failed` (`degraded` unless `--ready-ignore-failed` or `--require-all-datasets`). | [API.md](../API.md#startup), [USAGE.md](../USAGE.md#endpoints-and-operations) |
| Graceful shutdown | `SIGTERM` and `SIGINT` stop new connections, drain in-flight requests up to `--shutdown-grace` seconds, and cancel remaining work without committing aborted writes. | [USAGE.md](../USAGE.md#endpoints-and-operations) |

Generation indexes support multi-version reads so format upgrades apply on compaction and older backups stay restorable, tested against `testsuite/formats/`. Degraded derived-index reporting and WAL replay progress remain tracked under roadmap [item 402](../ROADMAP.md).

### Interrupted dataset deletes

Managed persistent deletes journal intent in `delete.json`, and startup validates the journal and `config.json` registry before recovering any pending rename, restore, or delete. An unsupported format, invalid journal or registry, or symlink replacing `delete.json`, `config.json`, or `databases` prevents the catalog from opening, and any prepared delete or staged `databases/.replaced-<name>-<task>` directory requires a valid registry even when empty.

#### Delete staging and journal formats

Before committing a delete, the catalog moves the dataset to `databases/.kept-<name>-<token>` and synchronizes the directory. On startup, recovery acquires the dataset process lock, verifies the staged copy against the persistent dataset UUID in `config.json`, and either restores the original path if the same UUID stays registered or removes the staged copy if deletion or replacement committed.

If a later registration reuses both name and UUID, journal format 4 durably records the prior delete commit before publishing the new registration so recovery reclaims only that committed copy. Format 3 journals treat a sole verified `.deleted-<token>` trash copy as proof of commit while leaving ambiguous kept copies or conflicting paths closed on disk for inspection. Busy, unverifiable, or ambiguous earlier journal entries remain preserved on disk.

#### In-place restore swaps and warnings

An indeterminate registry commit keeps the dataset name unavailable until reopen and preserves a published restore root. In-place restores record a swap revision in `config.json` format 3 and write a versioned swap marker inside `.replaced-` before moving the restored copy into place. Startup reconciles marked swaps by restoring the predecessor if its revision survived or rollback failed, or removing the predecessor once the restored revision committed, synchronizing the directory before clearing the marker.

Legacy unmarked format 2 pairs reconcile against the registered UUID and refuse ambiguous combinations, unmarked format 1 rows roll forward after synchronizing under the live store lock, and obsolete unmarked copies retire without populating the live path. Staged `.replaced-` copies carrying a `keepReplaced` marker move to `.kept-` under the store lock when free or stay reported when occupied, remaining recognizable even after later renames or deletes. Power-loss durability assumes a filesystem and platform supporting durable directory synchronization.

Startup warnings report `path`, `retained_bytes`, and whether the byte count is complete, leaving unrecognized kept entries untouched. Operators stop the catalog and all standalone dataset processes before moving or editing files inside a managed catalog directory.

### API compatibility

The [API compatibility policy](../DEVELOPMENT.md#api-compatibility) covers HTTP routes, CLI commands, and public library APIs. HTTP OpenAPI descriptions and standard CLI command trees are checked against a development commit baseline rather than a published release. Library and binding compatibility checks, CLI JSON and exit-code checks, MCP and metrics guards, deprecation signals, and released-artifact verification remain planned under roadmap [item 60](../ROADMAP.md). On-disk reader compatibility windows are managed separately.

## Configuration and usage

| Topic | Reference |
|---|---|
| NixOS, Home Manager, Docker, and Kubernetes deployment | [NixOS](../USAGE.md#deploying-on-nixos), [Home Manager](../USAGE.md#home-manager), [Docker](../USAGE.md#docker), [Kubernetes (Helm)](../USAGE.md#kubernetes-helm) |
| Layered settings, secrets, TLS, and declared prefixes | [Declarative settings](../USAGE.md#declarative-dataset-settings), [CLI settings](../USAGE.md#changing-dataset-settings-from-the-command-line), [TLS options](../USAGE.md#internal-certificates-and-tls-options), [Declared prefixes](../USAGE.md#declared-prefixes) |
| Outbound notifications, backups, and replication | [Sending notifications](../USAGE.md#sending-notifications), [Backup repositories](../USAGE.md#backup-repositories), [Replication](../USAGE.md#replication) |
| Upgrading databases, health probes, and server startup | [Upgrading databases](../USAGE.md#upgrading-databases), [Endpoints and operations](../USAGE.md#endpoints-and-operations), [Startup API](../API.md#startup) |

## Known gaps

[Replication](#replication) currently covers single-dataset asynchronous read replicas on `main`. Phase 2a NixOS VM and quiet-Intel benchmark verification alongside branch-family replication, encrypted captures, continuous archiving, synchronous quorum, and lease failover remain tracked in roadmap [item 66](../ROADMAP.md). Additional deployment, backup scope, encryption at rest, and runtime key protection limits are listed under [Server, access control and operations](../server/README.md#server-access-control-and-operations). Release binary, container image, and package publication limits are listed under [Bindings and packaging](../integrations/README.md#bindings-and-packaging). Degraded derived-index and WAL-replay startup reporting is tracked in roadmap [item 402](../ROADMAP.md), and full API compatibility checks in roadmap [item 60](../ROADMAP.md).

## Roadmap

Core design specifications for this area are [C01](../specs/C01-observability-and-budgets.md), [C19](../specs/C19-layered-settings.md), [C20](../specs/C20-declared-prefixes.md), [C21](../specs/C21-outbound-notifications.md), [F05](../specs/F05-snapshot-repositories/README.md), [F10](../specs/F10-replication.md), [F11](../specs/F11-encryption-at-rest.md), [X08](../specs/X08-disk-spill-and-server-memory.md), and [X12](../specs/X12-release-engineering.md).

The central [roadmap](../ROADMAP.md) owns priorities and dependencies, and its [completion paths](../ROADMAP.md#completion-paths-for-partially-complete-specs) link partially complete specs to their remaining work and acceptance criteria.
