---
description: Query and update RDF graphs from scratch with SPARQL patterns, filters, optional edges, unions, property paths, named graphs, aggregates, CONSTRUCT, multi-resource DESCRIBE, updates, time travel, and Sparkles search extensions.
---

# SPARQL

An operations assistant stores facts in a graph so it can answer concrete questions before
taking action: which services depend on customer PII, which services lack a runbook, which
external feed asserted an alias, and whether a migration actually removed a sensitive
dependency.

**SPARQL** is the W3C query and update language for RDF graphs. Conceptually, a SPARQL
query is a graph pattern with placeholders called **variables** (names starting with `?`,
such as `?service` or `?dep`). Evaluating the query finds every assignment of graph terms
to those variables that makes the pattern match the stored data — subgraph pattern matching
paired with relational operators such as projection, filtering, left outer join, union, and
aggregation.

Every command on this page runs against the `./ops-memory` store created in
[Named graphs and loading the operations memory](rdf-graphs.md#named-graphs-and-loading-the-operations-memory).

## Basic triple patterns and implicit joins

The simplest SPARQL query replaces one term in a triple with a variable. This command asks
which components `ops:checkout` directly depends on:

```sh
sparkles query --loc ./ops-memory \
  'SELECT ?dep WHERE { ops:checkout ops:dependsOn ?dep } ORDER BY ?dep'
```

Sparkles returns `<https://ops.example/billing-api>` and `<https://ops.example/session-cache>`.
`SELECT ?dep` chooses which variable columns appear in the output, `WHERE { ... }` holds the
graph pattern, and `ORDER BY ?dep` sorts the rows deterministically.

Sparkles remembers prefix declarations from loaded files, so short interactive CLI commands
can omit `PREFIX` lines. Any query shared across tools or saved in a `.rq` file should
declare every prefix explicitly at the top, such as `PREFIX ops: <https://ops.example/>`.

When two triple patterns inside `WHERE` share a variable, SPARQL joins them on that
variable automatically. There is no `JOIN` keyword and no foreign-key column to remember.

## Filtering, optional edges, and alternatives

Real graphs are rarely uniform: some services carry labels in multiple languages, and some
are missing optional attributes such as a runbook URL.

### `FILTER` and `OPTIONAL`

This query lists every service's English label and, when present, its runbook:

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

Three clauses work together here:

- The two patterns sharing `?service` match every resource of type `ops:Service` together
  with each of its `rdfs:label` values.
- **`FILTER(LANG(?name) = "en")`** evaluates a boolean predicate on each candidate match,
  discarding `"API de paiement"@fr` while keeping English labels.
- **`OPTIONAL { ... }`** acts like a SQL `LEFT OUTER JOIN`. It binds `?runbook` when the
  edge exists and leaves `?runbook` unbound when it does not, preserving `"Refund worker"@en`.
  Without `OPTIONAL`, `ops:refund-worker` would disappear silently from the result — a
  common source of incomplete reports over sparse graphs.

### `UNION` and `BIND`

**`UNION`** combines results from alternative graph patterns, and **`BIND(expr AS ?var)`**
assigns a computed value to a variable. This query collects both kinds of data stores in
the catalog and tags each row with a short category string:

```sh
sparkles query --loc ./ops-memory '
SELECT ?store ?kind WHERE {
  { ?store a ops:PiiStore . BIND("pii" AS ?kind) }
  UNION
  { ?store a ops:CacheStore . BIND("cache" AS ?kind) }
}
ORDER BY ?kind'
```

It returns `ops:session-cache` labeled `"cache"` and `ops:ledger-db` labeled `"pii"`.

## Following chains with property paths

`ops:ledger-db` sits two hops away from `ops:checkout` through `ops:billing-api`. Writing
two explicit triples breaks the moment a third service sits in the middle.

A **property path** generalizes a predicate into a regular expression over edge labels,
letting a single pattern traverse chains of arbitrary depth. Adding `+` after `ops:dependsOn`
matches one or more consecutive `ops:dependsOn` edges:

```sh
sparkles query --loc ./ops-memory '
SELECT ?service ?store WHERE {
  ?service a ops:Service ;
           ops:dependsOn+ ?store .
  ?store a ops:PiiStore .
}
ORDER BY ?service'
```

The query returns both `ops:billing-api` and `ops:checkout` paired with `ops:ledger-db`,
even if future architectures insert additional services along the chain.

| Path syntax | Meaning |
|---|---|
| `p+` | One or more `p` edges in sequence |
| `p*` | Zero or more `p` edges (includes the starting node) |
| `p?` | Zero or one `p` edge |
| `p/q` | A `p` edge followed immediately by a `q` edge |
| `^p` | A `p` edge traversed backwards, from object to subject |
| `p\|q` | Either a `p` edge or a `q` edge |

## Choosing the shape of the answer

Not every caller wants a table of rows. SPARQL provides four query forms that return
different result shapes from the same pattern-matching engine:

- **`SELECT`** returns a table of variable bindings, suited to reports, APIs, and
  application logic.
- **`ASK`** returns a boolean (`yes` or `no`), suited to deployment gates and preflight
  checks.
- **`CONSTRUCT`** builds a brand-new RDF graph from a triple template, suited to materialized
  views, exports, and distilled context graphs.
- **`DESCRIBE`** returns an RDF graph describing one or more named resources, suited to
  interactive exploration and gathering entity context in one round trip.

### Building derived graphs with `CONSTRUCT`

This `CONSTRUCT` query collapses multi-hop dependency chains into direct summary edges from
each service to the kinds of non-service stores it reaches:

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

It returns a compact Turtle graph containing:

```turtle
ops:billing-api ops:touchesStoreKind ops:PiiStore .
ops:checkout ops:touchesStoreKind ops:PiiStore , ops:CacheStore .
ops:status-page ops:touchesStoreKind ops:CacheStore .
```

### Fetching context for several resources with `DESCRIBE`

`DESCRIBE` accepts multiple IRIs (or variables bound in a `WHERE` clause) and returns a
single RDF graph describing all of them together. SPARQL 1.2 leaves the exact contents of a
`DESCRIBE` graph implementation-defined; by default, Sparkles returns each resource's
concise bounded description (CBD), and datasets can switch modes via
[DESCRIBE modes](../USAGE.md#describe-modes):

```sh
sparkles query --loc ./ops-memory 'DESCRIBE ops:checkout ops:billing-api'
```

In Sparkles's default CBD mode, this returns all outgoing triples for both `ops:checkout`
and `ops:billing-api`, the connected blank node for `ops:checkout`'s maintenance window, and
the RDF 1.2 reifier annotating `ops:billing-api ops:dependsOn ops:ledger-db`. Passing
several target IRIs lets an agent fetch full context for a set of related services in one
query without listing every predicate name ahead of time.

## Querying across named graphs and annotations

Ask the store whether `ops:refund-worker` reaches a PII store:

```sh
sparkles query --loc ./ops-memory \
  'ASK { ops:refund-worker ops:dependsOn+/a ops:PiiStore }'
```

The answer is `no`. By default, a plain `WHERE` block reads only the **default graph**. In
the default graph, `ops:refund-worker` points to `ops:payments-gateway`, which has no
outgoing edges there.

To inspect what external feeds have asserted in named graphs, wrap a pattern in
`GRAPH ?graph { ... }`:

```sh
sparkles query --loc ./ops-memory '
SELECT ?graph ?s ?p ?o WHERE {
  GRAPH ?graph { ?s ?p ?o }
}
ORDER BY ?s ?p'
```

That query reveals four quads inside `ops:telemetry-feed`: the active incident `ops:inc-408`
affecting `ops:billing-api`, and the identity link `ops:payments-gateway owl:sameAs ops:billing-api`.

To query across specific sources together, name them with `FROM` clauses (using Jena's
`<urn:x-arq:DefaultGraph>` IRI to include the default graph alongside `ops:telemetry-feed`)
and allow the path to cross `owl:sameAs` in either direction:

```sh
sparkles query --loc ./ops-memory '
ASK
FROM <urn:x-arq:DefaultGraph>
FROM ops:telemetry-feed
WHERE { ops:refund-worker (ops:dependsOn|owl:sameAs|^owl:sameAs)+/a ops:PiiStore }'
```

Now the answer is `yes`. (Sparkles also supports Jena's `--union-default-graph` option to
merge all named graphs automatically.) That contrast illustrates a vital rule of RDF
querying: an `ASK` returning `no`, or a `FILTER NOT EXISTS` guard matching, proves only that
no supporting triple exists in the queried graphs — never that the fact is false globally.

### Reading statement annotations

RDF 1.2 annotations are directly queryable with the same `{| ... |}` syntax. This query
fetches the source document and verification date attached to `ops:billing-api`'s database
dependency:

```sh
sparkles query --loc ./ops-memory '
SELECT ?dep ?doc ?verified WHERE {
  ops:billing-api ops:dependsOn ?dep
    {| prov:wasDerivedFrom ?doc ; ops:verifiedOn ?verified |} .
}'
```

It returns `ops:ledger-db`, `ops:arch-doc-42`, and `"2026-09-15"^^xsd:date`.

## Aggregating results

SPARQL supports relational-style aggregation with `GROUP BY`, aggregate functions (`COUNT`,
`SUM`, `AVG`, `MIN`, `MAX`, `SAMPLE`, and `GROUP_CONCAT`), and post-aggregation filtering
with `HAVING`.

This query counts distinct transitive dependencies per service and keeps only services with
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

Only `ops:checkout` qualifies, with `3` distinct transitive dependencies (`ops:billing-api`,
`ops:ledger-db`, and `ops:session-cache`).

## Updating the graph and querying the past

Operational facts drift as systems evolve. **SPARQL Update** mutates graphs with the same
triple-pattern syntax, executing deletions and insertions atomically in one transaction.

Suppose the payments team migrates `ops:billing-api` away from `ops:ledger-db` onto a
tokenized proxy `ops:token-vault`. First pin the current commit as a named snapshot, then
apply the update:

```sh
sparkles snapshot create --loc ./ops-memory before-migration
sparkles update --loc ./ops-memory '
DELETE { ops:billing-api ops:dependsOn ops:ledger-db }
INSERT { ops:billing-api ops:dependsOn ops:token-vault }
WHERE  { ops:billing-api ops:dependsOn ops:ledger-db }'
```

Sparkles commits the deletion and insertion together (adding `--dry-run` previews an update
without committing it). Notice that the RDF 1.2 reifier annotating the old dependency stays
in the store as historical evidence without re-asserting the removed edge.

Because every commit in Sparkles versions the entire dataset, the exact same query can
compare current reality against the pinned past:

```sh
sparkles query --loc ./ops-memory \
  'ASK { ops:checkout ops:dependsOn+/a ops:PiiStore }'
sparkles query --loc ./ops-memory --at snapshot:before-migration \
  'ASK { ops:checkout ops:dependsOn+/a ops:PiiStore }'
```

The live store answers `no`, while `--at snapshot:before-migration` answers `yes`.
[Time travel and snapshots](../storage/versioning.md#time-travel-and-snapshots) also accepts
commit numbers and timestamps, letting engineers or auditors reproduce historical answers
without separate backup tables.

## Search, graph analysis, and visual querying in Sparkles

Pure SPARQL excels at exact structural matching. Sparkles integrates full-text search,
vector similarity, spatial queries, graph algorithms, and history inspection directly as
SPARQL patterns so their scores and paths join cleanly with ordinary triples.

Build a full-text index on `./ops-memory` and search `rdfs:label` values for `"ledger"`:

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

Sparkles provides six built-in query extensions alongside visual tooling in its web UI:

- **[Full-text search](../search/README.md#full-text-search)** indexes literals with BM25
  scoring and exposes ranked matches through `text:query`.
- **[Vector and hybrid search](../search/README.md#vector-search-and-embeddings)** combines
  HNSW embedding similarity (`spk:vectorSearch` and `spk:hybridSearch`) with exact graph
  filters in one query.
- **[GeoSPARQL](../search/README.md#geosparql)** evaluates spatial predicates, distances,
  and indexed geometry filters through `geof:` functions.
- **[Path search](../search/README.md#path-search)** computes shortest, weighted, and
  length-bounded paths with edge witnesses through `SERVICE path:search`.
- **[Graph algorithms](../search/README.md#graph-algorithms)** runs PageRank, centrality,
  and community detection over graph projections through `SERVICE algo:pageRank` and sibling
  algorithms.
- **[History queries](../storage/versioning.md#diffs-change-feeds-and-history-queries)**
  inspect per-commit additions and removals through `SERVICE hist:changes`, complementing
  snapshot time travel with `--at`.
- **[Visual query builder](../visualization/explore-and-query.md#query-page)** and the
  [Pattern pane](../USAGE.md#the-pattern-pane) let authors draw and edit triple patterns,
  filters, and optional groups visually in the browser while inspecting live results.

Because these search and analysis patterns are specific to Sparkles or shared with Apache
Jena, portable queries keep them isolated from standard SPARQL patterns.

## Go deeper in Sparkles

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
