---
description: Create deduplicated backups on local disk or S3, encrypt repositories, schedule retention and verify restores.
---

# Backup and restore

A backup repository stores deduplicated blobs and commit-pinned manifests on local disk or
S3. A manifest cannot restore without the blobs it references. Keep an independent
recovery key whenever repository encryption is enabled, and verify restores before
relying on any capture or starting an upgrade.

```mermaid
flowchart TD
    db["Live or stopped DB"] --> cap["Commit-pinned manifest + blobs"]
    cap --> repo["Local disk or S3 repository"]
    repo --> ver["Verify (--level restore)"]
    ver --> dst["Restore to fresh directory"]
```

## Backup targets

Choose the capture method that matches whether the server is running and how many datasets
must align.

- **Single dataset on a live server:** use the Backups page in the web UI or send a
  request to `/$/backups/{ds}` with repository JSON. The route returns `202` and a task
  identifier.
- **Multiple datasets or whole server:** publish one atomic run through
  `/$/repositories/{repo}/backups` or `/$/server/backups`.
- **Stopped database:** create a capture directly from disk with the CLI. Pass
  `--server URL` to send the same request to a running server.
- **Cross-repository copies:** replicate verified backups to a second bucket or path with
  `sparkles repo copy`.
- **Fuseki-style dump:** send an empty body to `/$/backups/{ds}` to export N-Quads.

Schedule recurring captures and expiration through
[lifecycle policies](../API.md#lifecycle-policies). For S3 repositories with Object Lock,
save the protected version inventory outside the repository so operators can locate
shadowed keys; see [recovering protected S3 versions](../USAGE.md#recover-protected-s3-versions).

## Encryption and chunking

Optional repository encryption protects manifests and blobs with a caller-managed recovery
key. Test decryption during restore drills rather than trusting configuration alone.
Repository registrations can also enable FastCDC chunking for large vocabularies and
specify S3 storage classes. See
[encrypted repositories](../USAGE.md#encrypted-repositories).

## Restore verification drill

Run this offline exercise in an empty directory with a build that includes the `backup`
feature and `jq` installed. Never point `backup create --loc` at a directory opened by a
running server.

1. Load one triple and verify that the query prints `yes`.

   ```sh
   printf '%s\n' '<https://example.org/book> <https://example.org/title> "First edition" .' > books.nt
   sparkles load --create --loc books books.nt
   query='ASK { <https://example.org/book> <https://example.org/title> "First edition" }'
   sparkles query --loc books "$query"
   ```

2. Capture a backup, save its commit reference and verify that it restores cleanly.

   ```sh
   repo="file://$(pwd -P)/backups"
   sparkles backup create --loc books --repo "$repo" --name first --json > first.json
   ref=$(jq -er '.commit.ref' first.json)
   sparkles backup verify --repo "$repo" first --level restore
   ```

3. Delete the triple from the source database so the query prints `no`.

   ```sh
   sparkles update --loc books 'DELETE DATA { <https://example.org/book> <https://example.org/title> "First edition" }'
   sparkles query --loc books "$query"
   ```

4. Restore into a fresh directory, check integrity and history, and confirm the query
   prints `yes` at the recorded commit.

   ```sh
   sparkles backup restore --repo "$repo" first --to restored --identity new --check full
   sparkles check --loc restored
   sparkles log --loc restored
   sparkles query --loc restored --at "$ref" "$query"
   ```

During real recovery, run application queries and historical reads before switching
traffic. Leave the damaged dataset intact when a check fails, and inspect the
[integrity report](../USAGE.md#checking-a-database).

## Recovery limits

Review what each backup leaves out before planning disaster recovery.

- **Non-`main` branches:** a dataset backup captures one branch, and whole-server backups
  omit non-`main` branches. Back up each branch separately with `--branch` and verify
  restore before deleting its source.
- **History and snapshots:** captures include the current generation only unless
  `--include-history` is passed for a persistent `main` branch.
- **In-memory datasets:** restore as persistent datasets whose history starts at the
  captured head. Full-text indexes rebuild on open; incremental views resume separately.
- **Server-wide restore:** restoring offline into an empty directory places policies,
  registrations, notifications, watches, connections, model settings and embedding
  settings under `restore-paused/` so the server contacts nothing until reviewed.
- **External state:** repository backups omit `secrets.key`, operator-managed files
  (`auth.toml`, backup config and settings), external credentials, repository keys and
  original source data.

For a multi-dataset catalog drill with pinned history and changed grants, see
[catalog recovery](../benchmarks/recovery/README.md#catalog-recovery).

## Next steps

- [Replication](replication.md) keeps a warm asynchronous read replica.
- [Upgrading](upgrading.md) pairs a verified backup with safe format migration.
