---
description: Choose between property paths, path search and graph algorithms to connect, rank and group resources in a graph.
---

# Graph analysis

Sparkles answers structural questions over the same RDF data that SPARQL queries read,
using property paths, path search and graph algorithms without copying data to a separate
engine.

## Method selection

- **Reachability:** use a property path such as `foaf:knows+` in a
  [SPARQL query](../querying/README.md) to test whether two resources connect.
- **Connecting edges:** use [path search](../USAGE.md#finding-paths) for shortest,
  weighted or bounded all-paths results.
- **Importance and grouping:** use [graph algorithms](../USAGE.md#graph-algorithms) such
  as PageRank, betweenness and Leiden communities.
- **Visual inspection:** open [Explore](../visualization/explore-and-query.md#explore) in
  the web workbench.

## Resource ranking

PageRank scores nodes by incoming links from well-connected neighbours. This command
ranks every person in a local store by `foaf:knows`.

```sh
sparkles algo run --loc db pageRank --predicate http://xmlns.com/foaf/0.1/knows
```

Queries invoke the same algorithm via `SERVICE algo:pageRank` and join scores with other
patterns.

## Analysis in other tools

A [projection export](../USAGE.md#projection-export) writes the nodes and edges of the same
graph as Arrow tables for DuckDB, data frame and machine learning libraries.

```sh
sparkles algo export --loc db --out people --predicate http://xmlns.com/foaf/0.1/knows
```

## Status and limits

All six Graphalytics algorithms match the two reference example graphs, with no runs on
the benchmark's larger datasets. Path searches without a predicate scan every triple, so
specify predicates whenever possible; weighted betweenness requires finite positive
weights, and path weights lose exact tie precision above a 2^28 ratio.

[openCypher](../API.md#cypher) queries cannot call the algorithms, and Sparkles omits
standalone Datalog queries. See the
[path search](../API.md#path-search) and [graph algorithm](../API.md#graph-algorithms)
references, [known limitations](../guides-limitations.md#search-and-ai) and the
[graph benchmarks](../benchmarks/graph/RESULTS.md).
