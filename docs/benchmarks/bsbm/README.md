---
description: Methodology for the BSBM Explore and Business Intelligence SPARQL workloads.
---

# BSBM

The Berlin SPARQL Benchmark uses 28,480 products and 10,095,035 generated
triples for both Explore and Business Intelligence (BI). Each fixed template
has three instances. The report pools HTTP samples across those instances and
takes the median. Paired reruns have their own warm-up and sample counts.

Explore `q9` is a DESCRIBE query whose contents depend on the engine. It stays
unranked, as do unresolved disagreements. Direct checks against the input
reconstruct the reviews, offers and triples for `q8`, `q11` and `q12`. For BI, the harness checks the average prices in `q4` and `q5`
against exact means with an allowance for floating-point rounding.

The official driver measures throughput across a query mix. No BI driver run
completed with answers qualified for comparison.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#bsbm)
