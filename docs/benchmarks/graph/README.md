---
description: Methodology for path search, weighted pair search and graph algorithm benchmarks.
---

# Paths and graph algorithms

This Sparkles-only suite measures `SERVICE path:search` against SPARQL property paths on the 1.05M and 10.5M synthetic `foaf:knows` graphs (31 interleaved warm HTTP requests after 1 warm-up, checked against an independent traversal), server-side [weighted pair searches](RESULTS.md#weighted-pair-searches), and in-process graph algorithms on a 1M-node, 5M-edge uniform random graph.

On the Intel Core i5-13500 reference host, bidirectional pair search finds 17-edge paths at 10.5M triples in 3.24 ms, and 4-thread PageRank over 1M nodes runs in 161.6 ms. No external property-graph engine or standalone graph analytics library is ranked in this suite.

[Manual results](RESULTS.md) · [Empty run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Data generator](../../../scripts/gen-data.py) · [Algorithm test](../../../crates/sparkles-core/tests/integration/graph_algorithms_scale.rs)
