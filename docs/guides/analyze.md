---
description: Choose between property paths, path search and graph algorithms to connect, rank and group the resources in a graph.
---

# Graph analysis

Some questions depend on how resources connect more than on what each one says. Who links
two people? Which part would affect the most products if it failed? Sparkles answers these
with property paths, path search and graph algorithms over the same data that SPARQL reads.

## Method selection

- **Whether two resources connect:** use a property path such as `foaf:knows+` in an
  ordinary [SPARQL query](../querying/README.md).
- **How they connect:** use [path search](../USAGE.md#finding-paths), which returns the
  edges of the shortest paths, the cheapest paths or all paths up to a length.
- **Which resources matter, and which belong together:** use
  [graph algorithms](../USAGE.md#graph-algorithms) such as PageRank and Leiden communities.
- **What the neighbourhood looks like:** use
  [Explore](../visualization/explore-and-query.md#explore) in the workbench.

## Resource ranking

PageRank gives a high score to a person whom other well-connected people know. This command
scores every person in a local store by their `foaf:knows` links.

```sh
sparkles algo run --loc db pageRank --predicate http://xmlns.com/foaf/0.1/knows
```

A query can call the same algorithm through `SERVICE algo:pageRank` and join the scores
with other patterns.

## Limits

A path search without a predicate follows every triple, so name the predicates where
possible. The [path search](../API.md#path-search) and
[graph algorithm](../API.md#graph-algorithms) references list the parameters and bounds.

## Next steps

See the [graph measurements](../benchmarks/graph/RESULTS.md), or combine paths with
[text, vector and spatial search](../search/README.md).
