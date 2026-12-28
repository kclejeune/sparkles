---
description: Published Sparkles results for path search, weighted pair searches and graph algorithms.
---

# Paths and graph algorithms results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup](../reference/README.md)

## Paths and graph algorithms

### Path search

Sparkles-only HTTP TSV timings (ms, warm server, result cache off) on the `foaf:knows`
graph (89,090 reachable nodes and 12-edge shortest pair at 1.05M, 892,556 nodes and 17
edges at 10.5M). Backward and bidirectional searches do not traverse literals.

| query | what it does | 1.05M min | 1.05M median | 10.5M min | 10.5M median |
|---|---|---:|---:|---:|---:|
| `reach-plus` | `COUNT` of `ex:0 foaf:knows+ ?x` | 12.25 | 12.77 | 133.75 | 139.06 |
| `ps-any` | `COUNT` of one shortest path to every reachable person | 17.03 | 17.38 | 243.84 | 257.02 |
| `ask-pair` | `ASK { ex:0 foaf:knows+ ex:last }` | 10.98 | 11.56 | 129.86 | 131.24 |
| `ps-pair` | the shortest path between the same pair, one row per edge | 0.92 | 1.03 | 3.03 | 3.24 |
| `ps-pair-all` | every shortest path between them (1 at 1.05M, 3 at 10.5M) | 0.77 | 0.86 | 2.95 | 3.08 |
| `ps-pair-both` | shortest path with `path:direction path:both` (7 or 8 edges) | 0.80 | 0.87 | 1.54 | 1.69 |
| `ps-pair-k5` | five shortest simple paths, by Yen's algorithm | 11.50 | 12.10 | 73.22 | 79.08 |
| `ps-values10` | distances from 10 people bound by `VALUES` to the last person | 2.41 | 2.81 | 14.84 | 15.25 |
| `ps-all4` | `COUNT` of every path of up to 4 edges from person 0 | 0.36 | 0.43 | 0.65 | 0.78 |
| `pp-len4` | the same count as a `UNION` of four fixed-length property paths | 0.48 | 0.59 | 0.70 | 0.83 |
| `ps-any-weighted` | `ps-any` with `path:weight`, by Dijkstra's algorithm | 94.54 | 97.52 | 1,601.75 | 1,615.50 |

Bidirectional pair search runs 11–41× faster than property-path `ASK` by stopping where
frontiers meet. Full-graph shortest paths cost 1.4–1.8× reachability count, and Dijkstra
weighted search costs 5.6–6.3× unweighted.

### Weighted pair searches

Median server execution times (ms) on 10.5M triples using bidirectional Dijkstra with unit
or reified `ex:km` (1–100) edge weights
([study](../../specs/F07-path-search.md#weighted-searches-from-both-ends-2026-10-24)):

| query | weights | both ends (ms) |
|---|---|---:|
| `ps-pair` | all 1 | 3.5 |
| `ps-pair` with `path:direction path:both` | all 1 | 1.4 |
| `ps-pair-k5`, five cheapest paths | all 1 | 68.9 |
| `ps-pair` | 1 to 100 | 29.0 |
| `ps-pair` with `path:direction path:both` | 1 to 100 | 51.6 |
| `ps-pair-k5`, five cheapest paths | 1 to 100 | 656.0 |

`path:maxLength 6` hit the 1M-visit cap on the 17-edge pair. The unidirectional
[all-shortest search](../../specs/F07-path-search.md#every-cheapest-path-from-both-ends-2026-10-31)
took 896.8 ms with unit weights.

### Graph algorithm polling

Median of eight runs (best of three calls each, 4 pinned cores on Forge) on a uniform
random graph of 1M nodes and 5M edges with cancellation polling enabled (at most once per
64K work units). Uniform random graphs lack high-degree hubs. BFS peaks at 9.1 MB
workspace.

| Algorithm | Threads | Time (ms) | Range |
|---|---:|---:|---|
| PageRank, 20 iterations | 1 | 505.5 | 488.0–523.7 |
| Weakly connected components | 1 | 142.8 | 140.8–145.2 |
| Strongly connected components | 1 | 219.9 | 211.6–265.1 |
| Breadth-first search | 1 | 117.5 | 111.1–128.0 |
| Label propagation | 1 | 704.4 | 700.1–711.5 |
| Triangle count | 1 | 494.0 | 469.4–500.0 |
| K-core | 1 | 251.8 | 224.5–252.9 |
| FastRP | 1 | 2310.0 | 2123.9–2313.3 |
| PageRank, 20 iterations | 4 | 161.6 | 153.0–167.3 |
| Weakly connected components | 4 | 40.2 | 38.9–40.5 |
| Strongly connected components | 4 | 221.6 | 189.3–245.9 |
| Breadth-first search | 4 | 35.3 | 33.9–36.8 |
| Label propagation | 4 | 183.4 | 182.5–184.8 |
| Triangle count | 4 | 241.5 | 237.0–250.1 |
| K-core | 4 | 252.3 | 251.4–254.5 |
| FastRP | 4 | 1009.4 | 1003.0–1015.1 |

### Graphalytics reference verification

`scripts/graphalytics-native.sh` verified all six Graphalytics algorithms (`bfs`, `wcc`, `pr`, `cdlp`, `lcc` and `sssp`) against reference outputs on both the directed and undirected example graphs on quiet `forge` (12 of 12 checks passing).

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| Graphalytics native reference verification (6 algorithms × 2 graphs) | `forge` (Intel Core i5-13500, Linux `7.3.3`, quiet single-job) | Sparkles `27b2cd3aaa2c44c412de06d94f51e8ede3aa3305` (SHA-256 `891de77f9dbc8f44775d99195c8eb906120bbc143e510f9072b9091202eb8298`) | [graphalytics-record.json](runs/2026-12-28-forge-27b2cd3/graphalytics-record.json) |
| Weighted pair searches (bidirectional Dijkstra and Yen) | `forge` (Intel Core i5-13500, pinned server and client cores) | 2026-10-24 | [Path search study](../../specs/F07-path-search.md#weighted-searches-from-both-ends-2026-10-24) |
| Graph algorithms polling cost (1M nodes, 5M edges) | `forge` (4 cores pinned) | Release `polling_cost` test | `tests/graph_algorithms_scale.rs` |
