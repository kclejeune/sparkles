# F05: Backup repositories (incremental backup, restore, policies, GC)

> **Status:** implemented (Phases 1–2 and server, transfer and history completion; later encryption phases in F11)

Per-dataset, multi-dataset and whole-server repository backups, offline catalog restore, verification, verified repository copy, remote CLI operations, optional retained generation history and lifecycle policies are available, with optional encrypted repositories through F11. Backups and persistent clones carry view definitions, which come back paused, and restored catalog runs quarantine external integrations and dataset embedding settings under `restore-paused/`. The [Object Lock recovery commands](../../USAGE.md#recover-protected-s3-versions)
and [admin routes](../../API.md#protected-s3-versions) export, check and restore
external inventories of protected S3 versions under item 1336.

In-memory clones of views remain under item 401, FastCDC default-on and reserved repository-zstd decisions under item 1755, and later encryption phases under item 65.

## Documents

* [Design and acceptance](SPEC.md).
* [Delivery record](OUTCOME.md).
* [Provenance](PROVENANCE.md).

## User guides

[API: Backup repositories](../../API.md#backup-repositories) ·
[Usage: Backup repositories](../../USAGE.md#backup-repositories) ·
[Features](../../operations/README.md#operations) ·
[Benchmarks: Backup repositories](../../benchmarks/writes/RESULTS.md#backup-repositories-105m-triples)

The [roadmap](../../ROADMAP.md#completion-paths-for-partially-complete-specs)
tracks remaining work. The delivery record preserves the detailed phase history.
