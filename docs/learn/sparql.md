---
description: Query and update RDF graphs from scratch with SPARQL patterns, filters, optional edges, unions, property paths, named graphs, aggregates, CONSTRUCT, multi-resource DESCRIBE, updates, time travel, and Sparkles search extensions.
---

# SPARQL

A service dependency query matches edges against a pattern. SPARQL, the W3C query
and update language for RDF, binds variables in that pattern to terms in the graph.

[Query algebra](sparql/algebra-and-evaluation.md) explains which bindings survive a join.
[Paths and aggregates](sparql/property-paths-and-aggregates.md) counts dependencies
across several hops. [Updates and federation](sparql/updates-federation-and-time.md)
examines which inputs a historical query can reproduce.

The examples use the [operations dataset](rdf-graphs.md#named-graphs-and-the-operations-dataset).
Upload `ops-memory.trig` to a fresh dataset and run the queries in the Query page.
The [operations preset](http://localhost:3030/ui/datasets?demo=ops-demo) has its own
starter queries and different results.

## Graph patterns

### Basic triple patterns and implicit joins

A basic triple pattern replaces one or more terms with variables and matches against
stored edges:

```mermaid
flowchart TD
    subgraph pattern["SPARQL pattern"]
        q1["ops:checkout"] -.->|"ops:dependsOn"| qv["?dep"]
    end
    subgraph stored["Stored graph edges"]
        s1["ops:checkout"] -->|"ops:dependsOn"| o1["ops:billing-api"]
        s1 -->|"ops:dependsOn"| o2["ops:session-cache"]
    end
    subgraph bindings["Variable bindings"]
        r1["?dep = ops:billing-api"]
        r2["?dep = ops:session-cache"]
    end
    qv -.->|"matches"| o1
    qv -.->|"matches"| o2
    o1 --> r1
    o2 --> r2
```

```sparql
PREFIX ops: <https://ops.example/>
SELECT ?dep WHERE { ops:checkout ops:dependsOn ?dep } ORDER BY ?dep
```

The `WHERE` clause holds the graph pattern, `SELECT` chooses output columns, and
`ORDER BY` sorts rows deterministically. Whenever two patterns share a variable name,
SPARQL joins them automatically with no `JOIN` keyword or foreign-key column.

### Filters, optional edges, and alternatives

#### `FILTER` and `OPTIONAL`

An inner join drops any service missing a runbook. Combining `FILTER` with `OPTIONAL`
keeps English labels while preserving `ops:refund-worker` with an empty `?runbook`:

```sparql
PREFIX ops: <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
SELECT ?name ?runbook WHERE {
  ?service a ops:Service ;
           rdfs:label ?name .
  OPTIONAL { ?service ops:runbook ?runbook }
  FILTER(LANG(?name) = "en")
}
ORDER BY ?name
```

| `?name` | `?runbook` |
|---|---|
| `"Billing API"@en` | `<https://runbooks.example/billing>` |
| `"Checkout API"@en` | `<https://runbooks.example/checkout>` |
| `"Refund worker"@en` | |
| `"Status page"@en` | `<https://runbooks.example/status>` |

#### `UNION` and `BIND`

Alternative branches merge with `UNION`, and `BIND` computes a derived column value:

```sparql
PREFIX ops: <https://ops.example/>
SELECT ?store ?kind WHERE {
  { ?store a ops:PiiStore . BIND("pii" AS ?kind) }
  UNION
  { ?store a ops:CacheStore . BIND("cache" AS ?kind) }
}
ORDER BY ?kind
```

The result tags `ops:session-cache` as `"cache"` and `ops:ledger-db` as `"pii"`.

### Property paths

Fixed two-hop patterns break as soon as another service appears between `ops:checkout` and
`ops:ledger-db`. A **property path** turns a predicate into a regular expression over edge
labels, matching chains of any length:

```sparql
PREFIX ops: <https://ops.example/>
SELECT ?service ?store WHERE {
  ?service a ops:Service ;
           ops:dependsOn+ ?store .
  ?store a ops:PiiStore .
}
ORDER BY ?service
```

Both `ops:billing-api` and `ops:checkout` reach `ops:ledger-db` regardless of chain depth.

| Syntax | Meaning |
|---|---|
| `p+` | One or more `p` edges in sequence. |
| `p*` | Zero or more `p` edges (includes the starting node). |
| `p?` | Zero or one `p` edge. |
| `p/q` | A `p` edge followed immediately by a `q` edge. |
| `^p` | A `p` edge traversed backwards, object to subject. |
| `p\|q` | Either a `p` edge or a `q` edge. |

## Results and graph selection

### Query result forms

A `SELECT` query returns rows of bindings. An `ASK` query tests for at least one
solution. Both `CONSTRUCT` and `DESCRIBE` return graphs. A construction template
chooses the triples to emit for each solution.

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

That `CONSTRUCT` collapses multi-hop dependencies into direct summary triples:

```turtle
PREFIX ops: <https://ops.example/>
ops:billing-api ops:touchesStoreKind ops:PiiStore .
ops:checkout ops:touchesStoreKind ops:PiiStore , ops:CacheStore .
ops:status-page ops:touchesStoreKind ops:CacheStore .
```

`DESCRIBE` takes multiple IRIs (or bound variables) and defaults to each resource's
concise bounded description (CBD), including inline blank nodes and RDF 1.2 reifiers
([DESCRIBE modes](../USAGE.md#describe-modes)):

```sparql
PREFIX ops: <https://ops.example/>
DESCRIBE ops:checkout ops:billing-api
```

### Named graphs and annotations

A plain `WHERE` block reads only the default graph, which hides facts isolated inside
external feeds. Checking `ops:refund-worker` against the default graph returns `no`
because `ops:payments-gateway` has no outgoing catalog edges:

```sparql
PREFIX ops: <https://ops.example/>
ASK { ops:refund-worker ops:dependsOn+/a ops:PiiStore }
```

Wrap a pattern in `GRAPH ?graph { ... }` to inspect named graphs and surface the four
quads inside `ops:telemetry-feed`:

```sparql
SELECT ?graph ?s ?p ?o WHERE {
  GRAPH ?graph { ?s ?p ?o }
}
ORDER BY ?s ?p
```

Combining graphs with `FROM` (using `<urn:x-arq:DefaultGraph>` for the default graph) and
allowing `owl:sameAs` in either direction flips the answer to `yes`:

```sparql
PREFIX ops: <https://ops.example/>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
ASK
FROM <urn:x-arq:DefaultGraph>
FROM ops:telemetry-feed
WHERE { ops:refund-worker (ops:dependsOn|owl:sameAs|^owl:sameAs)+/a ops:PiiStore }
```

A negative `ASK` or `FILTER NOT EXISTS` proves only that no supporting triple exists in
the queried graphs, never that the fact is globally false. To read RDF 1.2 statement
provenance, match the same `{| ... |}` annotation syntax used when writing triples:

```sparql
PREFIX ops: <https://ops.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
SELECT ?dep ?doc ?verified WHERE {
  ops:billing-api ops:dependsOn ?dep
    {| prov:wasDerivedFrom ?doc ; ops:verifiedOn ?verified |} .
}
```

That query returns `ops:ledger-db`, `ops:arch-doc-42`, and `"2026-09-15"^^xsd:date`.

### Aggregates

`GROUP BY` collects matching rows, aggregate functions (`COUNT`, `SUM`, averages, extrema,
and concatenation) summarize each group, and `HAVING` filters groups:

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

Only `ops:checkout` qualifies, with `3` distinct transitive dependencies.

## Updates and historical snapshots

Sparkles commits both templates in one transaction. Before running the update,
create a snapshot named `before-migration` in the dataset page's Snapshots panel.
The update moves billing from the ledger to a token vault.

```sparql
PREFIX ops: <https://ops.example/>
DELETE { ops:billing-api ops:dependsOn ops:ledger-db }
INSERT { ops:billing-api ops:dependsOn ops:token-vault }
WHERE  { ops:billing-api ops:dependsOn ops:ledger-db }
```

The old reifier stays in the live graph as evidence of the retired dependency.
The Query page's At field accepts `snapshot:before-migration` to replay the earlier
answer.

```mermaid
flowchart TD
    snap["Snapshot: before-migration"] --> q1["ASK checkout -> PiiStore: yes"]
    snap --> upd["Atomic DELETE / INSERT"]
    upd --> live["Live commit (ledger-db replaced)"]
    live --> q2["ASK checkout -> PiiStore: no"]
    live --> meta["Old reifier kept as history"]
```

Because this update replaces `ops:ledger-db` with `ops:token-vault`, use a fresh dataset
such as `ops-rules` when continuing to the reasoning lesson. See
[Time travel and snapshots](../storage/versioning.md#time-travel-and-snapshots) for
commit numbers, named snapshots, timestamps, and dry-run update previews.

## Search, graph analysis, and visual queries

Sparkles exposes full-text search, vector similarity, spatial predicates, graph
algorithms, and commit history directly as SPARQL patterns so scores join with triples.
Enable indexing first through **Enable…** in the dataset page's **Full-text search**
panel. The text query ranks matching labels by BM25.

```sparql
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX text: <http://jena.apache.org/text#>
SELECT ?item ?label ?score WHERE {
  (?item ?score ?label) text:query (rdfs:label "ledger" 5) .
}
ORDER BY DESC(?score)
```

- **[Full-text search](../search/README.md#full-text-search):** indexes literals with BM25
  scoring via `text:query`.
- **[Vector and hybrid search](../search/README.md#vector-search-and-embeddings):** combines
  HNSW similarity (`spk:vectorSearch`, `spk:hybridSearch`) with graph filters.
- **[GeoSPARQL](../search/README.md#geosparql):** evaluates spatial predicates and
  distances through `geof:` functions.
- **[Path search](../search/README.md#path-search):** finds shortest and weighted paths
  with edge witnesses via `SERVICE path:search`.
- **[Graph algorithms](../search/README.md#graph-algorithms):** runs PageRank, centrality,
  and communities via `SERVICE algo:pageRank` and siblings.
- **[History queries](../storage/versioning.md#diffs-change-feeds-and-history-queries):**
  inspects per-commit deltas via `SERVICE hist:changes`.
- **[Visual query builder](../visualization/explore-and-query.md#query-page):** edits
  patterns, filters, and optional groups in the browser **Pattern** pane.

## Further reading

- [Querying](../querying/README.md) covers SPARQL 1.2 conformance, federation, Jena ARQ
  extensions, and streaming execution.
- [Explaining a query](../USAGE.md#explaining-a-query) shows how to profile plans and spot
  slow joins.
- [Incremental views](../querying/incremental-views.md) maintain answers continuously as
  writes commit.
- [Stored queries](../server/README.md#stored-queries) expose reviewed, parameterized
  queries to applications and agents.
- [Editor integration](../editors.md) configures the Sparkles formatter, linter, and
  language server.
- [Ontologies and reasoning](ontologies-and-reasoning.md) derives deployment policy from dependencies.
