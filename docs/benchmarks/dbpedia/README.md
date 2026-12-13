---
description: Methodology for benchmarking the 50M-triple slice and full English DBpedia datasets.
---

# DBpedia

English DBpedia 2022.12.01 tests real-world encyclopedia RDF at two scales: a 50M-statement
subject-hash slice (41,127,700 distinct triples) across five engines, and the full 1.24B-line
release (1,014,683,275 distinct triples, 28.7 GiB index under a 14 GiB cap) against QLever
and Fluree. Compared with the [reference setup](../reference/README.md#setup), slice warm
latencies are medians of 5 requests after 1 warm-up, full-dataset warm latencies are
means of 3 runs after 1 warm-up, and cold timings measure 1 request after restart and
cache eviction.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#dbpedia)
