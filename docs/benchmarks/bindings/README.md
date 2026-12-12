---
description: Methodology for benchmarking the Sparkles JVM, Python and Node.js language bindings.
---

# Language bindings

The main Atlas runs for JVM, Python and Node.js each load 105,302 synthetic triples for
10,000 people. The timer covers each library call through consumption of every
row and term. After one warm-up, the harness takes five samples per case in each
of two processes and reports the median of the process medians.

The published run covered 28 queries and five graph operations. The harness
checked only the row count for `export-500k` and compared other answers by value.
The [native Python study](RESULTS.md#python) used six processes with ten
warm-ups and thirty samples each for the export and four small lookups.
 A count of faster queries gives a tiny lookup the same vote as a
large join. The geometric mean summarizes the size of the ratios. Individual
API calls and HTTP requests have separate measurements.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../../scripts/bench-bindings/bench.py)
