---
description: Learn SPARQL 1.2 from first principles, covering graph homomorphisms, joins, three-valued filter logic, OPTIONAL versus MINUS, property paths, named graphs, aggregates, all four query forms, and atomic updates.
---

# 3. Querying and updating with SPARQL

Once facts from multiple sources live in one RDF dataset, answering real questions means traversing multi-hop relationships, handling optional attributes on incomplete records, scoping reads to specific named graphs, and inspecting statement annotations. **SPARQL** (SPARQL Protocol and RDF Query Language), defined in the W3C [SPARQL 1.2 Query Language](https://www.w3.org/TR/sparql12-query/) and [SPARQL 1.2 Update](https://www.w3.org/TR/sparql12-update/) specifications (extending SPARQL 1.1 with RDF 1.2 triple terms and annotations), is the query and update language built for that graph model: instead of hand-coding table joins and recursive SQL queries over fixed schemas, a query declares a graph pattern and lets the engine find every matching subgraph. By the end of this chapter, queries traverse multi-hop dependencies across `ops-catalog.trig` and `ops:telemetry-feed`, read attached provenance reviews, aggregate exposure counts, and migrate edges inside one atomic transaction.

Examples across Chapters 3 through 6 query the `ops-catalog.trig` dataset from [Chapter 1](rdf-graphs.md) together with the dependency annotation on `ops:billing-api` from [Chapter 2](statements-and-provenance.md).

## Basic graph patterns and homomorphisms

The atomic building block of SPARQL is a **triple pattern**: a triple in which any position (subject, predicate, or object) may be replaced by a query **variable** starting with `?` or `$`. A set of triple patterns inside `WHERE { ... }` forms a **basic graph pattern (BGP)**.

Evaluating a BGP against an RDF graph searches for every **graph homomorphism** mapping the pattern's variables to RDF terms in the graph so that substituting the mapping into every triple pattern produces triples present in the graph. Each valid mapping `μ` is called a **solution mapping**, and the query returns a multiset (bag) of solution mappings.

```mermaid
flowchart TD
    pat["Pattern<br/>(?service, ops:dependsOn, ?dep)"] -->|"μ1"| match1["?service → checkout<br/>?dep → billing-api"]
    pat -->|"μ2"| match2["?service → checkout<br/>?dep → session-cache"]
    pat -->|"μ3"| match3["?service → billing-api<br/>?dep → ledger-db"]
```

Because SPARQL uses **homomorphisms** instead of graph isomorphisms, two distinct variables in one pattern can bind to the exact same RDF node if the graph contains a self-loop or converging edges. Queries that require distinct endpoints state that explicitly with a filter such as `FILTER(?a != ?b)`.

## Joins through shared variables

Repeating the same variable name across multiple triple patterns requires `μ` to assign that variable one identical RDF term everywhere it appears. Shared variables therefore express relational **inner equijoins** with no explicit `JOIN ... ON` clause:

```sparql
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

SELECT ?service ?label ?dep WHERE {
  ?service a ops:Service ;
           rdfs:label ?label ;
           ops:dependsOn ?dep .
}
ORDER BY ?service ?dep
```

Here `?service` joins three separate edge lookups: class membership, label, and dependency. A service that lacks any one of those edges fails to produce a complete homomorphism and drops out of the result.

Because BGP results form a **multiset** rather than a strict set, projecting away a variable that differed across two matches can yield duplicate rows (for instance, `SELECT ?service` when `ops:checkout` has two labels and two dependencies). Adding `SELECT DISTINCT` collapses duplicate solution rows.

## Filters and three-valued logic

Graph patterns match exact RDF terms, while `FILTER` evaluates boolean expressions over bound values: numeric comparisons, language-tag checks, string matching, regular expressions, and datatype tests.

```sparql
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

SELECT ?service ?label ?slo WHERE {
  ?service a ops:Service ;
           rdfs:label ?label ;
           ops:sloTarget ?slo .
  FILTER(LANG(?label) = "en" && ?slo >= 99.95)
}
ORDER BY DESC(?slo)
```

SPARQL filters evaluate under **three-valued logic**: every filter expression produces **true**, **false**, or **error**. Errors arise when an operator receives an unbound variable or incompatible datatypes, such as comparing an `xsd:date` literal with `99.95`.

Three-valued logic prevents a single unexpected literal in an open, schema-free graph from aborting an entire query:

- **Filter retention:** a `FILTER` keeps a solution only when its expression evaluates to **true**. Both **false** and **error** discard the solution silently.
- **Negation of errors:** logical negation preserves errors (`!error = error`). Consequently, `FILTER(?slo < 99.95)` and `FILTER(!(?slo < 99.95))` both discard any service whose `?slo` is unbound or typed as a string.
- **Explicit bound checks:** use `BOUND(?var)` inside a filter whenever missing values must pass through an alternative branch.

> **Check your intuition:** In `ops-catalog.trig`, `ops:refund-worker` has no `ops:sloTarget` triple. Does it survive `FILTER(?slo < 99.95)` or `FILTER(!(?slo < 99.95))`?
>
> **Answer:** Neither. Evaluating a comparison on an unbound `?slo` yields *error* under three-valued logic, negating *error* still yields *error*, and `FILTER` drops both *false* and *error*. Use `BOUND(?slo)` explicitly when missing values must stay in the result.

## Optional patterns, negation, and alternatives

Plain triple patterns behave as inner joins: querying `?service ops:runbook ?runbook` drops `ops:refund-worker` immediately because no runbook triple exists for it. Four algebraic operators handle incomplete graphs, exclusions, branching schemas, and computed values.

### Left outer joins with `OPTIONAL`

Wrapping a subpattern in `OPTIONAL { ... }` computes a **left outer join**. Every solution from the left-hand pattern is preserved; when the optional pattern matches compatibly, its bindings extend the row, and when it fails to match, its variables stay unbound:

```sparql
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

SELECT ?name ?runbook WHERE {
  ?service a ops:Service ;
           rdfs:label ?name .
  OPTIONAL { ?service ops:runbook ?runbook }
  FILTER(LANG(?name) = "en")
}
ORDER BY ?name
```

`ops:refund-worker` appears in the result with an unbound `?runbook` cell instead of vanishing.

### Negation with `MINUS` and `FILTER NOT EXISTS`

SPARQL offers two negation forms whose semantics diverge on subtle cases:

- **Set-difference negation (`MINUS`):** evaluates the left and right patterns independently, then removes any left-hand solution that is compatible with a right-hand solution **and shares at least one bound variable** with it. If the two patterns share no variables in common, `MINUS` removes nothing.
- **Correlated negation (`FILTER NOT EXISTS`):** substitutes each left-hand solution into the inner pattern and keeps the row only when no match exists in the graph. It handles outer-variable correlation and disjoint-variable checks cleanly.

The following query lists non-platform services with missing runbooks using both forms:

```sparql
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

SELECT ?name WHERE {
  ?service a ops:Service ;
           rdfs:label ?name .
  MINUS { ?service ops:owner ops:team-platform }
  FILTER NOT EXISTS { ?service ops:runbook ?r }
  FILTER(LANG(?name) = "en")
}
```

> **Check your intuition:** Suppose a left-hand pattern binds only `?service`, followed by `MINUS { ?other ops:owner ops:team-platform }`. How many rows does `MINUS` remove?
>
> **Answer:** Zero. Set-difference negation with `MINUS` removes a left-hand solution only when it is compatible with a right-hand solution *and* shares at least one bound variable with it. When variable names are disjoint, use `FILTER NOT EXISTS` or align the shared variable name.

### Alternatives and computed bindings

`UNION` merges the solution multisets of two alternative patterns, while `BIND` computes a new variable per row and `VALUES` supplies an inline table of constant bindings:

```sparql
PREFIX ops: <https://ops.example/>

SELECT ?store ?kind WHERE {
  { ?store a ops:PiiStore .   BIND("pii" AS ?kind) }
  UNION
  { ?store a ops:CacheStore . BIND("cache" AS ?kind) }
}
ORDER BY ?kind
```

## Property paths and variable-depth traversal

Fixed-hop triple patterns break whenever a service topology grows deeper. Writing `?s ops:dependsOn ?m . ?m ops:dependsOn ?db` misses both one-hop and three-hop dependencies.

A **property path** generalizes a predicate into a regular expression over directed graph edges:

| Operator | Semantics |
|---|---|
| `p+` | One or more `p` edges in sequence (arbitrary positive depth). |
| `p*` | Zero or more `p` edges (includes the starting node itself). |
| `p?` | Zero or one `p` edge. |
| `p/q` | A `p` edge followed directly by a `q` edge. |
| `^p` | A `p` edge traversed in reverse, from object to subject. |
| `p\|q` | Either a `p` edge or a `q` edge. |
| `!p` | Any single predicate IRI other than `p`. |

Finding every service that reaches a PII store across any number of hops takes one path expression:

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

Path semantics directly control runtime cost. Fixed operators (`/` and `|`) expand into joins and unions that preserve path multiplicity. Arbitrary-length operators (`+` and `*`) evaluate **reachability** (returning each reachable pair once) specifically because counting every distinct walk across a graph with cycles would be infinite or exponential, whereas reachability completes in polynomial time (`O(|V| + |E|)` per start node via breadth-first search).

More broadly, evaluating a fixed BGP join has polynomial **data complexity** (proportional to graph size raised to the pattern's join width), while combined complexity (varying both query and graph) is NP-complete for conjunctive BGPs and PSPACE-complete once deeply nested `OPTIONAL` blocks enter. Query planners avoid intermediate blowups by ordering selective triple patterns first and keeping star joins localized around shared subject variables.

## Named graphs and RDF 1.2 annotations

Every SPARQL query runs against an **RDF dataset** containing one active default graph and zero or more named graphs. Plain triple patterns inspect only the default graph, so the query above cannot see `ops:telemetry-feed`.

Even after merging that telemetry graph into the active default graph, a plain `ops:dependsOn+` path still misses `ops:refund-worker`, because standard SPARQL treats `owl:sameAs` as an ordinary predicate instead of an equality rule. Because W3C [SPARQL 1.1 Entailment Regimes](https://www.w3.org/TR/sparql11-entailment/#PropertyPathsLimitations) evaluate arbitrary-length property paths directly over the active graph, following aliases across `ops:dependsOn+` requires either an explicit path alternation or querying a materialized OWL closure ([Chapter 5](reasoning-and-proofs.md)).

### Querying named graphs

The `GRAPH` clause switches matching to a named graph. Passing a concrete IRI targets one source; passing a variable `?g` iterates over every named graph in the dataset and binds `?g` to each graph's IRI:

```sparql
SELECT ?g ?s ?p ?o WHERE {
  GRAPH ?g { ?s ?p ?o }
}
ORDER BY ?g ?s ?p
```

Dataset clauses shape what the query sees before `WHERE` runs: `FROM <iri>` merges the specified graphs into the query's default graph, and `FROM NAMED <iri>` restricts which graphs `GRAPH ?g` can visit.

```mermaid
flowchart TD
    dg["Stored default graph<br/>(catalog)"] -->|"FROM &lt;urn:x-arq:DefaultGraph&gt;<br/>(merges)"| adg["Active Default Graph"]
    tf["Named graph:<br/>ops:telemetry-feed"] -->|"FROM ops:telemetry-feed<br/>(merges)"| adg
    tf -->|"FROM NAMED"| slots["Named Graph Slots"]
    ar["Named graph:<br/>ops:archive"] -->|"FROM NAMED"| slots
    adg --> bgp["Plain BGP<br/>{ ?s ?p ?o }"]
    slots --> gclause["GRAPH ?g<br/>{ ?s ?p ?o }"]
```

### RDF 1.2 annotations and triple terms

SPARQL 1.2 mirrors Turtle 1.2's annotation braces `{| ... |}` and triple terms `<<( ?s ?p ?o )>>`, allowing one query to read both live edges and their attached provenance reifiers:

```sparql
PREFIX ops:  <https://ops.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>

SELECT ?dep ?doc ?verified WHERE {
  ops:billing-api ops:dependsOn ?dep
    {| prov:wasDerivedFrom ?doc ;
       ops:verifiedOn ?verified |} .
}
```

To inspect unasserted historical claims (such as retired ownership records from [Chapter 2](statements-and-provenance.md)), match `rdf:reifies` directly against a triple-term pattern without asserting the base triple pattern:

```sparql
PREFIX ops:  <https://ops.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>

SELECT ?claim ?oldOwner ?ended WHERE {
  ?claim rdf:reifies <<( ops:billing-api ops:owner ?oldOwner )>> ;
         prov:invalidatedAtTime ?ended .
}
```

## Grouping, aggregates, and solution modifiers

`GROUP BY` partitions solutions into groups sharing identical grouping keys, enabling standard aggregate functions (count, sum, average, extrema, sample, and string concatenation via `GROUP_CONCAT`).

A grouped query may project only its grouping variables and aggregate expressions. `HAVING` filters groups *after* aggregation completes, whereas `FILTER` inside `WHERE` filters individual rows before grouping.

Solution modifiers execute in a defined sequence: `ORDER BY` sorts solution mappings *before* `SELECT` projection (allowing queries to order by unprojected variables), followed by duplicate elimination and pagination with `OFFSET` and `LIMIT`:

```sparql
PREFIX ops: <https://ops.example/>

SELECT ?service (COUNT(DISTINCT ?dep) AS ?depCount) WHERE {
  ?service a ops:Service ;
           ops:dependsOn+ ?dep .
}
GROUP BY ?service
HAVING(COUNT(DISTINCT ?dep) > 1)
ORDER BY DESC(?depCount)
LIMIT 10
```

## The four query forms

SPARQL defines four query forms tailored to different consumers:

- **`SELECT`:** projects chosen variables and computed expressions into a tabular result set (serialized as JSON, XML, CSV, or TSV).
- **`ASK`:** returns a single boolean (`true` or `false`) testing whether at least one solution matches, stopping as soon as the first witness is found.
- **`CONSTRUCT`:** instantiates an RDF triple template once per solution mapping and returns the resulting **RDF graph** (a set of deduplicated triples). Because `CONSTRUCT` outputs valid RDF, queries compose cleanly into multi-stage data pipelines.
- **`DESCRIBE`:** returns an RDF graph describing one or more named or bound resources. The W3C standard deliberately leaves the exact subgraph boundary to the server, most commonly a **Concise Bounded Description** (all outgoing triples of the resource, recursively expanding blank nodes).

The following `CONSTRUCT` query derives a compact summary graph classifying which store kinds each service reaches:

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

## Query planning and practical idioms

Writing clear SPARQL relies on knowing which structural choices a cost-based query planner handles automatically and which patterns inherently multiply work.

### Neighborhood extraction

A compact idiom retrieves every outgoing triple for every resource matching a selective path or class:

```sparql
PREFIX ops: <https://ops.example/>

SELECT ?s ?p ?o {
  ?s ?p ?o ;
     ops:dependsOn+ ops:ledger-db .
}
```

The same structure fetches the direct outgoing triples of every subclass of cellular component (`GO:0005575`) in the Gene Ontology without recursively extracting blank-node restrictions or full ontology subgraphs:

```sparql
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX GO:   <http://purl.obolibrary.org/obo/GO_>

SELECT ?s ?p ?o {
  ?s ?p ?o ;
     rdfs:subClassOf+ GO:0005575 .
}
```

Three syntactic features make this pattern valid and concise for retrieving outgoing triples of matching subjects, while its physical plan depends on how an engine schedules property paths against triple patterns:

- **Variable predicate (`?p`):** matches every outgoing predicate of `?s` without listing property IRIs individually.
- **Shared-subject semicolon (`;`):** joins both patterns on `?s` without repeating the subject variable.
- **Optional `WHERE`:** SPARQL grammar allows omitting the `WHERE` keyword immediately before the outer `{ ... }` block.
- **Path scheduling and wide scans:** planners that reorder property paths ahead of wide triple patterns evaluate the selective path first and probe outgoing triples by subject. When an engine plans triple-pattern leaves before attaching property paths (as Sparkles does in a single basic graph pattern), an unrestricted `?s ?p ?o` leaf can drive a full scan. Isolating the selective path in a `SELECT DISTINCT` subquery or adding another selective triple pattern can make an index join attractive; check the resulting plan with `EXPLAIN`.

### Automatic query optimization

Modern SPARQL engines apply five classes of eligible optimization without manual query hints:

- **Join reordering:** statistics on predicate cardinality and distinct values let the planner evaluate selective triple patterns first regardless of written order.
- **Filter pushdown, range scans, and ID masks:** eligible `FILTER` conditions push down toward base scans. Numeric range pushdown turns bounds on a scan's leading sorted column into index range scans, anchored string prefixes narrow vocabulary lookups, and numeric or calendar (`xsd:date` and `xsd:dateTime`) comparisons can evaluate via encoded ID masks and column filters without decoding every term.
- **Directed paths and early stopping:** eligible property paths traverse from the more selective endpoint (or meet from both ends when both are constrained), while `ASK` and bounded `LIMIT` pipelines stop as soon as enough answers arrive.
- **Correlated `EXISTS` and subquery decorrelation:** eligible `FILTER [NOT] EXISTS` blocks and subqueries rewrite into semi-joins, anti-joins, or batched probes instead of nested per-row loops.
- **Top-k execution:** eligible `ORDER BY ... LIMIT k` queries can read an ordered index or maintain a bounded heap instead of sorting the full intermediate multiset; `OFFSET` increases the required prefix (`OFFSET + LIMIT`), and Sparkles falls back to external sort under spill pressure or spilling `DISTINCT`.

### Optimizer limits

Four query shapes create structural work that a planner cannot eliminate by reordering alone:

- **Disconnected Cartesian products:** two graph patterns sharing no variable multiply their row counts (`|A| × |B|`), most often triggered accidentally by a misspelled variable name.
- **Leading-wildcard regular expressions:** expressions such as `REGEX(?label, ".*vault")` defeat sorted vocabulary prefix scans and force inspecting every candidate literal.
- **Deep `OPTIONAL` chains:** stacking many optional patterns over multi-valued predicates multiplies intermediate rows and restricts reordering because left-outer joins are non-associative.
- **Fully open transitive closures:** unbounded paths such as `?x :p* ?y` with both endpoints free can enumerate quadratic reachability pairs across dense connected components.

### Query hygiene

Five habits keep queries readable and predictable across engines:

- **Anchor with constants or classes:** supply concrete IRIs, literals, or `rdf:type` constraints so the planner starts from tight cardinality estimates.
- **Bind at least one path endpoint:** constrain either the subject or object of `+` and `*` paths whenever the question targets a specific subtree or neighborhood.
- **Prefer explicit negation:** use `FILTER NOT EXISTS` or `MINUS` for exclusion instead of an `OPTIONAL` block paired with `!BOUND`, which obscures anti-join intent and risks extra outer-join rows. They are not interchangeable when variables are disjoint or when inner filters reference outer bindings.
- **Use `VALUES` for finite lists:** replace long equality disjunctions inside `FILTER` with an inline values table when exact term matching fits the query. Inline values join on RDF term identity and preserve duplicate rows, whereas `=` compares numerically equal literals even across distinct lexical forms or datatypes.
- **Inspect planned and observed execution:** read `EXPLAIN` output before rewriting syntax by intuition to check join order, index selection, and planner estimates. Sparkles `EXPLAIN` returns estimated cardinalities without running the query; observing actual row counts requires executing the query or reading progress reporting.

## Atomic mutations with SPARQL Update

Reading a graph and writing back changes in two separate steps creates race conditions and half-migrated states. **SPARQL Update** expresses graph mutations declaratively on the server. The W3C specification mandates atomicity for individual operations such as `DELETE ... INSERT ... WHERE` and leaves request-wide atomicity and isolation to each engine; transactional stores such as Sparkles execute an entire update request atomically under snapshot isolation.

- **Ground mutations (`INSERT DATA` and `DELETE DATA`):** add or remove explicit triples or quads without evaluating a `WHERE` clause.
- **Conditional rewrites (`DELETE ... INSERT ... WHERE`):** evaluate `WHERE` against the pre-update graph state, apply all matched deletions, and apply all insertions as one atomic operation.
- **Graph management (`LOAD`, `CLEAR`, `DROP`, and graph copy/move operations):** manage whole named graphs in bulk.

Replacing a retired database edge (`ops:ledger-db`) with a new dependency (`ops:token-vault`) executes as one atomic operation, and under snapshot isolation in transactional stores such as Sparkles no concurrent reader observes zero database dependencies:

```sparql
PREFIX ops: <https://ops.example/>

DELETE { ops:billing-api ops:dependsOn ops:ledger-db }
INSERT { ops:billing-api ops:dependsOn ops:token-vault }
WHERE  { ops:billing-api ops:dependsOn ops:ledger-db }
```

Deleting an asserted triple removes only that edge; any `rdf:reifies` provenance reifiers attached to its triple term stay in the graph as historical audit evidence unless deleted explicitly.

Combining these operators across `ops-catalog.trig` answers the full operational picture: property paths trace multi-hop exposure to `ops:ledger-db`, optional patterns expose the missing runbook on `ops:refund-worker`, named-graph clauses reach into `ops:telemetry-feed`, annotation patterns read architecture reviews, and atomic updates rewrite live edges safely.

## In Sparkles

Sparkles executes SPARQL 1.2 queries and atomic updates over local directories and HTTP endpoints. Its default `DESCRIBE` implementation returns Concise Bounded Descriptions together with attached RDF 1.2 reifiers, and the special IRI `<urn:x-arq:DefaultGraph>` lets a `FROM` clause merge the store's default graph with a named graph such as `ops:telemetry-feed`:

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

For execution options, Jena ARQ extensions, federated `SERVICE` calls, and query plans, see [SPARQL, protocols, and execution](../features/sparql-and-execution.md).

Hand-coding `(ops:dependsOn|owl:sameAs|^owl:sameAs)+` inside every query duplicates domain policy across every caller. Continue to [Chapter 4: Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md) to encode class hierarchies, equivalence rules, and formal definitions directly in the graph.
