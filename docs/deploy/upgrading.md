---
description: Check on-disk format compatibility, migrate databases safely, recover interrupted deletes and roll back failed upgrades.
---

# Upgrading

On-disk index and metadata formats carry explicit versions, and a new build rejects any
version it does not understand. Sparkles carries no released compatibility guarantee yet, so
keep the matching binary, a verified backup and original source data whenever upgrading a
database.

```mermaid
flowchart LR
    fmt["Inspect formats + restore drill"] --> chk["migrate --check"]
    chk -->|"supported"| mig["migrate --keep-old (Preserve previous copy)"]
    chk -->|"unsupported"| reload["Dump and reload fresh dir"]
    mig --> ver["sparkles check + /$/ready"]
    ver -.->|"failure"| rb["Roll back to old build + copy"]
```

## Pre-upgrade checks

Before touching production data, confirm which formats the running server uses and verify
that a current backup restores cleanly.

1. Query `GET /$/server` and inspect the `formats` field.
2. Run a [restore verification drill](backup-and-restore.md#restore-verification-drill)
   using the current build and record the backup manifest reference.
3. Confirm free disk space can hold a second copy of the database if keeping the old
   directory side by side.

## Migration procedure

Stop every process that holds the database lock before running migration commands.

1. Test compatibility without modifying files.

   ```sh
   sparkles migrate --loc /var/lib/sparkles/databases/books --check
   ```

2. If the new build reports an unsupported format without an in-place migration path, dump
   the dataset using the old compatible build and reload it into a fresh directory.
3. Run the migration while preserving the previous directory copy.

   ```sh
   sparkles migrate --loc /var/lib/sparkles/databases/books --keep-old
   ```

4. Start the new build with `--read-only` (or block writers at the proxy) until readiness,
   integrity checks and key application queries pass.

   ```sh
   sparkles check --loc /var/lib/sparkles/databases/books
   curl -sS -i 'http://127.0.0.1:3030/$/ready/books'
   ```

See [upgrading databases](../USAGE.md#upgrading-databases) for migration flags and
recovery steps after an interrupted migration.

## Rollback

If verification fails, keep both the migrated and preserved directories intact. Stop the
new build and restore service using the compatible previous build with the verified
pre-upgrade copy. Resolve any interrupted migration before attempting a restore or moving
directories by hand.

## Interrupted deletes and compatibility

Restart the server after an interrupted dataset delete or in-place restore. Startup
reconciles the catalog from `delete.json` and `config.json`. Keep any `.kept-*` or
`.replaced-*` directory whose state is unclear, and stop every process using the
database before manual recovery.

For HTTP routes, CLI flags and library contracts, pin a build when scripts depend on exact
JSON fields or exit codes. See the [API compatibility policy](../DEVELOPMENT.md#api-compatibility)
and [compatibility boundaries](../CAPABILITIES.md#compatibility-boundaries).
