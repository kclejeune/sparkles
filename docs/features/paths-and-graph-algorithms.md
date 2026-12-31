---
description: Shortest-path search with RDF 1.2 edge weights, CSR graph algorithms inside SPARQL and HTTP, batched write-back, Arrow projection exports, and Explore lenses.
---

# Paths and graph algorithms

Sparkles answers reachability, shortest-path, centrality, and community-detection questions directly over RDF graphs without exporting to a separate graph engine. On an Intel Core i5-13500 workstation, bidirectional pair search finds 17-edge paths at 10.5M triples in 3.24 ms, and 4-thread PageRank over 1M nodes finishes in 161.6 ms ([graph results](../benchmarks/graph/RESULTS.md)).

To inspect weighted shortest paths and algorithm lenses interactively, start `sparkles serve` and open `/ui/datasets?demo=geo-demo`.

## Path search

Use standard SPARQL property paths such as `foaf:knows+` when only connectivity between endpoints matters. Use `SERVICE path:search` when the query needs the actual connecting hops, shortest paths, k-shortest paths, or RDF 1.2 reifier-weighted costs.

Path search (`SERVICE path:search`) finds one, all, k-shortest (Yen), or length-bounded paths over selected predicates, all triples, or nested patterns. Unweighted pairs run bidirectional BFS, while weighted paths read numeric properties on RDF 1.2 reifiers via Dijkstra or Pareto-pruned search, honoring node exclusions, degree caps, and caller grants:

```sparql
PREFIX path: <urn:x-sparkles:path#>
PREFIX grid: <https://grid.example/>
SELECT ?hop ?from ?to ?totalKm WHERE {
  SERVICE path:search {
    [] path:source grid:sub-east ;
       path:target grid:sub-north ;
       path:predicate grid:feeds ;
       path:weight grid:km ;
       path:algorithm path:shortest ;
       path:edgeIndex ?hop ;
       path:edgeSubject ?from ;
       path:edgeObject ?to ;
       path:cost ?totalKm .
  }
}
ORDER BY ?hop
```

In `/ui/explore`, press `Shift+P` to run the same path finder visually with numbered edge overlays across the neighbourhood graph.

![Explore Paths panel highlighting three shortest foaf:knows paths with numbered edges](../images/path-finder.png)

## CSR graph algorithms

Sparkles builds cached Compressed Sparse Row (CSR) projections filtered by caller grants and memory admission budgets. Algorithms run inside SPARQL (`SERVICE algo:<name>`), over HTTP, via MCP, and from Python and Node.js bindings:

- **Centrality and structure:** PageRank, personalized PageRank, betweenness, k-core, triangle counting, and local clustering coefficient.
- **Components and communities:** weakly connected components (WCC), strongly connected components (SCC), label propagation, Louvain, and Leiden.
- **Traversal, similarity, and embeddings:** BFS, single-source shortest paths (SSSP), node similarity, FastRP, and node2vec.

```http
POST           /api/v1/datasets/{dataset}/algorithms/runs
POST           /api/v1/datasets/{dataset}/algorithms/export
GET            /api/v1/datasets/{dataset}/algorithms/projections
GET|PUT|DELETE /api/v1/datasets/{dataset}/algorithms/projections/{name}
```

Join live PageRank scores with structured attributes inside one SPARQL query:

```sparql
PREFIX algo: <urn:x-sparkles:algo#>
PREFIX foaf: <http://xmlns.com/foaf/0.1/>
SELECT ?person ?name ?rank WHERE {
  SERVICE algo:pageRank {
    [] algo:predicate foaf:knows ;
       algo:node ?person ;
       algo:score ?rank .
  }
  ?person foaf:name ?name .
}
ORDER BY DESC(?rank)
LIMIT 10
```

Run an algorithm directly over HTTP (optionally writing scores back to a named graph in cancellable batches) or reuse a named projection across runs:

```sh
curl -X POST http://localhost:3030/api/v1/datasets/org/algorithms/runs \
  -H 'content-type: application/json' \
  -d '{"algorithm":"leiden","projection":{"predicates":["http://xmlns.com/foaf/0.1/knows"]}}'
```

In `/ui/explore`, press `Shift+L` to apply cancellable **Algorithm lenses** that size nodes by PageRank or betweenness and colour them by Leiden or Louvain communities.

![Explore algorithm lenses sizing nodes by PageRank and colouring Leiden communities](../images/explore-algo-lenses.png)

## Arrow projection export

Export any grant-filtered CSR projection pinned to a commit as Apache Arrow tables via HTTP, Rust, or Python helpers that register tables in DuckDB or write Parquet files for machine learning pipelines. Export metadata records edge direction, aggregation mode, and weight attributes alongside the node and edge tables.

## Tradeoffs and limits

- **Open predicate scans:** calling `path:search` without restricting predicates scans every triple; specify predicates whenever possible.
- **Weight bounds:** path weights lose exact tie precision above a $2^{28}$ ratio, and weighted betweenness requires finite positive weights; unbounded multi-target paths and cycle-closing Yen spurs run one-sided.
- **Language and protocol scope:** openCypher queries cannot call graph algorithms, Sparkles omits standalone Datalog queries, and Node.js and JVM bindings omit Arrow projection export.

## Reference

- **Parameters and schemas:** [HTTP and protocol API](../reference/http-api.md) and [CLI reference](../reference/cli.md) list every algorithm parameter, output variable, and write-back option.
- **Visual exploration:** [Query, explore, and analytics](ui-query-and-explore.md) covers Paths and Algorithm lenses in `/ui/explore`.
- **Benchmarks and limits:** [Graph results](../benchmarks/graph/RESULTS.md) reports timing across algorithms; [Limits and tradeoffs](../reference/limits.md) covers memory and projection caps.
