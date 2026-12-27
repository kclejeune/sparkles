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

The ledger, session cache and payments gateway have no outgoing edges. A compressed sparse
row (CSR) layout packs all target lists into one contiguous array indexed by per-source
offsets, so consecutive offsets delimit each node's neighborhood. Reversing edge direction
turns forward dependency tracing into a backward failure-impact scan starting at a faulted
store.

## Components and routes

Weakly connected components ignore edge direction, partitioning these seven nodes into two
components: the refund worker with its gateway, and the remaining five nodes. Strongly
connected components require directed paths in both directions; because this catalog is
acyclic, every node forms its own singleton strong component.

Adding an edge from the cache back to checkout merges checkout and the cache into one
two-node strong component. The status page can still reach that cycle without returning to
itself, so strong component analysis separates nodes participating in a cycle from
upstream callers merely exposed to it.

Breadth-first search explores nodes in layers of hop count, placing billing and the cache
at depth one from checkout and the ledger at depth two. With nonnegative edge weights,
Dijkstra's algorithm expands the lowest tentative total cost first, so a direct edge of
cost nine loses to two edges of cost three each. Sparkles
[path search](../../search/README.md#path-search) can read edge weights from RDF 1.2
reifiers and return the exact edges along the chosen route.

## Centrality and flow

PageRank distributes each node's score across its outgoing edges. With damping factor d, a
random walker follows an outgoing link with probability d and restarts uniformly
otherwise, while nodes with no outgoing links redistribute their mass uniformly across the
graph.

Starting from equal scores of 1/7 on the original catalog, the session cache receives
damped incoming edge contributions of d/14 from checkout plus d/7 from the status page,
whereas billing receives only d/14 from checkout. Because restart and dangling-node mass
apply equally to every node, the cache leads after the first iteration for any positive
damping factor.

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

This Sparkles service executes locally and reflects the chosen edge direction. Betweenness
centrality measures a different structural role by summing the fraction of shortest paths
passing through each node across endpoint pairs. Billing sits on the sole
checkout-to-ledger route, whereas the cache draws traffic from two callers without lying
on any path between two other nodes.

## Communities

Community detection partitions a graph into groups with dense internal edges. Modularity
compares observed internal edge weight against a degree-based null expectation, and
algorithms such as Louvain iteratively move nodes between groups and aggregate those
groups into coarser networks, even when a community boundary cuts across a connected
component.

Because changing the projection, resolution parameter or random seed can shift group
assignments, a reproducible [analysis](../../guides/analyze.md) records those parameters
alongside the input commit. Operational team ownership still comes from explicit catalog
assertions, since structural communities reflect call topology.
