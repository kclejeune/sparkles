---
description: Methodology for bulk index builds, compressed RDF input, validation and compaction benchmarks.
---

# Loading and index builds

The bulk comparison times one load per engine and input, including preparation
such as `oxigraph optimize`. Oxigraph reads N-Triples from standard input.
The DBpedia case covers 1.24 billion input lines and includes file-cache pages
in the memory peak. Jena and Oxigraph have no measurements at that scale.

The [RDF Thrift and Protobuf comparison](runs/2026-10-31-jena-syntaxes-atlas/README.md)
times the whole `sparkles load` command over five interleaved loads per build.
Each starts from a conversion of 5,263,584 generated triples. Both builds stored
5,263,576 quads in every round. That check establishes equal counts only.
The [query suites](../README.md#core-sparql-suites) check returned answers separately.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#engine-comparison)
