---
description: Methodology for WatDiv query template and instance benchmarks over HTTP.
---

# WatDiv

WatDiv v0.6 (scale 100, 10,973,381 triples) measures SPARQL join planning across 20 e-commerce query templates in four shapes (linear, star, snowflake, and complex) with 88 total instances under the [reference setup](../reference/README.md#setup). Each template score is the geometric mean of its instance means, and all five engines agreed by RDF value multiset on all 88 instances without an independent source oracle.

On the Intel Core i5-13500 reference host, Sparkles posts a 4.46 ms overall geometric mean compared to 6.97 ms for Fluree and 13.6 ms for Fuseki, holding the lowest displayed mean on 18 templates. Fluree ties Sparkles within 10% on templates `L1` and `S1`, and this suite measures single-client warm reads rather than multi-node scale or write throughput.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#watdiv)
