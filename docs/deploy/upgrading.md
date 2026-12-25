---
description: Check on-disk format compatibility, migrate databases safely, recover interrupted deletes and roll back failed upgrades.
---

# Upgrading

On-disk index and metadata formats carry explicit versions, and new builds refuse unknown
versions cleanly. Sparkles carries no release compatibility guarantee, so keep the
matching binary, a verified backup and original source data during every upgrade.

```mermaid
flowchart TD
    fmt["Inspect formats + restore drill"] --> chk["migrate --check"]
    chk -->|"supported"| mig["migrate --keep-old (Preserve previous copy)"]
    chk -->|"unsupported"| reload["Dump and reload fresh dir"]
    mig --> ver["sparkles check + /$/ready"]
    ver -.->|"failure"| rb["Roll back to old build + copy"]
```

## Pre-upgrade checks

1. Query `GET /$/server` and inspect the `formats` field.
2. Run a [restore verification drill](backup-and-restore.md#restore-verification-drill)
   with the current build and record its backup manifest reference.
3. Verify free disk fits a second database copy when preserving the old directory.

## Migration procedure

Stop every process holding the database lock before running migration commands.

1. Test compatibility without writing changes.

   ```sh
   sparkles migrate --loc /var/lib/sparkles/databases/books --check
   ```

2. When a build reports an unsupported format without an in-place path, dump with the old
   build and reload into a fresh directory.
3. Migrate while preserving the previous directory copy.

   ```sh
   sparkles migrate --loc /var/lib/sparkles/databases/books --keep-old
   ```

4. Start the new build with `--read-only` (or block writes at the proxy) until readiness,
   integrity and key application-query checks pass.

   ```sh
   sparkles check --loc /var/lib/sparkles/databases/books
   curl -sS -i 'http://127.0.0.1:3030/$/ready/books'
   ```

See [upgrading databases](../USAGE.md#upgrading-databases) for recovery after an
interrupted migration.

## Rollback

Keep both migrated and preserved directories intact if verification fails. Stop the new
build and restart the previous compatible build against the preserved copy; resolve any
interrupted migration before moving directories manually.

## Interrupted deletes and compatibility

Restart the server after an interrupted delete or in-place restore; startup reconciles
from `delete.json` and `config.json`. Keep unclear `.kept-*` or `.replaced-*` directories
and stop all processes before manual recovery. Pin a build whenever scripts rely on exact
JSON fields or exit codes ([API compatibility](../DEVELOPMENT.md#api-compatibility),
[storage limitations](../architecture-limitations.md#storage-and-durability)).
