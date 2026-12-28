---
description: Bulk loading, memory footprint, disk spill, compaction and durable write benchmarks.
---

# Loading, writes and memory

[Bulk loading](loading/RESULTS.md#bulk-loading) measures the time and peak memory
needed to turn RDF files into a queryable database. Only Sparkles, QLever and
Fluree ran on the full English DBpedia dataset.

## Sizing and write workloads

- [English DBpedia](dbpedia/RESULTS.md#dbpedia-at-124-billion-triples) tests 1.24 billion input lines under a 14 GiB cap where the index exceeds RAM.
- [Memory and disk](memory/RESULTS.md#memory-and-the-speed-it-buys) separates block-cache budgets, index sizes, streaming execution and disk spill.
- [Writes and updates](writes/RESULTS.md) measures durable commits, group commit, mixed read/write load and incremental views. Compare write latencies only under matching durability guarantees, since Oxigraph omits WAL fsync by default and QLever keeps updates in memory.

[Comparison methods](reference/README.md) · [All benchmarks](../BENCHMARKS.md)
