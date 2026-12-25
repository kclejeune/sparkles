---
description: Size memory profiles, query pools, disk spill and storage reserves using published measurements up to 1.24 billion triples.
---

# Sizing and scale

Sparkles trades resident memory for query speed through decoded-block caches and streaming
execution within bounded RAM. Run `--dry-run` before sizing a host or container cap.

```mermaid
flowchart TD
    ram["Available RAM or cgroup cap"] --> cache["Caches (up to 25%)"]
    ram --> pool["Shared query pool"]
    pool --> spill["Bounded disk spill (--spill-dir)"]
    cache --> ret["Retained pool (+ vector/geo)"]
```

## Memory profiles

Sparkles provides `default` and `small` memory profiles. Both profiles cap automatic
caches combined within 25% of startup memory (the lower of physical RAM and Linux cgroup
limits, assuming 512 MiB when unknown).

| Automatic upper limit | `default` profile | `small` profile |
|---|---:|---:|
| Block cache | 1024 MiB | 256 MiB |
| Result cache | 256 MiB | 64 MiB |
| SERVICE cache | 64 MiB | 16 MiB |
| History cache | 512 MiB | 128 MiB |
| Derived-table cache | 256 MiB | 64 MiB |
| Single-query memory | 8192 MiB | 1024 MiB |
| Shared query pool | Half left after caches | Same, capped at 2048 MiB |

Vector and spatial budgets add onto the retained pool and can exceed physical RAM
unless `--vector-memory-mb` and `--geo-mb` are set on small hosts. Profiles cap caches and
query work, not total RSS ([memory and caches](../USAGE.md#memory-and-caches)).

## Published scale measurements

These single-workload benchmark runs are not production SLAs, and RSS depends on memory
mapping versus explicit reads.

### Billion-triple DBpedia

Full English DBpedia (1,237,418,025 lines, 1,014,683,275 distinct triples, 205.9M terms)
ran inside a 14 GiB cap, no swap, 8 GiB query budget and 300 s timeout:

- **On-disk index:** `28.7 GiB` Sparkles vs `33.4 GiB` QLever and `69.7 GiB` Fluree.
- **Post-run RSS:** `4,480 MiB` Sparkles (`mmap` counts clean page cache) vs `1,426 MiB`
  QLever (`pread` excludes it).
- **Throughput:** `1,517 q/s` (`entity-facts-1`) and `830 q/s` (`place-births-1`) at 16
  clients.

See [DBpedia results](../benchmarks/dbpedia/RESULTS.md) and
[memory and disk results](../benchmarks/memory/RESULTS.md).

### Cache and load sizing

On the 10.5M-triple synthetic set (~378 MiB working set), a 256 MiB block cache matched
1,024 MiB (237 q/s and 1,056 ms versus 234 q/s and 1,058 ms), while disabling it dropped
throughput to 127 q/s (3,548 ms). A 50M-triple DBpedia slice loaded in 24.55 s with
3,229 MiB peak RSS and 1.41 GiB index ([memory results](../benchmarks/memory/RESULTS.md),
[DBpedia results](../benchmarks/dbpedia/RESULTS.md)).

## Disk spill and reservations

- **Spill modes:** `--spill encrypted` uses in-memory keys and `--spill off` keeps query
  data off disk. Place spill files on fast local storage via the spill directory flag
  ([memory and caches](../USAGE.md#memory-and-caches)).
- **Shared reservations:** spill, staged uploads, local backups, restores and writes share
  per-filesystem reservations subtracting active writes and the highest free-space reserve.
  Bulk loads reserve batch and blank-node spill space before writing, so ensure free disk
  covers index growth and temporary build peaks.

## Diagnosing resource errors

- **`503` with `Retry-After`:** query pool full; inspect `--query-admission-wait` and
  `/$/server/memory`.
- **`503 write-backpressure`:** write feed full or overlapping update; wait `Retry-After`
  and resend the same observation.
- **`507` on query:** exhausted query budget (rows, response bytes, memory or spill) named
  in the body.
- **`507` on write:** free disk space or storage quota exhausted; check `sparkles quota`.

Check computed limits with a dry run before deploying changes.

```sh
sparkles serve --data /var/lib/sparkles --memory-profile small --dry-run
```

## Next steps

- [Monitoring](monitoring.md) tracks query pool saturation and headroom.
- [Upgrading](upgrading.md) plans disk headroom for side-by-side migrations.
