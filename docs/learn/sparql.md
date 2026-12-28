---
description: Query and update RDF 1.2 graphs with SPARQL patterns, joins, filters, optional edges, paths, named graphs, aggregates, annotations, and atomic updates.
---

# 3. Querying and updating with SPARQL

SPARQL is the W3C query and update language for RDF. A SPARQL query writes a graph pattern with variables starting with `?` (or `$`), and the engine binds those variables to every matching subgraph in the dataset.

Every example in this chapter runs against the `ops-catalog.trig` dataset loaded into `./ops-book` in [Chapter 1](rdf-graphs.md), with the `ops:billing-api` dependency annotation from [Chapter 2](statements-and-provenance.md).

## Patterns, joins, and filtering

### Basic graph patterns

A basic graph pattern lists one or more triple patterns inside `WHERE { ... }`. Whenever two patterns share a variable name, SPARQL joins them automatically without foreign keys or explicit `JOIN` clauses.

```sparql
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

SELECT ?service ?label ?dep WHERE {
  ?service a ops:Service ;
           rdfs:label ?label ;
           ops:dependsOn ?dep .
  FILTER(LANG(?label) = "en")
}
ORDER BY ?service ?dep
```

`FILTER` narrows solutions using boolean expressions such as language checks, numeric comparisons, or regular expressions.

### Optional edges, negation, and alternatives

Plain patterns act as inner joins: querying `?service ops:runbook ?runbook` drops `ops:refund-worker` because it has no runbook. Four pattern combinators handle incomplete or branching graph structures:

- **`OPTIONAL`:** keeps left-hand matches even when the optional block fails to match, leaving its variables unbound.
- **`MINUS`:** removes solutions from the left side that match the right-hand pattern on shared variables.
- **`UNION`:** merges solutions from two alternative graph patterns.
- **`BIND`:** computes a new variable value per row from existing bindings.

This query lists every service's English label, preserves missing runbooks with `OPTIONAL`, and excludes services owned by `ops:team-platform` with `MINUS`:

```sparql
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

SELECT ?name ?runbook WHERE {
  ?service a ops:Service ;
           rdfs:label ?name .
  OPTIONAL { ?service ops:runbook ?runbook }
  MINUS    { ?service ops:owner ops:team-platform }
  FILTER(LANG(?name) = "en")
}
ORDER BY ?name
```

`UNION` combines distinct classes into one normalized output column:

```sparql
PREFIX ops: <https://ops.example/>

SELECT ?store ?kind WHERE {
  { ?store a ops:PiiStore .   BIND("pii" AS ?kind) }
  UNION
  { ?store a ops:CacheStore . BIND("cache" AS ?kind) }
}
ORDER BY ?kind
```

## Property paths and recursion

Fixed two-hop patterns break as soon as another microservice sits between `ops:checkout` and `ops:ledger-db`. A **property path** uses regular-expression operators over predicates to traverse chains of arbitrary depth:

| Operator | Meaning |
|---|---|
| `p+` | One or more `p` edges in sequence. |
| `p*` | Zero or more `p` edges (includes the starting node). |
| `p?` | Zero or one `p` edge. |
| `p/q` | A `p` edge followed directly by a `q` edge. |
| `^p` | A `p` edge traversed backwards from object to subject. |
| `p\|q` | Either a `p` edge or a `q` edge. |

Find every service that reaches a PII store across any number of dependencies:

```sparql
PREFIX ops: <https://ops.example/>

SELECT ?service ?store WHERE {
  ?service a ops:Service ;
           ops:dependsOn+ ?store .
  ?store a ops:PiiStore .
}
ORDER BY ?service
```

Both `ops:billing-api` (one hop) and `ops:checkout` (two hops) match `ops:ledger-db`.

## Named graphs, aggregates, and annotations

By default, queries read only the default graph, so `ops:refund-worker` does not reach `ops:ledger-db` because the `owl:sameAs` alias lives inside `ops:telemetry-feed`.

### Named graphs and `GRAPH`

Wrap a pattern in `GRAPH ?g { ... }` to inspect named graphs and bind their IRIs:

```sparql
SELECT ?g ?s ?p ?o WHERE {
  GRAPH ?g { ?s ?p ?o }
}
ORDER BY ?g ?s ?p
```

Combining the default graph (`<urn:x-arq:DefaultGraph>`) with `ops:telemetry-feed` in `FROM` clauses and traversing aliases in either direction reveals that `ops:refund-worker` reaches a PII store:

```sparql
PREFIX ops: <https://ops.example/>
PREFIX owl: <http://www.w3.org/2002/07/owl#>

ASK
FROM <urn:x-arq:DefaultGraph>
FROM ops:telemetry-feed
WHERE {
  ops:refund-worker (ops:dependsOn|owl:sameAs|^owl:sameAs)+/a ops:PiiStore
}
```

### Aggregates and RDF 1.2 annotations

Grouping with `GROUP BY` feeds aggregate functions (`COUNT`, `SUM`, averages, extrema, and string concatenation), while `HAVING` filters groups after aggregation:

```sparql
PREFIX ops: <https://ops.example/>

SELECT ?service (COUNT(DISTINCT ?dep) AS ?deps) WHERE {
  ?service a ops:Service ;
           ops:dependsOn+ ?dep .
}
GROUP BY ?service
HAVING(COUNT(DISTINCT ?dep) > 1)
ORDER BY DESC(?deps)
```

SPARQL 1.2 also matches annotation syntax directly to pull provenance metadata off an edge:

```sparql
PREFIX ops:  <https://ops.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>

SELECT ?dep ?doc ?verified WHERE {
  ops:billing-api ops:dependsOn ?dep
    {| prov:wasDerivedFrom ?doc ;
       ops:verifiedOn ?verified |} .
}
```

## Query forms and atomic updates

SPARQL defines four query forms, including `SELECT`:

- **`SELECT`:** returns a table of variable bindings.
- **`ASK`:** returns a boolean indicating whether at least one solution exists.
- **`CONSTRUCT`:** builds a new RDF graph by filling a triple template for each solution.
- **`DESCRIBE`:** returns an RDF graph describing the named or bound resources (concise bounded descriptions plus reifiers by default in Sparkles).

```sparql
PREFIX ops: <https://ops.example/>

CONSTRUCT { ?service ops:touchesStoreKind ?kind }
WHERE {
  ?service a ops:Service ;
           ops:dependsOn+ ?dep .
  ?dep a ?kind .
  FILTER(?kind != ops:Service)
}
```

SPARQL Update modifies graphs atomically inside one transaction. `INSERT DATA` and `DELETE DATA` mutate literal triples, while `DELETE ... INSERT ... WHERE` rewrites matched patterns atomically:

```sparql
PREFIX ops: <https://ops.example/>

INSERT DATA {
  ops:refund-worker ops:runbook <https://runbooks.example/refund> .
}
```

```sparql
PREFIX ops: <https://ops.example/>

DELETE { ops:billing-api ops:dependsOn ops:ledger-db }
INSERT { ops:billing-api ops:dependsOn ops:token-vault }
WHERE  { ops:billing-api ops:dependsOn ops:ledger-db }
```

In Sparkles, every committed update creates a numbered commit; reifiers attached to deleted triples stay in the graph as historical provenance unless explicitly removed.

## Next steps

For SPARQL 1.2 execution options, Jena ARQ extensions, federated `SERVICE` queries, and query explain plans, see [SPARQL, protocols, and execution](../features/sparql-and-execution.md).

Continue to [Chapter 4: Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md) to encode dependency rules and class definitions directly inside the graph so callers do not repeat path and alias logic in every query.
