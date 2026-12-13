---
description: Methodology for path search, weighted pair search and graph algorithm benchmarks.
---

# Paths and graph algorithms

These Sparkles-only benchmarks compare `SERVICE path:search` with SPARQL property paths
on the 1.05M and 10.5M synthetic `foaf:knows` graphs (31 interleaved warm HTTP requests
after 1 warm-up, checked against an independent traversal), time server-side
[weighted pair searches](RESULTS.md#weighted-pair-searches), and measure in-process graph
algorithms on a 1M-node, 5M-edge uniform random graph.

[Manual results](RESULTS.md) · [Empty run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Data generator](../../../scripts/gen-data.py) · [Algorithm test](../../../crates/sparkles-core/tests/integration/graph_algorithms_scale.rs)
