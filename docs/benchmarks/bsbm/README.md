---
description: Methodology for the BSBM Explore and Business Intelligence SPARQL workloads.
---

# BSBM

The Berlin SPARQL Benchmark (28,480 products, 10,095,035 triples) evaluates e-commerce
product discovery (Explore) and analytical aggregation (Business Intelligence) using fixed
template queries (three instances each, pooled median latency) and the official multi-client
throughput driver (50 warm-up and 500 measured mixes) under the
[reference setup](../reference/README.md#setup). Explore `q9` (DESCRIBE) is engine-dependent
and unranked. Source oracles independently verify Explore `q8`, `q11` and `q12` and BI `q2`,
`q4`, `q5`, `q6` and `q7`.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#bsbm)
