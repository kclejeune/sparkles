---
description: Query and update RDF graphs from scratch with SPARQL patterns, filters, optional edges, unions, property paths, named graphs, aggregates, CONSTRUCT, multi-resource DESCRIBE, updates, time travel, and Sparkles search extensions.
---

# SPARQL

**SPARQL** is the W3C query and update language for RDF graphs. A query defines a graph
pattern with placeholder **variables** (names starting with `?`, such as `?service` or
`?dep`), and evaluation returns every assignment of stored terms that matches the pattern.
Queries combine pattern matching with relational operators such as projection, filtering,
optional joins, union, and aggregation.

Every command on this page runs against the `./ops-memory` store created in
[Named graphs and loading the operations memory](rdf-graphs.md#named-graphs-and-loading-the-operations-memory).

## Basic triple patterns and implicit joins

A basic triple pattern replaces one or more terms with variables. Matching the pattern
against stored edges binds each variable to the corresponding nodes:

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

Run that pattern against `./ops-memory`:

```sh
sparkles query --loc ./ops-memory \
  'SELECT ?dep WHERE { ops:checkout ops:dependsOn ?dep } ORDER BY ?dep'
```

`SELECT` picks output columns, `WHERE` holds the graph pattern, and `ORDER BY` sorts rows
deterministically. Sparkles remembers prefixes from loaded files for short CLI queries,
while portable query files declare every `PREFIX` explicitly at the top.

When two triple patterns inside `WHERE` share a variable name, SPARQL joins them on that
variable automatically without a `JOIN` keyword or foreign-key column.

## Filtering, optional edges, and alternatives

Real operational graphs mix languages and omit attributes on incomplete records.

### `FILTER` and `OPTIONAL`

List every service's English label and, when present, its runbook:

```sh
sparkles query --loc ./ops-memory '
SELECT ?name ?runbook WHERE {
  ?service a ops:Service ;
           rdfs:label ?name .
  OPTIONAL { ?service ops:runbook ?runbook }
  FILTER(LANG(?name) = "en")
}
ORDER BY ?name'
```

| `?name` | `?runbook` |
|---|---|
| `"Billing API"@en` | `<https://runbooks.example/billing>` |
| `"Checkout API"@en` | `<https://runbooks.example/checkout>` |
| `"Refund worker"@en` | |
| `"Status page"@en` | `<https://runbooks.example/status>` |

- **Implicit join:** repeating `?service` links each `ops:Service` to its `rdfs:label`
  values.
- **`FILTER`:** evaluates a boolean expression on each match, discarding `"API de paiement"@fr`
  and keeping English labels.
- **`OPTIONAL`:** acts like a SQL left outer join, binding `?runbook` when present and
  leaving it empty for `ops:refund-worker`. Omitting `OPTIONAL` drops services without a
  runbook from the result.

### `UNION` and `BIND`

`UNION` combines alternative graph patterns, and `BIND` computes a derived variable value.
Collect both store classes and tag each row with a category string:

```sh
sparkles query --loc ./ops-memory '
SELECT ?store ?kind WHERE {
  { ?store a ops:PiiStore . BIND("pii" AS ?kind) }
  UNION
  { ?store a ops:CacheStore . BIND("cache" AS ?kind) }
}
ORDER BY ?kind'
```

The query returns `ops:session-cache` as `"cache"` and `ops:ledger-db` as `"pii"`.

## Following chains with property paths

Fixed two-hop patterns break as soon as another service sits between `ops:checkout` and
`ops:ledger-db`. A **property path** generalizes a predicate into a regular expression over
edge labels, traversing chains of arbitrary length. Adding `+` matches one or more
consecutive `ops:dependsOn` edges:

```sh
sparkles query --loc ./ops-memory '
SELECT ?service ?store WHERE {
  ?service a ops:Service ;
           ops:dependsOn+ ?store .
  ?store a ops:PiiStore .
}
ORDER BY ?service'
```

Both `ops:billing-api` and `ops:checkout` match `ops:ledger-db`, regardless of chain depth.

| Path syntax | Meaning |
|---|---|
| `p+` | One or more `p` edges in sequence |
| `p*` | Zero or more `p` edges (includes the starting node) |
| `p?` | Zero or one `p` edge |
| `p/q` | A `p` edge followed immediately by a `q` edge |
| `^p` | A `p` edge traversed backwards, from object to subject |
| `p\|q` | Either a `p` edge or a `q` edge |

## Query result forms

SPARQL returns four result shapes from the same pattern-matching engine:

- **`SELECT`:** tabular variable bindings for reports, APIs, and application code.
- **`ASK`:** a boolean (`yes` or `no`) for preflight checks and gates.
- **`CONSTRUCT`:** a new RDF graph built from a triple template for exports and views.
- **`DESCRIBE`:** an RDF graph summarizing one or more resources in a single round trip.

### Building derived graphs with `CONSTRUCT`

Collapse multi-hop dependency chains into direct summary edges from each service to the
store classes it reaches:

```sh
sparkles query --loc ./ops-memory '
CONSTRUCT { ?service ops:touchesStoreKind ?kind }
WHERE {
  ?service a ops:Service ;
           ops:dependsOn+ ?dep .
  ?dep a ?kind .
  FILTER(?kind != ops:Service)
}'
```

Sparkles returns a compact Turtle graph:

```turtle
ops:billing-api ops:touchesStoreKind ops:PiiStore .
ops:checkout ops:touchesStoreKind ops:PiiStore , ops:CacheStore .
ops:status-page ops:touchesStoreKind ops:CacheStore .
```

### Fetching context for several resources with `DESCRIBE`

`DESCRIBE` accepts multiple IRIs (or variables bound in `WHERE`) and returns one combined
graph. SPARQL 1.2 leaves the exact contents implementation-defined; Sparkles defaults to
each resource's concise bounded description (CBD) and supports alternative
[DESCRIBE modes](../USAGE.md#describe-modes):

```sh
sparkles query --loc ./ops-memory 'DESCRIBE ops:checkout ops:billing-api'
```

In default CBD mode, Sparkles returns all outgoing triples for both services, the blank node
for the maintenance window on `ops:checkout`, and the RDF 1.2 reifier annotating the
database dependency on `ops:billing-api`.

## Querying across named graphs and annotations

A plain `WHERE` block reads only the default graph, which hides facts isolated in external
feeds.

### Default and named graphs

Check whether `ops:refund-worker` reaches a PII store in the default graph:

```sh
sparkles query --loc ./ops-memory \
  'ASK { ops:refund-worker ops:dependsOn+/a ops:PiiStore }'
```

Sparkles answers `no` because `ops:payments-gateway` has no outgoing edges in the default
graph. Wrap a pattern in `GRAPH ?graph { ... }` to inspect named feeds:

```sh
sparkles query --loc ./ops-memory '
SELECT ?graph ?s ?p ?o WHERE {
  GRAPH ?graph { ?s ?p ?o }
}
ORDER BY ?s ?p'
```

That query surfaces the four quads inside `ops:telemetry-feed`, including the active
incident and the `owl:sameAs` link between `ops:payments-gateway` and `ops:billing-api`.

Combine specific graphs with `FROM` clauses (using Jena's `<urn:x-arq:DefaultGraph>` IRI for
the default graph) and let the path cross `owl:sameAs` in either direction:

```sh
sparkles query --loc ./ops-memory '
ASK
FROM <urn:x-arq:DefaultGraph>
FROM ops:telemetry-feed
WHERE { ops:refund-worker (ops:dependsOn|owl:sameAs|^owl:sameAs)+/a ops:PiiStore }'
```

Now the answer is `yes` (Sparkles also supports `--union-default-graph` to merge all named
graphs). A negative `ASK` or a `FILTER NOT EXISTS` match proves only that no supporting
triple exists in the queried graphs, never that the fact is globally false.

### Statement annotations

Query RDF 1.2 annotations with the same `{| ... |}` syntax to read the source document and
verification date on `ops:billing-api`:

```sh
sparkles query --loc ./ops-memory '
SELECT ?dep ?doc ?verified WHERE {
  ops:billing-api ops:dependsOn ?dep
    {| prov:wasDerivedFrom ?doc ; ops:verifiedOn ?verified |} .
}'
```

Sparkles returns `ops:ledger-db`, `ops:arch-doc-42`, and `"2026-09-15"^^xsd:date`.

## Aggregating results

SPARQL groups matches with `GROUP BY`, summarizes them with aggregate functions (`COUNT`,
`SUM`, and siblings for averages, extrema, sampling, and concatenation), and filters groups
with `HAVING`. Count distinct transitive dependencies per service and keep services with
more than one:

```sh
sparkles query --loc ./ops-memory '
SELECT ?service (COUNT(DISTINCT ?dep) AS ?deps) WHERE {
  ?service a ops:Service ;
           ops:dependsOn+ ?dep .
}
GROUP BY ?service
HAVING(COUNT(DISTINCT ?dep) > 1)
ORDER BY DESC(?deps)'
```

Only `ops:checkout` qualifies, with `3` distinct transitive dependencies.

## Updating the graph and querying the past

**SPARQL Update** applies deletions and insertions atomically in one transaction. Suppose
the payments team migrates `ops:billing-api` from `ops:ledger-db` onto a tokenized proxy
`ops:token-vault`. Pin a named snapshot first, then commit the update:

```sh
sparkles snapshot create --loc ./ops-memory before-migration
sparkles update --loc ./ops-memory '
DELETE { ops:billing-api ops:dependsOn ops:ledger-db }
INSERT { ops:billing-api ops:dependsOn ops:token-vault }
WHERE  { ops:billing-api ops:dependsOn ops:ledger-db }'
```

Sparkles commits deletions and insertions together, and `--dry-run` previews an update
without committing. The RDF 1.2 reifier annotating the old edge remains as historical
metadata without re-asserting the deleted dependency.

Because Sparkles versions every commit, the same query compares live state against the
pinned snapshot:

```sh
sparkles query --loc ./ops-memory \
  'ASK { ops:checkout ops:dependsOn+/a ops:PiiStore }'
sparkles query --loc ./ops-memory --at snapshot:before-migration \
  'ASK { ops:checkout ops:dependsOn+/a ops:PiiStore }'
```

The live store answers `no`, while the pinned snapshot answers `yes`.
[Time travel and snapshots](../storage/versioning.md#time-travel-and-snapshots) also accepts
commit numbers and timestamps for audit reproduction without separate backup tables.

## Search, graph analysis, and visual querying in Sparkles

Sparkles integrates full-text search, vector similarity, spatial predicates, graph
algorithms, and history inspection directly as SPARQL patterns so their scores join with
ordinary triples. Build a text index and search `rdfs:label` values for `"ledger"`:

```sh
sparkles index text build --loc ./ops-memory
sparkles query --loc ./ops-memory '
PREFIX text: <http://jena.apache.org/text#>
SELECT ?item ?label ?score WHERE {
  (?item ?score ?label) text:query (rdfs:label "ledger" 5) .
}
ORDER BY DESC(?score)'
```

The query returns `ops:ledger-db` with `"Customer ledger database"@en` and its BM25 score.

- **[Full-text search](../search/README.md#full-text-search):** indexes literals with BM25
  scoring through `text:query`.
- **[Vector and hybrid search](../search/README.md#vector-search-and-embeddings):** combines
  HNSW embedding similarity (`spk:vectorSearch`, `spk:hybridSearch`) with graph filters.
- **[GeoSPARQL](../search/README.md#geosparql):** evaluates spatial predicates, distances,
  and geometry filters through `geof:` functions.
- **[Path search](../search/README.md#path-search):** computes shortest, weighted, and
  bounded paths with edge witnesses through `SERVICE path:search`.
- **[Graph algorithms](../search/README.md#graph-algorithms):** runs PageRank, centrality,
  and community detection through `SERVICE algo:pageRank` and sibling algorithms.
- **[History queries](../storage/versioning.md#diffs-change-feeds-and-history-queries):**
  inspect per-commit additions and removals through `SERVICE hist:changes`.
- **[Visual query builder](../visualization/explore-and-query.md#query-page):** edits
  triple patterns, filters, and optional groups visually in the browser alongside the
  [Pattern pane](../USAGE.md#the-pattern-pane).

Because these extensions are specific to Sparkles or Apache Jena, portable queries keep them
separate from standard SPARQL patterns.

## Further reading

- [Querying](../querying/README.md) documents SPARQL 1.2 conformance, federation, Jena ARQ
  extensions, and streaming execution.
- [Explaining a query](../USAGE.md#explaining-a-query) shows how to profile plans and locate
  slow joins.
- [Incremental views](../querying/incremental-views.md) maintain query answers continuously
  as writes commit.
- [Stored queries](../server/README.md#stored-queries) expose reviewed, parameterized
  queries to applications and agents.
- [Editor integration](../editors.md) configures the Sparkles SPARQL formatter, linter, and
  language server.

Next, [encode domain rules with ontologies and reasoning](ontologies-and-reasoning.md).
