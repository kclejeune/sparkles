---
description: Configure asynchronous read replicas, control read consistency with minCommit, monitor lag and perform manual failover.
---

# Replication

An asynchronous replica follows one dataset's `main` branch from a primary server,
preserves the primary's commit numbers and refuses local writes with `403`. Use replicas
to scale read traffic or maintain a warm standby; failover requires manual promotion.

```mermaid
flowchart LR
    pri["Primary main branch"] -->|"verified capture"| boot["Replica bootstrap"]
    pri -->|"Async commit stream"| rep["Read replica (403 on writes)"]
    boot --> rep
    rep -.->|"manual promote"| fork["New UUID + forkedFrom"]
```

## Prerequisites

- A primary dataset with verified backup or capture access.
- Either a user grant allowing whole-dataset `read` access on the `replication` endpoint
  (see [replication grants](access-control.md#replication-grants)), or mutual TLS peer
  certificates listed in `--peer-roster-file` or `[[peers]]`.
- Network reachability from the replica to the primary over HTTPS (or loopback HTTP for
  local tests).

## Replica lifecycle

A replica bootstraps from a verified capture or backup containing the dataset generation,
history and identity, then long-polls the primary for new commits.

```sh
sparkles serve --data /var/lib/sparkles-replica --host 0.0.0.0 --port 3031 \
  --auth-config /etc/sparkles/auth.toml \
  --peer-roster-file /etc/sparkles/peers.toml
```

Graph-restricted grants cannot replicate because replicas copy whole generations and
commits. See [replication commands](../USAGE.md#replication) for bootstrap and follow
CLI syntax.

## Read consistency

Clients can request an exact commit or wait for a recent write to arrive on the replica.

- **Read-your-writes:** pass `minCommit=N` on a query request. The replica answers once it
  reaches commit `N`, or returns `503 commit-not-visible` when its wait times out.
- **Exact snapshot:** pass `at=commit:N` to read a specific retained commit number.
- **Fork detection:** send the original `Sparkles-Dataset-Id` header with `minCommit` so
  clients detect commits missing from a promoted fork.

## Operations and failover

### Health and lag monitoring

Readiness routes expose replica state to load balancers and operators.

- **Single dataset:** `/$/ready/{ds}` returns `503` while the replica is paused, has not
  reached its primary or exceeds its lag limit.
- **Any ready replica:** `/$/health/replica` returns success when at least one replica is
  ready.
- **Status inspection:** check [replication status](../API.md#replication) for current lag
  and last contact timestamp.

### Manual failover

Failover is manual, and promoting a lagging replica loses commits that have not arrived
from the primary.

1. Stop writes on the primary dataset.
2. Compare the head commit numbers on the primary and the replica.
3. Promote the replica using the [replication promote command](../USAGE.md#replication).

Promotion mints a new dataset UUID and records the previous UUID in `forkedFrom`. Re-point
clients after verifying key application queries against the promoted dataset.

## Limits

Replication follows one dataset's `main` branch asynchronously. It excludes non-`main`
branch families, encrypted captures, continuous archiving, synchronous quorum and
automatic failover. See [feature limitations](../guides-limitations.md) and
[backup and restore](backup-and-restore.md) for complementary protection.
