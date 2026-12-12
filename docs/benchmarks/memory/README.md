---
description: Methodology for measuring memory and disk usage across index, cache and execution settings.
---

# Memory and disk

On the 10.5M synthetic dataset the cache probe starts a fresh server, runs
28 queries once each and then sends three rounds of 160 concurrent star joins.
It records resident memory after the queries and peak resident memory during
the probe. The full suite measures post-run memory separately. Neither reading
is the index size on disk.

A separate spill comparison runs four queries on 10.5M triples
with eight threads and 4,096-row batches. It compares eager execution with an
unlimited cursor and cursors capped at 16 or 4 MiB. Each run times three rounds
after one warm-up and checks spilled rows against eager results. Bytes written
to disk measure a separate cost from elapsed time.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#engine-comparison)

The [spill default and execution cost records](records/spill-item-93-2026-10-31/README.md)
hold the manual records of the forge runs for roadmap item 93. They list their builds,
configuration and file hashes, and the run catalog does not include them. The
[charged DISTINCT records](records/charged-distinct-2026-11-20/README.md) hold the forge
comparison of DISTINCT before and after its move onto charged buffers in the same way,
and the [conditional merge pair-condition records](records/conditional-merge-atlas-445a7f11/README.md)
hold the quiet `atlas` comparison of `merge_pair_conditions` in forced streaming. The
[conditional merge qualification records](records/conditional-merge-forge-2026-12-01/README.md)
hold the quiet `forge` streamed-to-eager and automatic-mode qualification for eligible
`OPTIONAL` `EXISTS` conditions.
