# F07: Path search

> **Status:** implemented in part (Phases 1 and 2)
>
> **Phases:** Phase 1 shipped. It covers `SERVICE path:search` with the four modes,
> predicate sets and directions, ends bound by the query, weights on reifiers, the
> limits and the masked view. Searches per named graph under `GRAPH ?g`, planned for
> Phase 2, came with it, and the MCP tool `find_paths` came later. The rest of Phase 2
> shipped on 2026-10-03: edges from a nested pattern, a direction per predicate and the
> `path:edge` binding. Skipped predicates and a degree limit for hubs (§4.9) shipped on
> 2026-10-23 with [U09](U09-path-finder.md) Phase 1. Phase 3 waits for the Cypher frontend of [F01](F01-cypher.md),
> which is not built.
>
> **User docs:** [API: Path search](../API.md#path-search) · [Usage: Finding paths](../USAGE.md#finding-paths) · [Features](../search/README.md#search)
>
> This is the design as written before implementation. The [Outcome](#outcome) section at
> the end records how it landed.

The design depends on the budgets of [C01](C01-observability-and-budgets.md) and on the
filtered dataset views of [C12](C12-graph-access-control.md) and
[C12b](C12b-triple-access-control.md). [F01](F01-cypher.md) plans to compile Cypher's
`shortestPath` and GQL's `ANY SHORTEST` to the search described here.

## 1. Summary, goals, non-goals

SPARQL 1.1 property paths answer reachability. `?x foaf:knows+ ?y` says that a path
exists, but the query cannot see the path, its length or its edges. A path search returns
the paths themselves as solutions. Each solution row holds the path's start and end, a
path number, and either one edge of the path or the path as a whole.

The search is a local `SERVICE` with a reserved IRI and a block of configuration triples,
the form QLever and GraphDB use for their path services. It needs no new grammar, so it
parses with the vendored spargebra and with any SPARQL 1.1 tool.

```sparql
PREFIX path: <urn:x-sparkles:path#>
PREFIX foaf: <http://xmlns.com/foaf/0.1/>
SELECT ?path ?i ?s ?o WHERE {
  SERVICE path:search {
    [] path:source <http://example.org/alice> ;
       path:target <http://example.org/dave> ;
       path:predicate foaf:knows ;
       path:algorithm path:shortest ;
       path:pathIndex ?path ;
       path:edgeIndex ?i ;
       path:edgeSubject ?s ;
       path:edgeObject ?o .
  }
}
ORDER BY ?path ?i
```

**Goals**

1. Paths as bindings. A path has a start, an end, a number, a length, a cost and an
   ordered list of edges, and each edge is a stored triple.
2. Four modes. One shortest path per pair (GQL's `ANY SHORTEST`), all shortest paths per
   pair (`ALL SHORTEST`), the k shortest paths per pair (`SHORTEST k`, by Yen's
   algorithm), and all paths up to a length.
3. Edges given by a set of predicates or by every predicate, followed forward, backward
   or in both directions.
4. Sources and targets as constants or as variables bound by the rest of the group, so
   that a `VALUES` block or a pattern chooses the pairs.
5. Optional edge weights read from a numeric property of each edge's RDF 1.2 reifier,
   with Dijkstra's algorithm for the cheapest paths.
6. Limits on length, on the number of paths and on the nodes a search visits, inside the
   query's existing timeout, row and memory budgets.
7. Exact answers under access control. A path never uses a triple the caller cannot see.
8. Searches that read the permutations directly, with bidirectional breadth-first search
   for unweighted shortest paths, so that a path query costs no more than the property
   path query that tests the same reachability.

**Non-goals**

- New SPARQL grammar, such as Stardog's `PATHS` query form or Virtuoso's `TRANSITIVE`
  options.
- Edges given by an arbitrary graph pattern. QLever and GraphDB allow a nested pattern
  that binds the two ends of an edge. Phase 2 adds it (§6).
- Graph algorithms beyond paths, such as centrality, communities or connected components.
- Paths across a remote SERVICE.
- Walks and trails. Every path is simple, as §4.1 defines.

## 2. User-visible behavior

### 2.1 Syntax

All terms live in the namespace `PREFIX path: <urn:x-sparkles:path#>`. The search is
`SERVICE path:search { … }`. The block holds triples whose subject is one blank node, or
any single term, and whose predicates are the parameters below. A parameter outside the
table is an error, as is a parameter given twice when it takes one value.

| Parameter | Value | Default | Meaning |
|---|---|---|---|
| `path:source` | a variable or a constant | required | The first node of each path. |
| `path:target` | a variable or a constant | required | The last node of each path. |
| `path:algorithm` | `path:shortest`, `path:allShortest`, `path:kShortest` or `path:all` | `path:shortest` | The mode (§4.2). |
| `path:predicate` | an IRI, repeatable | every predicate | The predicates whose triples are edges. |
| `path:direction` | `path:forward`, `path:backward` or `path:both` | `path:forward` | How an edge's triple is followed (§4.3). |
| `path:minLength` | a non-negative integer | 1 | The fewest edges of a path. |
| `path:maxLength` | a non-negative integer | none, required for `path:all` | The most edges of a path. |
| `path:k` | a positive integer | required for `path:kShortest` | Paths per pair in `path:kShortest`. |
| `path:limit` | a positive integer | none | The most paths the call returns, over all pairs. |
| `path:maxVisited` | a positive integer | 10,000,000 | The most nodes one search may visit (§4.7). |
| `path:weight` | an IRI | none | The property of an edge's reifier that holds its weight (§4.5). |
| `path:defaultWeight` | a non-negative number | 1 | The weight of an edge without one. |
| `path:pathIndex` | a variable | — | The path's number in the result, from 0. |
| `path:edgeIndex` | a variable | — | The edge's position in its path, from 0. |
| `path:edgeSubject`, `path:edgePredicate`, `path:edgeObject` | variables | — | The edge's triple as it is stored. |
| `path:length` | a variable | — | The number of edges, an `xsd:integer`. |
| `path:cost` | a variable | — | The sum of the weights, an `xsd:double`. Without `path:weight` it equals the length, as an `xsd:integer`. |

Parameter values other than the sources, the targets and the output variables must be
constants. A blank node in a source or target position is a variable, as everywhere in a
pattern.

### 2.2 Rows

If any of `path:edgeIndex`, `path:edgeSubject`, `path:edgePredicate` or
`path:edgeObject` is given, the call returns one row per edge, like GraphDB, Stardog and
QLever. Otherwise it returns one row per path. A path of length zero has one row, with the
edge variables unbound.

The source and target variables are bound to each path's first and last node. The other
output variables are bound as the table says. Rows come in path order, and within a path
in edge order, but a query that needs an order should say `ORDER BY ?path ?i`.

### 2.3 Sources and targets from the rest of the query

The service joins with the rest of its group like any pattern. When `path:source` or
`path:target` is a variable that another pattern of the same group binds, the search runs
from the values that pattern produces, and each of its rows is extended with the paths
between its own source and target. A row whose source is bound and whose target is not
gets the paths to every reachable node. A row with a target and no source gets the paths
from every node that reaches the target. A row with neither is an error, as is a search
whose source and target are both variables that nothing binds.

```sparql
# shortest friend chains from each of two people to anyone who works for org/7
SELECT ?a ?b ?len WHERE {
  VALUES ?a { ex:person/1 ex:person/2 }
  ?b ex:worksFor ex:org/7 .
  SERVICE path:search {
    [] path:source ?a ; path:target ?b ; path:predicate foaf:knows ;
       path:length ?len .
  }
}
```

### 2.4 Graph scope

The search reads the active graph, as a triple pattern in the same place would. Inside
`GRAPH <g>` it reads `<g>`. In a merged default graph a triple stored in several graphs is
one edge. `GRAPH ?g` around the service is an error in Phase 1, because a path whose edges
come from several graphs has no single graph to bind.

### 2.5 Plans

`EXPLAIN` and the query plan show a `PathSearch` operator with its mode, predicates,
direction and limits. After execution it carries counters for the searches run, the nodes
visited and the paths found.

## 3. Standards and sources

**SPARQL 1.1 property paths.** SPARQL 1.1 Query §9 defines `p+`, `p*` and the other
path operators by their reachability, with no binding for the path itself. The working
group's "PathLength" and "Path binding" feature pages record the requests for lengths and
paths that the standard left out. Arbitrary-length paths are evaluated with set semantics,
so their cost is a reachability search, and the search here reads the same index ranges.

**QLever.** QLever's `pathSearch` service (Apache-2.0 source in `src/engine/PathSearch.*`
and `src/parser/PathQuery.*`) takes `source`, `target`, `start`, `end`, `pathColumn`,
`edgeColumn`, `edgeProperty`, `algorithm` (only `allPaths`), `cartesian`,
`numPathsPerTarget` and `maxDepth`. Edges come from a nested subquery. It returns one row
per edge with a path column and an edge column, and its sources may be bound by the rest
of the query. The magic-service form, the one-row-per-edge result and the binding of
sources from outside come from here.

**GraphDB.** GraphDB's graph path search (`SERVICE path:search`, namespace
`http://www.ontotext.com/path#`) has the modes `path:shortestPath`, `path:allPaths`,
`path:distance` and `path:cycle`, the bindings `path:sourceNode`, `path:destinationNode`,
`path:pathIndex`, `path:resultBindingIndex`, `path:resultBinding`, `path:startNode`,
`path:endNode` and `path:propertyBinding`, and the limits `path:minPathLength` and
`path:maxPathLength`, whose default is 8. `path:bidirectional true` follows edges both
ways. Edges are a nested `SERVICE <urn:path> { … }` pattern. The parameter names
`pathIndex` and `edgeIndex`, the indexes from 0, the lengths and the both-ways direction
come from here.

**Stardog.** Stardog's `PATHS [SHORTEST | ALL] [CYCLIC] START ?s [= iri | { pattern }]
END ?e … VIA pattern | ?p | path [MAX LENGTH n] [LIMIT n]` is a query form of its own. It
returns one edge per row, separates paths with an empty row, and returns shortest paths by
default. Its `START` and `END` may be patterns, and a free end variable means any node.
Unbound ends here follow that reading. The empty separator row is not adopted, because
`pathIndex` numbers the paths.

**Neo4j and GQL.** Neo4j's `shortestPath` and `allShortestPaths`, and the ISO GQL path
selectors `ANY SHORTEST`, `ALL SHORTEST`, `SHORTEST k`, `ANY` and the path modes `WALK`,
`TRAIL`, `SIMPLE` and `ACYCLIC`, give the four modes their meaning. GQL's `SIMPLE` mode
defines the paths here: no node repeats, except that the last node may be the first.

**Virtuoso.** Virtuoso's `OPTION (TRANSITIVE, t_in(…), t_out(…), t_min, t_max,
t_direction, t_shortest_only, t_distinct, t_step('path_id'), t_step('step_no'), t_no_cycles,
t_cycles_only, t_end_flag)` binds a path id and a step number per row. It confirms the
row-per-step shape, the direction values (forward, backward, both) and the cap on length.

**Algorithms.** Breadth-first search, and its bidirectional form, which meets in the
middle and expands the smaller frontier (Pohl 1971). Dijkstra's algorithm (1959) for
non-negative weights. Yen's algorithm (1971) for the k shortest loopless paths. The
pruning of the all-paths search by the distance to the target is the standard bound for
bounded simple-path enumeration.

## 4. Semantics

### 4.1 Paths

A path from `s` to `t` is a sequence of edges `e0 … en-1`, each a triple of the active
graph that matches the predicates, where edge `i` leads from node `i` to node `i + 1` in
the direction of §4.3, node 0 is `s` and node `n` is `t`. No node occurs twice, except
that node `n` may equal node 0. So a path from a node to itself is a cycle, and the
shortest path from `s` to `s` is the shortest cycle through `s`, which matches
`s p+ s`. The path of length zero from `s` to `s` exists when `path:minLength` is 0.

Literals are nodes. A literal object can end a path, and no edge leaves it.

Two edges are the same when their triples are the same. A path that uses `(a p b)` and one
that uses `(a q b)` are different paths.

### 4.2 Modes

- **`path:shortest`.** For each pair, one path of the smallest length, or of the smallest
  cost with weights. Among equal paths the search returns the one it finds first, which is
  deterministic for a given snapshot.
- **`path:allShortest`.** For each pair, every path of the smallest length or cost.
- **`path:kShortest`.** For each pair, the `k` paths of smallest length or cost, by Yen's
  algorithm. Fewer exist when the graph has fewer. Ties at the `k`-th place are broken by
  the order of discovery. The target must be bound.
- **`path:all`.** For each pair, every path whose length lies between `path:minLength`
  and `path:maxLength`, in depth-first order. `path:maxLength` is required.

In the two shortest modes `path:minLength` may only be 0 or 1. The other two modes filter
by both lengths.

### 4.3 Direction

With `path:forward`, a triple `(a p b)` is an edge from `a` to `b`. With
`path:backward` it is an edge from `b` to `a`. With `path:both` it is both. The edge
variables always give the triple as stored, so a backward edge reports its subject as the
later node.

### 4.4 Pairs and results

The pairs searched are the distinct (source, target) values of the input rows, or the one
pair of constants. A row of the input is extended with the paths of its own pair, and
compatible output variables follow SPARQL's join: a variable the input binds must hold
the same value in the path's row.

`path:limit` caps the paths of the whole call. The search stops once it has found that
many, so which paths are returned depends on the order of the pairs, which is the order
of their term ids. `pathIndex` numbers the paths in the order they were found.

### 4.5 Weights

`path:weight ex:w` reads the weight of the edge `(s p o)` from the RDF 1.2 reifiers of the
triple term `<<( s p o )>>`. The weight is the value of `ex:w` on a reifier `r` with
`r rdf:reifies <<( s p o )>>`, which is what the Turtle annotation
`:a :road :b {| :km 12 |}` writes. With several reifiers or values the smallest value is
used. An edge without one has `path:defaultWeight`. A weight that is not a number, is
negative or is NaN fails the query.

Without `path:maxLength`, `path:shortest` and `path:allShortest` use Dijkstra's algorithm
and `path:kShortest` uses Yen's algorithm with Dijkstra's as its inner search, while
`path:minLength` filters the paths enumerated in cost order. With `path:maxLength`,
weighted `path:shortest` and Yen's weighted spurs in `path:kShortest` and `path:allShortest`
run a Pareto-pruned search over `(node, length)` pairs that bounds each search by
`path:maxLength` instead of enumerating longer paths. Single-pair searches and Yen's spurs
split the edge budget into `ceil(L / 2)` forward and `floor(L / 2)` backward halves and
fall back to a source-order bounded search when wide weights or overflow could affect
ranking, with Yen's spurs carrying their accumulated prefix cost and weight range into that
check and fallback. Unbound ends in weighted `path:shortest` with `path:maxLength` run a
one-ended Pareto-pruned search. When a reverse search for an unbound source encounters wide
weights or overflow, it retains minimum backward edge distances and the outgoing hops of
each branch. As each source is requested, the search checks the branches on its parent
chain. For each branch it caches the shortest budget admitting two simple suffixes with
distinct first edges. A hop to a node at the same or a smaller minimum edge distance can
follow that node's shortest suffix directly. For a hop one level deeper, the shortest
suffix also avoids the branch if its first step reaches a different node at the branch's
depth. The search checks these hops first. If two qualify, a hop with a larger depth
gap cannot improve their threshold. The first deeper hop that still needs an ancestry
check builds a preorder interval for each real node in the shortest-hop tree. Later
checks take constant time. A neighbor outside the branch's interval has a shortest
suffix that avoids it. The search walks the recorded hops only if an unresolved hop
could supply a second route or improve the certified threshold. It excludes the branch
and prunes over-budget prefixes. It orders pending work by the prefix length plus the
minimum remaining distance. At equal bounds the walk uses an existing ancestry index immediately.
Before building one, it allows visits and child scans that could reach a shallow exit
to examine up to one hop or queue entry per node in the tree in total. It checks
intervals first if the next scan would exceed that allowance or the children are
too deep to reach a shallow exit. A child scan that yields partway through its slice
can pass its visit directly to the next turn. The visit then costs only the hops
it examines. If an interval takes that turn, the visit goes back on the heap.
The walk keeps offsets into a node's hop list for its deeper tree children, pending
interval checks and hops whose indexed suffix returns to the branch. It settles exits
before enqueuing those returning hops, so a shorter exit can discard the whole group.
It groups indexed returns by their exact lower bound and links offset ranges when
other depths fall between them. The temporary table for grouping these ranges lasts
for one scan of a node. When new tree children and indexed returns tie, the shorter
slice starts first. Each group schedules one visit per turn, including tree children
that run before the ancestry index exists.
Each node expands at its shortest prefix. The walk stops when the remaining bounds cannot improve the threshold.
The virtual endpoint represents a completed cycle and can only appear as a source of
recorded hops. The query memory budget covers retained hops and intervals, the
temporary child links used to build the intervals, the return ranges and their links,
the queue and the shortest known prefixes. A reverse search skips collecting
branch hops when the weights are known to be constant and too small to overflow. A
source reconstructs directly when its reverse tree path has no competing suffix within
the remaining edge budget. The other sources run bounded searches in source order, pruned by
the minimum backward edge distances. Weighted `path:allShortest`
with `path:maxLength` requires both ends bound because it enumerates tied short paths through
Yen's algorithm. Lengths still count edges.

The cost of a path is the sum of its weights, added in double-double arithmetic, and
`path:cost` is that sum rounded to the nearest double. Two paths tie in the shortest modes
when their sums are equal, whatever order the weights are added in, as long as the weights
lie within a factor of 2^28 of each other. Beyond that a double-double sum can round, and
ties are decided on the sums added from the source. This paragraph was added with
[ROADMAP](../ROADMAP.md) item 277.

### 4.6 Access control

The search reads the caller's view of the dataset. A grant limited to some graphs limits
the active graph as for any pattern ([C12](C12-graph-access-control.md)). A protection that
hides triples hides them from the masked snapshot the query runs on
([C12b](C12b-triple-access-control.md)), so a path never crosses a hidden triple, and a
weight on a hidden reifier is never read. No separate check is needed, and the answers are
the ones a caller would get on a dataset that held only the visible triples.

### 4.7 Budgets

Each search counts the nodes it visits. A search that visits more than
`path:maxVisited` fails with an error that names the parameter, rather than returning a
partial answer. In a length-bounded weighted search, each settled `(node, length)` label
counts as one visit, so a node can count more than once at distinct non-dominated lengths.
Unexpanded half-length boundary labels in bidirectional pair searches are charged to the
query's memory budget without counting as settled visits, while one-ended searches count
each settled label up to `path:maxLength`. The visited sets, Pareto frontiers, and parent
lists are charged to the query's memory budget, the rows to its row budgets, and the search
checks the timeout and cancellation across frontier steps and edge relaxations. Enumeration
in `path:allShortest` and `path:all` can produce exponentially many paths, which
`path:limit` and the row budget bound.

### 4.8 Errors

Every malformed call fails at planning time with a `400` that starts with
`path:search:`. The cases are an unknown parameter, a missing source or target, a
variable where a constant is required, a value of the wrong kind, `path:kShortest`
without `path:k`, `path:all` without `path:maxLength`, a `path:minLength` above 1 in a
shortest mode, and `GRAPH ?g` around the call. An unbound source and target, a
`path:kShortest` row without a target, too many visited nodes and a bad weight fail at
execution.

### 4.9 Skipped predicates and hubs

This section was added with [U09](U09-path-finder.md) Phase 1.

`path:excludePredicate p` removes the triples with predicate `p` from the edges of §4.1.
It may be given several times, and it cannot be combined with `path:predicate` or with a
nested pattern of edges, because those already name the edges to follow.

`path:maxDegree n` removes nodes from the graph the search runs on. The degree of a node
`x` is the number of distinct edges that leave `x` in path order, under the call's
predicates and directions and in the active graph of the caller's view, with a
self-loop that both directions can follow counted once. A node whose degree is above `n`
is a hub. The source and the target of each pair are never hubs. The modes of §4.2 and the
lengths of §4.4 then apply to the graph without the hubs, so no interior node of a path is
a hub. A path may end at a hub when the target is a variable, because the hub is reached
without being left. The degree depends only on the node and the call, so it is the same
whichever side of a bidirectional search reaches the node.

A hub that a search would have expanded counts as visited, and EXPLAIN ANALYZE's
`PathSearch` counters gain `skippedHubs`. The degree is read from the index's counts when
every quad of the dataset is in the active graph, minus the counts of the excluded
predicates and of the node's self-loops. Otherwise the search reads the node's edges up to
one past the limit. Both read the masked snapshot of §4.6, so a hidden triple never makes a
node a hub.

## 5. Design sketch

**Planning.** The planner recognizes `SERVICE <urn:x-sparkles:path#search>` before it
would plan a remote call and builds a `PathSearch` leaf from the configuration triples.
Constants become ids. Predicates absent from the store are dropped, and a call whose
predicates are all absent has no edges. When a source or target is a variable, the leaf
is attached to the rest of its join group as the group's last operator, the way
`spk:vectorSearch` with a variable query is attached. The leaf never reaches the remote
SERVICE executor, so `--no-service` and the outbound policy do not apply to it.

**Adjacency.** The neighbours of a node come from index scans. With predicates, forward
neighbours come from `PSO [p, x]` and backward ones from `POS [p, x]`. Without
predicates, from `SPO [x]` and `OSP [x]`. A large frontier of a breadth-first level is
expanded by one merged pass over the predicate's range, as the transitive path operator
does. Rows of graphs outside the active graph are skipped, and equal triples from several
graphs are merged. Searches that revisit nodes, such as Yen's spur searches, the
depth-first enumeration and Dijkstra's algorithm, cache each node's neighbours for the
call.

**Searches.**

- Unweighted shortest paths for a single pair use bidirectional breadth-first search. The
  side with the smaller frontier expands a whole level, and the search stops at the first
  level where the two visited sets meet. All meeting nodes then lie at the same total
  distance, and the paths are the products of the forward and backward parent lists of
  each meeting node.
- A source with several targets, or with an unbound target, uses one forward
  breadth-first search that stops when every target has been reached. A target with an
  unbound source uses one backward search.
- Weighted searches use Dijkstra's algorithm from the source, with a binary heap, and
  stop when every target is settled.
- `path:kShortest` uses Yen's algorithm. Its spur searches exclude the root's nodes and
  the edges that earlier paths with the same root took, and with no weights they are
  breadth-first searches bounded by the remaining length.
- `path:all` enumerates simple paths depth first. With a bound target it first computes
  each node's distance to the target by a backward search bounded by `path:maxLength`,
  and only extends a path to nodes that can still reach the target in time.
- A cycle through the source is found by giving the target a virtual id, so that the
  source can be both the first node and the last.

**Output.** Each search yields paths as edge lists. The executor numbers them, builds one
table of the path columns and extends each input row with the rows of its pair.

## 6. Phasing

**Phase 1.** Everything in §2 and §4. The `PathSearch` operator, the four modes, the
predicate sets and directions, constant and bound sources and targets, weights from
reifiers, the limits, documentation, tests and a measurement against the property path
query of the same reachability.

**Phase 2.** Edges from a nested pattern, as QLever's subquery and GraphDB's
`SERVICE <urn:path>` give them. A per-predicate direction. `GRAPH ?g` around the call,
with a path per graph. A `path:edge` binding of the edge as a triple term. An MCP tool
for paths between two resources.

**Phase 3.** Cypher's `shortestPath`, `allShortestPaths` and GQL's `ANY SHORTEST`
compiled to this operator by [F01](F01-cypher.md) Phase 3.

## 7. Acceptance examples

The graph for A1 to A6 has the triples `a→b`, `b→c`, `c→d`, `a→e`, `e→d`, `d→a` and
`b→d`, all with `ex:p`, and `x→y` with `ex:q`.

- **A1.** `path:shortest` from `a` to `d` returns one path of length 2, through `b` or
  `e`.
- **A2.** `path:allShortest` from `a` to `d` returns two paths, `a b d` and `a e d`.
- **A3.** `path:kShortest` with `k` 3 from `a` to `d` returns `a b d`, `a e d` and
  `a b c d`, the last of length 3.
- **A4.** `path:all` with `path:maxLength` 3 from `a` to `d` returns the same three paths.
- **A5.** `path:shortest` from `a` to `a` returns the cycle `a b d a` or `a e d a`, of
  length 3. With `path:minLength 0` it returns the path of length zero.
- **A6.** `path:shortest` from `x` to `a` returns nothing, and with no predicate and
  `path:direction path:both` it still returns nothing, because `x` and `y` are not
  connected to `a`.
- **A7.** With `VALUES ?s { a b }` and an unbound target, each source gets one path to
  each node it reaches, and the reachable sets equal those of `?s ex:p+ ?t`.
- **A8.** With weights `a→b` 1, `b→d` 5, `a→e` 1, `e→d` 1 on reifiers, weighted
  `path:shortest` from `a` to `d` returns `a e d` with cost 2.
- **A9.** A caller whose protection hides `e→d` gets `a b d` as the only shortest path,
  and `path:allShortest` returns one path.
- **A10.** A search with `path:maxVisited 2` over a larger graph fails with an error that
  names `path:maxVisited`.

## 8. Rejected alternatives

- **A `PATHS` query form or `TRANSITIVE` options.** Both need grammar changes in the
  vendored parser, and queries written for them would not parse anywhere else.
- **A property function with list arguments**, in the style of `spk:vectorSearch`. A
  search has about fifteen parameters, which are hard to read as positional list
  elements. Named triples in a `SERVICE` block read better and match QLever and GraphDB.
- **Binding the whole path as one value**, such as a list literal or a JSON string. SPARQL
  1.1 has no list type, and rows per edge join with the rest of the query.
- **Walk or trail semantics.** Walks make `path:all` infinite on cyclic graphs, and trails
  allow a node to repeat, which surprises users who think of routes. GQL's `SIMPLE` mode
  gives the paths people expect and keeps the result finite.
- **Weights on the target node or on the predicate.** A weight belongs to an edge, and
  RDF 1.2 reifiers are the standard place for statements about a triple. F01 maps
  relationship properties to reifiers in the same way.
- **Truncating a search that visits too many nodes.** A truncated shortest-path answer
  would look like a real one. Failing with an error keeps the answers exact.
- **Reusing the transitive path operator.** It keeps only visited sets, without parents,
  and it answers reachability per binding. The searches here need parent lists, cycles
  through the source and enumeration, so they get their own operator that reuses the same
  index access.

## 9. Open questions (defaults chosen)

1. **Default `path:minLength`.** 1, so that a search from a node to itself looks for a
   cycle, as `p+` does. 0 adds the empty path.
2. **Default `path:maxVisited`.** 10 million nodes. A breadth-first search over the whole
   10.5M benchmark graph visits about a million people, and memory is bounded separately.
3. **Every predicate when none is given.** Kept, as in GraphDB and Stardog. The search
   then follows `rdf:type` and every other triple, which the docs warn about.
4. **Zero-weight edges in `path:allShortest`.** Dijkstra's algorithm records the parents
   of a node only until the node is settled. With edges of weight zero between nodes at
   the same distance, some equally cheap paths can be missed. Positive weights are exact.
   The Roadmap follow-ups at the end of the Outcome record the fix.

## 10. Sources

- W3C, SPARQL 1.1 Query Language, §9 Property Paths, and the SPARQL working group's
  feature pages "PathLength" and "Path binding" (2009).
- W3C, RDF 1.2 Concepts and Turtle 1.2 drafts, for triple terms, `rdf:reifies` and
  annotations.
- QLever, `src/engine/PathSearch.h`, `src/engine/PathSearch.cpp`,
  `src/parser/PathQuery.h` and `src/parser/PathQuery.cpp` (Apache-2.0).
- Ontotext GraphDB documentation, "Graph path search" (version 10.8).
- Stardog documentation, "Path Queries".
- Neo4j Cypher manual, "Shortest paths", and public summaries of ISO/IEC 39075:2024 (GQL)
  path selectors and path modes. Deutsch et al., "Graph Pattern Matching in GQL and
  SQL/PGQ" (SIGMOD 2022).
- OpenLink Virtuoso documentation, "Transitivity in SPARQL" and "Transitivity in SQL".
- I. Pohl, "Bi-directional Search", Machine Intelligence 6 (1971).
- E. W. Dijkstra, "A note on two problems in connexion with graphs", Numerische
  Mathematik 1 (1959).
- J. Y. Yen, "Finding the K Shortest Loopless Paths in a Network", Management Science 17
  (1971).

## Provenance

This record preserves design sources, licensing and adoption decisions at the
stages recorded below. Delivery statements in the record are historical. Current
capabilities and remaining work are described by the spec status and Outcome.

- **Spec:** [`F07-path-search.md`](F07-path-search.md), written on 2026-10-02
  independently from:
  - the Sparkles code and the [C01](C01-observability-and-budgets.md),
    [C12](C12-graph-access-control.md), [C12b](C12b-triple-access-control.md),
    [F01](F01-cypher.md) and [F04](F04-vector-search.md) specs;
  - SPARQL 1.1 Query §9 and the SPARQL working group's feature pages on path lengths and
    path binding, and the RDF 1.2 Concepts and Turtle 1.2 drafts for reifiers;
  - QLever's `PathSearch` and `PathQuery` sources (Apache-2.0), read for the parameters
    and the result shape;
  - the public documentation of Ontotext GraphDB (graph path search), Stardog (path
    queries), Neo4j (shortest paths) and OpenLink Virtuoso (transitivity in SPARQL and
    SQL), and public summaries of the GQL path selectors and path modes, read for
    behaviour only;
  - Pohl (1971) on bidirectional search, Dijkstra (1959) and Yen (1971).

  The review of other databases that named the roadmap item was not used.
- **Implementation** (2026-10-02): from the spec and the Sparkles code. The searches,
  the adjacency scans and the planner's handling of the service are our own code, and
  the index sweep follows the transitive path operator Sparkles already had.
  **Dependencies:** none new.
- **Rejected** (spec §8):
  - a `PATHS` query form or `TRANSITIVE` options, which need new grammar;
  - a property function with list arguments;
  - one value per path, such as a list literal or JSON;
  - walk and trail semantics;
  - weights on nodes or predicates instead of on reifiers;
  - truncating a search that visits too many nodes;
  - reusing the transitive path operator.

## Outcome

**Delivered** on 2026-10-02, as Phase 1.

* **Planning.** `crates/sparkles-core/src/sparql/pathsearch.rs` holds the operator. The
  planner turns `SERVICE <urn:x-sparkles:path#search>` into a `PathSearch` leaf before
  it would plan a remote call, so the outbound policy and `--no-service` never apply to
  it. A leaf with a variable source or target is attached to the rest of its join group
  after the join order is chosen, the way a vector search with a variable query is. The
  leaf's description in EXPLAIN gives the mode, the ends, the predicates, the direction
  and the limits, and the executed plan adds the counters `searches`, `visited`, `paths`
  and `sweeps`. The result cache keys the leaf on its whole configuration.
* **Adjacency.** Each predicate is a lane of `PSO` or `POS` rows, and a search without
  predicates reads `SPO` and `OSP`. A breadth-first level of at least 64 nodes whose
  size times 512 reaches the lane's row count is expanded by one merged pass over the
  lane, as in the transitive path operator. Smaller levels seek per node. Rows of
  graphs outside the active graph are skipped and equal triples of several graphs are
  merged. In both directions a self-loop is one edge.
* **Searches.** One unweighted pair runs as a bidirectional breadth-first search that
  expands the smaller frontier a whole level at a time. A source with several or
  unbound targets runs one forward search, and a target without a source one backward
  search. Weighted searches use Dijkstra's algorithm with a binary heap.
  `path:kShortest` uses Yen's algorithm, and its unweighted spur searches are
  bidirectional too, around the banned nodes and edges. `path:all` is a depth-first
  enumeration pruned by a bounded backward search from the targets. A cycle through
  the source ends at a virtual id that stands for the source.
* **Output.** A path that no output needs edges for (no edge variable, no weight, one
  path per pair) keeps only its length, which the breadth-first tree already knows.
  A search to every node returns its paths in the order it finished their ends, by
  length and id for a breadth-first search and by cost for Dijkstra's algorithm. Each
  input row is extended with the rows of its own pair, and output variables that the
  input binds are joined, not overwritten.
* **MCP.** No dedicated tool was added. Path searches run through `sparql_query` and
  `explain_query`, and `explain_query` no longer warns that SERVICE is disabled when the
  only SERVICE is a path search.

**Deviations.**
* `GRAPH ?g` around the call is not an error. The planner already evaluates a group
  that is not a plain join group once per named graph, so each named graph is searched
  on its own and `?g` is bound to it. The error of §4.8 remains for a graph variable
  that reaches the leaf any other way.
* In the shortest modes, a weighted search with `path:maxLength` enumerates paths in
  cost order with Yen's algorithm and keeps the cheapest ones within the length, which
  is exact. It therefore needs both ends bound, like `path:kShortest`.
* `path:maxVisited` counts every search of a pair, so the spur searches of Yen's
  algorithm share one budget.
* `path:defaultWeight` without `path:weight` is an error, and so is `path:k` outside
  `path:kShortest`.
* RDFS on read does not add edges. The search reads the stored triples of the view, so
  a triple derived through `rdfs:subPropertyOf` on read is not an edge.

**Tests at landing.** `crates/sparkles-core/tests/integration/path_search.rs` has ten tests. They cover
the acceptance examples A1 to A10, rows per path and per edge, the three directions,
ends from `VALUES`, `BIND` and triple patterns, limits and every planning error,
searches per named graph and in the union graph, weights from annotations, and a
protection that hides an edge. Two differential tests build random graphs with two
predicates and compare every mode and direction with paths enumerated by brute force
in the test, the unbounded search with the `+` property path, and the weighted modes
with brute-force costs. `mise run ci` passes, and the W3C suites pass 482/328/157/269 with no failures.

**Performance at landing.** Measured on the benchmark data's `foaf:knows` graph with a
warm server, 31 interleaved runs per query, while other builds kept the load average
between 33 and 80 on 16 cores ([BENCHMARKS.md](../benchmarks/graph/RESULTS.md#path-search)). The
fastest runs at 10.5M were 3.0 ms for the shortest path between two people 17 edges
apart, against 123 ms for `ASK` with `foaf:knows+` on the same pair, and 2.7 ms for all
three shortest paths. One shortest path from a person to each of the 892,556 nodes it
reaches took 227 ms, against 133 ms for counting the same nodes with `foaf:knows+`, so
returning paths costs 1.7 times the reachability query. The 5 shortest paths took 69 ms,
and every path of up to 4 edges took 0.7 ms, the same as the `UNION` of four fixed-length
property paths. Before Yen's spur searches became bidirectional, the 5 shortest paths
visited more than 10 million nodes and failed. A weighted search from one person to
everyone took 1.6 s, because Dijkstra's algorithm seeks the index once per node instead
of sweeping whole levels.

**Not built at first.** Edges from a nested pattern, a direction per predicate, a
`path:edge` binding of the edge as a triple term and the Cypher frontend's use of the
operator were not built with Phase 1. Zero-weight edges hid equally cheap paths from
`path:allShortest`, as §9 says, until the fix recorded below.

**Later additions (2026-10-03).** The MCP server gained a dedicated tool, `find_paths`,
which writes the search's block from its arguments and returns the paths with their
edges ([C11](C11-mcp-server.md#outcome)).

**The rest of Phase 2 (2026-10-03).**
* **A direction per predicate.** The spec named the feature but not its syntax. A
  `path:predicate` value can be a list of the predicate and a direction, as in
  `path:predicate ex:knows, (ex:parent path:backward)`. Such a predicate is followed in
  its own direction, and `path:direction` applies to the others. Each predicate's
  direction gives its own index lanes, so a mixed search reads the indexes exactly as a
  search with one direction does. The planner takes a list's `rdf:first` and `rdf:rest`
  triples out of the block before it reads the parameters.
* **`path:edge`.** It binds each edge, in the rows per edge, to the triple term
  `<<( s p o )>>` of its stored triple, built once per edge of the call. The term joins
  with `rdf:reifies` and the triple term functions.
* **Edges from a nested pattern.** The block can hold a graph pattern besides its
  configuration triples: plain triples, groups, `UNION`s or a subquery, and a `FILTER`
  of the block filters it. `path:start` and `path:end` name its variables of an edge's
  ends, which follows QLever's `pathSearch:start` and `pathSearch:end`. The planner
  plans the pattern in the active graph as the leaf's last child, after the input of a
  search with bound ends. The executor evaluates it once and keeps its distinct
  (start, end) pairs in two maps, by start and by end, which the searches read in place
  of the indexes. `path:direction` applies to these edges. Since they have no triple,
  `path:predicate`, `path:edgePredicate`, `path:edge` and `path:weight` are refused with
  a pattern, and so are a pattern without `path:start` and `path:end`, those two
  without a pattern, and an end variable the pattern does not bind.
* **Tests.** `crates/sparkles-core/tests/integration/path_search.rs` gained a test of the three
  features and their errors, a test of edges that are a join in the block with a
  `FILTER`, and a differential test on random graphs. It compares a search with
  `ex:p0` forward and `ex:p1` backward, and the same search over the pattern
  `{ ?x ex:p0 ?y } UNION { ?y ex:p1 ?x }`, with paths enumerated by brute force.
* **Performance.** On the 10.5M-triple benchmark data, with 21 to 31 interleaved runs
  per query against the build before the change, while other builds kept the load
  average between 39 and 49 on 16 cores, the searches over predicates did not change.
  The shortest path 17 edges long took a median of 7.5 ms and 6.1 ms of server CPU,
  against 8.9 ms and 7.1 ms. The 5 shortest paths took 134 ms and 119 ms of CPU,
  against 146 ms and 128 ms, and the paths to everyone 693 ms and 476 ms of CPU,
  against 737 ms and 474 ms. A search with `foaf:knows` forward and `ex:advisor`
  backward took 12 ms. The same shortest path over the nested pattern
  `?x foaf:knows ?y` took 1.4 s, because the pattern's 2.6 million edges are read and
  kept in maps first, so a pattern is for edges that predicates cannot describe.

### Roadmap follow-ups (2026-10-12)

**Zero-weight edges in `path:allShortest`** (item 5, Tier 1, [ROADMAP](../ROADMAP.md)).
§9 and *Not built at first* above record the gap. In
`crates/sparkles-core/src/sparql/pathsearch.rs`, `Engine::dijkstra` skips an edge whose
end is already settled (`if settled.contains(&y) ... continue`), and it stops as soon as
the last target is settled. Both drop equally cheap parents when an edge weighs zero:
with `s → a` and `s → t` of weight 1 and `a → t` of weight 0, `a` and `t` both reach
cost 1. If `t` leaves the heap first it is settled and, as the only target, ends the
search, so `s a t` is never found; if the search went on, the edge `a → t` would still be
skipped because `t` is settled. With positive weights every equally cheap parent of a
node has a lower cost and is settled first, which is why the result is exact there.
`Tree::paths` has no guard against a cycle in the recorded parents, which a plain fix
would introduce: zero-weight edges `a → b` and `b → a` at the same cost make `a` and `b`
parents of each other.

The fix, in `dijkstra` when `all` is set:

* An edge into a settled node is not skipped when `d + w == dist[y]`. The edge's start
  is pushed to `tree.extra[y]` as another parent. A cheaper cost cannot occur for a
  settled node, and a higher one is ignored as now.
* The search does not stop when the last target is settled. It goes on popping nodes
  until the heap's next cost exceeds the largest settled target cost, so every node of
  that cost is expanded and has offered its parents. Without zero-weight edges this pops
  only the nodes of the final cost, so the measured searches change little.
* `Tree::paths` keeps the set of nodes on its current stack and skips a parent already
  in it. The paths it returns are then simple, as the other modes' paths are, and the
  enumeration ends.
* `path:shortest` keeps today's behaviour, and the weighted search with
  `path:maxLength` keeps Yen's algorithm, which already compares whole path costs.

A 0-1 breadth-first search over a deque would also settle zero-weight edges first, but it
fits only weights of 0 and 1. Recording equal-cost parents after settlement works for
any non-negative weight and keeps one code path.

Acceptance examples:

* **A-Z1.** Edges `ex:s ex:p ex:a`, `ex:s ex:p ex:t` and `ex:a ex:p ex:t`, with weights
  1, 1 and 0. `path:allShortest` from `ex:s` to `ex:t` returns two paths of cost 1,
  `s t` and `s a t`, whatever the ids of `ex:a` and `ex:t`.
* **A-Z2.** Add `ex:t ex:p ex:a` with weight 0. The result is still those two paths; the
  cycle `a t a` is not followed and the search ends.
* **A-Z3.** A search from `ex:s` with an unbound target returns, for each node, every
  simple path of its least cost, as the brute-force enumeration in
  `crates/sparkles-core/tests/integration/path_search.rs` computes it. The weighted differential
  test gains a weight of 0 among the random weights.

**Landed (2026-10-13).** `dijkstra` in `pathsearch.rs` now follows the design above. With
`path:allShortest` it records an edge into a settled node as another parent when the
cost is equal, and it keeps popping nodes after the last target is settled until the
next cost in the heap is higher. `Tree::paths` skips a parent that is already on the
path it is building, so zero-weight cycles end and the paths stay simple. The other modes
keep their earlier behaviour. The regression test `all_shortest_over_zero_weight_edges`
in `crates/sparkles-core/tests/integration/path_search.rs` covers A-Z1 and A-Z2 with names that put
the target before and after the middle node in the dictionary, and with an unbound
target. The weighted differential test now draws zero weights too and runs 40 graphs
instead of 6. A review found that the walk over recorded parents could explore
exponentially many dead branches when a zero-weight cycle lies beyond the target, since
those branches can only return through a node already on the path. For `allShortest`,
`Tree::paths` now follows a parent of the same cost only when that parent reaches the root
off the path. A parent that the search settled before every node of the path does so at
once, because its first parents were settled still earlier. A cheaper parent does so at
once too. Other parents are searched. `path:shortest` does no pruning, since its first
parents form a tree. A second review found that the search over other parents did not
count toward the deadline, and that pruning made reconstruction quadratic on a long
zero-weight chain. The walk and the pruning search now count their steps together and
check the deadline and cancellation every 4096 steps, which bounds a search whose real
paths are too many. The settling-order map that makes the quick test possible costs about 32 bytes
per settled node, which is charged to the query's memory budget, and it buys linear
reconstruction on zero-weight chains. The tests are `all_shortest_prunes_a_zero_weight_cycle_behind_the_target`,
`all_shortest_path_enumeration_honours_the_timeout`, the `tree_tests` unit tests
`pruning_work_is_checked_against_the_deadline`, `single_path_reconstruction_is_linear` and
`all_shortest_reconstruction_of_a_two_way_zero_weight_chain_is_linear` with its one-way
twin, and `zero_weight_chains_reconstruct_inside_the_deadline` and
`all_shortest_charges_its_settling_order_to_the_memory_budget`.

**Cypher integration** (with item 20, Tier 3, [F01](F01-cypher.md)). Phase 3, the Cypher frontend's use of this operator for
`shortestPath` and `allShortestPaths`, waits for [F01](F01-cypher.md). Nothing in the
operator needs to change for it beyond the fix above, since Cypher's
`allShortestPaths` counts hops and would use the unweighted search.

### Skipped predicates and hubs (2026-10-23)

[U09](U09-path-finder.md) Phase 1, under [ROADMAP](../ROADMAP.md) item 103, added
`path:excludePredicate` and `path:maxDegree` as §4.9 defines them, and MCP's `find_paths`
gained them as `excludePredicates` and `maxDegree`. A search without predicates skips the
excluded ones as it scans the SPO and OSP lanes, so no triple of theirs is read twice. The
hub check runs once per node and call and is cached. When every quad is in the active
graph it takes one index count per lane. Only a node whose count is above the limit takes
more, one count per lane and excluded predicate and a few for self-loops. When some quads
lie outside the active graph, a node above the limit by its counts has at most `n + 1` of
its edges read. The source and target are exempt, and a bidirectional search never meets at a
hub. EXPLAIN shows the two parameters in the operator's description.

A probe written for U09 found that searches backward and both ways passed through
literals, contrary to §4.1. A search both ways stepped from a resource to a literal object
and on to every other subject that stated the same literal, so two people of the same age
were two edges apart. The search now never expands a literal to its successors, expands it
to its predecessors only when it is the root of a search, drops literals from the
predecessors it reads, and does not meet at a literal. A literal still ends a path forward
and both ways. This changes answers of earlier releases for searches with `path:backward`
or `path:both` over predicates with literal objects, which were wrong. The checks run only
when a lane can leave a literal, which is a lane read by the object on the successor side
or by the subject on the predecessor side, so a forward search never makes them. The
[Namespace screen](../benchmarks/graph/RESULTS.md#path-search) found no
change above the noise in the searches that use neither new parameter.

`crates/sparkles-core/tests/integration/path_search_filters.rs` tests both parameters in every mode,
their errors, the ends exempt from the limit, the degree after predicates and direction,
the degree in a masked view and per named graph, and the literals. Two differential tests
compare the search with brute-force paths on random graphs, one in a single graph where
the counts are used, and one over named graphs with duplicate triples where the edges are
read. The router tests in `http/router_tests/auth/paths.rs` check that a restricted
reader's paths and degrees stay inside its view.

### Weighted searches from both ends (2026-10-24)

[ROADMAP](../ROADMAP.md) item 150 made a weighted search for the cheapest path of one pair
run Dijkstra's algorithm from both ends, and the spur searches of Yen's algorithm with
weights do the same. The search keeps a heap and a distance table for each end and grows
the end whose heap is smaller. Each relaxation that reaches a node the other end has
reached records a meeting, and the search stops once the two heads of the heaps add up to
at least the cheapest meeting. Like the unweighted search, it never meets at a hub that
`path:maxDegree` excludes or at a literal, and Yen's banned nodes and edges apply on both
ends. The two halves are joined at the meeting node and any loop is
cut out, so the result is always a simple path.

Weighted `path:allShortest` without `path:maxLength`, cycles through the source and
searches to several or unbound targets still run from the source alone. With weights and
`path:maxLength`, `path:shortest` and `path:allShortest` list paths by Yen's algorithm in
order of cost until they pass the cheapest short enough, so their spur searches now run
from both ends. A pair with no path short enough still runs until the
visit limit, which item 275 addresses with a search bounded by the length.

The search adds weights in double-double arithmetic, where a cost is the sum of two
doubles, so that a path's cost is the same to about 2^-106 of its value from either end. A
plain double ranked paths by the end it came from when the weights differed greatly in
size, as a review found with one weight of 10^16 beside weights of 1. When the sum of the
high parts would overflow, both costs are halved, added and doubled, and a cost is
infinite only when the exact sum rounds past the largest double. Yen's algorithm ranks each
candidate by its whole cost in double-double, added from the source, and not by the root's
cost plus the spur's, which a later review found could put a dearer candidate first. The
search for every cheapest path from the source alone still adds plain doubles, as before
this change. Among paths of equal cost
the search can return a different one than before, which §4.2 allows.

A differential test in `crates/sparkles-core/tests/integration/path_search.rs` compares the cheapest path and the four
cheapest paths with brute-force paths on 60 random weighted graphs, in every direction,
with an excluded predicate and with hub limits of 2 and 3. Three more tests cover weights
of mixed size and weights near the largest double, and unit tests check that costs add up
alike in either order and that two halves sharing a node give a simple path.

On forge, in interleaved rounds against the build before the change on the 10.5M-triple
data, a weighted pair search went from 820 ms to 3.5 ms with every edge weighing 1 and from
4.9 s to 29 ms with weights from 1 to 100. The five cheapest weighted paths had failed at
the limit of 10 million visited nodes, and they now take 69 ms and 656 ms.
[BENCHMARKS](../benchmarks/graph/RESULTS.md#weighted-pair-searches) has the figures. The unweighted pair,
k-shortest and `VALUES` searches measured 3 to 4% slower in every round, and weighted
`path:allShortest` 2.3% slower, although the change does not touch their searches. Item 276
looks for the cause, and item 277 would run weighted `path:allShortest` from both ends.

### Every cheapest path from both ends (2026-10-31)

[ROADMAP](../ROADMAP.md) item 277 made weighted `path:allShortest` between one pair run
Dijkstra's algorithm from both ends, and the cheapest weighted cycles through the source in
both shortest modes. `Engine::dijkstra_pair_all` in `pathsearch.rs` keeps a heap, a
distance table and a tree of parents for each end and grows the end whose heap is smaller.
Each side records every parent of equal cost, as the search from one end does for
zero-weight edges, and neither side expands the other's root, since no path passes through
an end. An edge that one side relaxes onto a node the other side has reached is kept as a
meeting, unless one of its nodes is a hub or a literal that a path may not pass through.

The search stops once the least costs of the two heaps add up to more than the cheapest
meeting and both are above zero. The forward region is then the set of nodes whose cost
from the source is below the forward heap's least cost, and the backward region is defined
in the same way from the target. Every node of either region is settled with its final
parents. A node on a cheapest path lies in one of the regions, because its costs from the
source and to the target add up to the path's cost, which is below the sum of the two least
costs. Costs only rise along a cheapest path, so the path's nodes in the forward region form
a prefix and the rest lie in the backward region. The search therefore takes each meeting
edge that leaves the forward region, and joins every cheapest path from the source to the
edge's start with every cheapest path from the edge's end to the target. It adds the
cheapest paths that lie wholly in the forward region. Each path has exactly one such split,
so none is returned twice, and its two halves share no node, so it is simple. A backward
half that enters the forward region is dropped, which can only happen when rounding breaks
these properties. The condition that both least costs are above zero puts the source in the
forward region even when zero-weight edges surround it. A side whose heap empties has
settled every node it reaches, and the other side then goes on until its own least cost is
above zero.

The halves are listed through the recorded parents with the pruning of the search from one
end. For one cheapest cycle, `path:shortest` records neither tied parents nor every
meeting. It keeps the cheapest meeting edge, stops as the search for one cheapest pair
does once the least costs add up to at least that meeting, and joins the first parents of
the edge's ends, cutting out any loop that zero-weight edges make. Its memory then grows
with the nodes it settles, and a cycle with exponentially many tied halves is found at
once. The paths go to the output one at a time, so `path:limit` stops the enumeration, and
only the backward halves are kept while the search joins them. A cycle through the source
uses the virtual id of the search from one end as its target. The forward side records an
edge into the source as an edge into the virtual id, and the backward side starts from the
virtual id with the source's predecessors and never expands the source.

**Ties.** Both searches compare costs as double-double sums, so the search from the source
alone, which still runs for several or unbound targets and for a target without a source,
now adds its weights in double-double as well. Two paths tie when the sums of their weights
are equal. A double-double holds about 106 bits, so the sums are exact while the weights
lie within a factor of 2^28 of each other, since a search visits fewer than 2^24 nodes by
default. Beyond that the two sides of a search could round one path's cost apart. The
search from both ends therefore records the smallest and largest positive weights it
relaxes, and when they lie further apart, when the cheapest cost is past the largest
double, or when a meeting yields no join, it returns nothing and the search from the
source alone answers on the same visit budget. Both searches then always return the same
paths, but beyond that range the search from the source alone can round too, so a tie of
exact sums can still be missed. 493 would decide ties exactly at any range. In
plain doubles `0.1 + 0.2 + 0.3` and `0.3 + 0.2 + 0.1` differ, so
the search from one end used to return only one of two equally cheap paths. `path:cost` now
reports the double-double sum rounded to the nearest double in every weighted mode, so
equally cheap paths report the same cost. Costs of integer weights do not change while
every partial sum stays below 2^53, and above that the reported cost can differ from the
plain double sum, as `10^16 + 1 + 1` reports 10000000000000002 where it reported 10^16.

**Cycles and several targets.**

* A cycle through the source searches from both ends in both shortest modes, because the
  virtual id makes it an ordinary pair. Yen's spur searches that close a cycle, in
  `path:kShortest`, still search from one end, which 492 addresses.
* A source with several bound targets keeps one search from the source, as the unweighted
  search and the single cheapest path do. That search settles the region near the source
  once for all targets, while a search per pair settles it again for each target, and which
  costs less depends on the number of targets and how far apart they are. 491 would
  choose between them. A source with an unbound target and a target without a source have
  only one end to search from.

**Budgets.** The product of the halves can be far larger than either, so `join_halves`
counts each joined path against the deadline and cancellation, as the listing of the
halves counts its steps. The unit test `joining_halves_is_checked_against_the_deadline`
covers it.

**Tests.** `crates/sparkles-core/tests/integration/path_search_all_shortest.rs` compares the search
from both ends on 120 random weighted graphs, in every direction, with skipped predicates,
hub limits, self-loops and parallel edges, and with weights of 0, 0.1, 0.2, 0.3, 0.5, 1, 2
and 3. For every pair, including the source with itself, the paths must equal the simple
paths of least exact cost from a brute-force enumeration with integer sums, and those of the
search from the source alone with an unbound target and with two targets. No path may
appear twice, every reported cost must be the exact sum rounded to a double, `path:limit 1`
must return one of the paths, and `path:shortest` one of them as well. Three more tests
cover ties that hold only for exact sums, a zero-weight chain that both sides reach at the
same cost, and cycles through the source with self-loops and parallel edges. Three tests
added after review cover a chain of 32 diamonds whose 2^32 tied cycles `path:shortest`
must not list, weights at the largest double, and weights 2^106 apart, where the two
sides would round a cost apart. A fourth checks that one cheapest cycle in a complete
graph of 200 nodes with zero weights holds no more memory than twice a pair search on the
same graph. Each fails without its fix.

**Performance.** A Namespace screen on an 8-vCPU AMD EPYC instance compared the build
before the change with this one, in two A, B, B, A rounds of five timed requests per query
and server process. The data was the 10.5M-triple benchmark set with an `ex:km` weight from
1 to 100 on a reifier of each of its 2.5 million `foaf:knows` triples, 15.5 million quads in
all. Each search ran from person 0 to the last person, or from person 0 to itself for the
cycles, over `foaf:knows`. Unit weights used a weight property absent from the data, so
every edge had the default weight of 1. The table gives medians of the server's execution
time.

| search | weights | one end (ms) | both ends (ms) |
|---|---|---:|---:|
| every cheapest path | 1 | 775.3 | 5.7 |
| every cheapest path | 1 to 100 | 6,756.7 | 28.5 |
| every cheapest path, `path:direction path:both` | 1 | 708.2 | 4.2 |
| every cheapest path, `path:direction path:both` | 1 to 100 | 8,362.8 | 25.8 |
| every cheapest cycle | 1 | 549.0 | 3.1 |
| every cheapest cycle | 1 to 100 | 3,622.4 | 42.2 |
| one cheapest cycle | 1 to 100 | 3,258.9 | 39.0 |

The paths of each search were the same in both builds, compared as sets of edge lists,
and only their order differed. Two targets bound by `VALUES`, which still search from the
source, took 6,657 ms before the change and 6,648 ms after it. One weighted path to every
reachable person took 1,846 and 1,694 ms, so adding costs in double-double measured no
slower. The unweighted `ps-pair-all`, whose search did not change, measured 20.6% slower in
this screen with a spread of 92 to 131% between server processes. A rerun of four rounds of
30 requests measured it 1.9% slower, at 1.20 and 1.23 ms, and the weighted cheapest pair
0.5% slower, at 24.1 and 24.3 ms, so neither change is above the noise. Item 276 rechecks
both on forge.

### Weighted searches under a length limit (2026-11-26)

[ROADMAP](../ROADMAP.md) item 275 replaced unbounded cost-order enumeration for weighted
searches with `path:maxLength` with a Pareto-pruned search over `(node, length)` states in
both the eager engine and the streaming cursor reader.

* **Single pairs and Yen's spurs.** `Engine::dijkstra_pair_bounded` and
  `SearchContext::run_dijkstra_pair_bounded` run a bidirectional Pareto-pruned search from
  both ends, splitting the edge budget `L` into `ceil(L / 2)` forward and `floor(L / 2)`
  backward halves, including cycles through the source via the virtual end id. Each side
  keeps a node's reached `(length, cost)` labels sorted by strictly increasing length and
  strictly decreasing cost, discarding any label when another label at the same node is
  both cheaper-or-equal and shorter-or-equal. Labels at a side's half-length boundary
  record their least cost in `bounds[side]` without entering that side's heap, and the
  search stops once `min(top[0] + min(top[1], bound[1]), top[1] + min(top[0], bound[0]))`
  reaches the cheapest valid meeting or becomes empty. When `L > 1` and edge weights
  across the prefix and spur span more than 2²⁸, exceed the exact double-double span for
  `L`, or overflow to infinity, both engines release their bidirectional state and fall
  back to a source-order one-ended bounded Pareto search seeded with the prefix's
  accumulated cost so candidate ranking agrees with Yen's source-order `exact_cost`.
  `path:shortest` with bound ends runs this search directly, and Yen's algorithm passes the
  remaining length `maxLength - i` and the prefix cost and weight range into this search
  for every weighted spur in both `path:kShortest` and length-bounded `path:allShortest`.
* **Unbound ends in `path:shortest`.** `Engine::dijkstra_bounded` and
  `SearchContext::run_dijkstra_bounded` (streamed by `BoundedShortestJob`) run a
  one-ended Pareto-pruned search over `(node, length)` up to `maxLength`, so weighted
  `path:shortest` with `path:maxLength` now answers unbound targets and unbound sources as
  well as bound pairs. When a reverse search for an unbound source encounters wide weights
  or overflow with `maxLength > 1`, both engines retain the minimum backward edge
  distances and the recorded hops at branches. Both engines resolve competing suffixes
  when a source is requested and cache the result at each branch on its parent chain.
  The first nonempty reverse path is a single edge from a neighbor of the target, so
  its suffix check requires at most one walk over the recorded topology.
  Branch hops remain live while the search emits rows. Each walk releases its scratch
  before path reconstruction or source-order ranking.
  Both engines skip collecting branch hops when the planner knows all weights are
  constant and too small to overflow. A source's reverse tree path reconstructs directly
  when no competing suffix fits the remaining edge budget. The other sources run bounded searches in source order, pruned by the
  minimum backward edge distances. Eager direct reconstruction transfers its edge-buffer
  charge to the result.
  Weighted `path:allShortest` with `path:maxLength` continues to run Yen's algorithm with
  length-bounded spurs and therefore still requires both ends bound.
* **Tests.** `pathsearch.rs` adds unit tests for Pareto frontier pruning and lower-bound
  arithmetic. In `crates/sparkles-core/tests/integration/path_search.rs`,
  `weighted_shortest_under_max_length_skips_many_cheap_long_paths` verifies that 262,144
  cheap length-7 paths beside dearer short paths stay under `path:maxVisited 500`.
  `weighted_bounded_edge_cases` covers `maxLength` 0 and 1, equal costs at different
  lengths, zero-weight edges and cycles, `minLength > 1` in `kShortest`, unbound target
  and reverse Pareto unbound-source queries, `minLength 0` with `path:limit 1` and
  `path:maxVisited 1` across `shortest` and `kShortest`, negative weight refusal, and
  `path:maxVisited` enforcement.
  `random_weighted_bounded_against_brute_force` compares 45 random graphs across all
  directions, excluded predicates, hubs, zero and decimal weights, and lengths 1 to 5
  against brute-force enumeration for bound pairs, unbound targets, unbound sources,
  `path:allShortest`, and `path:kShortest`. Additional regressions verify wide-weight
  four-edge cycle ranking, shared-prefix Yen spur ranking, variable-source wide-weight
  cross-form ranking, visit-budget preservation on unique-route reverse wide-weight graphs
  (separate single-edge paths, a 500-edge chain, and a chain beside a wide-weight diamond),
  self-loops and cycles within tight visit budgets, deferred backtracks with a valid exit,
  remaining edge budgets on shared prefixes, and eager and streaming first-row work on
  bidirectional chains with sibling entries, ancestor entries, long exits or a target cycle.
  They cover memory admission for a sparse dead backtrack with overflow and dense branches
  with fixed default weights, cancellation and reuse of a cached suffix threshold,
  eager edge-buffer charge transfer, streaming
  eager weight lookups on a 5,000-reifier edge, eager frontier memory
  pre-admission and release across repeated pairs, single-visit `VIRT` pruning, and eager
  mid-relaxation cancellation.
  `crates/sparkles-core/tests/integration/cursor_pathsearch.rs` verifies eager and streaming parity,
  counter equality across `maxLength` 0 and 1, cycles, unbound ends, `VALUES`, `kShortest`,
  and `allShortest`, visit-budget preservation on reverse wide-weight unique-route graphs,
  and memory release after bounded weighted admission failure, early close, and within-pull
  relaxation cancellation.
  `crates/sparkles-core/tests/heap_audit/cursor_memory_audit.rs` audits bounded weighted `shortest` on
  bound, unbound, and reverse wide-weight fallback forms and `kShortest` at
  `Allowance::EXACT`, plus bounded scratch heap for eager high-reifier weight lookup.
