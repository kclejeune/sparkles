---
description: Methodology for measuring memory and disk usage across index, cache and execution settings.
---

# Memory and disk

These measurements separate index size on disk, resident server memory (`VmRSS` and peak `VmHWM`), decoded block-cache budgets, streaming versus eager execution, disk spill, and HTTP and backup compression on the 1.05M and 10.5M synthetic datasets and full DBpedia under the [reference setup](../reference/README.md#setup). Cache probes run all 28 queries once plus three rounds of 160 concurrent star joins on a fresh server, and spill checks verify identical rows across 16 MiB and 4 MiB budgets ([spill records](records/spill-item-93-2026-10-31/README.md)).

On Forge at 10.5M triples, Sparkles' index takes 287 MiB on disk (QLever 276 MiB) with 780 MiB post-run RSS, and a 256 MiB block cache matches the 1 GiB default within 1%. QLever uses less peak RSS under 16 concurrent readers (939 vs 1,339 MiB), and disabling Sparkles' block cache lowers RSS to 304 MiB at 3.4x latency.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#engine-comparison)

## External sort audit

The [external sort measurements](RESULTS.md#external-sort-memory) use the
[X19 allocator](../../specs/X19-charged-buffers/SPEC.md#the-audit) on `wally`.
The native `OrderBy` node must spill under a 2 MiB query budget. It sorts
20,000 distinct names in descending order and also serves 257 rows after
an offset of 17,000. The audit takes the third run to exclude initial index
cache fills. An injected checksum failure on the first read isolates the
peak through run writing and reader setup, before any merge keys decode.

The sparse fixture loads 8,192 names into a mapped, front-coded vocabulary.
Unselected literals separate the two ranges of names by more than 16 MiB.
The first run spans more than 4 KiB per selected key, so with I/O hints
enabled the decoder builds a list of blocks to prefetch. The same heap limits
apply to this list and to key reconstruction.

Run `AUDIT_PRINT=1 mbx test -p sparkles-core --test heap_audit spilled_sort -- --nocapture`
with the workspace test profile. Repeat with `AUDIT_REALLOC=exact` to count
in-place growth at the new allocation size alone. The budget sweep checks
every output key against the known descending sequence at each successful
step and requires the sort itself to spill.

## Footprint checks

The synthetic comparison uses the same 1.05M and 10.5M input files, CPU placement,
allocator, thread count and memory limit for each repetition. A fresh server stands
idle for two seconds after readiness. The [RSS probe](../../../scripts/rss-probe.sh)
records total, anonymous, file-backed and shared resident pages at startup and after
the query mix. The idle target at each scale is at most 1.5 times the matching
Oxigraph process. Cache occupancy comes from the server counters and excludes
allocator slack. The comparison records those counters separately from resident pages.

The Python comparison uses fresh processes for the bindings read workload on the
same input. Peak RSS should stay within 1.1 times pyoxigraph with each query inside
the benchmark tie band. Full-text runs record logical file bytes after a checkpoint
and idle merge at both scales, with the same indexed predicates, analyzers and
position settings. The reference sizes are 13.1 MB and 122.5 MB. A smaller index must
preserve phrase answers and keep hit decoding within 5% of the reference time.
