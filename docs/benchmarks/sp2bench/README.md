---
description: Methodology for SP²Bench SPARQL benchmarks over generated bibliographic data.
---

# SP²Bench

SP²Bench v1.01 generates 10,000,091 bibliographic triples for the 10M run.
The timer includes the complete HTTP response under a 600-second request
budget and a 12 GiB server limit. The benchmark raises the Sparkles response
allowance from 1 GiB to 4 GiB to accommodate the large `q4` answer.

Independent reconstruction from the input verifies the recovered Sparkles
`q4` and `q6` results. Timeouts and errors leave gaps in the comparison.
Fluree’s SELECT timings use its plain TSV dialect, while the typed checks use
JSON. The timings therefore include different serialization costs.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#standard-suites)
