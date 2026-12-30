---
description: Methodology for benchmarking the Sparkles JVM, Python and Node.js language bindings.
---

# Language bindings

The main ten-engine comparison embeds JVM (Jena), Python, and Node.js bindings over 1,052,807 synthetic triples (100,000 people) on the reference Intel Core i5-13500 host and times queries, loads, and point lookups through full consumption of every returned row and term. Each run uses two processes per engine with 5 samples after 1 warm-up and achieves 36/36 value agreement across all ten timed engines, with `export-500k` checking row counts only. An older single-thread JNI point-operation micro-benchmark on 105k in-memory triples ran on a second dedicated Intel Core i5-13500 host ([JVM results](RESULTS.md#jvm)).

On the 1,052,807-triple comparison, Sparkles leads joins, aggregations, loads, and 500k-row exports over Jena TDB2, Jena TIM, `pyoxigraph`, `rdflib`, Oxigraph JS, and Comunica across all three languages. In Node.js, `@sparkles-db/engine` exports 500,000 rows in 374.3 ms versus 2,264 ms for N3.js with Comunica while Oxigraph JS times out at 120 s. Direct in-runtime engines still lead tiny single-call lookups because Sparkles crosses JNI or FFI boundaries, including Jena TIM `Graph.contains` at 0.53 versus 1.68 µs in the older 105k-triple JNI micro-benchmark.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../../scripts/bench-bindings/bench.py)
