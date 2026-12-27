---
description: Property paths find reachable stores, while subqueries and grouping control which routes, endpoints and service records contribute to a count.
---

# Property paths and aggregates

A deployment review needs the number of dependencies reachable from each service.
Counting direct edges misses the ledger behind billing. Counting paths can charge the
same endpoint twice. The unit of the count determines the query.

## Paths as regular expressions

The [operations catalog](../rdf-graphs.md#named-graphs-and-the-operations-dataset)
gives checkout two direct targets. One more step from billing reaches the ledger.
A sequence composes two edge relations, an alternative takes either, and an inverse
reverses the direction of an edge.

```sparql
PREFIX ops: <https://ops.example/>
SELECT ?caller WHERE {
  ops:ledger-db ^ops:dependsOn+ ?caller .
}
ORDER BY ?caller
```

Billing and checkout reach the ledger in one or more steps. The refund worker stops
at the payments gateway in this graph. A path stays within its active graph. Reading
an alias from telemetry requires a [different dataset selection](../sparql.md#named-graphs-and-annotations).

A traversal can track pairs of graph nodes and states of an automaton for the expression.
Returning to a node with a different state can expose a different suffix. Revisiting
the same pair adds no new reachable endpoints.

## Cycles and multiplicity

Suppose the cache also depends on checkout. A positive-length walk from checkout now
returns to its starting point. The repeated path with a plus sign includes checkout
once. A star also permits the empty walk, so it includes checkout even before the
extra edge arrives.

A fixed sequence behaves differently. Suppose instead that the cache depends on the
ledger. A two-step sequence from checkout to the ledger has two intermediate bindings,
billing and the cache. Projecting the intermediate variable away leaves two rows.
An arbitrary-length dependency path from that start reports the ledger once. Neither
form returns an ordered list of steps. [Path search](../../guides/analyze.md) supplies
witnesses when the route matters.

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

The inline table restricts the starts to three services. Each group contains the
endpoints for one service. The group filter removes billing and the refund worker
because each reaches one endpoint. The subquery exports only the service and count.
The outer join produces two checkout rows, each with a count of three and a true
review flag.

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

The ledger is a store included here as a control. Its one unextended row contributes
one to the row count and zero to the bound count. Checkout contributes two to both.
A zero-length path would bind the ledger to itself and change the meaning of zero.
