---
description: Compare query latency, classification time, search, imports and client calls on named datasets.
---

# Benchmarks

## Representative results

### SPARQL queries

[Compare query workloads](benchmarks/queries.md) across single-entity lookups, complex joins,
large exports and real-world DBpedia data, with [WatDiv](benchmarks/watdiv/RESULTS.md#watdiv)
and [synthetic](benchmarks/synthetic/RESULTS.md) baselines.

### Loading and durable writes

[Compare import time, memory and writes](benchmarks/storage.md) across
[bulk loads](benchmarks/loading/RESULTS.md#bulk-loading),
[memory budgets](benchmarks/memory/RESULTS.md#memory-and-the-speed-it-buys) and
[durable commits](benchmarks/writes/RESULTS.md).

### Reasoning and ontology classification

[Compare OWL 2 profiles](benchmarks/ontologies.md) by the answers they produce.
The benchmarks check QL query answers, RL derived graphs and EL and DL class hierarchies.

### Search and graph traversal

[Compare search and graph workloads](benchmarks/search.md) across full-text queries,
typeahead, vector similarity, spatial predicates and shortest paths.

### Client libraries and Ask

[Compare embedded bindings and Ask](benchmarks/applications.md) across JVM, Python, Node.js
and [natural-language question answering](benchmarks/natural-language/RESULTS.md#ask-across-providers).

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
