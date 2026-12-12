---
description: Compare query latency, classification time, search, imports and client calls on named datasets.
---

# Benchmarks

## Representative results

### SPARQL queries

[Compare query workloads](benchmarks/queries.md) from individual lookups to large joins.
On WatDiv, all five engines agreed on 88 answers. Sparkles averaged **4.63 ms**
across 20 templates using the geometric mean.

### Loading and durable writes

[Compare import time and memory](benchmarks/storage.md). Loading 10.5 million triples
took **3.67 seconds** in Sparkles. QLever used less peak memory.

### Reasoning and ontology classification

[Compare classifiers](benchmarks/ontologies.md) or measure the cost of deriving facts.
Sparkles classified the Gene Ontology in **77 ms** on eight threads after parsing.

### Search and graph traversal

[Compare full-text search](benchmarks/search.md) and explore typeahead, similarity,
spatial queries and shortest paths.

### Client libraries and Ask

[Compare library calls](benchmarks/applications.md) or check how often Ask returned
the correct answer for a fixed set of questions.

## Known tradeoffs

- [Small Jena lookups](benchmarks/bindings/RESULTS.md#jvm) can finish sooner in Jena’s in-memory store.
- [Materialization](benchmarks/reasoning/RESULTS.md#against-nemo) used less memory in Nemo on seven of eight inputs.
- [Cache size](benchmarks/memory/RESULTS.md#memory-and-the-speed-it-buys) trades resident memory for query latency.
- [Write latency](benchmarks/writes/RESULTS.md) depends on whether the store synchronizes each commit.

## Measurement coverage

The [workload index](benchmarks/README.md) lists the measured cases. Spatial queries
and query-time reasoning have no peer ranking. The [comparison guide](COMPARISON.md) explains where differences in behavior affect the results.

## Reading the comparisons

Results within a factor of 1.10 count as ties. Unresolved answer disagreements,
errors and timeouts stay out of rankings. Compare times only within the same
run and timing method.

## Reports and reproduction

[Comparison methods](benchmarks/reference/README.md) · [Run the benchmarks](BENCHMARKING.md)
