---
description: Methodology for the BSBM Explore and Business Intelligence SPARQL workloads.
---

# BSBM

The Berlin SPARQL Benchmark (28,480 products, 10,095,035 triples) measures e-commerce product discovery (Explore) and analytical aggregation (Business Intelligence) using fixed template queries and the official multi-client throughput driver under the [reference setup](../reference/README.md#setup). Explore `q9` (DESCRIBE) is engine-dependent and unranked, and source oracles independently verify Explore `q8`, `q11`, and `q12` and BI `q2`, `q4`, `q5`, `q6`, and `q7`.

On Forge, Sparkles posts the lowest median latency on every ranked Explore and BI template. Fluree ties Sparkles within 10% on BI `q4`, and no engine completed a qualified multi-client BI driver run.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#bsbm)
