---
description: Wire liveness and readiness probes, export Prometheus metrics and OpenTelemetry telemetry, configure alerts, and upgrade Sparkles safely.
---

# Monitoring and upgrades

Sparkles separates listener liveness from dataset readiness so slow database openings
avoid container restart loops. Pair probes with Prometheus metrics, OpenTelemetry
telemetry, alert channels, and a verified backup before upgrading binary or format
versions.

## Probes and graceful shutdown

Route health checks, readiness traffic, and server diagnostics through dedicated HTTP
endpoints:

```http
GET /api/v1/server/live
GET /api/v1/server/ready
GET /api/v1/datasets/{ds}/ready
GET /api/v1/server
GET /api/v1/server/memory
```

Send liveness checks to `/api/v1/server/live` (or the Fuseki compatibility route
`/$/ping`), which answers once the listener binds. Route traffic with the readiness
endpoint, which returns status 200 only after startup completes and every dataset is
ready.

```sh
curl -sS http://127.0.0.1:3030/api/v1/server/live
curl -sS -i http://127.0.0.1:3030/api/v1/datasets/books/ready
```

With authentication active, single-dataset readiness requires access to that dataset:

- **HTTP `200`:** ready; the dataset is open or idle (idle datasets open on first request).
- **HTTP `503`:** starting, shutting down, a dataset failed to open, or a replica is
  paused or past its lag limit.
- **HTTP `404`:** dataset absent or caller lacks a grant.

Keep healthy datasets routable when one fails by passing `--ready-ignore-failed` (the
failed dataset still answers 503), or abort startup instead with `--require-all-datasets`.

During startup, readiness reports WAL bytes scanned per dataset. A dataset with a failed
full-text, vector, or spatial index reports `degraded` while still serving RDF; inspect
`degradedIndexes` as a server administrator before routing search traffic.

Drain load-balancer traffic before sending `SIGTERM` or `SIGINT`. After `--shutdown-grace`
seconds (default 20), in-flight requests cancel, though already-committing writes can
still finish. Inspect commit history before retrying an interrupted write.

## Metrics, traces, and alerts

Every HTTP response carries `X-Request-Id` matching its `sparkles::access` log line, and
admin mutations write structured audit events under `sparkles::audit`.

```http
GET  /api/v1/server/metrics
GET  /api/v1/server/notifications
POST /api/v1/server/notifications/test/{channel}
GET  /api/v1/server/watches
```

### Prometheus and OpenTelemetry

Scrape the metrics endpoint for query latency, shared query pool headroom
(`sparkles_query_pool_*`), storage, and HTTP counters. Add `--metrics-fuseki-names` when
reusing Apache Fuseki dashboards.

Bind metrics to a separate listener with `--metrics-addr`. Non-loopback metrics listeners
require `--auth-config` or explicit open-network mode.

Builds compiled with the `otel` feature export traces, metrics, and logs over OTLP
(`--otel`, `--otel-logs`) and propagate trace context into outbound federation and HTTP
load calls.

Query text and plan operator details stay omitted from spans by default; turn on
`--otel-query-text` only when trace storage is authorized to retain query literals.

### Notifications and watches

Configure webhook, ntfy, and email channels (each with an independent retry queue) to
alert on backup failures, garbage-collection errors, stale reviews, and exhausted token
budgets. Watches send email digests when commits touch selected entities or ontology
subtrees. Manage channels in **Admin > Notifications** (`/ui/admin/notifications`) or over
HTTP.

![Server Notifications panel showing ntfy and webhook channels, event routes, active conditions, and recent deliveries](../images/notifications-settings.png)

## Upgrading

Sparkles is preparing its `0.1.0` release with a versioned on-disk format. Index and
metadata files carry explicit format versions, and readers verify them and refuse unknown
versions cleanly. Take a verified backup or snapshot, inspect the installed build with
`sparkles tools version`, and keep the previous binary available when upgrading across
minor `0.x` versions.

```mermaid
flowchart TD
    fmt["Inspect GET /api/v1/server + restore drill"] --> chk["sparkles dataset migrate --check"]
    chk -->|"supported"| mig["sparkles dataset migrate --keep-old"]
    chk -->|"unsupported"| reload["Dump with old build + reload"]
    mig --> ver["sparkles dataset verify + read-only /api/v1/server/ready"]
    ver -.->|"failure"| rb["Roll back to old build + preserved copy"]
```

### Pre-upgrade checks and migration

Inspect the `formats` object from the server info endpoint, run a
[restore verification drill](backup-and-replication.md#restore-verification-drill) with
the current binary, and confirm free disk space holds a second copy of each database.

Stop every process holding `sparkles.lock` before running migration commands:

```sh
sparkles dataset migrate --store /var/lib/sparkles/databases/books --check
sparkles dataset migrate --store /var/lib/sparkles/databases/books --keep-old
sparkles dataset verify --store /var/lib/sparkles/databases/books
```

To check or migrate every persistent dataset in a stopped server catalog together, pass
`--data-dir` instead of `--store`. When a build reports a format outside its supported
window, dump with the old build and reload into a fresh directory.

Start the new build with `--read-only` (or block writes at the reverse proxy) until the
readiness endpoint and representative application queries pass.

### Rollback and interrupted operations

If verification fails, stop the new build, keep both the migrated and `.pre-migrate-*`
directories intact, and restart the previous compatible binary against the preserved copy.

Restarting the server after an interrupted delete or in-place restore reconciles state
from `delete.json` and `config.json`. Leave unclear `.kept-*` or `.replaced-*` directories
untouched and stop all processes before manual recovery.

## Reference

- **Flags and OTLP variables:** [Config, flags, and environment](../reference/configuration.md)
  documents logging, metrics, OpenTelemetry, and probe flags.
- **Capacity troubleshooting:** [Configuration and sizing](configure.md#sizing-and-scale)
  diagnoses `503` and `507` resource errors.
- **Browser alerts and admin:** [Datasets, branches, and admin](../features/ui-datasets-and-admin.md)
  covers the Notifications, Watches, and Server UI screens.
