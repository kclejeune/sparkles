---
description: Methodology for benchmarking the 50M-triple slice and full English DBpedia datasets.
---

# DBpedia

The subject-hash slice of DBpedia 2022.12.01 has 50,143,058 input statements.
Sparkles and QLever store 41,127,700 distinct triples from it. Warm latency is
the median of five requests after one warm-up, including `curl`. A cold sample
is one request after a server restart and file-cache eviction.

Separate answer checks qualify both sets of timings. The five-engine comparison
uses the 27 queries with complete, agreeing content checks. On the full English
input, the engines disagree on `births-by-decade`. The Sparkles comparisons
between builds for that query cannot settle the peer ranking.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#dbpedia)
