---
description: Methodology for spatial SPARQL query and GeoSPARQL compliance benchmarks.
---

# Spatial queries

This Sparkles-only benchmark compares indexed against unindexed GeoSPARQL execution on
100,000 points and 180,640 geometry literals (five HTTP requests after one warm-up,
including `curl`, verified on coordinate-normalized answers). The
[GeoSPARQL 1.0 compliance benchmark](RESULTS.md#geosparql-compliance-benchmark) separately
scores 206 conformance queries on a 338-triple fixture, running R25–R30 with RDFS
entailment and query rewriting and earlier requirements without them.

[Manual results](RESULTS.md) · [Empty run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#other-scripts)
