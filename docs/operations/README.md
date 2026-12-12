---
description: Packaging, layered configuration, notifications, memory pools and quotas, observability, encrypted backups, integrity checks and format migrations.
---

# Deployment and operations

Sparkles runs as a single binary packaged for NixOS, Home Manager, Docker, and Kubernetes (Helm), with layered configuration, outbound notifications, shared memory pools and quotas, Prometheus and OpenTelemetry observability, incremental encrypted backups, asynchronous read replicas, and degraded-safe startup and migration. The [capability matrix](../CAPABILITIES.md#capability-status) records delivery status.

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

| Target | Packaging and runtime model | Reference |
|---|---|---|
| NixOS and Home Manager | The Nix flake builds `sparkles` with embedded UI, WASM formatter, completions, and man pages. `services.sparkles` runs a hardened systemd unit; `programs.sparkles` installs the CLI and coding-agent hooks. | [NixOS](../USAGE.md#deploying-on-nixos), [Home Manager](../USAGE.md#home-manager) |
| Docker and Kubernetes | `Dockerfile` builds an unprivileged server+UI image (with an `ocr` target for PDFium/ONNX), `compose.yaml` binds loopback, and `deploy/helm/sparkles` runs a single-replica StatefulSet with read-only root and live reloads. | [Docker](../USAGE.md#docker), [Helm](../USAGE.md#kubernetes-helm) |
| Server artifacts | An unpublished GNU `x86_64` candidate workflow bundles the binary, man pages, completions, OpenAPI, licences, and detached symbols. Published releases remain under roadmap [item 59](../ROADMAP-DETAILS.md#tier-1-now). | [DEVELOPMENT.md](../DEVELOPMENT.md#server-artifact-candidates) |

### Settings and notifications

| Area | Behaviour | Reference |
|---|---|---|
| Layered settings and prefixes | Assistant, memory, ingest, index, and prefix settings merge defaults, `serve --settings` locks (`SIGHUP` reload), and `/$/settings/{ds}/{kind}` overrides with `If-Match`. Declared prefixes are never overwritten by loaded data. | [API.md](../API.md#settings), [USAGE.md](../USAGE.md#declarative-dataset-settings) |
| Server models and secrets | `/$/server/settings/models` and `sparkles settings --global` manage providers and budgets; write-only secrets seal under `--secrets-key` or a generated data-dir key. | [API.md](../API.md#server-settings), [TLS options](../USAGE.md#internal-certificates-and-tls-options) |
| Outbound notifications | Signed Standard Webhooks, ntfy, and email alert on stale reviews, backup/GC failures, and exhausted token budgets from independent retry queues (`sparkles notify`). | [API.md](../API.md#notifications), [USAGE.md](../USAGE.md#sending-notifications) |

![The Notifications section of the Server page showing ntfy and webhook channels, event routes, active conditions and recent deliveries](../images/notifications-settings.png)

Entity and subtree watches monitor ontology edits and batch verified email digests through `watchers` channels alongside the in-app Watches feed ([API.md](../API.md#watches)).

![The Watches page with a subtree watch on Professor expanded to list the commits that modified watched terms](../images/watches.png)

### Memory and resource limits

| Budget or cache | Controls and accounting | Reference |
|---|---|---|
| Server and derived caches | Shared block, result, `SERVICE`, history, and `--derived-table-cache-mb` (256 MiB default) caches enforce server-wide caps; `--memory-profile small` trims ~70 MiB RSS at 10.5M triples. | [USAGE.md](../USAGE.md#memory-and-caches), [X08](../specs/X08-disk-spill-and-server-memory.md#gates) |
| Query pool, budgets, and quotas | `--total-query-memory-mb` bounds active work in FIFO admission order (`503` on wait timeout), per-query budgets cap memory/rows/bytes (`507` over budget), and `--max-dataset-mb` / `sparkles quota` cap persistent disk usage before commit. | [C01](../specs/C01-observability-and-budgets.md), [API.md](../API.md#storage-quotas) |

Monitor admission via `GET /$/server/memory` and `sparkles_query_pool_*` metrics. Pool accounting tracks decoded value caches, computed terms, geometries, `EXISTS` memos, and regex state, releasing cursor charges as state drops.

### Observability

| Signal | Export and coverage |
|---|---|
| Audit and access logs | Admin actions emit `INFO` records under `sparkles::audit` with actor, operation, and failure codes (never credentials). HTTP requests log one text or JSON line with `X-Request-Id`. |
| Prometheus and OpenTelemetry | `/$/metrics` exports Prometheus series (plus `?format=json`, `--metrics-fuseki-names`, `--metrics-addr`). The `otel` feature (`--otel` / `OTEL_*`) propagates W3C `traceparent` across `SERVICE`/`LOAD`, emits commit/query spans, bridges metrics, and exports OTLP logs ([ENVIRONMENT.md](../ENVIRONMENT.md#logging-and-opentelemetry)). |

### Backups

`sparkles-backup` (default `backup` feature) manages online deduplicated backups to local filesystems or S3-compatible stores (AWS S3, MinIO, Cloudflare R2, Ceph RGW) ([API.md](../API.md#backup-repositories), [USAGE.md](../USAGE.md#backup-repositories)).

| Capability | Behaviour |
|---|---|
| Incremental encryption | Deduplicates into 32 MiB content-addressed chunks, uploads appended WAL/catalog bytes, and supports opt-in local-key or passphrase encryption with core-dump protection. |
| Restore, schedules, and S3 Lock | Restores to new datasets or swaps in place (`503` during swap), verifies three integrity levels, runs cron/`every` retention schedules with shared leases, and supports `Repository::copy_to`, FastCDC chunking, storage classes, and S3 Object Lock. |

### Replication

Sparkles supports single-dataset asynchronous read replicas on `main` ([F10](../specs/F10-replication.md), [API.md](../API.md#replication), [USAGE.md](../USAGE.md#replication)). Replicas preserve primary commit numbers, timestamps, blank nodes, annotations, and digests while refusing local writes with `403`.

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

Empty replicas bootstrap from a digest-verified primary capture or an F05 backup repository, adopting new generations online without lowering visible commits. Replication routes require `replication` endpoint grants or static mTLS certificates verified against `--tls-client-ca` and a `SIGHUP`-reloadable peer roster. Read routes honor `minCommit` across lineages; manual promotion mints a new UUID (`forkedFrom`) so non-diverged followers adopt automatically. `/$/health/primary`, `/$/health/replica`, `/$/health/read`, and `sparkles_replication_*` metrics expose lag and contact age.

### Upgrades and on-disk formats

`GET /$/server` reports read/write format versions and refuses unreadable newer formats cleanly. `sparkles migrate` upgrades stopped databases on a verified copy preserving UUIDs and history ([USAGE.md](../USAGE.md#upgrading-databases)), while compactions upgrade generations online and persistent ontology classifications reload from optional `SPKCLSF` sidecars. The server binds its socket before opening datasets in parallel (`/$/ping` checks liveness; `/$/ready` reports `open`, `opening`, or `failed`), and `SIGTERM`/`SIGINT` drains requests up to `--shutdown-grace` ([API.md](../API.md#startup)).

### Interrupted dataset deletes

Managed persistent deletes and in-place restores journal intent in `delete.json` and `config.json` before staging directories in `databases/.kept-*` or `.replaced-*` ([API.md](../API.md#startup)). On startup, the catalog validates both files (refusing symlinks or unsupported versions), acquires the dataset lock, reconciles copies by UUID and swap revision, and logs `path` and `retained_bytes` warnings for ambiguous entries. Stop the server and standalone dataset processes before manually editing managed catalog directories.

### API compatibility

The [API compatibility policy](../DEVELOPMENT.md#api-compatibility) covers HTTP routes, CLI commands, and public libraries. OpenAPI descriptions and CLI trees check against a development baseline; library, JSON/exit-code, MCP, metrics, and release-artifact guards remain under roadmap [item 60](../ROADMAP-DETAILS.md#tier-1-now).

## Configuration and usage

Deployment guides for NixOS, Home Manager, Docker, and Helm, plus CLI references for settings, notifications, backups, replication, and upgrades, live in [USAGE.md](../USAGE.md#deploying-on-nixos) and [ENVIRONMENT.md](../ENVIRONMENT.md). Operational HTTP routes live in [API.md](../API.md#startup).

## Known gaps

[Replication](#replication) covers single-dataset asynchronous read replicas on `main`; NixOS VM and quiet-Intel benchmark confirmation, branch-family replication, encrypted captures, continuous archiving, synchronous quorum, and lease failover remain under roadmap [item 66](../ROADMAP-DETAILS.md#tier-6-later-operational-completion). Backup scope, live encryption, and key management limits live in [Server, access control and operations](../server/README.md#server-access-control-and-operations), and release packaging limits live in [Bindings and packaging](../integrations/README.md#bindings-and-packaging). Degraded derived-index/WAL-replay reporting and full API compatibility checks remain under roadmap [items 60 and 402](../ROADMAP-DETAILS.md#contents).

## Roadmap

Core design specs are [C01](../specs/C01-observability-and-budgets.md), [C19](../specs/C19-layered-settings.md), [C20](../specs/C20-declared-prefixes.md), [C21](../specs/C21-outbound-notifications.md), [F05](../specs/F05-snapshot-repositories/README.md), [F10](../specs/F10-replication.md), [F11](../specs/F11-encryption-at-rest.md), [X08](../specs/X08-disk-spill-and-server-memory.md), and [X12](../specs/X12-release-engineering.md), prioritized in the [central roadmap](../ROADMAP.md#completion-paths-for-partially-complete-specs).
