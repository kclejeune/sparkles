---
description: Configure asynchronous read replicas, control read consistency with minCommit, monitor lag and perform manual failover.
---

# Replication

An asynchronous replica follows one dataset's `main` branch from a primary, keeps the
primary's commit numbers and rejects local writes with `403`. Use replicas to scale reads
or hold a warm standby; failover requires manual promotion.

```mermaid
flowchart TD
    pri["Primary main branch"] -->|"verified capture"| boot["Replica bootstrap"]
    pri -->|"Async commit stream"| rep["Read replica (403 writes)"]
    boot --> rep
    rep -->|"minCommit=N read"| cli["Client"]
    rep -.->|"manual promote"| fork["New UUID + forkedFrom"]
```

## Prerequisites

- Primary dataset with a `replication` grant
  ([replication grants](access-control.md#replication-grants)) or mutual TLS peer certs in
  `--peer-roster-file` or `[[peers]]`.
- HTTPS reachability from replica to primary (or loopback HTTP for local tests).

## Replica lifecycle

A replica fetches a verified capture (generation, history and identity), then long-polls
the primary for new commits.

```sh
sparkles serve --port 3031 --data /srv/replica \
  --replica-of https://primary.example.org:3030 \
  --replicate books \
  --replication-token-file /run/secrets/replication-token
```

Use a TOML file via `--replication-config` to manage multiple settings together. A
primary using mutual TLS configures TLS, client CA verification and the peer roster:

```sh
sparkles serve --port 3030 --data /srv/primary \
  --tls-cert /etc/sparkles/fullchain.pem \
  --tls-key /etc/sparkles/key.pem \
  --tls-client-ca /etc/sparkles/ca.pem \
  --peer-roster-file /etc/sparkles/peers.toml
```

Graph-restricted grants cannot replicate whole generations. See
[replication commands](../USAGE.md#replication) for retention flags and online controls.

## Read consistency

- **Read-your-writes:** pass `minCommit=N` on queries to wait for commit `N`, or receive
  `503 commit-not-visible` on timeout.
- **Exact snapshot:** pass `at=commit:N` to read a retained commit number.
- **Fork detection:** send the original `Sparkles-Dataset-Id` with `minCommit` to spot
  commits missing from a promoted fork.

## Operations and failover

### Health and lag monitoring

- **Single dataset:** `/$/ready/{ds}` returns `503` when paused, disconnected or past lag
  limit.
- **Any ready replica:** `/$/health/replica` succeeds when at least one replica is ready.
- **Status inspection:** **Admin > Replication** or
  [replication status](../API.md#replication) reports role, lag, last contact and known
  replicas.

### Manual failover

Promoting a lagging replica drops unreceived commits from the primary.

1. Stop writes on the primary dataset.
2. Compare head commit numbers on primary and replica.
3. Promote via **Admin > Replication** or the
   [promote command](../USAGE.md#replication).

Promotion mints a new UUID and records the prior UUID in `forkedFrom`. Re-point clients
after verifying key queries.

## Limits

Replication follows one dataset's `main` branch asynchronously and excludes non-`main`
branch families, encrypted captures, continuous archiving, synchronous quorum and
automatic failover ([limitations](../guides-limitations.md),
[backup and restore](backup-and-restore.md)).
