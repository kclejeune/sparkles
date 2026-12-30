---
description: Methodology for measuring memory and disk usage across index, cache and execution settings.
---

# Memory and disk

These measurements separate index size on disk, resident server memory (`VmRSS` and peak `VmHWM`), decoded block-cache budgets, streaming versus eager execution, disk spill, and HTTP and backup compression. Runs use the 1.05M and 10.5M synthetic datasets and full DBpedia under the [reference setup](../reference/README.md#setup). Cache probes run all 28 queries once plus three rounds of 160 concurrent star joins on a fresh server, and spill checks verify identical rows across 16 MiB and 4 MiB budgets ([spill records](records/spill-item-93-2026-10-31/README.md)).

On the Intel Core i5-13500 reference host at 10.5M triples, Sparkles' index takes 287 MiB on disk (QLever 276 MiB) with 780 MiB post-run RSS, and a 256 MiB block cache matches the 1 GiB default within 1%. QLever uses less peak RSS under 16 concurrent readers (939 vs 1,339 MiB), and disabling Sparkles' block cache lowers RSS to 304 MiB at 3.4x latency.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#engine-comparison)

## External sort audit

The [external sort measurements](RESULTS.md#external-sort-memory) use the [X19 allocator](../../specs/X19-charged-buffers/SPEC.md#the-audit) on a 32 GiB Intel Core i7-12800H workstation. The native `OrderBy` node spills under a 2 MiB query budget, sorting 20,000 distinct names in descending order and serving 257 rows after an offset of 17,000. The audit takes the third run to exclude initial index cache fills, and an injected checksum failure on the first read isolates the peak through run writing and reader setup before any merge keys decode.

The sparse fixture loads 8,192 names into a mapped, front-coded vocabulary with unselected literals separating the two ranges by more than 16 MiB. Because the first run spans more than 4 KiB per selected key, I/O hints cause the decoder to build a prefetch block list subject to the same heap limits as key reconstruction.

Run the audit with the workspace test profile:

```sh
AUDIT_PRINT=1 mbx test -p sparkles-core --test heap_audit spilled_sort -- --nocapture
```

Repeat with `AUDIT_REALLOC=exact` to count in-place growth at the new allocation size alone. The budget sweep checks every output key against the descending sequence at each step and requires the sort to spill.

## Footprint checks

- **Server RSS:** synthetic runs keep the same 1.05M and 10.5M inputs, CPU placement, allocator, thread count, and memory limit across repetitions. After a fresh server stands idle for two seconds, the [RSS probe](../../../scripts/rss-probe.sh) records total, anonymous, file-backed, and shared resident pages at startup and after the query mix. The idle target is at most 1.5x the matching Oxigraph process, with server cache counters recorded separately from resident pages to exclude allocator slack.
- **Python bindings:** fresh processes run the bindings read workload on the same input. Peak RSS targets staying within 1.1x of `pyoxigraph` with each query inside the benchmark tie band.
- **Full-text indexes:** runs record logical file bytes after a checkpoint and idle merge at both scales with matching predicates, analyzers, and position settings. Reference sizes are 13.1 MB and 122.5 MB; smaller indexes must preserve phrase answers and keep hit decoding within 5% of reference time.
