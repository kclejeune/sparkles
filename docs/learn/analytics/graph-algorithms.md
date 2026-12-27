---
description: A projection of service dependencies gives connected components, shortest paths, PageRank scores and communities distinct operational meanings.
---

# Graph algorithms over RDF

A service and its owner connect through an ownership edge. Counting that edge as a
runtime dependency creates routes through teams. A graph projection chooses the nodes,
edge predicates, direction and weights that an algorithm will interpret.

## A dependency projection

Keeping only direct dependency edges from the
[operations catalog](../rdf-graphs.md#named-graphs-and-the-operations-dataset)
gives this adjacency list. The projection includes the endpoints of the five edges.

| Source | Targets | Outdegree |
|---|---|---|
| Checkout | Billing, session cache | 2 |
| Billing | Ledger | 1 |
| Refund worker | Payments gateway | 1 |
| Status page | Session cache | 1 |

The ledger, session cache and gateway have no outgoing edges. A compressed sparse
row representation stores the targets in one array with an offset for each source.
Consecutive offsets delimit a neighborhood. Reversing the edges supports an impact
query starting at a failed dependency.

## Components and routes

A weakly connected component ignores direction. The seven nodes form two such
components, one containing the refund worker and gateway and one containing the other
five nodes. A strongly connected component requires directed paths in both directions.
The graph has no directed cycles, so each node forms its own strong component.

Adding a cache dependency on checkout puts checkout and the cache in one strong
component. The status page can reach that component but has no return path. A
component analysis therefore distinguishes participants in a cycle from callers
exposed to it.

Breadth-first search visits nodes in layers of hop count. Starting at checkout,
billing and the cache are at depth one and the ledger at depth two. For nonnegative
edge costs, Dijkstra's algorithm expands the smallest tentative total cost first.
A direct edge of cost nine loses to two edges of cost three each. Sparkles
[path search](../../search/README.md#path-search) can read costs from reifiers and
return the edges of the chosen route.

## Centrality and flow

PageRank distributes a node's score over its outgoing links. With damping factor d,
a random walker follows a link with probability d and otherwise restarts. In the
uniform model a node without outgoing links redistributes its mass uniformly.

Starting with equal scores of one seventh on the original graph, the cache receives
half of checkout's contribution and all of the status page's contribution. Billing
gets the other half from checkout. The common restart and dangling-node contributions
leave the cache ahead after one iteration for positive damping.

```sparql
PREFIX ops:  <https://ops.example/>
PREFIX algo: <urn:x-sparkles:algo#>
SELECT ?node ?rank WHERE {
  SERVICE algo:pageRank {
    [] algo:predicate ops:dependsOn ;
       algo:direction algo:forward ;
       algo:node ?node ;
       algo:score ?rank .
  }
}
ORDER BY DESC(?rank)
```

This Sparkles service runs locally. The scores describe the chosen direction.
Betweenness centrality instead sums the fraction of shortest paths through a node
over endpoint pairs. Billing lies on the only checkout-to-ledger route. The cache
receives traffic from two callers but lies on no route between two other nodes.

## Communities

Community detection looks for groups with dense internal connections. Modularity
compares observed internal edge weight with an expectation based on degrees.
Methods such as Louvain move nodes between groups and aggregate groups for further
optimization. A community boundary can cut a connected component.

Changing the projection, resolution or random seed can change assignments. A
reproducible [analysis](../../guides/analyze.md) records those choices with the
input commit. Assigning a team to a service still requires an ownership assertion.
