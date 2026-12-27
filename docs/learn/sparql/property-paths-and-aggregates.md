---
description: Property paths find reachable stores, while subqueries and grouping control which routes, endpoints and service records contribute to a count.
---

# Property paths and aggregates

A deployment review needs the number of dependencies reachable from each service.
Counting direct edges misses the ledger behind billing, while counting raw paths can
charge the same endpoint twice, so the unit of the count determines the query.

## Paths as regular expressions

The [operations catalog](../rdf-graphs.md#named-graphs-and-the-operations-dataset)
gives checkout two direct targets, and one more hop from billing reaches the ledger.
In a property path, a sequence composes two edge relations, an alternative accepts either,
and an inverse reverses edge direction.

```sparql
PREFIX ops: <https://ops.example/>
SELECT ?caller WHERE {
  ops:ledger-db ^ops:dependsOn+ ?caller .
}
ORDER BY ?caller
```

Both billing and checkout reach the ledger in one or more hops, while the refund worker
stops at the payments gateway in this graph. Because a property path evaluates inside the
active graph, crossing the telemetry alias requires a
[different dataset selection](../sparql.md#named-graphs-and-annotations).

An evaluator can traverse a path by tracking pairs of graph nodes and finite-automaton
states. Reaching the same node in a new automaton state can unlock a different suffix,
while revisiting an already seen state pair adds no new reachable endpoints and keeps
cycles finite.

## Cycles and multiplicity

Suppose the cache also depends on checkout, so a positive-length walk from checkout
returns to its origin. The one-or-more path (`+`) includes checkout once, whereas the
zero-or-more path (`*`) allows the empty walk and includes checkout even before that
cycle edge exists.

A fixed sequence behaves differently because it expands into a join with an intermediate
variable. If the cache instead depends on the ledger, a two-step sequence from checkout
to the ledger matches through two intermediates, billing and the cache, leaving two rows
after projection. An arbitrary-length path between the same endpoints reports the ledger
once. Neither form returns the ordered list of hops; [path search](../../guides/analyze.md)
supplies route witnesses when the intermediate steps matter.

## Grouping before a join

The original graph has two checkout labels. Grouping dependencies inside a subquery
keeps the language choice out of the count.

```sparql
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
SELECT ?service ?label ?total ?review WHERE {
  {
    SELECT ?service (COUNT(DISTINCT ?dep) AS ?total) WHERE {
      VALUES ?service { ops:checkout ops:billing-api ops:refund-worker }
      ?service ops:dependsOn+ ?dep .
    }
    GROUP BY ?service
    HAVING (COUNT(DISTINCT ?dep) >= 2)
  }
  ?service rdfs:label ?label .
  BIND(?total > 2 AS ?review)
}
ORDER BY LANG(?label)
```

The inline `VALUES` table restricts the starting set to three services, and `GROUP BY`
collects the reachable endpoints for each one. Because billing and the refund worker each
reach only one endpoint, the `HAVING` clause filters both out. The subquery exports just
the service and its count, so the outer label join yields two checkout rows, each carrying
a count of three and a true review flag.

## Empty groups and missing values

A required path drops a service with no dependency before grouping. A report that
includes idle services starts from their type and makes the path optional.

```sparql
PREFIX ops: <https://ops.example/>
SELECT ?service (COUNT(*) AS ?rows) (COUNT(?dep) AS ?bound) WHERE {
  VALUES ?service { ops:checkout ops:ledger-db }
  OPTIONAL { ?service ops:dependsOn ?dep }
}
GROUP BY ?service
ORDER BY ?service
```

The ledger is a store included here as a zero-dependency control. Its single unextended
row contributes one to `COUNT(*)` and zero to `COUNT(?dep)`, whereas checkout contributes
two to both. Using a zero-length path (`*`) would bind the ledger to itself and turn that
zero into one.
