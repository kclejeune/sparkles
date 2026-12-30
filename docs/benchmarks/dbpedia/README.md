---
description: Methodology for benchmarking the 50M-triple slice and full English DBpedia datasets.
---

# DBpedia

English DBpedia 2022.12.01 measures real-world encyclopedia RDF at two scales: a 50M-statement subject-hash slice (41,127,700 distinct triples) across five engines, and the full 1.24B-line release (1,014,683,275 distinct triples, 28.7 GiB index under a 14 GiB cap) against QLever and Fluree. Compared with the [reference setup](../reference/README.md#setup), slice warm latencies are medians of 5 requests after 1 warm-up, full-dataset warm latencies are means of 3 runs after 1 warm-up, and cold timings measure 1 request after restart and cache eviction.

On the Intel Core i5-13500 reference host at 1.01B distinct triples, Sparkles runs under a 14 GiB cap at 1,180 q/s on `entity-facts-1` versus 1,064 q/s for QLever while preserving exact RDF 1.1 lexical identity. Sparkles leads cold `outlink-classes-2` (32.0 vs 34.9 ms), while QLever leads three cold queries (`geo-box`, `country-population`, and `costar-birthplace`) and remains built for multi-billion-triple read datasets larger than a single workstation's disk budget.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#dbpedia)
