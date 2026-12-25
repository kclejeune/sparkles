---
description: Size memory profiles, query pools, disk spill and storage reserves using published measurements up to 1.24 billion triples.
---

# Sizing and scale

Sparkles trades resident memory for query speed through decoded-block caches and streaming
execution while keeping large datasets within bounded RAM. Measure startup allowances with
`--dry-run` before sizing a host or container limit.

```mermaid
flowchart TD
    ram["Available RAM or cgroup cap"] --> cache["Caches (up to 25%)"]
    ram --> pool["Shared query pool"]
    pool --> spill["Bounded disk spill (--spill-dir)"]
    cache --> ret["Retained pool (+ vector/geo)"]
```

## Memory profiles

Sparkles ships a default memory profile for ordinary hosts and a `small` profile for
constrained hosts or containers. Both profiles keep automatic caches together within one
quarter of available memory at startup (the smaller of physical RAM and Linux cgroup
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

Vector and spatial index budgets are added to the retained pool and can exceed physical
RAM unless `--vector-memory-mb` and `--geo-mb` are set on small hosts. Memory profiles
cap caches and query work, not total resident process memory. See
[memory and caches](../USAGE.md#memory-and-caches) for details.

## Published scale measurements

Benchmark results are controlled single-workload measurements rather than production SLAs,
and RSS figures depend on memory mapping versus explicit reads.

### Billion-triple DBpedia

Full English DBpedia (1,237,418,025 lines, 1,014,683,275 distinct triples, 205.9M terms)
ran inside a 14 GiB cap with no swap, an 8 GiB query budget and a 300 s timeout.

- **On-disk index:** `28.7 GiB` for Sparkles, compared with `33.4 GiB` for QLever and
  `69.7 GiB` for Fluree.
- **Post-run RSS:** `4,480 MiB` for Sparkles (memory-mapped clean file pages count toward
  RSS), compared with `1,426 MiB` for QLever (`pread` excludes clean page cache).
- **Throughput:** `1,517 q/s` on `entity-facts-1` and `830 q/s` on `place-births-1` with
  16 clients.

Full timings, host specifications and methodology live in the
[DBpedia results](../benchmarks/dbpedia/RESULTS.md) and the
[memory and disk results](../benchmarks/memory/RESULTS.md) (QLever and Fluree index sizes
and RSS).

### Cache and index sizing

On the 10.5M-triple synthetic workload, the working set touched about 378 MiB of index
blocks. Running with a 256 MiB block cache reached 237 q/s (1,056 ms sum of 28 query
means), matching 1,024 MiB (234 q/s, 1,058 ms), while disabling the cache dropped
throughput to 127 q/s (3,548 ms). See
[memory and disk results](../benchmarks/memory/RESULTS.md) for full sweeps and host
records.

On the 50M-triple DBpedia slice, a single-pass load completed in 24.55 s with 3,229 MiB
peak RSS and a 1.41 GiB on-disk index. See
[DBpedia results](../benchmarks/dbpedia/RESULTS.md) for load comparisons.

## Disk spill and reservations

Queries that exceed their memory budget spill sorted runs and intermediates to disk.

- **Spill encryption:** `--spill encrypted` encrypts temporary files with in-memory keys;
  `--spill off` keeps query data off disk entirely.
- **Spill directory:** place `--spill-dir` on fast local storage. Configure the shared
  space cap and per-query cap with the [memory and caches](../USAGE.md#memory-and-caches)
  flags.
- **Shared reservations:** spill files, staged uploads, local backups, restores and
  storage writes share disk reservations per filesystem, subtracting active writes and the
  highest free-space reserve in use.

Bulk loads reserve space for compressed batches and blank-node spills before writing them.
Ensure free disk covers both index growth and temporary build peaks.

## Diagnosing resource errors

Inspect the HTTP status and response body when requests hit limits under load.

- **`503` with `Retry-After`:** the shared query pool is full; check pool size,
  `--query-admission-wait` and `/$/server/memory`.
- **`503 write-backpressure`:** the write feed is full or an update overlaps an active
  one; wait for `Retry-After`, then resend the same observation.
- **`507` on a query:** an exhausted query budget (such as rows, response bytes, memory
  or spill) named in the response body.
- **`507` on a write:** free disk space or the dataset storage quota is exhausted; check
  with `sparkles quota`.

Run a dry run before deploying limit changes.

```sh
sparkles serve --data /var/lib/sparkles --memory-profile small --dry-run
```

## Next steps

- [Monitoring](monitoring.md) tracks query pool saturation and headroom.
- [Upgrading](upgrading.md) plans disk headroom for side-by-side migrations.
