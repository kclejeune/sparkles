---
description: Methodology for benchmarking the Sparkles JVM, Python and Node.js language bindings.
---

# Language bindings

Embedded JVM (Jena), Python and Node.js bindings load 105,302 synthetic triples (10,000
people) on Atlas and time 28 queries plus five graph operations through full consumption
of every returned row and term (two processes per engine, 5 samples after 1 warm-up,
value-verified except `export-500k` which checks row counts). Native Python export and
small-lookup rows use a six-process Forge assessment ([Python results](RESULTS.md#python)).
Geometric means summarize speedup ratios without letting tiny lookups outweigh large joins.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../../scripts/bench-bindings/bench.py)
