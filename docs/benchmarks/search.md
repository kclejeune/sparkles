---
description: How quickly can a search box return ten hits for a rare term?
---

# Search and graph traversal

How quickly can a search box return ten hits for a rare term?

![Mean HTTP latency in ms. Sparkles 5.8, QLever 7.8, Fuseki 15.0.](../images/benchmark-search.svg)

The [full-text test](full-text/RESULTS.md#full-text-search) used 10.5 million triples.
Counting all 49,837 matches for a common term gave a different result.
QLever took 13.5 ms and Sparkles took 14.8 ms, within the 10% tie band.
QLever indexed every literal. Sparkles and Fuseki indexed three predicates.

## Other ways to find a resource

- [Ontology typeahead](entity-search/RESULTS.md#typeahead-latency) shows how typos affect the slowest searches.
- [Vector search](vector/RESULTS.md) measures how much recall an approximate search trades for speed.
- [Spatial queries](spatial/RESULTS.md) show where an index helps.
- [Graph traversal](graph/RESULTS.md) measures the cost of finding a path and returning its edges.

[Comparison methods](reference/README.md) · [All benchmarks](../BENCHMARKS.md)
