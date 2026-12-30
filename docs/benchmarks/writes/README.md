---
description: Methodology for write and update benchmarks covering serial latency, group commit, concurrent readers and writers and maintenance work.
---

# Writes and updates

Write benchmarks measure serial commit latency, single-triple churn, group commit throughput, mixed read and write load, maintenance operations, and incremental view updates against the 1.05M and 10.5M synthetic stores under [the reference setup](../reference/README.md).

On the Intel Core i5-13500 reference host, synced 10.5M churn reaches 422 commits/s in the drive's slow NVMe sync state (previous fast-state runs reached 684 commits/s; synced Fuseki reaches 26), 16-writer group commit reaches 18,304 tx/s, and 16 concurrent readers beside one writer hold 2,358 reads/s at 1.05M versus 15.7 for Oxigraph. Unsynced Oxigraph commits faster serially (0.549 to 0.929 ms versus 1.075 to 1.284 ms) and during unpaced mixed writes, while its concurrent read rate drops to 12 to 16 reads/s at 1.05M and zero at 10.5M.

The group-commit test sends 50,000 changes from 4 or 16 writers to fresh store copies across six alternating rounds of group commit and individual synchronization on the same Sparkles binary. Both modes synchronize before acknowledging and verify distinct, contiguous commit receipts and final store state. Compare transactions per second alongside p99 latency at the same scale and writer count.

Cross-engine durability guarantees differ by default. Sparkles and Jena TDB2 synchronize before acknowledgement, Oxigraph writes its RocksDB WAL without synchronizing it, QLever holds updates in memory, and Fluree uses its default commit path.

The incremental-view [rewrite gate](../../BENCHMARKING.md#rewrite-gates) stores its baseline in [the results](RESULTS.md#incremental-view-gate-baseline). Changes to incremental-view paths run `mise run bench:incr` on the reference host and compare against that record with `scripts/bench-gate.py compare`.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Write workloads](../../../scripts/bench-writes.py)

## Paced observations

The in-process HTTP workload runs four sources against a fresh persistent store with group commit at 80 and 400 observations per second for ten seconds each. Sources take turns on a common clock, waiting for each receipt before advancing, while two readers issue 50 single-row queries per second each.

Write p99 includes delay from the scheduled observation time to acknowledgement, and reader p99 and max cover request through response body. The test verifies per-source order, contiguous receipts, and commit and triple counts after reopening. These short runs exercise admission and durability; populated-store comparisons use the mixed-load benchmark.

```sh
mbx test --locked -p sparkles-http --lib timed_observations_with_concurrent_readers -- --ignored --nocapture
```
