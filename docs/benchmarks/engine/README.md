---
description: Methodology for engine feature and overhead benchmarks across query execution, planning, serialization and index features.
---

# Engine features and overheads

This Sparkles-only suite isolates individual query-engine optimizations, result serialization, cardinality estimation, vocabulary codecs, and per-request instruction counts on the 10.5M synthetic workload. Each run checks answer parity and records changes above 25% in HTTP latency or throughput when a switch is disabled (its `filter_id_ranges` row predates removing that switch).

Disabling `decorrelate_exists` slows `exists-join` by 196x (2,835.7 vs 14.5 ms), and disabling `batched_join` drops 16-client throughput from 242 to 112 q/s. The [serialization study](RESULTS.md#the-cost-of-result-serialization) separates server execution, client wall time, and instructions per request without ranking external engines.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#engine-comparison)

Two [rewrite gates](../../BENCHMARKING.md#rewrite-gates) record their baselines in [the results](RESULTS.md#rewrite-gate-baselines). These are the W3C suites under streaming execution and the instruction counts of vocabulary scans and WAL replay. A change to an executor, a vocabulary reader or the WAL reader runs `mise run test:w3c:streaming` or `mise run bench:insn` and compares the record with the baseline through `scripts/bench-gate.py compare`.
