---
description: Methodology for SP²Bench SPARQL benchmarks over generated bibliographic data.
---

# SP²Bench

SP²Bench v1.01 generates 10,000,091 DBLP-style bibliographic triples (1.49 GB N-Triples)
and stresses complex joins, optional blocks and large result streams under a 600 s request
budget and the [reference setup](../reference/README.md#setup). Sparkles raises its
response cap from the 1 GiB default to 4 GiB (`--max-result-mb 4096`) to allow `q4`'s
1.82 GiB TSV answer. Independent source reconstruction verifies Sparkles `q4`, `q5a` and
`q6`.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#standard-suites)
