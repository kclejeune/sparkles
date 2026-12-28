---
description: Create deduplicated local or S3 backups, run verified restores, and stream asynchronous read replicas with manual failover.
---

# Backup, restore, and replication

Sparkles protects durable data with deduplicated, commit-pinned backups to local disk or
S3 and scales read throughput with asynchronous primary-to-replica streaming. Verify a
full restore before trusting any capture or starting an upgrade, and keep offline copies
of every repository encryption key.

## Backup targets and encryption

A backup repository stores content-addressed blobs beside commit-pinned manifests; a
manifest cannot restore without its referenced blobs. Repositories run on local disk or S3
buckets (with optional FastCDC chunking and storage classes) and support encryption using
caller-managed recovery keys. KMS, Vault, and `age` integrations are not supported. On S3
Object Lock buckets, keep the protected version inventory outside the repository.

![Shared generation lifecycle showing how snapshot pins, linked branches, and backup leases hold immutable base generations on disk](../images/generations-branches-backups.svg)

Manage repositories, policies, and live captures over HTTP or in **Admin > Backups**
(`/ui/admin/backups`):

```http
POST /api/v1/datasets/{ds}/backups
POST /api/v1/server/backups/repositories/{repo}/backups
POST /api/v1/server/backups
POST /api/v1/datasets/{ds}/backups/{repo}/{backup}/restore
POST /api/v1/server/backups/policies
```

Posting repository JSON to the dataset backup route queues a deduplicated capture and
returns status 202 with a task ID; use `POST /api/v1/datasets/{ds}/dumps` (or the Fuseki
compatibility route `POST /$/backups/{ds}` with an empty body) for a compressed N-Quads
dump:

```sh
curl -sS -X POST -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"repository":"primary-s3","name":"nightly"}' \
  https://sparql.example.org/api/v1/datasets/books/backups
```

Use the standalone CLI for stopped databases, offline verification, and cross-repository
copies (`backup repo copy`). Never point a local backup command (`--store`) at a
data directory held by a running server.

## Restore verification drill

Run this offline drill in an empty directory with a `backup`-enabled build and `jq` to
confirm capture, verification, and point-in-time recovery.

1. Load one triple and verify the query returns `yes`.

   ```sh
   printf '%s\n' '<https://example.org/book> <https://example.org/title> "First edition" .' > books.nt
   sparkles load --create --store books books.nt
   query='ASK { <https://example.org/book> <https://example.org/title> "First edition" }'
   sparkles query --store books "$query"
   ```

2. Capture a backup, record its commit reference, and verify restore integrity.

   ```sh
   repo="file://$(pwd -P)/backups"
   sparkles backup create --store books --repo "$repo" --name first --format json > first.json
   ref=$(jq -er '.commit.ref' first.json)
   sparkles backup verify --repo "$repo" first --level restore
   ```

3. Delete the triple so the query returns `no`.

   ```sh
   sparkles update --store books 'DELETE DATA { <https://example.org/book> <https://example.org/title> "First edition" }'
   sparkles query --store books "$query"
   ```

4. Restore to a fresh directory, run full integrity checks, and confirm `yes` at the
   captured commit.

   ```sh
   sparkles backup restore --repo "$repo" first --to restored --identity new --check full
   sparkles dataset verify --store restored
   sparkles query --store restored --at "$ref" "$query"
   ```

During real recovery, run representative application queries and historical reads before
routing traffic, and leave damaged directories intact if integrity checks fail.

## Backup scope and exclusions

- **Non-`main` branches:** dataset backups capture one branch at a time, and whole-server
  backups omit non-`main` branches; capture needed branches with `--branch` before
  removing the source.
- **History and snapshots:** captures include the current generation only unless
  `--include-history` is set on a persistent `main` branch.
- **In-memory datasets and views:** in-memory datasets restore as persistent stores at the
  captured head; full-text indexes rebuild on open and incremental views resume
  separately.
- **Server-wide restore safety:** offline server restores place policies, registrations,
  notifications, watches, connections, and model settings under `restore-paused/` until
  reviewed.
- **Excluded keys and operator files:** backups omit `secrets.key`, operator files
  (`auth.toml`, `backup.toml`, `settings.json`), external credentials, and repository
  encryption keys.

### Dataset configuration and recovery

A dataset backup includes its runtime settings. This includes the RDFS setting and
uploaded schema, query reasoning, assistant, temporal, paths, forms, ontology imports,
ingest and backup notification settings. Those files return to their active paths.
A dataset manifest requires `dataset-config/1` only when it contains one or more of the
fourteen additional files. Replication keeps its own file selection.

Standalone, multi-dataset and server restores put `git-sync.json`, `graphrag.json`,
`memory.json` and `ontology-classify.json` under `restore-paused/` inside each restored
dataset. The `quarantined` list in the restore report and each dataset's `restore.json`
identifies files to review. With the server stopped, check destinations, credentials and
job policies before moving a selected file back to the dataset root. Git sync
settings require an integer `formatVersion` and must fit within 1 MiB.

Restore removes embedding providers from the active `vector.json` before the
first open. Existing vector indexes remain searchable. A standalone restore keeps
the original file in the dataset's `restore-paused/vector.json`. A server or
multi-dataset restore keeps it under `restore-paused/databases/NAME/vector.json`
in the catalog. Review the provider and restore its model configuration before
reinstating the original file.

Whole-server runs require `config-provenance/1` for a checked advisory blob. The local
inspection command shows the recovery checklist and the known configuration facts.

```sh
sparkles backup show RUN --repo REPO --format json
```

Online captures record the accepted generation, counts of declarations and locks,
policy flags and fingerprints of keys that open the captured sealed values.
The configuration digest covers selected access flags, limits, timeouts and index
defaults. It excludes paths, credentials and URLs. A live capture fails if the
key set changes during capture or a sealed value has no matching key.
Offline captures mark unavailable facts as unknown. The checklist warns
when the Sparkles version or platform differs. Restore never installs the provenance
file. Keep deployment inputs and historical keys separately.

### Restore on a mounted volume

Mount a writable volume at a parent such as `/data`. Leave the target child absent.
For a fresh catalog, inspect the restore checklist before starting the server.

```sh
sparkles backup restore-server RUN --repo REPO --data-dir /data/catalog
sparkles serve --data-dir /data/catalog
```

A standalone dataset follows the same layout.

```sh
sparkles backup restore NAME --repo REPO --to /data/books
```

The staging directory and target share a parent on the volume. A single rename
publishes the checked directory and Sparkles syncs its parent. The mount root and
`lost+found` stay in place. If the parent sync fails after the rename, the complete
child remains visible and its durability is uncertain. Check it before retrying.
Preserve an existing root layout until its data has been migrated. Use regular configuration files inside
the data directory and mount external declarations separately.

## Replication

An asynchronous replica follows one dataset's `main` branch from a primary, preserves the
primary's commit numbers, and rejects local writes with `403`. The follower bootstraps
from a verified primary capture (generation, history, and identity) and then long-polls
the primary for new commits over HTTPS (or loopback HTTP for local testing).

### Primary and follower setup

The primary requires either a whole-dataset `replication` grant
([Access control and security](access-control.md)) or mutual TLS peer certificates in
`--peer-roster-file`. Start a follower against the primary, or pass `--replication-config`
for multi-dataset TOML settings:

```sh
sparkles serve --port 3031 --data-dir /srv/replica \
  --replica-of https://primary.example.org:3030 \
  --replicate books \
  --replication-token-file /run/secrets/replication-token
```

Callers needing read-your-writes consistency pass `minCommit` (or the
`Sparkles-Min-Commit` header) to wait until the requested commit applies, receiving
`503 commit-not-visible` on timeout. Pair that request with `Sparkles-Dataset-Id` to
detect commits missing after a promoted fork.

### Lag monitoring and manual failover

Inspect replication status, health probes, and role transitions over HTTP or in
**Admin > Replication** (`/ui/admin/replication`):

```http
GET  /api/v1/datasets/{ds}/replication
GET  /api/v1/datasets/{ds}/ready
GET  /api/v1/server/health/replica
POST /api/v1/datasets/{ds}/replication/promote
POST /api/v1/datasets/{ds}/replication/demote
POST /api/v1/datasets/{ds}/replication/reseed
```

Single-dataset readiness returns status 503 when a replica is paused, disconnected, or
past its configured lag limit, and the replica health endpoint succeeds when at least one
replica is ready.

Failover is manual because promoting a lagging replica drops unreceived commits from the
primary. Stop writes on the primary (or call the demote endpoint), confirm head commit
numbers match, and promote the replica:

```sh
curl -sS -X POST -H "Authorization: Bearer $TOKEN" \
  'https://replica.example.org:3031/api/v1/datasets/books/replication/promote?catchUp=10'
```

Promotion mints a new dataset UUID and records the prior UUID in `forkedFrom`. Replication
excludes non-`main` branches, encrypted captures, synchronous quorum, and automatic
failover ([Limits and tradeoffs](../reference/limits.md)).

## Reference

- **CLI backup and replication commands:** [CLI reference](../reference/cli.md) documents
  `sparkles backup`, `sparkles backup repo`, and `sparkles server replication`.
- **Backup and replication routes:** [HTTP and protocol API](../reference/http-api.md)
  covers repository registration, lifecycle policies, and capture headers.
- **Health and upgrades:** [Monitoring and upgrades](monitoring-and-upgrades.md) pairs
  verified backups with readiness probes and format migrations.
