---
description: Route traffic with liveness and readiness probes, and collect Prometheus metrics, OpenTelemetry traces, audit logs and alerts.
---

# Monitoring

Sparkles separates process liveness from dataset readiness so slow openings do not trigger
restart loops. Pair health probes with Prometheus metrics, OpenTelemetry exports, audit
logs and notification channels.

```mermaid
flowchart TD
    srv["Sparkles server"] --> probes["Liveness and readiness probes"]
    srv --> metrics["Prometheus (/$/metrics) + OTel"]
    srv --> logs["Access (X-Request-Id) + audit logs"]
    srv --> alert["Webhook, ntfy and email alerts"]
```

## Liveness and readiness probes

Send liveness checks to `/$/ping`, which answers as soon as the HTTP listener binds.
Route client traffic using `/$/ready`, which returns `200` only after startup finishes and
every dataset is ready.

```sh
curl -sS 'http://127.0.0.1:3030/$/ping'
curl -sS -i 'http://127.0.0.1:3030/$/ready/books'
```

On a server with authentication enabled, checking a single dataset requires access to
that dataset.

- **HTTP `200`:** the server is ready and `books` is open or idle (an idle dataset opens
  on its first request).
- **HTTP `503`:** startup is incomplete, shutdown is running, any dataset failed to open,
  or `books` itself is opening, failed, paused as a replica or past its lag limit.
- **HTTP `404`:** the dataset does not exist, or the caller lacks a grant on it.

To keep healthy datasets routable when one dataset fails to open, pass
`--ready-ignore-failed` (the failed dataset still answers `503` on its own route). To stop
startup instead when any dataset fails, pass `--require-all-datasets`.

During startup, readiness reports how many bytes of the write-ahead log each dataset has
scanned. A dataset with an unavailable full-text, vector or spatial index reports
`degraded` and continues serving RDF; inspect `degradedIndexes` as a server administrator
before routing search-dependent traffic.

## Graceful shutdown

Drain traffic before stopping the server, then send `SIGTERM` or `SIGINT` and wait for
exit. After `--shutdown-grace` seconds (default `20`), in-flight requests are cancelled,
though a write already committing may finish. Check commit history before retrying an
interrupted write.

## Metrics, traces and logs

Every HTTP response includes an `X-Request-Id` header matching its access log entry.
Administrative operations emit structured audit events under `sparkles::audit`.

- **Prometheus:** `/$/metrics` exposes query, pool, storage and HTTP metrics. Pass
  `--metrics-addr` to serve scrapes on a dedicated listener and `--metrics-fuseki-names`
  to add Fuseki metric names for existing dashboards.
- **OpenTelemetry:** builds with the `otel` feature export traces, metrics and logs, and
  propagate trace context to outbound `SERVICE` and `LOAD` requests. See
  [logging and OpenTelemetry](../ENVIRONMENT.md#logging-and-opentelemetry).
- **Query pool signals:** track admission waits and saturation with
  `sparkles_query_pool_*` metrics, or inspect `/$/server/memory` for live headroom.

## Alerting and watches

Configure webhook, ntfy or email notification channels for backup failures, garbage
collection errors, stale reviews and exhausted token budgets. Each channel maintains an
independent retry queue. Use watches to send email digests when commits alter a selected
entity or ontology subtree. See [sending notifications](../USAGE.md#sending-notifications)
and [watches API](../API.md#watches).

![Server Notifications panel showing ntfy and webhook channels, event routes, active conditions, and recent deliveries.](../images/notifications-settings.png)

## Next steps

- [Sizing and scale](sizing.md) diagnoses `503` and `507` resource errors.
- [Upgrading](upgrading.md) monitors migration verification and readiness.
