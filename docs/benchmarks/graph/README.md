---
description: Methodology for path search, weighted pair search and graph algorithm benchmarks.
---

# Paths and graph algorithms

How far is person 0 from person 999,999 in the 10.5M-triple `foaf:knows`
graph? The path search returns the 17 edges of a shortest directed path. A property-path
ASK answers only whether a path exists. The warm Sparkles server runs each
query once to warm up and then 31 times, interleaved, with the result cache off.
Each sample includes a new HTTP connection and the complete TSV response.

An independent traversal checks reachability, distance, path counts and
returned edges. The [weighted comparison](RESULTS.md#weighted-pair-searches)
instead varies the search algorithm across builds with unit or `ex:km` edge
weights. Its medians cover server execution alone.

[Manual results](RESULTS.md) · [Empty run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Data generator](../../../scripts/gen-data.py) · [Algorithm test](../../../crates/sparkles-core/tests/integration/graph_algorithms_scale.rs)
