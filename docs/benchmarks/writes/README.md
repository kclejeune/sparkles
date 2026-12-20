---
description: Methodology for write and update benchmarks covering serial latency, group commit, concurrent readers and writers and maintenance work.
---

# Writes and updates

Write benchmarks measure serial commit latency, single-triple churn, group commit throughput, mixed read/write load, maintenance operations and incremental view updates against the 1.05M and 10.5M synthetic stores. General host, warmup and answer-check rules live in [the reference setup](../reference/README.md).

The concurrent group-commit test sends 50,000 changes from four or sixteen writers to fresh store copies across six alternating rounds of group commit and individual synchronization on the same Sparkles binary. Both modes synchronize before acknowledging and verify distinct, contiguous commit receipts and final store state. Compare transactions per second alongside p99 latency at the same scale and writer count.

Cross-engine durability guarantees differ by default. Sparkles and Jena TDB2 synchronize before acknowledgement, Oxigraph writes its RocksDB WAL without synchronizing it, QLever holds updates in memory and Fluree uses its default commit path.

The incremental-view [rewrite gate](../../BENCHMARKING.md#rewrite-gates) stores its baseline in [the results](RESULTS.md#incremental-view-gate-baseline). Changes to incremental-view paths run `mise run bench:incr` on `forge` and compare against that record with `scripts/bench-gate.py compare`.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Write workloads](../../../scripts/bench-writes.py)

## Paced observations

The in-process HTTP workload runs four sources against a fresh persistent store
with group commit at each offered rate. Sources take turns on a common clock at
80 and 400 observations per second for ten seconds each. Each source waits for
its receipt before advancing. Two readers each issue 50 single-row queries per
second. The write p99 includes delay from the scheduled observation time to
acknowledgement. The reader p99 and maximum cover request through response body.
The test checks per-source order, contiguous receipts, and the commit and triple
counts after reopening. These short runs exercise admission and durability.
Comparisons on the populated synthetic stores use the mixed-load benchmark.

```sh
mbx test --locked -p sparkles-http --lib timed_observations_with_concurrent_readers -- --ignored --nocapture
```
