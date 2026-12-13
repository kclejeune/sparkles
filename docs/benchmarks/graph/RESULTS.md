---
description: Published Sparkles results for path search, weighted pair searches and graph algorithms.
---

# Paths and graph algorithms results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup and answer checks](../reference/README.md)

## Paths and graph algorithms

### Path search

These Sparkles-only runs compare `SERVICE path:search` with property paths on the
benchmark's `foaf:knows` graph, with a warm server and the result cache off. Each query
had one warm-up and 31 measured requests, interleaved with the other queries, and times
include a fresh HTTP connection and the complete TSV response. Answers were checked
against an independent traversal of the input: reachability, distances, shortest-path
counts, five simple-path lengths and every returned edge. The `+` path from person 0
reaches 89,090 nodes at 1.05M and 892,556 at 10.5M. The last person is 99,999 or 999,999,
with shortest chains of 12 and 17 edges.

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

Times are in milliseconds. A pair search is 11–41× faster than the property-path ASK,
because the bidirectional search stops where its frontiers meet. Searching from one
person to everyone costs 1.4–1.8× the `+` count, since it also keeps path parents and
levels, and weighted search costs 5.6–6.3× the unweighted search.

Backward and bidirectional searches do not pass through literals.

### Weighted pair searches

[Bidirectional Dijkstra](../../specs/F07-path-search.md#weighted-searches-from-both-ends-2026-10-24)
finds the cheapest path and handles spur searches for weighted Yen queries.
On 10.5M triples, each query bound `path:weight` and `path:cost` between person 0
and the last person. Each `foaf:knows` edge weighed 1 or carried a reified
`ex:km` weight from 1 to 100.

| query | weights | both ends (ms) |
|---|---|---:|
| `ps-pair` | all 1 | 3.5 |
| `ps-pair` with `path:direction path:both` | all 1 | 1.4 |
| `ps-pair-k5`, five cheapest paths | all 1 | 68.9 |
| `ps-pair` | 1 to 100 | 29.0 |
| `ps-pair` with `path:direction path:both` | 1 to 100 | 51.6 |
| `ps-pair-k5`, five cheapest paths | 1 to 100 | 656.0 |

Times are median server execution times. With unit weights the pair search
costs about 1.5 times the unweighted `ps-pair` at 2.3 ms. The search with
`path:maxLength 6` used by the UI hit the million-visit limit. The shortest
path has 17 edges. The
[all-shortest search](../../specs/F07-path-search.md#every-cheapest-path-from-both-ends-2026-10-31)
ran from the source alone in this run, taking 896.8 ms with unit weights.

On Forge, the client and server ran on separate pinned cores in interleaved
rounds. Unit weights used four rounds of 20 requests, and variable weights used
two rounds of five. Both five-path cases used one round of three requests.
See [Run environment](#run-environment).

### Graph algorithm polling

The ignored `polling_cost` test of `tests/graph_algorithms_scale.rs` runs each algorithm
on a random graph with 1,000,000 nodes and 5,000,000 edges, pinned to four cores, under a
far deadline so that every cancellation check reads the clock. Each run is the fastest of
three calls, and the table gives the median of eight runs with the slowest and fastest.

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

*Measured on forge.*

Every long loop checks for cancellation and its deadline within bounded work, at most once
per 64K units, and charges its workspace to the call. Breadth-first search
charges at most 9.1 MB at its peak on this graph. A unit test keeps it under
16 bytes a node on a graph of 100,000 nodes of degree 50. The graph is uniform random, so it has no node of very high degree.

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| Weighted pair searches (bidirectional Dijkstra and Yen) | `forge` (Intel Core i5-13500, pinned server and client cores) | 2026-10-24 | [Path search study](../../specs/F07-path-search.md#weighted-searches-from-both-ends-2026-10-24) |
| Graph algorithms polling cost (1M nodes, 5M edges) | `forge` (4 cores pinned) | Release `polling_cost` test | `tests/graph_algorithms_scale.rs` |
