---
description: Learn SPARQL 1.2 from first principles, covering graph pattern matching, joins, missing fields, variable-depth paths, named graphs, aggregates, all four query forms, and atomic updates.
---

# Querying and updating with SPARQL

Querying a knowledge graph means traversing variable-depth class hierarchies and relationships, matching incomplete entities without rigid table joins, inspecting statement provenance, and scoping lookups across named graphs. Relational SQL requires recursive common table expressions, explicit foreign-key join chains, and `NULL`-padded outer joins to express patterns that graphs represent directly as connected edges.

**SPARQL** (SPARQL Protocol and RDF Query Language, specified in [SPARQL 1.2 Query](https://www.w3.org/TR/sparql12-query/) and [SPARQL 1.2 Update](https://www.w3.org/TR/sparql12-update/)) matches declarative graph patterns against an RDF dataset, combining multi-hop property paths, optional matching, named-graph selection, RDF 1.2 annotation queries, aggregation, and atomic graph updates in one language. Against `ops-catalog.trig` from [Graphs, IRIs, and triples](rdf-graphs.md), the `ops:billing-api` provenance annotations from [RDF 1.2, provenance, and time](statements-and-provenance.md), and `ops:telemetry-feed`, the queries below trace transitive dependencies, read statement annotations, count exposed services, and rewrite edges atomically.

## Basic graph patterns and homomorphisms

The atomic building block of SPARQL is a **triple pattern**: a triple in which any position (subject, predicate, or object) may be replaced by a query **variable** starting with `?` or `$`. A set of triple patterns inside `WHERE { ... }` forms a **basic graph pattern (BGP)**.

To evaluate a BGP, the engine finds every way to fill in the pattern's variables with RDF terms from the graph so that every resulting triple exists in the graph. In graph theory, this structure-preserving match is a **graph homomorphism**.

Each valid variable assignment $\mu$ is called a **solution mapping**, and the query returns a **multiset** (a bag that allows duplicate rows, like SQL results without `DISTINCT`).

```mermaid
flowchart TD
    pat["Pattern<br/>(?service, ops:dependsOn, ?dep)"] -->|"μ1"| match1["?service → checkout<br/>?dep → billing-api"]
    pat -->|"μ2"| match2["?service → checkout<br/>?dep → session-cache"]
    pat -->|"μ3"| match3["?service → billing-api<br/>?dep → ledger-db"]
```

Because SPARQL uses **homomorphisms** instead of graph isomorphisms (one-to-one matches that forbid two variables from sharing a node), two distinct variables in one pattern can bind to the same RDF node if the graph contains a self-loop or converging edges. Queries that require distinct endpoints state that explicitly with a filter such as `FILTER(?a != ?b)`.

## Shared-variable joins

Repeating the same variable name across multiple triple patterns requires $\mu$ to assign that variable one identical RDF term everywhere it appears. Shared variables therefore express relational **inner equijoins** (keeping only rows where both patterns match the same value) with no explicit `JOIN ... ON` clause:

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

SPARQL filters evaluate under **three-valued logic** ([SPARQL 1.2 expression evaluation](https://www.w3.org/TR/sparql12-query/#expressions)): every filter expression produces **true**, **false**, or **error**. Errors arise when an operator receives an unbound variable or incompatible datatypes, such as comparing an `xsd:date` literal with `99.95`.

Three-valued logic prevents a single unexpected literal in an open, schema-free graph from aborting an entire query:

- **Filter retention:** a `FILTER` keeps a solution only when its expression evaluates to **true**. Both **false** and **error** discard the solution without raising an error.
- **Negation of errors:** logical negation preserves errors (`!error = error`). Consequently, `FILTER(?slo < 99.95)` and `FILTER(!(?slo < 99.95))` both discard any service whose `?slo` is unbound or typed as a string.
- **Explicit bound checks:** use `BOUND(?var)` inside a filter whenever missing values must pass through an alternative branch.

> **Check your intuition:** In `ops-catalog.trig`, `ops:refund-worker` has no `ops:sloTarget` triple. Does it survive `FILTER(?slo < 99.95)` or `FILTER(!(?slo < 99.95))`?

<details>
<summary>Reveal answer</summary>

Neither. Evaluating a comparison on an unbound `?slo` yields *error* under three-valued logic, negating *error* still yields *error*, and `FILTER` drops both *false* and *error*. Use `BOUND(?slo)` explicitly when missing values must stay in the result.

</details>

## Optional patterns, negation, and alternatives

Plain triple patterns behave as inner joins: querying `?service ops:runbook ?runbook` drops `ops:refund-worker` immediately because no runbook triple exists for it. SPARQL provides dedicated operators for incomplete graphs, exclusions, branching patterns, and computed values.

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

SPARQL provides two negation operators with different variable-scoping rules:

- **Set-difference negation (`MINUS`):** evaluates the left and right patterns independently, then removes any left-hand solution that is compatible with a right-hand solution **and shares at least one bound variable** with it. If the two patterns share no variables in common, `MINUS` removes nothing.
- **Correlated negation (`FILTER NOT EXISTS`):** substitutes each left-hand solution into the inner pattern and keeps the row only when no match exists in the graph. It handles outer-variable correlation and disjoint variables.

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

<details>
<summary>Reveal answer</summary>

Zero. Set-difference negation with `MINUS` removes a left-hand solution only when it is compatible with a right-hand solution *and* shares at least one bound variable with it. When variable names are disjoint, use `FILTER NOT EXISTS` or align the shared variable name.

</details>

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

## Property paths

Fixed-hop triple patterns break whenever a service topology grows deeper. Writing `?s ops:dependsOn ?m . ?m ops:dependsOn ?db` misses both one-hop and three-hop dependencies.

A **[property path](https://www.w3.org/TR/sparql12-query/#propertypaths)** generalizes a predicate into a regular expression over directed graph edges:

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

Path semantics control runtime cost. Fixed operators (`/` and `|`) expand into joins and unions that keep path multiplicity. Arbitrary-length operators (`+` and `*`) compute **reachability** (each reachable pair once) in polynomial time ($O(|V| + |E|)$ per start node, proportional to the vertices and edges visited), because counting every walk across a cycle would be infinite or exponential.

Query cost scales differently along two axes: **data complexity** holds the query fixed as the graph grows, whereas **combined complexity** lets both the query and the graph grow together.

Evaluating a fixed BGP join has polynomial data complexity in the graph size. In combined complexity, checking whether a supplied complete mapping satisfies a conjunctive BGP is polynomial, whereas deciding whether a BGP has *any* solution is **$\text{NP}$-complete** (verifiable in polynomial time, with no known polynomial worst-case algorithm). In [Pérez, Arenas, and Gutierrez, *Semantics and Complexity of SPARQL*](https://arxiv.org/abs/cs/0605124), Theorems 1–2 show that checking a supplied mapping stays polynomial for conjunctive BGPs and becomes NP-complete once `UNION` is added, while nested `OPTIONAL` blocks make evaluation **$\text{PSPACE}$-complete** (solvable in polynomial memory, believed harder than NP), meaning worst-case runtime can grow exponentially with query size. Query planners avoid blowups by running selective patterns first and grouping star joins on shared subjects.

## Named graphs and RDF 1.2 annotations

Every SPARQL query runs against an **RDF dataset** containing one active default graph and zero or more named graphs. Plain triple patterns inspect only the default graph, so the query above cannot see `ops:telemetry-feed`.

Even after merging `ops:telemetry-feed` into the active default graph, `ops:dependsOn+` still misses `ops:refund-worker` because SPARQL treats `owl:sameAs` as an ordinary predicate.

Under W3C [SPARQL 1.1 Entailment Regimes](https://www.w3.org/TR/sparql11-entailment/#PropertyPathsLimitations), arbitrary-length property paths run directly on the active graph, so crossing aliases needs either path alternation or a materialized OWL closure (precomputed implied facts, covered in [Inference, profiles, and proofs](reasoning-and-proofs.md)).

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

To inspect unasserted historical claims (such as retired ownership records from [RDF 1.2, provenance, and time](statements-and-provenance.md)), match `rdf:reifies` directly against a triple-term pattern without asserting the base triple pattern:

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

## Query forms

SPARQL defines four query forms producing tabular bindings, a boolean answer, or an RDF graph:

- **`SELECT`:** projects chosen variables and computed expressions into a tabular result set (serialized as [JSON](https://www.w3.org/TR/sparql12-results-json/), XML, or [CSV and TSV](https://www.w3.org/TR/sparql12-results-csv-tsv/)).
- **`ASK`:** returns a single boolean (`true` or `false`) testing whether at least one solution matches, stopping as soon as the first witness is found.
- **`CONSTRUCT`:** instantiates an RDF triple template once per solution mapping and returns the resulting **RDF graph** (a set of deduplicated triples). Because `CONSTRUCT` outputs valid RDF, queries compose into multi-stage data pipelines.
- **`DESCRIBE`:** returns an RDF graph describing one or more named or bound resources. The W3C standard deliberately leaves the exact subgraph boundary to the server, most commonly a **[Concise Bounded Description](https://www.w3.org/Submission/CBD/)** (all outgoing triples of the resource, recursively expanding blank nodes).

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

## Query planning and idioms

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

The same structure fetches the direct outgoing triples of every subclass of cellular component (`GO:0005575`) in the [Gene Ontology](https://geneontology.org/) (a standard biomedical vocabulary of biological processes, molecular functions, and cellular components) without recursively extracting blank-node restrictions or full ontology subgraphs:

```sparql
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX GO:   <http://purl.obolibrary.org/obo/GO_>

SELECT ?s ?p ?o {
  ?s ?p ?o ;
     rdfs:subClassOf+ GO:0005575 .
}
```

This pattern combines three SPARQL features:

- **Variable predicate (`?p`):** matches every outgoing predicate of `?s` without listing property IRIs individually.
- **Shared-subject semicolon (`;`):** joins both patterns on `?s` without repeating the subject variable.
- **Optional `WHERE`:** SPARQL grammar allows omitting `WHERE` immediately before the outer `{ ... }` block.

Physical execution depends on how the planner schedules property paths against triple patterns. Planners that run selective paths first probe outgoing triples by subject, while engines that plan triple-pattern leaves before paths can scan `?s ?p ?o` first. Wrap the selective path in a `SELECT DISTINCT` subquery or add a selective triple pattern when needed, and verify the plan with `EXPLAIN`.

### Planner optimizations

Cost-based SPARQL planners apply several optimizations automatically:

- **Join reordering:** predicate cardinality and distinct-value statistics run selective patterns first regardless of written order.
- **Filter pushdown and ID masks:** eligible `FILTER` bounds become sorted index range scans, anchored string prefixes narrow vocabulary lookups, and numeric or date comparisons evaluate directly on encoded IDs.
- **Directed paths:** eligible property paths traverse from the more selective endpoint, or meet from both ends when both are constrained.
- **Early stopping:** eligible `ASK` queries and unordered `LIMIT` pipelines stop once enough answers arrive. For ordinary cursor-based `LIMIT` execution, `ORDER BY` or whole-input execution prevents early termination, whereas eligible ordered index scans can stop once unread values cannot improve the top results.
- **Subquery and `EXISTS` decorrelation:** eligible `FILTER [NOT] EXISTS` blocks and subqueries rewrite into semi-joins (filtering by matches without duplicating rows), anti-joins (filtering out matches), or batched probes instead of nested per-row loops.
- **Top-k execution:** eligible `ORDER BY ... LIMIT k` queries read an ordered index or keep a bounded heap (`OFFSET + LIMIT` entries), falling back to external sort (spilling sorted chunks to disk) when memory limits or operator requirements prevent bounded buffering.

### Optimizer limits

Some query shapes create work that join reordering cannot remove:

- **Disconnected Cartesian products:** two patterns sharing no variable multiply their row counts ($|A| \times |B|$), often caused by a misspelled variable name.
- **Leading-wildcard regular expressions:** patterns such as `REGEX(?label, ".*vault")` defeat prefix scans and inspect every candidate literal.
- **Deep `OPTIONAL` chains:** stacking optional blocks over multi-valued predicates multiplies rows and blocks reordering because left outer joins are non-associative (reordering them can change which rows keep unbound variables).
- **Fully open transitive closures:** unbounded paths like `?x :p* ?y` with both endpoints free compute the full transitive closure (all node pairs reachable across zero or more hops) and can enumerate quadratic pairs (up to every pair of nodes in a dense component).

### Query design practices

Consistent query structure keeps plans predictable across engines:

- **Anchor with constants or classes:** supply concrete IRIs, literals, or `rdf:type` patterns so cardinality estimates stay tight.
- **Bind at least one path endpoint:** constrain the subject or object of `+` and `*` paths whenever targeting a specific subtree.
- **Prefer explicit negation:** use `FILTER NOT EXISTS` or `MINUS` instead of `OPTIONAL` with `!BOUND`. They differ when variables are disjoint or when inner filters reference outer bindings.
- **Use `VALUES` for finite lists:** replace long equality disjunctions in `FILTER` with an inline values table when exact RDF term matching fits. Inline tables join by term identity and keep duplicates, whereas `=` compares numeric values across lexical forms.
- **Check execution plans:** inspect `EXPLAIN` output before rewriting queries by guess. Static `EXPLAIN` output shows estimated cardinalities without running the query; run the query or inspect execution reports for observed row counts.

## SPARQL Update

Reading a graph and writing changes in two steps risks race conditions and partial updates. **SPARQL Update** expresses graph mutations on the server. W3C [SPARQL 1.1 Update](https://www.w3.org/TR/sparql11-update/) recommends request-level atomicity and leaves concurrency semantics to implementations.

- **Ground mutations (`INSERT DATA` and `DELETE DATA`):** add or remove explicit triples or quads without evaluating a `WHERE` clause.
- **Conditional rewrites (`DELETE ... INSERT ... WHERE`):** evaluate `WHERE` against the pre-update graph state, apply all matched deletions, and apply all insertions as one atomic operation.
- **Graph management (`LOAD`, `CLEAR`, `DROP`, and graph copy/move operations):** manage whole named graphs in bulk.

Replacing a retired database edge (`ops:ledger-db`) with a new dependency (`ops:token-vault`) executes as one atomic operation, and under snapshot isolation (where concurrent readers keep seeing a consistent point-in-time view) no concurrent reader observes zero database dependencies:

```sparql
PREFIX ops: <https://ops.example/>

DELETE { ops:billing-api ops:dependsOn ops:ledger-db }
INSERT { ops:billing-api ops:dependsOn ops:token-vault }
WHERE  { ops:billing-api ops:dependsOn ops:ledger-db }
```

Deleting an asserted triple removes only that edge; any `rdf:reifies` provenance reifiers attached to its triple term stay in the graph as historical audit evidence unless deleted explicitly.

Together, these operators cover the full operational workflow on `ops-catalog.trig`: property paths trace multi-hop exposure to `ops:ledger-db`, optional patterns expose the missing runbook on `ops:refund-worker`, named-graph clauses reach into `ops:telemetry-feed`, annotation patterns read architecture reviews, and atomic updates rewrite live edges safely.

## In Sparkles

Sparkles executes SPARQL 1.2 queries and atomic updates over local directories and HTTP endpoints, running each update request atomically under snapshot isolation.

Its planner orders triple-pattern leaves before property paths within one BGP, applies cursor-based early stopping for `LIMIT` only when ordering and whole-input execution do not apply, falls back from top-k heaps to external sort under spill pressure or spilling `DISTINCT`, and prints estimated cardinalities in `EXPLAIN` without executing the query.

Its default `DESCRIBE` implementation returns Concise Bounded Descriptions together with attached RDF 1.2 reifiers, and the special IRI `<urn:x-arq:DefaultGraph>` lets a `FROM` clause merge the store's default graph with a named graph such as `ops:telemetry-feed`:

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

For execution options, [Apache Jena ARQ](https://jena.apache.org/documentation/query/) (Apache Jena's SPARQL engine) extensions, [federated `SERVICE` calls](https://www.w3.org/TR/sparql12-federated-query/) (dispatching subqueries to remote SPARQL endpoints over HTTP), and query plans, see [SPARQL, protocols, and execution](../features/sparql-and-execution.md).

Hand-coding `(ops:dependsOn|owl:sameAs|^owl:sameAs)+` inside every query duplicates domain policy across every caller. Continue to [Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md) to encode class hierarchies, equivalence rules, and formal definitions directly in the graph.
