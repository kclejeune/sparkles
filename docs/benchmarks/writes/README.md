---
description: Methodology for write and update benchmarks covering serial latency, group commit, concurrent readers and writers and maintenance work.
---

# Writes and updates

The concurrent test sends 50,000 changes from four or sixteen writers to
fresh copies of the 1.05M and 10.5M stores. Six rounds alternate group commit
and individual synchronization on the same Sparkles binary. Both modes wait
for durability before acknowledging. Each run checks distinct, contiguous
commit receipts and the final state.

Compare transactions per second with p99 request latency
at the same scale and writer count. The [serial and mixed tests](RESULTS.md#serial-writes-with-reader-work)
use different traffic. Oxigraph’s default WAL writes omit synchronization
and QLever keeps updates in memory, so their acknowledgements carry different
guarantees.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Write workloads](../../../scripts/bench-writes.py)

The incremental-view gate of the [rewrite gates](../../BENCHMARKING.md#rewrite-gates) records its baseline in [the results](RESULTS.md#incremental-view-gate-baseline). A change to an incremental-view path runs `mise run bench:incr` on forge and compares the record with that baseline through `scripts/bench-gate.py compare`.
