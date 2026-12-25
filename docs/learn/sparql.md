---
description: SPARQL by example, covering patterns, optional data, property paths, named graphs, aggregates, updates, time travel and the search extensions in Sparkles.
---

# SPARQL

A SPARQL query is a graph with some parts replaced by variables. The database finds every
way to fill in the variables so that the pattern matches the data.

The examples use the `./bakery` database from [RDF graphs](rdf-graphs.md#named-graphs).
A query runs from the command line as an argument or from a file with `--query`.

```sh
sparkles query --loc ./bakery 'SELECT ?part WHERE { ex:croissant ex:hasIngredient ?part }'
```

The answer is `ex:frangipane`. Sparkles remembers the prefixes of loaded files, so
the short queries on this page leave them out. A query meant for other tools should
declare each one, as in `PREFIX ex: <https://bakery.example/>`.

## Match a pattern

A triple pattern is a triple that can hold variables. Patterns that share a variable join
on it, so there is no `JOIN` keyword and no foreign key to remember. A `WHERE` block
combines triple patterns with clauses such as `OPTIONAL` and `FILTER`.

```sparql
SELECT ?name ?price WHERE {
  ?product a ex:Product ;
           rdfs:label ?name .
  OPTIONAL { ?product ex:price ?price }
  FILTER(LANG(?name) = "en")
}
ORDER BY ?name
```

| `?name` | `?price` |
|---|---|
| Almond croissant | 4.50 |
| Chocolate tart | 6.00 |
| Cinnamon bun | |

`FILTER` keeps only the English labels. `OPTIONAL` keeps the bun, which has no price.
Without `OPTIONAL` the bun would vanish from the answer, a common cause of results that
look complete and are not.

`UNION` combines alternatives. The next query labels each ingredient by the branch that
matched it.

```sparql
SELECT ?ingredient ?kind WHERE {
  { ?ingredient a ex:TreeNut . BIND("nut" AS ?kind) }
  UNION
  { ?ingredient a ex:Dairy . BIND("dairy" AS ?kind) }
}
```

## Follow a path

Almond flour sits two steps from the croissant. A property path reaches it at any depth.

```sparql
SELECT ?product ?ingredient WHERE {
  ?product a ex:Product ;
           ex:hasIngredient+ ?ingredient .
  ?ingredient a ex:TreeNut .
}
```

The query returns `ex:croissant` with `ex:almondFlour`. Recipes can nest further without
any change to it.

| Path | Meaning |
|---|---|
| `ex:hasIngredient+` | One or more steps |
| `ex:hasIngredient*` | Zero or more steps |
| `ex:hasIngredient?` | Zero or one step |
| `ex:hasIngredient/rdfs:label` | One predicate, then another |
| `^ex:hasIngredient` | The link followed backwards |
| `rdfs:label\|skos:prefLabel` | Either predicate |

## Choose the shape of the answer

| Form | Returns | Typical use |
|---|---|---|
| `SELECT` | A table of variable bindings | Reports and application code |
| `ASK` | True or false | Checks and guards |
| `CONSTRUCT` | A new graph built from a template | Exports, views and context for an agent |
| `DESCRIBE` | A graph about one or more resources | Exploration |

This `CONSTRUCT` turns the path query into direct links from each product to the kinds of
ingredient inside it.

```sparql
CONSTRUCT { ?product ex:mayTrigger ?kind }
WHERE { ?product a ex:Product ; ex:hasIngredient+/a ?kind }
```

It returns `ex:croissant ex:mayTrigger ex:Dairy , ex:TreeNut .`

## Choose which graphs to read

A plain pattern reads the default graph. The chocolate tart therefore looks free of nuts.

```sparql
ASK { ex:tart ex:hasIngredient+/a ex:TreeNut }
```

The answer is `no`, because the supplier's claim lives in a named graph. `GRAPH` with a
variable shows who said what.

```sparql
SELECT ?graph ?item ?part WHERE {
  GRAPH ?graph { ?item ex:hasIngredient ?part }
}
```

Jena's union graph, which Sparkles supports, merges every named graph. Naming the sources
with `FROM` gives finer control and can include the default graph.

```sparql
ASK
FROM <urn:x-arq:DefaultGraph>
FROM ex:supplier-feed
WHERE { ex:tart ex:hasIngredient+/a ex:TreeNut }
```

This time the answer is `yes`. The first `no` meant only that the shop's own graph held no
evidence of nuts. The same caution applies to `FILTER NOT EXISTS`, which tests whether a
fact is missing and cannot show that it is false.

Annotations are queryable as well. This pattern finds the evidence behind one recipe line.

```sparql
SELECT ?part ?source ?checked WHERE {
  ex:frangipane ex:hasIngredient ?part
    {| prov:wasDerivedFrom ?source ; ex:checked ?checked |} .
}
```

## Summarize

`GROUP BY` collects rows, aggregates reduce each group to a value, and `HAVING` filters
the groups.

```sparql
SELECT ?product (COUNT(DISTINCT ?part) AS ?parts) WHERE {
  ?product a ex:Product ;
           ex:hasIngredient+ ?part .
}
GROUP BY ?product
HAVING(COUNT(DISTINCT ?part) > 1)
```

Only the croissant qualifies, with three ingredients. SPARQL also provides `SUM`, `AVG`,
`MIN`, `MAX`, `SAMPLE` and `GROUP_CONCAT`.

## Change the graph

SPARQL Update writes with the same patterns. Pin the current state first, then replace the
almond flour.

```sh
sparkles snapshot create --loc ./bakery before-recipe-change
sparkles update --loc ./bakery '
DELETE { ex:frangipane ex:hasIngredient ex:almondFlour }
INSERT { ex:frangipane ex:hasIngredient ex:apricotKernel }
WHERE  { ex:frangipane ex:hasIngredient ex:almondFlour }'
```

Sparkles commits the removal and the insertion together. The annotation on the old recipe
line stays, because it describes that triple without asserting it. The `--dry-run` flag previews an
update without committing it.

## Ask about the past

Every commit is a version of the whole dataset. Running one query at two versions shows
what the edit changed.

```sh
sparkles query --loc ./bakery \
  'ASK { ex:croissant ex:hasIngredient+/a ex:TreeNut }'
sparkles query --loc ./bakery --at snapshot:before-recipe-change \
  'ASK { ex:croissant ex:hasIngredient+/a ex:TreeNut }'
```

The current recipe answers `no` and the snapshot answers `yes`. An auditor can rerun last
month's question against last month's facts for as long as the snapshot exists.
[Time travel](../storage/versioning.md#time-travel-and-snapshots) also accepts commit
numbers and timestamps.

## Search inside a query

Sparkles adds search and graph analysis as SPARQL patterns. Their results join with
ordinary triples, so one query can rank text and check facts together.

```sh
sparkles index text build --loc ./bakery
sparkles query --loc ./bakery '
PREFIX text: <http://jena.apache.org/text#>
SELECT ?item ?label ?score WHERE {
  (?item ?score ?label) text:query (rdfs:label "almond" 5) .
}
ORDER BY DESC(?score)'
```

| Question | Extension | Entry point |
|---|---|---|
| Which labels mention these words? | [Full-text search](../search/README.md#full-text-search) | `text:query` |
| Which items are similar in meaning? | [Vector search](../search/README.md#vector-search-and-embeddings) | `spk:vectorSearch`, `spk:hybridSearch` |
| What lies near this place? | [GeoSPARQL](../search/README.md#geosparql) | `geof:` functions and spatial indexes |
| How are these two things connected? | [Path search](../search/README.md#path-search) | `SERVICE path:search` |
| Which nodes matter most? | [Graph algorithms](../search/README.md#graph-algorithms) | `SERVICE algo:pageRank` |
| What changed, and when? | [History queries](../storage/versioning.md#diffs-change-feeds-and-history-queries) | `SERVICE hist:changes` |

These extensions are specific to Sparkles or shared with Jena, so a portable query should
keep them separate from its standard patterns.

## Go deeper in Sparkles

- [Querying](../querying/README.md) covers standards coverage, federation, Jena extensions
  and execution.
- The [Pattern pane](../USAGE.md#the-pattern-pane) draws the query as a graph and
  edits triple patterns, filters and optional groups visually.
- [Explaining a query](../USAGE.md#explaining-a-query) describes the profile that shows
  where a slow query spends its time.
- [Incremental views](../querying/incremental-views.md) keep a query's answer up to date as
  data changes.
- [Stored queries](../server/README.md#stored-queries) give applications and agents a
  reviewed query with typed parameters.
- [Editor support](../editors.md) sets up formatting, linting and completion.

Next, [teach the graph what its terms mean](ontologies-and-reasoning.md).
