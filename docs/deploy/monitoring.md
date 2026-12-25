---
description: Route traffic with liveness and readiness probes, and collect Prometheus metrics, OpenTelemetry traces, audit logs and alerts.
---

# Monitoring

Sparkles separates process liveness from dataset readiness so slow openings avoid restart
loops. Pair probes with Prometheus metrics, OpenTelemetry exports, audit logs and alert
channels.

```mermaid
flowchart TD
    srv["Sparkles server"] --> probes["Liveness and readiness probes"]
    srv --> metrics["Prometheus (/$/metrics) + OTel"]
    srv --> logs["Access (X-Request-Id) + audit logs"]
    srv --> alert["Webhook, ntfy and email alerts"]
```

## Liveness and readiness probes

Send liveness checks to `/$/ping`, which answers once the listener binds. Route traffic
using `/$/ready`, which returns `200` only after startup completes and every dataset is
ready.

```sh
curl -sS 'http://127.0.0.1:3030/$/ping'
curl -sS -i 'http://127.0.0.1:3030/$/ready/books'
```

With auth enabled, single-dataset readiness requires access to that dataset.

- **HTTP `200`:** ready; `books` is open or idle (idle datasets open on first request).
- **HTTP `503`:** starting, shutting down, a dataset failed to open, or `books` is
  opening, failed, paused as a replica or past its lag limit.
- **HTTP `404`:** dataset absent or caller lacks a grant.

Keep healthy datasets routable when one fails by passing `--ready-ignore-failed` (the
failed dataset still answers `503`), or fail startup instead with `--require-all-datasets`.

During startup, readiness reports WAL bytes scanned per dataset. A dataset with a failed
full-text, vector or spatial index reports `degraded` while still serving RDF; check
`degradedIndexes` as a server admin before routing search traffic.

## Graceful shutdown

Drain traffic before sending `SIGTERM` or `SIGINT`. After `--shutdown-grace` seconds
(default `20`), in-flight requests cancel, though committing writes may still finish.
Inspect commit history before retrying an interrupted write.

## Metrics, traces and logs

Every HTTP response carries `X-Request-Id` matching its access log line. Admin actions
emit structured audit events under `sparkles::audit`.

- **Prometheus:** `/$/metrics` exports query, pool, storage and HTTP metrics. Pass
  `--metrics-addr` for a dedicated listener and `--metrics-fuseki-names` for Fuseki
  metric names.
- **OpenTelemetry:** `otel`-enabled builds export traces, metrics and logs and propagate
  trace context to outbound `SERVICE` and `LOAD` calls
  ([logging and OTel](../ENVIRONMENT.md#logging-and-opentelemetry)).
- **Query pool signals:** monitor `sparkles_query_pool_*` metrics or `/$/server/memory`.

## Alerting and watches

Configure webhook, ntfy or email channels (independent retry queues) for backup failures,
GC errors, stale reviews and exhausted token budgets. Watches send email digests on
selected entity or subtree commits ([notifications](../USAGE.md#sending-notifications),
[watches API](../API.md#watches)).

![Server Notifications panel showing ntfy and webhook channels, event routes, active conditions, and recent deliveries.](../images/notifications-settings.png)

## Next steps

- [Sizing and scale](sizing.md) diagnoses `503` and `507` resource errors.
- [Upgrading](upgrading.md) monitors migration verification and readiness.
