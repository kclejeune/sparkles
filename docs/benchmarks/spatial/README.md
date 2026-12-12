---
description: Methodology for spatial SPARQL query and GeoSPARQL compliance benchmarks.
---

# Spatial queries

The spatial fixture has 100,000 points and 180,640 indexed geometry literals.
The harness compares coordinate-normalized answers with the index on and off.
For each of nine queries it measures five HTTP requests after one warm-up,
including `curl` startup. The nearest-neighbor case also runs with spatial
rewrites disabled. All timings are for Sparkles.

The [GeoSPARQL 1.0 compliance benchmark](RESULTS.md#geosparql-compliance-benchmark)
checks 206 queries on a separate 338-triple fixture. Requirements 25 through 30
use RDFS entailment and query rewriting. Running every query with those
extensions changes the expected matches and gives a different score.

[Manual results](RESULTS.md) · [Empty run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#other-scripts)
