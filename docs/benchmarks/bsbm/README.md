---
description: Methodology for the BSBM Explore and Business Intelligence SPARQL workloads.
---

# BSBM

The Berlin SPARQL Benchmark (28,480 products, 10,095,035 triples) measures e-commerce product discovery (Explore) and analytical aggregation (Business Intelligence) using fixed template queries and the official multi-client throughput driver under the [reference setup](../reference/README.md#setup). Explore `q9` (DESCRIBE) is engine-dependent and unranked, and source oracles independently verify Explore `q8`, `q11`, and `q12` and BI `q2`, `q4`, `q5`, `q6`, and `q7`.

On the Intel Core i5-13500 reference host, Sparkles leads nine of ten ranked Explore templates (tying Oxigraph on `q7`) and seven of eight BI templates (QLever leads BI `q3`). Sparkles completes the 500-mix BI driver at 4 and 16 clients without a qualified peer driver run for cross-engine comparison.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#bsbm)
