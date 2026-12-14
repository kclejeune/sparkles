---
description: Compare query latency, classification time, search, imports and client calls on named datasets.
---

# Benchmarks

## Representative results

### SPARQL queries

Compare query workloads across [WatDiv](benchmarks/watdiv/RESULTS.md#watdiv),
[synthetic](benchmarks/synthetic/RESULTS.md), [BSBM](benchmarks/bsbm/RESULTS.md),
[SP²Bench](benchmarks/sp2bench/RESULTS.md) and [DBpedia](benchmarks/dbpedia/RESULTS.md)
baselines.

### Loading and durable writes

Compare import time, memory and writes across
[bulk loads](benchmarks/loading/RESULTS.md#bulk-loading),
[memory budgets](benchmarks/memory/RESULTS.md#memory-and-the-speed-it-buys) and
[durable commits](benchmarks/writes/RESULTS.md).

### Reasoning and ontology classification

Compare [LUBM and OWL 2 RL/QL reasoning](benchmarks/reasoning/RESULTS.md) alongside
[OWL 2 EL and DL classification](benchmarks/el-classification/RESULTS.md) across
biomedical and ORE ontologies.

### Search and graph traversal

Compare [full-text search](benchmarks/full-text/RESULTS.md),
[entity typeahead](benchmarks/entity-search/RESULTS.md),
[vector similarity](benchmarks/vector/RESULTS.md),
[GeoSPARQL](benchmarks/spatial/RESULTS.md) and
[graph algorithms](benchmarks/graph/RESULTS.md).

### Client libraries and Ask

Compare [embedded language bindings](benchmarks/bindings/RESULTS.md) across JVM, Python and Node.js
alongside [natural-language question answering](benchmarks/natural-language/RESULTS.md#ask-across-providers).

## Known tradeoffs

- [Small Jena lookups](benchmarks/bindings/RESULTS.md#jvm) can finish sooner in Jena’s in-memory store.
- [Materialization](benchmarks/reasoning/RESULTS.md#against-nemo) used less memory in Nemo on seven of eight inputs.
- [Cache size](benchmarks/memory/RESULTS.md#memory-and-the-speed-it-buys) trades resident memory for query latency.
- [Write latency](benchmarks/writes/RESULTS.md) depends on whether the store synchronizes each commit.

## Measurement coverage

The [workload index](benchmarks/README.md) lists all measured suites. Spatial queries and
query-time reasoning have no peer ranking. The [comparison guide](COMPARISON.md) documents
behavioral differences that affect interpretation.

## Reading the comparisons

Results within a factor of 1.10 count as ties. Unresolved answer disagreements, errors and
timeouts stay out of rankings. Compare times only within the same host, run and timing
contract, as defined in [comparison methods](benchmarks/reference/README.md).

## Reports and reproduction

[Comparison methods](benchmarks/reference/README.md) · [Run the benchmarks](BENCHMARKING.md)
