---
description: Methodology for engine feature and overhead benchmarks across query execution, planning, serialization and index features.
---

# Engine features and overheads

Which queries depend on a particular optimization? The warm 10.5M-triple
synthetic suite ran with defaults and then with one optimization disabled at
a time. The harness checked answers for every configuration. The first table
shows changes above 25% in HTTP latency or throughput. Its `filter_id_ranges`
row predates the removal of that switch.

For example, disabling `batched_join` changes both a single `star-lookup`
request and throughput under load. The [serialization study](RESULTS.md#the-cost-of-result-serialization)
separates server execution, client wall time and instructions per request.
Instruction counts include parsing and writing the response.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#engine-comparison)

Two [rewrite gates](../../BENCHMARKING.md#rewrite-gates) record their baselines in [the results](RESULTS.md#rewrite-gate-baselines). These are the W3C suites under streaming execution and the instruction counts of vocabulary scans and WAL replay. A change to an executor, a vocabulary reader or the WAL reader runs `mise run test:w3c:streaming` or `mise run bench:insn` and compares the record with the baseline through `scripts/bench-gate.py compare`.
