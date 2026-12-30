---
description: Methodology for benchmarking the Sparkles JVM, Python and Node.js language bindings.
---

# Language bindings

Embedded JVM (Jena), Python, and Node.js bindings load 105,302 synthetic triples (10,000 people) on a dedicated Intel Core i5-13500 host and time 28 queries plus five graph operations through full consumption of every returned row and term. Each run uses two processes per engine with 5 samples after 1 warm-up and verifies values, except `export-500k` which checks row counts. Native Python export and small-lookup rows use a six-process run on the reference Intel Core i5-13500 host ([Python results](RESULTS.md#python)).

Sparkles leads joins and aggregations over Jena TDB2, Jena TIM, `pyoxigraph`, `rdflib`, Oxigraph JS, and Comunica across all three languages. Direct in-runtime engines lead tiny single-call lookups because Sparkles crosses JNI or FFI boundaries (Jena TIM `Graph.contains` runs in 0.53 vs 1.68 µs), and N3.js with Comunica exports 105,300 rows faster in Node.js (406.8 vs 586.8 ms).

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../../scripts/bench-bindings/bench.py)
