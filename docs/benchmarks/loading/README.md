---
description: Methodology for bulk index builds, compressed RDF input, validation and compaction benchmarks.
---

# Loading and index builds

Bulk comparisons time one full load per engine and input (including required post-steps such as `oxigraph optimize`) under the [reference setup](../reference/README.md#setup), alongside compressed inputs, Jena binary and XML syntaxes, Python streaming loads, secondary indexes, validation, partial compaction, mappings, and bulk SPARQL `LOAD`.

On the Intel Core i5-13500 reference host, Sparkles loads 10.5M triples in 3.00 s versus 9.35 s for QLever and loads 1.24B-line DBpedia in 439 s at 5,723 MiB peak RSS versus 1,674 s for QLever (under a 14 GiB cap including file cache). Oxigraph read standard input to preserve blank-node labels instead of using its faster parallel `--file` loader, and Jena and Oxigraph have no full-DBpedia measurements here.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#engine-comparison)
