---
description: Methodology for bulk index builds, compressed RDF input, validation and compaction benchmarks.
---

# Loading and index builds

Bulk comparisons time one full load per engine and input (including required post-steps
such as `oxigraph optimize`) under the [reference setup](../reference/README.md#setup).
Oxigraph reads N-Triples from standard input to preserve blank node labels, which is slower
than its parallel `--file` loader. The 14 GiB limit for full DBpedia includes file-cache
pages. GNU time reports peak process RSS separately. Jena and Oxigraph have no
measurements at this scale.
Additional sections measure compressed inputs, Jena binary/XML syntaxes (count-checked on
5.26M quads), Python streaming loads, secondary indexes, validation, partial compaction,
mappings and bulk SPARQL `LOAD`.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#engine-comparison)
