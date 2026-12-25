---
description: Run, configure, secure, back up, replicate, monitor, size and upgrade a Sparkles server.
---

# Deploy

A Sparkles server is one process that owns its data directory. Before it holds data that
matters, it needs access control, a tested restore and a way to report trouble. The pages
below follow that order.

## Setup

### Deployment options

[Run the server](../operations/README.md#deployment) with Docker, Kubernetes, NixOS or
a source build.

### Configuration

[Set server options](../reference/deployment.md) and
[dataset settings](../operations/README.md#settings-and-notifications).

### Access control

[Require authentication and grant access](../server/README.md#access-control-and-security)
before exposing the server beyond loopback.

## Data protection

### Backup and restore

[Schedule backups](../operations/README.md#backups) and
[test a restore](../operations/README.md#test-a-restore).

### Replication

[Follow a primary or promote a replica](../operations/README.md#replication).

## Operation

### Monitoring

[Check readiness](../operations/README.md#startup-and-shutdown) and
[collect metrics, traces and logs](../operations/README.md#observability).

### Sizing and scale

[Set memory limits](../operations/README.md#memory-and-resource-limits). The
[DBpedia report](../benchmarks/dbpedia/RESULTS.md) covers 1.24 billion triples, and the
[memory report](../benchmarks/memory/RESULTS.md) shows what a larger cache buys.

### Upgrading

[Check format compatibility](../operations/README.md#upgrades-and-on-disk-formats) before
starting a new build on existing data.
