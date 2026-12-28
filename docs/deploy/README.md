---
description: Configure, deploy, secure, back up, replicate, monitor, and upgrade Sparkles locally or on production servers.
---

# Deployment and configuration

Sparkles runs as a single-writer process holding an exclusive lock on its data directory,
serving local workspaces and production servers from the same binary. Start with
configuration to tune memory, settings, and secrets on any host, and configure access
control, verified restores, and readiness probes before storing durable data.

## Configuration and setup

- [Configuration and sizing](configure.md): layer flags, locked settings files, sealed
  secrets, live reloads, memory profiles, and disk spill budgets for local and server hosts.
- [Deployment options](choose-a-deployment.md): select embedded libraries, standalone
  binaries, Docker Compose, Kubernetes Helm, NixOS, or Home Manager.
- [Access control and security](access-control.md): require authentication, terminate TLS,
  scope dataset and triple grants, and restrict outbound requests before leaving loopback.

## Protection and operations

- [Backup, restore, and replication](backup-and-replication.md): capture deduplicated local
  or S3 backups, run restore drills, and stream asynchronous read replicas with manual
  failover.
- [Monitoring and upgrades](monitoring-and-upgrades.md): wire liveness and readiness
  probes, export Prometheus metrics and OpenTelemetry traces, configure alerts, and migrate
  on-disk formats safely.

## Reference

- [Config, flags, and environment](../reference/configuration.md): exhaustive tables of
  server flags, environment variables, packaging values, and config schemas.
- [HTTP and protocol API](../reference/http-api.md): full endpoint, header, and status
  code specifications.
- [Limits and tradeoffs](../reference/limits.md): hard caps, unsupported clustering modes,
  and operational boundaries.
