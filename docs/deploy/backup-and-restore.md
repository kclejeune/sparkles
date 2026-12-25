---
description: Create deduplicated backups on local disk or S3, encrypt repositories, schedule retention and verify restores.
---

# Backup and restore

A backup repository stores deduplicated blobs and commit-pinned manifests on local disk or
S3. Manifests cannot restore without their referenced blobs. Keep an offline copy of any
encryption recovery key, and verify restores before relying on captures or upgrading.

```mermaid
flowchart TD
    db["Live or stopped DB"] --> cap["Commit-pinned manifest + blobs"]
    cap --> repo["Local disk or S3 repository"]
    repo --> ver["Verify (--level restore)"]
    ver --> dst["Restore to fresh directory"]
```

## Backup targets

- **Single live dataset:** use the Backups UI page or send repository JSON to
  `POST /$/backups/{ds}` (returns `202` and a task ID); an empty body emits a Fuseki-style
  N-Quads dump.
- **Multiple datasets or server:** publish one atomic run via
  `/$/repositories/{repo}/backups` or `/$/server/backups`.
- **Stopped database:** capture directly from disk with the CLI, or pass `--server URL`
  to target a live server.
- **Cross-repository copy:** replicate verified captures with `sparkles repo copy`.

Schedule captures and expiry with [lifecycle policies](../API.md#lifecycle-policies). On
S3 Object Lock buckets, keep the protected version inventory outside the repository
([Object Lock recovery](../USAGE.md#recover-protected-s3-versions)).

## Encryption and chunking

Optional encryption protects manifests and blobs with a caller-managed recovery key
(verify decryption during drills). Repository registrations also support FastCDC chunking
and S3 storage classes ([encrypted repositories](../USAGE.md#encrypted-repositories)).
KMS, Vault and `age` key integrations remain unavailable.

## Restore verification drill

Run this offline drill in an empty directory with a `backup`-enabled build and `jq`. Never
point `backup create --loc` at a directory held by a live server.

1. Load one triple and verify the query prints `yes`.

   ```sh
   printf '%s\n' '<https://example.org/book> <https://example.org/title> "First edition" .' > books.nt
   sparkles load --create --loc books books.nt
   query='ASK { <https://example.org/book> <https://example.org/title> "First edition" }'
   sparkles query --loc books "$query"
   ```

2. Capture a backup, record its commit reference and verify restore integrity.

   ```sh
   repo="file://$(pwd -P)/backups"
   sparkles backup create --loc books --repo "$repo" --name first --json > first.json
   ref=$(jq -er '.commit.ref' first.json)
   sparkles backup verify --repo "$repo" first --level restore
   ```

3. Delete the triple so the query prints `no`.

   ```sh
   sparkles update --loc books 'DELETE DATA { <https://example.org/book> <https://example.org/title> "First edition" }'
   sparkles query --loc books "$query"
   ```

4. Restore to a fresh directory, verify integrity and confirm `yes` at the captured commit.

   ```sh
   sparkles backup restore --repo "$repo" first --to restored --identity new --check full
   sparkles check --loc restored
   sparkles log --loc restored
   sparkles query --loc restored --at "$ref" "$query"
   ```

During real recovery, run application queries and historical reads before switching
traffic. Leave damaged datasets intact on failure and inspect the
[integrity report](../USAGE.md#checking-a-database).

## Recovery limits

- **Non-`main` branches:** dataset backups capture one branch and whole-server backups
  omit non-`main` branches. Back them up with `--branch` before deleting the source.
- **History and snapshots:** current generation only unless `--include-history` is set on
  a persistent `main` branch.
- **In-memory datasets:** restore as persistent stores starting at the captured head;
  full-text indexes rebuild on open and views resume separately.
- **Server-wide restore:** offline restore places policies, registrations, notifications,
  watches, connections, model and embedding settings under `restore-paused/` until reviewed.
- **External state:** omits `secrets.key`, operator files (`auth.toml`, backup config,
  settings), external credentials, repository keys and source files.

For a multi-dataset drill with pinned history and changed grants, see
[catalog recovery](../benchmarks/recovery/README.md#catalog-recovery).

## Next steps

- [Replication](replication.md) keeps a warm asynchronous read replica.
- [Upgrading](upgrading.md) pairs a verified backup with format migration.
