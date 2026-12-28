---
description: Methodology for spatial SPARQL query and GeoSPARQL compliance benchmarks.
---

# Spatial queries

This Sparkles-only benchmark measures indexed against unindexed GeoSPARQL execution on 100,000 points and 180,640 geometry literals (five HTTP requests after one warm-up, verified on coordinate-normalized answers), alongside the 206-query [GeoSPARQL 1.0 compliance benchmark](RESULTS.md#geosparql-compliance-benchmark) on a 338-triple fixture.

Spatial indexing cuts `geo-q1-within` from 793.7 ms to 21.9 ms in a historical Sparkles-only run. That spatial timing lacks archived host or commit metadata, and no peer GeoSPARQL engine is ranked here.

[Manual results](RESULTS.md) · [Empty run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#other-scripts)
