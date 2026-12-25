---
description: Run, configure, secure, back up, replicate, monitor, size and upgrade a Sparkles server.
---

# Deploy

A Sparkles server is one process holding an exclusive lock on its data directory. Before
storing durable data, configure access control, verify a restore and enable readiness
monitoring.

## Setup

### Deployment options

[Select Docker, Compose, Kubernetes Helm, NixOS, Home Manager or source builds](choose-a-deployment.md).

### Configuration

[Layer flags, locked settings files, sealed secrets and live reloads](configure.md).

### Access control

[Enable authentication and scope dataset, graph and triple grants](access-control.md)
before exposing the server past loopback.

## Data protection

### Backup and restore

[Run deduplicated local or S3 backups, encrypt repositories and verify restores](backup-and-restore.md).

### Replication

[Follow a primary dataset asynchronously and promote manually on failover](replication.md).

## Operation

### Monitoring

[Route traffic with readiness probes and collect metrics, traces and alerts](monitoring.md).

### Sizing and scale

[Budget memory profiles, query pools, spill storage and billion-triple hosts](sizing.md).

### Upgrading

[Verify format versions, migrate side by side and roll back safely](upgrading.md).

## Deeper reference

- [Server operations](../operations/README.md) summarizes operational workflows and limits.
- [Access control and protocols](../server/README.md) covers Fuseki, GraphQL, stored queries and linked data.
- [Deployment reference](../reference/deployment.md) lists server flags and packaging options.
