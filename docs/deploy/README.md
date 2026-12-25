---
description: Run, configure, secure, back up, replicate, monitor, size and upgrade a Sparkles server.
---

# Deploy

A Sparkles server is one process that owns its data directory. Before it holds important
data, configure access control, verify a restore and monitor readiness. These guides follow
that order.

## Setup

### Deployment options

[Choose between Docker, Kubernetes, NixOS, Home Manager and source builds](choose-a-deployment.md).

### Configuration

[Layer server defaults, dataset settings, sealed secrets and reloads](configure.md).

### Access control

[Require authentication and scope dataset, graph and triple grants](access-control.md)
before exposing the server beyond loopback.

## Data protection

### Backup and restore

[Manage deduplicated repositories, schedule captures and verify restores](backup-and-restore.md).

### Replication

[Follow a primary dataset asynchronously and fail over manually](replication.md).

## Operation

### Monitoring

[Route traffic with readiness probes and collect metrics, traces and audit logs](monitoring.md).

### Sizing and scale

[Size memory profiles, query pools, spill storage and billion-triple hosts](sizing.md).

### Upgrading

[Check on-disk formats, migrate safely and roll back when verification fails](upgrading.md).

## Deeper reference

- [Server operations](../operations/README.md) summarizes operational workflows and recovery limits.
- [Access control and protocols](../server/README.md) covers Fuseki, GraphQL, stored queries and linked data.
- [Deployment reference](../reference/deployment.md) lists server flags and packaging options.
