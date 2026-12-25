# F14: Graph algorithms

> **Status:** implemented in part, Phases 1 and 2 and the embeddings of Phase 3.
>
> **Phases:** The graph algorithms, projections, write-back runs and graph embeddings
> are available. Algorithm lenses are available through [U10](U10-canvas-lenses.md).
> A typed JVM handle exposes projection administration, query text, query execution,
> statistics and write-back. The reference harness validates all six Graphalytics
> algorithms, and the query editor completes algorithm names and parameters. Projections
> export as Arrow tables over HTTP, from the CLI and in Rust and Python. C23 writer
> integration remains, and openCypher procedures wait for [F01](F01-cypher.md).
>
> **User docs:** [Graph algorithms API](../API.md#graph-algorithms),
> [usage](../USAGE.md#graph-algorithms) and [features](../search/README.md#search).
>
> This is the design as written before implementation. The [Outcome](#outcome) records
> what shipped and the remaining work.

This design was written from the public documentation of the Neo4j Graph Data Science
library (its algorithm pages, graph projections and execution modes), the public
documentation of Amazon Neptune Analytics' algorithms, the LDBC Graphalytics
specification and Iosup et al., "LDBC Graphalytics: A Benchmark for Large-Scale Graph
Analysis on Parallel and Distributed Platforms" (VLDB 2016), and the papers that define
each algorithm: Page, Brin, Motwani and Winograd, "The PageRank Citation Ranking:
Bringing Order to the Web" (Stanford technical report, 1999); Haveliwala,
"Topic-sensitive PageRank" (WWW 2002); Brandes, "A faster algorithm for betweenness
centrality" (Journal of Mathematical Sociology, 2001); Brandes and Pich, "Centrality
estimation in large networks" (International Journal of Bifurcation and Chaos, 2007);
Tarjan, "Depth-first search and linear graph algorithms" (SIAM Journal on Computing,
1972); Raghavan, Albert and Kumara, "Near linear time algorithm to detect community
structures in large-scale networks" (Physical Review E, 2007); Blondel, Guillaume,
Lambiotte and Lefebvre, "Fast unfolding of communities in large networks" (J. Stat.
Mech., 2008); Traag, Waltman and van Eck, "From Louvain to Leiden: guaranteeing
well-connected communities" (Scientific Reports, 2019); Batagelj and Zaversnik, "An O(m)
algorithm for cores decomposition of networks" (2003); Watts and Strogatz, "Collective
dynamics of 'small-world' networks" (Nature, 1998); Chen et al., "Fast and Accurate
Network Embeddings via Very Sparse Random Projection" (CIKM 2019); and Grover and
Leskovec, "node2vec: Scalable Feature Learning for Networks" (KDD 2016). Only public
documentation of Neo4j GDS was read, not its source. The call syntax follows path search
([F07](F07-path-search.md)), and the design builds on budgets
([C01](C01-observability-and-budgets.md)), the views of [C12](C12-graph-access-control.md)
and [C12b](C12b-triple-access-control.md), vector indexes ([F04](F04-vector-search.md)),
server tasks, the MCP server ([C11](C11-mcp-server.md)) and the embedding API of
[P06](P06-library-admin-api.md). GraphRAG ([C22](C22-graph-rag-community-summaries.md))
uses its Leiden communities.

## 1. Summary, goals, non-goals

Sparkles has no graph-algorithm library. A user who wants the most central people, the
communities of a citation graph or embeddings of nodes exports the data to NetworkX,
igraph or a property-graph database, and imports the results back. F07 added paths, and
its non-goals listed centrality, communities and components.

This spec adds a library of whole-graph algorithms that run inside the engine on a
projection of the dataset. A call is a local `SERVICE` with a block of parameters, as in
F07, so it needs no new grammar and its results join with the rest of the query.

```sparql
PREFIX algo: <urn:x-sparkles:algo#>
PREFIX foaf: <http://xmlns.com/foaf/0.1/>
SELECT ?person ?rank WHERE {
  SERVICE algo:pageRank {
    [] algo:predicate foaf:knows ;
       algo:node ?person ; algo:score ?rank .
  }
}
ORDER BY DESC(?rank) LIMIT 20
```

**Goals**

1. The algorithms of §4: PageRank and personalized PageRank, betweenness (exact and
   sampled), weakly and strongly connected components, label propagation, Louvain and
   Leiden, node similarity by Jaccard and overlap, triangle counts and clustering
   coefficients, k-core, BFS depth and single-source shortest paths, FastRP and node2vec.
2. Projections defined by predicates with directions, by node classes, by weights on RDF
   1.2 reifiers, or by a nested graph pattern, with the same parameters for every
   algorithm.
3. Results as rows that join with the query, or written back as triples to a named graph
   in a commit, with a record of the run.
4. Embeddings written as `spk:vector` literals to a predicate that an F04 vector index
   covers, so that `spk:vectorSearch` finds similar nodes.
5. Budgets for memory, time and threads, cancellation, and parallel execution on a
   bounded pool.
6. Exact answers under access control: a projection never holds an edge the caller
   cannot see.
7. Results that validate against LDBC Graphalytics' reference outputs for its six
   algorithms, and published timings on its graphs.

**Non-goals**

- A graph catalog of mutable in-memory graphs, as GDS's `mutate` mode keeps. A projection
  belongs to one snapshot and is rebuilt from the store.
- Machine-learning pipelines: link prediction, node classification and training of graph
  neural networks. Sparkles does not train models. [ROADMAP](../ROADMAP.md) item 463 plans integration
  with standard ML pipeline, model registry and collaborative-filtering tools under [F28](F28-ml-and-probabilistic-integration/README.md).
- Distributed execution across machines.
- Algorithms on RDF lists or on literals as nodes. Literals are not nodes of a projection,
  except as endpoints of a nested pattern's edges when the pattern binds them.
- Incremental maintenance of algorithm results after each commit. [F13](F13-incremental-views-and-provenance.md)
  could maintain some of them later (§13). Item 463 plans incremental WCC, PageRank and
  label propagation as maintained views in this spec's Roadmap follow-ups, after the
  shared maintenance core of [F23](F23-reasoner-core/README.md).

## 2. User-visible behaviour

### 2.1 Syntax

All terms live in `PREFIX algo: <urn:x-sparkles:algo#>`. Each algorithm is a service IRI
of that namespace, such as `SERVICE algo:pageRank { … }`. The block holds triples whose
subject is one blank node and whose predicates are the parameters. A parameter that the
algorithm does not take is an error, as in F07.

**Projection parameters**, shared by every algorithm:

| Parameter | Value | Default | Meaning |
|---|---|---|---|
| `algo:predicate` | an IRI, or a list `(iri direction)`, repeatable | every predicate between resources except `rdf:type` (§11) | The predicates whose triples are edges, with an optional direction each, as in F07. |
| `algo:direction` | `algo:forward`, `algo:backward`, `algo:undirected` | per algorithm (§4) | How edges are read. `undirected` reads each triple both ways. |
| `algo:nodeClass` | an IRI, repeatable | none | Keep only nodes with one of these `rdf:type`s, and the edges between them. |
| `algo:weight` | an IRI | none | The property of an edge's reifier that holds its weight, as `path:weight` in F07. |
| `algo:defaultWeight` | a number | 1 | The weight of an edge without one. |
| `algo:aggregate` | `algo:none`, `algo:sum`, `algo:max`, `algo:count` | `algo:none` | How parallel edges between two nodes combine: kept apart, or merged into one edge. |
| `algo:start`, `algo:end`, `algo:edgeWeight` | variables | — | With a nested pattern in the block, the pattern's variables for an edge's ends and weight. |
| `algo:projection` | a string | — | A named projection (§2.4) in place of the parameters above. |

**Execution parameters:** `algo:maxIterations`, `algo:tolerance`, `algo:seed`,
`algo:concurrency` (threads, capped by the server), `algo:maxMemory` (bytes, capped by the
query's budget) and `algo:limit` (rows).

**Output parameters**, which bind variables: `algo:node`, and per algorithm `algo:score`,
`algo:component`, `algo:community`, `algo:level`, `algo:otherNode`, `algo:similarity`,
`algo:triangles`, `algo:coefficient`, `algo:core`, `algo:depth`, `algo:distance` and
`algo:embedding`. A call can also bind `algo:summary` to one JSON literal of statistics
(iterations run, convergence, node and edge counts, modularity), which with no other
output variables gives GDS's `stats` mode.

Stats mode emits one row per selected concrete graph, including empty projections and
empty node, pair or community results. Normal SPARQL joins retain their multiplicity,
and selecting no named graphs under `GRAPH ?g` produces no stats row. An explicitly
requested PageRank personalization with no matching node does no ranking work. Its
summary keeps the projection counts and reports zero iterations and convergence,
rather than running unpersonalized PageRank.

### 2.2 Rows and inputs

A call returns one row per node, or per node pair for similarity, or per node and level
for hierarchical communities. Nodes come out as the IRIs or blank nodes of the dataset.
Nodes of the projection that no edge touches are left out, except that `algo:nodeClass`
adds every instance of the class, so isolated members get their own component or score.

Inputs that need nodes, such as the sources of personalized PageRank, of BFS and of
shortest paths, are given by `algo:source`, a constant or a variable that the rest of the
join group binds, as `path:source` is in F07. The call then runs once with all the bound
sources, not once per row, and the planner attaches it after join ordering as it does a
path search.

### 2.3 Graph scope and access

The projection reads the active graph, as a triple pattern in the same place would.
`GRAPH <g>` limits it to `<g>`, and `GRAPH ?g` runs the algorithm once per named graph,
binding `?g`, as path search does since its Phase 1 outcome. The projection is built from
the caller's view: the graphs of its grants ([C12](C12-graph-access-control.md)) and the
masked snapshot of its protections ([C12b](C12b-triple-access-control.md)). A weight on a
reifier the caller cannot read is not read, and the edge gets the default weight.

### 2.4 Named projections

Building a projection reads the index ranges of its predicates once, which for tens of
millions of edges takes seconds. A named projection stores the projection parameters per
dataset, so several calls use one definition, and the server caches the built projection
per (definition, commit, view fingerprint).

```
PUT /$/algo/{ds}/projections/{name}
{ "predicates": [ "foaf:knows" ], "direction": "undirected",
  "nodeClasses": [ "foaf:Person" ], "weight": "ex:strength" }
```

The cache is a bounded LRU charged to the server's cache memory. A call at a new commit
reuses the cached projection when a bounded walk of the delta shows that no quad the
projection reads changed, as [Memory and caches](../USAGE.md#memory-and-caches)
describes, and otherwise builds a new one. An older build is evicted when no call uses it. `GET
/$/algo/{ds}/projections` lists definitions with their cached builds, node and edge
counts and bytes. Defining a projection needs the dataset's `admin` grant, and using one
needs `read`.

### 2.5 Write-back

A SPARQL Update writes results with an ordinary template.

```sparql
PREFIX algo: <urn:x-sparkles:algo#>
DELETE { GRAPH <urn:graph:rank> { ?n ex:rank ?old } }
INSERT { GRAPH <urn:graph:rank> { ?n ex:rank ?r } }
WHERE  { SERVICE algo:pageRank { [] algo:projection "people" ; algo:node ?n ; algo:score ?r . }
         OPTIONAL { GRAPH <urn:graph:rank> { ?n ex:rank ?old } } }
```

That runs in one write transaction, which suits results of up to a few million triples.
For larger results and for runs that should report progress and be cancelled, the run
is a task:

```
POST /$/algo/{ds}/run
{ "algorithm": "leiden", "projection": "citations",
  "params": { "resolution": 1.0, "maxLevels": 3, "seed": 7 },
  "write": { "graph": "urn:graph:communities", "mode": "replace",
             "predicates": { "community": "ex:community", "level": "ex:level" } } }
```

The task computes at the head commit, then replaces the graph's contents with the
results in commits of at most `batchSize` triples (100,000 by default) through the
batched updates of [C23](C23-batched-updates-and-triggers.md), or in one commit when
`"atomic": true`. The graph also receives a run record:

```turtle
<urn:uuid:…> a spk:AlgorithmRun ;
    spk:algorithm "leiden" ;
    spk:parameters "{\"resolution\":1.0,\"maxLevels\":3,\"seed\":7}" ;
    spk:projection "citations" ;
    spk:sourceCommit 412 ;
    prov:startedAtTime "…"^^xsd:dateTime ; prov:endedAtTime "…"^^xsd:dateTime ;
    prov:wasAssociatedWith <urn:x-sparkles:principal:alice> .
```

`mode: "replace"` clears the graph first and `"merge"` replaces only the values of the
written predicates for the nodes in the result. Hierarchical communities are written as
one community resource per community and level, `urn:x-sparkles:algo:{run}:{level}:{id}`,
with `ex:community` from each node to its community at each level and `skos:broader`
between levels, which C22 reads. Writing needs `write` on the target graph.

### 2.6 Embeddings into vector indexes

FastRP and node2vec bind `algo:embedding` to a `spk:vector` literal. A write-back task
with `"write": { "predicates": { "embedding": "ex:fastrp" } }` writes one vector per node.
When an F04 index is configured on `ex:fastrp` with the same dimension, the vectors are
served at once from the index's overlay of the snapshot delta, exactly, and the HNSW
graph covers them after the next rebuild, or after the incremental inserts of ROADMAP
item 10. `spk:vectorSearch` then finds structurally similar nodes, and
`spk:hybridSearch` can rank by them together with text.

### 2.7 CLI, HTTP, bindings, MCP and UI

- **CLI.** `sparkles algo --loc DB run pageRank --predicate foaf:knows --top 20`, with the
  parameters as flags, prints a table or JSON lines. `--write-graph IRI` runs a write-back.
  `sparkles algo projections list|put|delete` manages named projections, and
  `--url` targets a server.
- **HTTP.** Calls in SPARQL go through `/{ds}/sparql` as any query. `POST
  /$/algo/{ds}/run` without `write` streams rows as SPARQL JSON results, with the same
  parameters as JSON, for clients that do not write SPARQL. With `write` it returns a
  task, followed through `/$/tasks/{id}` with progress per phase (projection, iterations,
  write batches) and cancelled with `DELETE`.
- **Rust and bindings.** `Dataset::algorithms()` returns an `Algorithms` handle with
  `run(&AlgoRequest, &Control) -> AlgoRows` and `run_write`, and the projection
  methods. Python exposes `ds.algorithms.page_rank(predicates=[…], …)` and the other
  algorithms as methods that return row iterators of the same solution type that `query`
  returns. Node and the JVM follow P06's mapping.
- **MCP.** The read tool `graph_algorithm` runs one algorithm on predicates or a named
  projection and returns the top rows, at most 100, in the compact table format of C11,
  with the summary. It runs under the MCP budgets and never writes.
- **UI.** The explorer can colour nodes by a community and size them by a score from a
  call, and the query editor completes `algo:` parameters from the algorithm's table.

## 3. Projections

### 3.1 Building

A projection maps the nodes it holds to dense `u32` indexes and stores compressed sparse
rows: an offset array per direction it needs, an array of neighbour indexes, and an
optional `f32` array of weights. Nodes are numbered in the order of their `Id`s, so a
node's index is found by binary search and results are reproducible. Edges come from
index scans as in path search: `PSO` for forward edges of a predicate and `POS` for
backward ones, `SPO` and `OSP` without predicates. A projection over many predicates
reads each predicate's range once and merges them. Triples whose object is a literal
are skipped, as are rows of graphs outside the active graph. Equal triples in several
graphs are one edge.

With `algo:nodeClass`, the class members come from `POS [rdf:type, class]` and edges
with an end outside them are dropped. With weights, each edge's reifiers are looked up
by `rdf:reifies` with its triple term, as F07's weighted search does, and the minimum
visible numeric value of the weight property is used. Only visible resource edges whose
ends pass the class filter are applicable. An applicable non-numeric weight fails the
call, while unrelated weights do not affect it. A
negative weight fails the algorithms that need non-negative weights.

A nested pattern in the block, as in F07's Phase 2, gives edges from any query: its
solutions' `algo:start` and `algo:end` bindings are the edges and `algo:edgeWeight`
their weights. The pattern is evaluated once and its distinct pairs become the
projection.

### 3.2 Memory

A projection of `n` nodes and `m` edges takes about `8n + 4m` bytes per direction, plus
`4m` for weights and the node id table of `8n`. The ten-million-triple benchmark's
`foaf:knows` graph of 2.6 million edges and about a million people takes about 40 MB
undirected. The projection and the main arrays of each algorithm are charged to the
query's memory budget, so a call that would pass it fails before it allocates. The
workspaces of every algorithm are charged too, including the heap of single-source
shortest paths, the search stacks and the per-thread scratch. A workspace that grows
charges its new capacity before it grows, and gives its charge back when it drops.

## 4. Algorithms

Each algorithm's defaults follow Neo4j GDS's documentation where GDS has the algorithm,
so results compare across the two, unless Graphalytics defines it differently. For
Graphalytics' algorithms, a parameter `algo:graphalytics true` selects its exact
definition.

| Service | Default direction | Outputs | Parameters and notes |
|---|---|---|---|
| `algo:pageRank` | forward | `score` | `dampingFactor` 0.85, `maxIterations` 20, `tolerance` 1e-7. Pull-based power iteration in parallel over nodes. The rank of dangling nodes is spread evenly, as Graphalytics defines. With `algo:source`, personalized PageRank teleports to the sources only. Weighted with `algo:weight`. |
| `algo:betweenness` | forward | `score` | Brandes' algorithm runs in parallel over sources and requires finite, strictly positive weights when weighted. A competitive distance addition that cannot retain a strict increase at `f64` precision is refused. `algo:samples k` estimates from `k` sources chosen with `algo:seed`, after Brandes and Pich, and scales the scores. |
| `algo:wcc` | undirected | `component` | Union-find with path compression, parallel over edges. Components are numbered by their smallest node, so numbers are stable for a commit. |
| `algo:scc` | forward | `component` | Iterative Tarjan's algorithm, without recursion. |
| `algo:labelPropagation` | undirected | `community` | `maxIterations` 10. Synchronous updates. A tie goes to the smallest label, which is the CDLP rule of Graphalytics and makes the result deterministic. Weighted with `algo:weight`. |
| `algo:louvain` | undirected | `community`, `level`, `summary` with modularity | `resolution` 1.0, `maxLevels` 10, `tolerance` 1e-4. Local moving in node order, then aggregation, per level. |
| `algo:leiden` | undirected | `community`, `level`, `summary` | As Louvain, with Leiden's refinement phase, whose parts are connected and become the nodes of the next level. Each reported community is also split into its connected pieces after local moving, so every reported community is connected. `randomness` 0.01 and `seed` for the refinement. The randomness is measured in units of edge weight, so multiplying every weight by a factor divides its effect by that factor. `algo:level` binds one row per node and level, from the finest. |
| `algo:nodeSimilarity` | forward | `node`, `otherNode`, `similarity` | `metric` `jaccard` or `overlap`, `topK` 10 per node, `similarityCutoff` 1e-42, `degreeCutoff` 1. Candidate pairs share a neighbour; pairs are generated per shared neighbour, bounded by `algo:maxPairs`. |
| `algo:triangleCount` | undirected | `triangles` | Forward algorithm over nodes ordered by degree. |
| `algo:clustering` | undirected, or forward with `graphalytics` | `coefficient`, and `triangles` outside Graphalytics mode | Local clustering coefficient. Graphalytics' LCC counts directed edges among neighbours and returns only the coefficient. Explicit projection and predicate directions take precedence. |
| `algo:kCore` | undirected | `core` | Batagelj and Zaversnik's bucket algorithm, linear in edges. |
| `algo:bfs` | forward | `depth` | From `algo:source`. Levels expanded in parallel. Unreached nodes are left out, or bound with depth `"inf"` under `graphalytics`. |
| `algo:sssp` | forward | `distance` | From one `algo:source`, Dijkstra's algorithm with weights, BFS without. |
| `algo:fastRP` | undirected | `embedding` | `dimension` 128, at most 16384 as in a vector index, `iterationWeights` (0.0, 1.0, 1.0), `nodeSelfInfluence` 0, `normalizationStrength` 0, `seed`. Very sparse random projection, then powers of the normalized adjacency, as Chen et al. define. The two weights mean what they do in Neo4j GDS. The list holds one weight for each propagation, so the default propagates three times and weights the second and third rounds. `nodeSelfInfluence` weights the random vectors as a 0th round. An empty list or one with only zero weights needs a non-zero `nodeSelfInfluence`. The default once propagated twice and now propagates three times. |
| `algo:node2vec` | forward | `embedding` | `dimension` 128, at most 16384, `walkLength` 80, `walksPerNode` 10, `windowSize` 10, `returnFactor` (p) 1, `inOutFactor` (q) 1, `negativeSamples` 5, `epochs` 1, `learningRate` 0.025, `seed`. Biased second-order walks, then skip-gram with negative sampling. |

**Determinism.** Every algorithm is deterministic for a commit, a projection, its
parameters and a seed when it runs on one thread. Parallel PageRank, components, BFS,
label propagation, triangles and k-core give the same result on any number of threads,
because their updates are synchronous or order-independent. Louvain's and Leiden's
local moving, betweenness sampling and node2vec's training are sequential in their
dependent steps by default; `algo:concurrency` above 1 parallelizes them and may change
the result, which the documentation says.

**Convergence.** An iterative algorithm that reaches `maxIterations` before `tolerance`
returns its result and sets `converged: false` in the summary. It is not an error.

## 5. Budgets and parallelism

Algorithm calls share a process-wide budget of `--algo-threads` threads, by default
half the cores. A call reserves `algo:concurrency` slots, at most
`--algo-max-threads-per-call` (4 by default), and waits when those slots are busy.
The wait counts against its timeout and checks cancellation. Admission checks both
controls before accepting free slots, including after each wake. A one-thread call
runs on its caller without a Rayon pool and keeps one slot until the call ends.
A multithreaded call owns a Rayon pool under its reservation, separate from the
reasoner's pool. If pool construction fails, it runs sequentially while retaining
that reservation. Returning an error or unwinding releases the reservation.

Native callers can explicitly use `Par::single` or `Par::with_threads` outside this
admission policy. Production `SERVICE algo:` calls use `Par::acquire`. Admission has no
queue order. A call that asks for four slots waits until four are free at once, and
one-thread calls that arrive meanwhile can keep taking single free slots, so the wide
call can wait until its timeout. A write-back run has no deadline unless the request or
`--update-timeout` gives one, so it waits for its slots until they are free or the task
is cancelled. On a server with a query memory pool, a write-back task holds its initial
grant of the pool while it waits, because it takes the grant when it starts and asks for
its slots only when it computes. The held memory is bounded, since a dataset has at most
one write-back task at a time, so the grants held by waiting tasks add up to one initial
grant for each dataset. The wait has no deadline, so those grants stay held for as long
as the slots stay taken, and queries can answer `503` meanwhile with no work running. A
read run has its grant before it asks for slots, and the calls that hold slots are
computing, so the wait cannot form a cycle with the pool.

Each call checks the query's timeout and cancel flag between iterations, and every
long loop over nodes, rows, heap entries or intersection steps inside one counts its
work and checks once the count reaches 64K units. A unit is a node, an edge of a row, a
heap entry or one step of an intersection. Consecutive rows that hold at most 64K units
together are counted at once before the first of them, so the loops over them carry no
count per row and at most 128K units pass between two checks. Rows that hold more are
counted one at a time before each is read, so a node of high degree is checked before
the next row starts, and a loop over one row's edges is not interrupted. Triangle
counting bounds the merges of a node by its higher neighbours times the sum of their
number and the longest list of higher neighbours. It counts that bound before the
merges when it is at most 64K units, and otherwise counts each merge before it starts.
Strongly connected components count a node's row when the search enters it, up to its
first 64K edges, and count each further piece of 64K edges of a longer row before the
scan reads it. The search therefore checks at least once in every 128K units of work,
even inside the row of a hub whose neighbours have all been seen.
The sorts that sit between two checks run as one step that cannot be interrupted. They
are the sort of all node indexes by degree in triangle counting, which takes time
proportional to `n log n` for `n` nodes, the sort of one row in triangle counting,
clustering and the merging of weighted rows, which is bounded by that row's stored edges,
the sort of the neighbouring communities of one community in Louvain and Leiden, and the
sort of the labels around one node in label propagation. The last two are bounded by the
degree of the community or node. Building a projection also sorts all of its edge keys,
bounded by the number of stored edges. A cancel or deadline that arrives inside a sort
takes effect when the sort ends, so the wait grows with the size of the sort and has not
been measured. Node2vec also checks at entry, before returning
and at most every 64K operations across its own initialization, shuffle, walk, neighbor
and training loops. Binary searches count as one operation and take at most the machine
word's bit width in comparisons. PageRank counts the rows of each block in its four
iteration passes and checks around the passes and their reductions. These are work
bounds, not a wall-clock preemption guarantee.
Node2vec reserves its embedding arrays and temporary buffers before allocation, using
checked capacity arithmetic and fallible allocation. Sampling scratch reserves the
maximum outgoing degree, and walk scratch reserves `walkLength`, even if one walk uses
less. Temporary reservations end after
their buffers are dropped, and the returned embedding remains charged to the call.
This accounts for Vec capacities on the pinned Rust Global allocator, excluding
allocator bookkeeping. Incoming graph storage is reserved separately for each directed-graph caller, even
when another call has already built it. Only its initializer reserves construction
cursor offsets. Waiting and construction check cancellation and deadlines, and a failed
initialization publishes no partial rows. Symmetric graphs reuse outgoing rows.
PageRank reserves five f64 arrays, a temporary personalized-source copy and one reusable
fixed-block reduction buffer before allocation. Temporary owners release reservations
after dropping their buffers. Returned scores remain charged to the call. Allocator and
Rayon bookkeeping and small summary metadata are outside these vector bounds.
Memory is charged as §3.2 says. Rows count against the query's row
budget. Betweenness without sampling on more than `--algo-exact-betweenness-max`
nodes (100,000) is refused with a message that suggests `algo:samples`. Node similarity
stops with an error when its candidate pairs pass `algo:maxPairs` (10 million).

A write-back task runs with the dataset's task limits, reports progress per phase, and
stops at a cancel between batches. Batches already committed stay, the run record says
which batches were written, and a second run with `mode: "replace"` produces a complete
graph.

## 6. Architecture

- `crates/sparkles-core/src/algo/` holds the library: `projection.rs` (building, the
  compressed rows and the cache key), `pagerank.rs`, `betweenness.rs`, `components.rs`,
  `labelprop.rs`, `community.rs` (Louvain and Leiden), `similarity.rs`, `triangles.rs`,
  `kcore.rs`, `traverse.rs` (BFS and SSSP), `fastrp.rs`, `node2vec.rs`, and `pool.rs`.
  The algorithms work on `u32` indexes and know nothing of SPARQL.
- `crates/sparkles-core/src/sparql/algosvc.rs` holds the `AlgoCall` leaf. The planner
  recognizes `SERVICE <urn:x-sparkles:algo#…>` before remote SERVICE planning, as it does
  `path:search` in `pathsearch.rs` and `hist:changes` in `history_svc.rs`. A leaf with
  bound sources is attached after join ordering. EXPLAIN shows the algorithm, the
  projection, the parameters and, after execution, the projection's size and build time,
  the iterations and the time per phase. The result cache keys the leaf on its whole
  configuration and the snapshot, as it does path searches.
- Named projections are stored in `<root>/algo.json`. The projection cache lives beside
  the result cache in `sparql::cache` and shares the server's cache memory limit.
- `crates/sparkles/src/handles/algorithms.rs` in the embedding API, and the server's
  `http/algo.rs`, `mcp/algo.rs` and `algo_cmd.rs` on it. The route table, `auth/routes.rs`
  and the OpenAPI description gain `/$/algo/{ds}/…`.
- Write-back builds its triples from the result rows and commits through C23's batched
  writer, so it shares that writer's progress, cancellation and audit.
- No new dependency. node2vec's training is a small skip-gram loop over `f32` arrays, and
  random numbers come from the `rand` crate the engine already uses with a seeded
  generator.

## 7. Phases

**Phase 1.** Projections from predicates, directions, node classes and weights, the
projection cache, `algo:pageRank` with personalization, `algo:wcc`, `algo:scc`,
`algo:labelPropagation`, `algo:triangleCount`, `algo:clustering`, `algo:kCore`,
`algo:bfs`, `algo:sssp`, `algo:summary`, the thread pool and budgets, write-back through
SPARQL Update, and the Graphalytics harness of §9.

**Phase 2.** `algo:betweenness`, `algo:louvain`, `algo:leiden` with levels,
`algo:nodeSimilarity`, nested patterns, named projections, `POST /$/algo/{ds}/run` with
write-back tasks and run records, `sparkles algo`, the library handle, the bindings, the
MCP tool and the UI.

**Phase 3.** `algo:fastRP` and `algo:node2vec`, written to vector indexes, and openCypher
procedures: F01 compiles `CALL algo.pageRank({…}) YIELD node, score` to the same leaf,
with the projection parameters as a map.

## 8. Acceptance examples

The graph for A1 to A8 has `ex:p` edges `a→b`, `b→c`, `c→a`, `c→d`, `d→e`, `e→d`, `f→g`,
and a node `h` with `rdf:type ex:N` and no edges.

- **A1.** `algo:wcc` returns three components: `{a b c d e}`, `{f g}`, and, with
  `algo:nodeClass ex:N` added for `h`, a third component `{h}`.
- **A2.** `algo:scc` returns `{a b c}`, `{d e}`, `{f}` and `{g}`.
- **A3.** `algo:pageRank` with 100 iterations gives scores that sum to 1 within 1e-6, and
  `d` and `e` rank above `a`, `b` and `c`.
- **A4.** Personalized PageRank from `f` gives `g` a positive score and every node of the
  first component a score of 0.
- **A5.** `algo:triangleCount` returns 1 for `a`, `b` and `c` and 0 for the others.
- **A6.** `algo:kCore` returns core 2 for `a`, `b`, `c` and core 1 for the others.
- **A7.** `algo:bfs` from `a` returns depths `a 0`, `b 1`, `c 2`, `d 3`, `e 4`.
- **A8.** A caller whose protection hides `c→d` gets two components among `{a b c}` and
  `{d e}` from `algo:wcc`, as on a dataset without the triple.
- **A9.** On Zachary's karate club graph, `algo:leiden` with seed 1 returns communities
  whose modularity is at least 0.41, every community is connected, and the result is the
  same on a second run.
- **A10.** `algo:nodeSimilarity` with Jaccard on `ex:likes` edges `u1→x`, `u1→y`, `u2→x`,
  `u2→y`, `u3→x` returns `(u1, u2, 1.0)` and `(u1, u3, 0.5)`.
- **A11.** A write-back task of PageRank into `urn:graph:rank` with `batchSize` 2 on A1's
  graph commits in batches, the graph then holds one `ex:rank` per node and a run
  record with the source commit, and a second run with `mode: "replace"` leaves no stale
  value.
- **A12.** `algo:fastRP` with dimension 16 written to `ex:emb`, with an F04 index on
  `ex:emb`, makes `spk:vectorSearch` from `a`'s vector return `b` and `c` before `f`.
- **A13.** `algo:betweenness` without `algo:samples` on a projection over the node limit
  fails with an error that names `algo:samples`.
- **A14.** A call with `algo:maxMemory` below the projection's size fails before
  building it, with a budget error.

## 9. Testing and measurement

**Correctness.** Each algorithm has unit tests on small graphs with known answers, and
differential tests on random graphs against a straightforward reference implementation
in the test: components by repeated search, PageRank by dense matrix iteration,
betweenness by counting shortest paths, triangles by triple loops, k-core by repeated
peeling and similarity by set operations. Leiden is checked for connectedness of every
community and for modularity no lower than Louvain's on the same graph. Embedding
tests check dimensions, determinism with a seed, and that nodes of a planted
two-community graph are closer to their own community's nodes.

**LDBC Graphalytics.** [X06](X06-benchmark-coverage.md) runs the Graphalytics workload: BFS, PageRank, WCC, CDLP,
LCC and SSSP, with `algo:graphalytics true`, on the benchmark's validation graphs and on
its S and M class graphs, converted to RDF with one `ex:edge` predicate and weights on
reifiers for SSSP. A run must pass the benchmark's output validation for every algorithm
and graph. The report gives load time, projection time and processing time per
algorithm and graph, and is published with the numbers of the reference platforms that
the benchmark's public results list for the same hardware class, so the comparison is
explicit about where it is not like for like.

**Other measurements.** The projection build rate in edges per second, the memory per
edge, and the scaling of PageRank, WCC and Leiden with 1, 2, 4 and 8 threads on the
LDBC SNB SF10 `knows` graph and the ten-million-triple benchmark graph.

## 10. Rejected alternatives

- **A graph catalog with mutable projections**, as GDS keeps. Snapshots already give a
  consistent graph, and a projection that outlives its commit would answer with data the
  caller may no longer be allowed to see. The cache gives the reuse without the state.
- **One `SERVICE algo:run` with `algo:algorithm`**, as F07 does for path modes. The
  algorithms take different parameters and outputs, and an IRI per algorithm makes
  completion and errors specific. Path modes share one parameter set.
- **Property functions** in the style of `spk:vectorSearch`. They take positional
  lists, which do not suit a dozen named parameters.
- **Calling an external library** such as igraph or NetworKit through FFI. Both would
  bring a C or C++ build, a copy of the graph in their format, and no access to the
  query's budgets and cancellation. igraph is GPL-licensed.
- **Writing results only through SPARQL Update.** One transaction for tens of millions
  of rows holds the writer and has no progress. The task path batches.
- **Recursive SPARQL for the algorithms.** PageRank or components as repeated updates
  are orders of magnitude slower and write every intermediate state to history.

## 11. Open questions (defaults chosen)

1. **Default `algo:predicate`.** Every predicate between resources, as in F07, which
   includes `rdf:type` edges to classes. Classes then become hubs. The default chosen
   leaves `rdf:type` out unless named, which differs from F07, and the documentation says
   so.
2. **Literal nodes.** Kept out. A user who wants values as nodes uses a nested pattern.
3. **Undirected weights from two directions.** When `a→b` and `b→a` both exist and are
   read undirected with `aggregate none`, they are two parallel edges, as GDS does.
4. **Projection cache across commits.** A projection could be patched with a commit's
   changes instead of rebuilt. That is F13's work, and the default chosen is a rebuild.

## 12. Dependencies

Phase 2's write-back tasks need C23's batched writer. C22 needs Phase 2's Leiden.
F01's procedures need F01 Phase 1. Graphalytics needs X06's harness.

## 13. Later work

F13 could maintain WCC, label propagation and PageRank incrementally after each commit,
as differential dataflow does for iterative computations, so that a view of components
stays current. It is left out of this spec, and [ROADMAP](../ROADMAP.md) item 463 plans
it in this spec's Roadmap follow-ups, after the shared maintenance core of
[F23](F23-reasoner-core/README.md).

## 14. Sources

- Neo4j Graph Data Science library documentation: graph projections, execution modes
  (`stream`, `stats`, `mutate`, `write`) and the pages for each algorithm named in §4,
  for parameters and defaults. Public documentation only.
- Amazon Neptune Analytics documentation of its graph algorithms.
- LDBC Graphalytics specification, and A. Iosup et al., "LDBC Graphalytics: A Benchmark
  for Large-Scale Graph Analysis on Parallel and Distributed Platforms", VLDB 2016.
- L. Page, S. Brin, R. Motwani and T. Winograd, "The PageRank Citation Ranking: Bringing
  Order to the Web", Stanford InfoLab technical report, 1999.
- T. H. Haveliwala, "Topic-sensitive PageRank", WWW 2002.
- U. Brandes, "A faster algorithm for betweenness centrality", Journal of Mathematical
  Sociology 25(2), 2001. U. Brandes and C. Pich, "Centrality estimation in large
  networks", International Journal of Bifurcation and Chaos 17(7), 2007.
- R. Tarjan, "Depth-first search and linear graph algorithms", SIAM Journal on Computing
  1(2), 1972.
- U. N. Raghavan, R. Albert and S. Kumara, "Near linear time algorithm to detect
  community structures in large-scale networks", Physical Review E 76, 2007.
- V. D. Blondel, J.-L. Guillaume, R. Lambiotte and E. Lefebvre, "Fast unfolding of
  communities in large networks", J. Stat. Mech., 2008.
- V. A. Traag, L. Waltman and N. J. van Eck, "From Louvain to Leiden: guaranteeing
  well-connected communities", Scientific Reports 9, 2019.
- V. Batagelj and M. Zaversnik, "An O(m) algorithm for cores decomposition of networks",
  2003.
- D. J. Watts and S. H. Strogatz, "Collective dynamics of 'small-world' networks",
  Nature 393, 1998.
- H. Chen et al., "Fast and Accurate Network Embeddings via Very Sparse Random
  Projection", CIKM 2019.
- A. Grover and J. Leskovec, "node2vec: Scalable Feature Learning for Networks", KDD 2016.
- W. W. Zachary, "An information flow model for conflict and fission in small groups",
  Journal of Anthropological Research 33(4), 1977, for the karate club graph of A9.
- The Sparkles code: `sparql/pathsearch.rs`, `sparql/history_svc.rs`, `sparql/cache.rs`,
  `sparql/plan.rs`, `access.rs`, `task.rs`, `vector/config.rs`, and the specs C01, C11,
  C12, C12b, F04, F07 and P06.

## Provenance

This record preserves design sources, licensing and adoption decisions at the
stages recorded below. Delivery statements in the record are historical. Current
capabilities and remaining work are described by the spec status and Outcome.

- **Spec:** [`F14-graph-algorithms.md`](F14-graph-algorithms.md), written on 2026-10-12
  independently from:
  - the public documentation of the Neo4j Graph Data Science library (projections,
    execution modes and algorithm pages) and of Amazon Neptune Analytics' algorithms.
    No GDS source was read;
  - the LDBC Graphalytics specification and Iosup et al. (VLDB 2016);
  - the papers defining each algorithm: Page et al. (1999), Haveliwala (WWW 2002),
    Brandes (2001), Brandes and Pich (2007), Tarjan (1972), Raghavan, Albert and Kumara
    (2007), Blondel et al. (2008), Traag, Waltman and van Eck (2019), Batagelj and
    Zaversnik (2003), Watts and Strogatz (1998), Chen et al. FastRP (CIKM 2019), Grover
    and Leskovec node2vec (KDD 2016), and Zachary (1977) for a test graph;
  - the Sparkles code and specs C01, C11, C12, C12b, F04, F07 and P06.
- **Projection export:** written from the public Apache Arrow columnar format and IPC
  specification and the FlatBuffers encoding it uses. No Arrow implementation was read, and
  pyarrow only read the output back.
- **Implementation:** not built. The spec plans no new dependency; `rand` and `rayon`
  are already used.
- **Rejected** (spec §10):
  - a graph catalog with mutable projections;
  - one `SERVICE algo:run` with an algorithm parameter;
  - property functions with positional arguments;
  - igraph (GPL) or NetworKit through FFI;
  - writing results only through SPARQL Update;
  - the algorithms as recursive SPARQL updates.

## Outcome

The Graphalytics reference harness covers all six algorithms at two levels. The Rust
test of `sparkles-graph` calls the kernels, and the
[reference adapter](../../testsuite/graphalytics/README.md) runs the same pinned example
graphs through `SERVICE algo:` in a Sparkles binary. The adapter converts each graph to
RDF with one edge predicate and weights on RDF 1.2 reifiers, and it compares every vertex
under the benchmark's rules. BFS and CDLP match exactly, WCC matches as a partition, and
PageRank, LCC and SSSP match within a relative error of 0.0001. All twelve comparisons
pass on the directed and undirected examples. `algo:labelPropagation` returns a community
as the position of its label's node in term id order, so the adapter pads vertex
identifiers to a fixed width, which makes the smallest-label tie rule numeric. The harness
is not the official Graphalytics driver, and it measures no time. The S and M class runs of
§9 and the published comparison belong to the
[benchmark coverage workstream](X06-benchmark-coverage.md#benchmark-gates-and-competitive-coverage-workstream),
which keeps X06 acceptance item A13 open.

The query editor completes the `algo:` namespace by position. After `SERVICE` it offers
the fifteen algorithms. Inside a call it offers the outputs and parameters that the
algorithm takes, with their types and defaults. It reads the whole call around the cursor
and leaves out a parameter that is already given, unless the parameter repeats, and those
that the engine refuses beside it. A stored projection excludes the explicit projection
parameters, stored edges exclude the variables of a nested pattern, and Graphalytics
clustering excludes `algo:triangles`. After `algo:direction`,
`algo:aggregate` and `algo:metric`, and in the list form of `algo:predicate`, it offers
the accepted values. A prefix that the query declares takes precedence over the known
prefixes. A unit test compares the editor's table with the names, outputs and parameters
in `algosvc.rs`, so a change to one side alone fails.

The library's `Algorithms::stats_of` accepts the captured snapshot and resolved
options. JVM, Python and Node.js transactions use this shared implementation.
Python and Node.js also accept a historical selector on the dataset handle.
Tests distinguish the retained snapshot, live head and private edits and check
the view after rollback.

Algorithm SERVICE allocations now enter the same query ledger as ordinary query work.
The ledger admits each projection, workspace and result-buffer increment through the
query's current memory owner before allocation. Eager results retain their admitted
high-water contribution, and cursor results retain live ownership through fallback,
sorting, batching and early close. Cached projections and result tables retain plain
data. Each warm caller admits its own copied or shared storage without keeping the
initializer's query grant alive.

A query that calls no graph algorithm does not create the ledger. An eager context
first charges and checks a fast account of a few atomic counters, which applies the
ledger's rules for a single owner to the live estimate, the query's limit and the
admitted high-water contribution to its grant. The first algorithm call, output lease,
cursor transition or change of the public grant creates the ledger, and the ledger
takes the account over as its first owner with its live bytes, contribution and peak.
Charges made before that point grow and release there. Algorithm admission runs only
on the `/$/algo/{ds}/run` route, and the global restore guard skips that route because
it has its own guard inside admission. On forge with 1.05M triples, these changes cut
the instructions per HTTP request by 6 to 9 thousand on the small benchmark queries, and
the median execution time of distinct-obj from 3.75 to 3.19 µs, compared with the build
before the lazy ledger. Against origin/main at 20f01c82, the release before F14, the
execution time of the three smallest queries stays 0.5 to 0.7 µs higher, and the wall
time of the four small queries that the screen flagged is 0.7 to 3.3% higher. The numbers are
in [BENCHMARKS](../benchmarks/engine/RESULTS.md#the-fixed-cost-of-a-plain-query). The fast account adds
a mutex, four atomic counters and a lazily set grant to each query context, and saves the
ledger that a plain query no longer allocates. A plain query's contribution to its grant
is unchanged.

A call's `algo:maxMemory` covers all selected graphs together, including retained
outputs and old and replacement append buffers while both are live. Accumulation
within one call reuses column capacity and grows it geometrically. The complete
incoming part stays admitted during each replacement, and retained spare capacity
continues to count after the old backing is dropped. This avoids repeated prefix
copies at the cost of unused admitted capacity. Native scratch ends with its graph
frame. The final SERVICE output keeps its query reservation when
the completed call closes its native budget. `peakBytes` keeps its existing boundary
before the final input join, whose inherited kernel and estimates remain unchanged.
Summary and embedding serialization use admitted growing buffers. Local term insertion
retains the existing key-byte estimate rather than claiming an allocator or RSS bound.
These ownership repairs do not establish a performance result or complete the remaining
acceptance gates.

Node similarity now reuses at most one logical workspace per admitted thread. Fixed
counters, touched IDs and a bounded topK heap remain charged while live, and duplicate
outgoing rows use a temporary owned CSR with the existing controlled transpose.
Candidate limits count distinct ordered nonself pairs before degree, score and topK
filters. Worker outputs retain their spare capacities through checked growth, and the
final ordered merge admits both old outputs and its exact replacement before copying.
Cancellation and deadlines are polled inside duplicate scans, neighbour intersections,
selection and output migration. Temporary owners release on failure or unwind, while
returned pair storage remains charged to the call.

More admitted workspaces reserve more scratch, including in sequential pool fallback.
Heap selection and scheduling change access costs without establishing a speed result.
The bounds describe requested Vec capacities, excluding allocator and Rayon bookkeeping.
Broader algorithm and acceptance work remains pending.

PageRank iteration cancellation polls in its dangling-rank, contribution,
incoming-rank and delta passes, with checks around their reductions. Each pass counts
its rows and their edges and checks after 64K units, as the other algorithms do.
Targeted cancellation and real-deadline tests at one, two and four threads return
typed errors without partial output and restore the workspace budget. The complete
weighted personalized reference retains the earlier score bits at all three thread
counts. The fixed blocks, neighbor order and floating-point expressions are unchanged.

PageRank now rejects negative and nonfinite stored weights before iteration, including
native graph inputs, and refuses nonfinite totals or rank arithmetic. Zero weights
remain valid, and a zero outgoing sum follows the dangling-node rule. Applicable
reifier candidates and the first accepted nested-pattern weight must remain finite in
f32 storage. Checks precede minimum selection and aggregation. Defaults are converted
only when they supply an accepted edge. Sum aggregation retains its existing stored-overflow check. Targeted regressions cover
these refusals, cancellation and reservation release, and preserve the positive
reference bits at one, two and four threads. Other algorithm weight domains and the
remaining review and acceptance gates are unchanged.

Projection collection now streams snapshot rows and resolves only applicable visible
edge weights through indexed reifier lookups. Class members, predicate directions and
nested-pattern distinct pairs hold admitted capacity owners. Key reconstruction,
raw edges, padded sort keys, aggregation and outgoing CSR storage remain charged while
they overlap. Native consumed inputs enter the same builder by actual capacity, and
SERVICE transfers its existing owners under one Control. Node deduplication retains
its allocation and charge, and a successful build retains exactly its base capacities.
The incoming-CSR reservation remains independent.

The allocation bounds use the pinned Rust Global Vec and hashbrown 0.16.1 requested
layouts. They exclude allocator metadata, size classes, process RSS and Rayon scheduler
storage. Edge-driven weight reads replace the earlier global pass with per-edge index
and vocabulary lookups. This changes locality and lookup cost without establishing a
speed improvement. Other algorithm workspace gaps and acceptance measurements remain
separate.

Node2vec now checks bounded work inside its own loops and admits every owned buffer's
fixed capacity before allocation. Controlled cancellation and low-memory tests cover
inner walks and training, and retained seeded fixtures preserve the earlier f32 bits.
Overflow and allocation failures release temporary reservations. This repair does not
establish a performance result. Incoming-CSR and PageRank vector-workspace accounting
have separate targeted repairs. Other auxiliary-workspace gaps remain.

**Delivered** on 2026-10-13, as Phases 1 and 2 and the embeddings of Phase 3, with the
gaps listed under "Not built".

The counter confinement, unit-weight sum, Graphalytics clustering, empty-result
statistics, transaction projection-cache and operation-control repairs have targeted
regression coverage. The review follow-ups of roadmap item 8 are resolved as the items
below describe.

* **Library.** `crates/sparkles-core/src/algo/` holds the algorithms on compressed
  sparse rows. `graph.rs` builds the projection, and the modules `pagerank`,
  `components` (weakly connected components by an atomic union-find and strongly
  connected components by an iterative Tarjan), `labelprop`, `kcore`, `triangles`,
  `traverse` (breadth-first search and single-source shortest paths), `betweenness`
  (Brandes, sampled when asked), `community` (Louvain, and Leiden with refinement and a
  connectivity split at each level), `similarity`, `fastrp` and `node2vec` hold one
  algorithm each. `pool.rs` holds the control handle (cancel, deadline, memory budget)
  and the thread pools. Every algorithm takes a seed where it needs one, so a run is
  repeatable, and tests check that PageRank and FastRP give the same result at any thread
  count. Production admission includes one-thread calls, which keep one process slot
  while running on the caller without creating a Rayon pool. Cancellation and deadline
  checks apply before free-slot acceptance and after waking. A reservation guard exists
  before pool construction, so unwinding releases slots and sequential construction
  fallback retains its slots until the call ends. Pool regression fixtures isolate
  configuration in subprocesses and prove waiting, control errors and release using
  boundary handshakes.
* **SPARQL.** `sparql/algosvc.rs` plans `SERVICE algo:<name>` as an `AlgoCall` leaf, as
  `path:search` is planned, so the outbound policy and `--no-service` never apply to it.
  A variable `algo:source` makes the leaf read the rest of its join group, and `GRAPH
  ?g` runs the call once for each named graph. The call of each graph keeps only that
  graph's rows of a variable source and of a nested pattern, and refuses a nested
  pattern that does not bind the graph variable. It reads the graph's own quads by GSPO
  when they are fewer than the quads of its predicates in all graphs, counted exactly,
  so the calls of `GRAPH ?g` together read each graph once instead of every graph's
  edges once per graph. The projection is read from the
  permutations of the query's snapshot, so the caller's graph view and masked triples
  decide which edges exist. EXPLAIN shows the counters `nodes`, `edges`, `projectionMs`,
  `runMs`, `peakBytes` and `cachedProjections`.
* **Projection cache.** `algo/cache.rs` keeps built projections under a byte budget
  (`--algo-cache-mb`), keyed by the query's view and the projection's definition, and
  evicts the least recently used. A committed write changes the key. The next call
  reuses the projection of the earlier commit unchanged when a bounded walk of the
  delta shows that none of the quads it reads changed, and rebuilds it otherwise.
  Transaction views explicitly disable lookup and insertion, including through masked
  and derived snapshots, so pending changes neither reuse committed projections nor
  enter their cache. Committed views retain projection reuse when the query result
  cache is disabled. Patching a projection with a commit that changes its edges stays
  the work of F13, as question 4 of §11 decided.
  Sum aggregation retains multiplicity weights even without an explicit weight
  predicate. Each resulting edge uses one additional `f32`, including its reverse
  entry when built. Build reservations and cache accounting include those weights,
  and a sum that is not finite in the stored `f32` representation is refused.
  Cache admission reserves immutable base storage and one future incoming CSR, whether
  incoming rows exist already or not. Each caller charges base storage separately from
  its incoming handle, avoiding a changing resident-byte snapshot during initialization.
  Native callers migrate from `g.inn()` to `let incoming = g.inn(ctl)?` and borrow
  `&*incoming` until all workers using it join. The handle owns the caller's reservation;
  the Graph owns the retained rows. Native prebuilt base graphs remain caller-owned.
  Similarity uses the same controlled transpose construction for deduplicated rows.
* **Weighted betweenness.** Native and SERVICE calls refuse any stored `f32` weight
  that is nonfinite or not strictly positive, including signed zero and SERVICE
  conversion overflow or underflow to zero. Validation scans borrowed weights before
  allocating source or Brandes working arrays, acquiring incoming edges or returning
  scores. Long valid scans retain cooperative cancellation and deadline checks.
  Unweighted betweenness, zero-weight SSSP and nonnegative PageRank retain their
  existing behavior. Nonnegative betweenness remains the follow-up below.
  Weighted searches also refuse a competitive candidate distance that does not
  increase the source distance at `f64` precision, or a nonfinite computed distance.
  This dynamic check can follow workspace allocation and other source searches.
  It returns `Invalid` for the whole invocation before score rows, success statistics
  or write-back commits are published. Noncompetitive absorbed edges remain accepted.
  Sampling checks only its selected source searches. Accepted distance and path-count
  arithmetic remains approximate, as the numerical follow-up below describes.
* **Named projections.** `algo/catalog.rs` keeps `<db>/algo.json` as
  `{"format": 2, "projections": {name: {revision, updated, author?, definition}},
  "deleted": {name: revision}}`, written the way `queries.json` is, with a revision for
  `If-Match`. The `deleted` member keeps the last revision of each deleted projection,
  so a projection created again under the same name continues its revisions and a client
  that holds a revision of the old one cannot mistake the new one for it. Format 2 is in
  the shared settings registry. A format 1 file reads as a catalog with no deleted
  projections, and a missing marker reads as 1 without a rewrite. A future
  version gives `Unsupported` at dataset admission before metadata writers, including
  for active and retained branches, and migration planning makes the same read-only
  check. Malformed JSON, duplicate known struct fields or invalid current definitions
  leave the catalog empty and read-only, so it is never overwritten. Backups, clones and branch copies preserve the file.
  `algo:projection "name"` is resolved
  when the query is planned, also inside SPARQL Update, so a query at an older commit
  uses today's definitions.
* **Runs and write-back.** `sparql/algorun.rs` turns a JSON request into the query it
  stands for and runs the batched write-back. The first commit of a run clears the graph
  in replace mode and writes the run record. Every commit holds whole nodes, updates the
  record's `spk:batchesWritten` and `spk:triplesWritten`, and carries the message
  `algo run <uuid> batch i/n`. The run keeps the result as term identifiers, orders its
  rows by node, and decodes the terms of one batch at a time, so the decoded terms of
  the whole result are never in memory together. The identifiers of the result stay in
  memory until the run ends. Counter replacement is confined to the requested
  destination graph. Values for the same run in other graphs are preserved, so
  replacing the counters needs write grants only for the destination graph.
  The last commit adds `prov:endedAtTime` and
  `spk:status`. Task and query cancellation sources share checks in computation, result
  preparation and writer admission. A relative timeout starts at operation entry and is
  intersected with the absolute and task deadlines once, without phase renewal.
  Built-in SHACL and ShEx guards carry those controls through validation and SPARQL
  evaluation. History SERVICE lookups carry composed cancellation and the same absolute
  deadline into the native change-log scan checks. Native history queries accept that
  composition alongside their existing single flag. These checks do not preempt
  history indexing, reads or flushing. Custom guards remain responsible for checking
  the full `WriteOptions`.
  A partial cancelled or failed run attempts one optional status commit with no writer
  wait and a separate 100 ms cooperative cleanup budget. The budget cannot interrupt a
  durability call, and recording failure never replaces the original error. A control
  error observed after the final batch preserves its durable complete record. A cancel
  can still race the final check. In merge mode the old values of the written predicates are deleted inside the
  batch's own commit. Louvain and Leiden communities are written as resources
  `urn:x-sparkles:algo:{run}:{level}:{id}` with a level and a `skos:broader` link.
  The writer of C23 does not exist yet, so the loop is built on the store's
  `try_write_with`, and a later C23 writer can take its place.
* **Surfaces.** `sparkles::Dataset::algorithms()` holds `run`, `stats`, `run_write` and
  the projections. `POST /$/algo/{ds}/run` runs a request, as rows or as a cancellable
  task of kind `algo-run`. A caller that has neither Read through Query nor Write
  through Update is refused before the body is read. Body-aware admission then parses
  once under the existing admin-body and decompressed-size caps, and checks Read through
  Query for rows or summaries and Write through Update for write-back before dataset
  lookup or restore disclosure. A read run waits for its initial grant of the query
  memory pool as a query does, and a write-back task takes its grant when it starts.
  A query that calls an algorithm never runs in place on the receiving thread. Only a
  server administrator sees the size of the projection cache, which all datasets
  share. Query rate and concurrency limits cover computation and the body,
  including blocking and streaming work after disconnect. Query and Update HTTP
  permits also cover admitted error bodies, including when only the raw body remains
  with a client. Update HTTP admission
  covers the `202` body; background work uses the existing task queue and algorithm
  thread admission without retaining the HTTP permit. The queue defaults to four
  running tasks and prechecks 1,000 waiting tasks. Per-dataset active-task checks are
  not a new atomic reservation. `/$/algo/{ds}/projections[/{name}]` manages projections
  with `ETag` and `If-Match`. `sparkles algo run` and `sparkles algo projections` work
  on a database directory. The MCP tool `graph_algorithm` is read-only and returns at
  most 100 rows with the run's summary. The Python and Node.js bindings have the same
  `algorithms` handle. The server flags are `--algo-threads`,
  `--algo-max-threads-per-call`, `--algo-cache-mb` and `--algo-exact-betweenness-max`.
  The OpenAPI description, `docs/openapi.json` and the generated TypeScript types
  describe the routes.
* **Tests.** The acceptance examples A1 to A14 run as tests: `tests/graph_algorithms.rs`
  for the queries and the budgets, `tests/graph_algorithm_runs.rs` for write-back, and
  the unit tests of each module, which compare PageRank with dense iteration,
  betweenness with counting shortest paths, components with repeated search, triangles
  with a triple loop, k-core with repeated peeling and similarity with set operations.
  A9 holds with seed 1 (modularity at least 0.41, every community connected, the same
  result twice), and on random planted-community graphs Leiden's modularity is within
  0.01 of Louvain's with every community connected. Because `run` splits each reported
  community into its connected pieces, those checks hold for any refinement, so a
  separate test runs the refinement alone and checks that each refined part lies in one
  community and is connected, also when a community is given as two pieces. Weighted
  betweenness is compared with distances and path counts found by Bellman and Ford on
  weights whose sums are exact, the mean of 600 sampled runs with `n - 1` sources with
  the exact score, the modularity of each Louvain and Leiden level with a recomputation
  from the definition at three resolutions, and label propagation with its rule applied
  over the edge list. Cancellation tests stop the long loops of each algorithm through a
  probe inside them, and further tests check that the shortest-path heap and the other
  workspaces are charged and given back. Further tests cancel a running
  node2vec call by flag and by deadline, run eight calls at once, and check the EXPLAIN
  counters. The HTTP, MCP, Python and Node.js surfaces have a test each.

**Measurements.** One run on a 20-core Intel host with nothing else running, on a
synthetic graph of 2,000,000 nodes and 10,000,000 undirected edges (20,000,000 stored
edges) with a skewed degree distribution
(`tests/graph_algorithms_scale.rs`, `ALGO_NODES=2000000 ALGO_EDGES=10000000`).

| | 1 thread | 2 | 4 | 8 |
|---|---|---|---|---|
| PageRank, 20 iterations | 1343 ms | 792 ms | 431 ms | 326 ms |
| Weakly connected components | 342 ms | 174 ms | 87 ms | 68 ms |
| Label propagation | 1478 ms | 884 ms | 399 ms | 258 ms |
| Triangle count | 1353 ms | 952 ms | 585 ms | 469 ms |

K-core takes 650 ms on one thread. Louvain takes 88 s and Leiden 113 s, both on one
thread, and reach modularity 0.2345 and 0.2372 on this graph, which has no planted
structure. Building the projection from edge arrays on 8 threads takes 0.80 s, 25
million stored edges per second, and the projection takes 107 MiB, 5.6 bytes per stored
edge. The build rate does not include the scan of the permutations that feeds it, so a
query's `projectionMs` is higher. These numbers are not from the LDBC SNB SF10 `knows`
graph or the ten-million-triple benchmark graph that §9 names.

The polling and charging of roadmap item 8 were measured on forge on a random graph of
1,000,000 nodes and 5,000,000 edges under a far deadline, in eight ABBA pairs against
824b7238, the code before the follow-ups. A first build that counted every row and every
merge cost triangle counting 5 to 7.5% and the connected components about 5% on one
thread. Counting blocks of rows at once and keeping the checks out of the inner loops
removed that cost. PageRank is 3.4 to 3.9 times faster, because it no longer reads the
clock before every node. After the search of strongly connected components began to
check every 64K edges within a row and breadth-first search went back to charging its
next frontier row by row, a second run of eight pairs measured breadth-first search 10
to 15% faster and strongly connected components about 7% faster, with triangle counting
at +0.6% to +1.0%. Breadth-first search charges at most 9.1 MB at its peak there,
against 8.0 MB before, when its frontiers were not charged. Weakly connected components
and k-core stay between -2% and -0.2%. The graph is uniform random, so the checks
inside a long row are covered by the cancellation tests rather than by this timing. Label propagation and FastRP measured +0.4% to +1.4% in one
run and +0.4% to +0.9% in a repeat, within the noise of the measurement. The table is in
[BENCHMARKS](../benchmarks/graph/RESULTS.md#graph-algorithm-polling).

**Deviations.**
* A1 says `{h}` appears as a third component "with `algo:nodeClass ex:N`". `nodeClass`
  keeps the nodes of the class, so the result is the single component `{h}`, not three.
  The test expects that, and the nodes of a class include those without edges.
* `algo:limit` keeps the best rows by the algorithm's main measure before the call's
  rows are joined with the rest of the group. Ties go to the lower term id, and BFS and
  SSSP return the nearest nodes first.
* `algo:nodeSimilarity` returns each pair in both orders, with the `topK` best partners
  of each node. A caller who wants one row per pair uses `SELECT DISTINCT` with an
  ordered filter. A later `algo:distinctPairs` parameter could do it in the leaf.
* A double result has its four lowest mantissa bits cleared, so that every score is an
  inline id. A caller who compares two scores for equality across runs gets the same
  values, and one who compares with a value computed elsewhere should allow a relative
  difference of 2^-48.
* The default `algo:predicate` leaves `rdf:type` out, as question 1 of §11 decided, and
  the API reference says so.
* The summary is an `rdf:JSON` literal in the `algo:summary` variable.
* `GRAPH ?g` runs the call once for each named graph, as path search does.
* Embeddings reach a vector index through `INSERT { ?n ex:emb ?e } WHERE { SERVICE
  algo:fastRP … }` or through a write-back run. The call has no direct write into an
  index, because F04 indexes follow the commits either way.

**Risks that stay open.**
* A replace run commits its first batch before the others, so a reader sees part of the
  new results until the run ends. `atomic` avoids it at the price of one large commit.
* Merge mode with hierarchical output leaves the community resources of an earlier run
  in the graph, because they are not the written predicate of any node.
* Nothing reports a run as `interrupted` after a restart. Its record stays at the last
  batch it wrote, without an end time.
* The default `batchSize` of 100,000 is below the store's bulk threshold of 250,000
  quads, so a run's commits stay ordinary commits. A larger batch takes the bulk path.

The JVM algorithm handle exposes eight operations: projection list, get, put and
delete, query text, query execution, statistics and write-back. Write-back retains
committed batches if a later batch fails. See the [JVM outcome](P04-jvm-bindings/OUTCOME.md).

**Not built.**
* Graphalytics runs on the benchmark's S and M class graphs, under roadmap item 452.
* The openCypher procedures, which wait for F01 under roadmap item 20.
* The routing of write-back through the writer of C23, under roadmap item 36.

### Nonnegative weighted betweenness semantics

Weighted betweenness currently requires finite, strictly positive stored weights. A
future extension must define how zero-weight dependencies, parallel edges and cycles
contribute to shortest paths before supporting the nonnegative domain. It needs an
independently reviewed algorithm and small-graph reference tests. A heap tie-breaker
or zero-component contraction alone does not establish correct vertex scores.
[Roadmap item 79](../ROADMAP-DETAILS.md#tier-5-backlog) tracks this work.

### Positive-weight numerical robustness

Weighted betweenness uses `f64` distances and path counts over stored `f32` weights.
It refuses a competitive candidate when addition cannot preserve a strict increase
from its source distance, and refuses nonfinite computed distances. This avoids
publishing dependencies whose numerical order violates the weighted Brandes search.
The check applies only to the searches performed by the invocation. A sampled run
does not certify unsampled sources, and noncompetitive absorbed edges stay accepted.

Accepted arithmetic remains approximate. For example, a diamond with edges
`0→1=1`, `0→2=2`, `1→3=2^100` and `2→3=2^100` has rounded equal-length paths
and returns scores `[0, 0.5, 0.5, 0]`. Exact real sums instead give `[0, 1, 0, 0]`.
The current guard does not establish exact path equality or prevent path-count
overflow. Supporting refused mixed-scale inputs and defining stronger numerical
guarantees needs a separately reviewed distance and path-count design.
[Roadmap item 80](../ROADMAP-DETAILS.md#tier-5-backlog) tracks this work separately from zero-weight semantics.

### Validation of the free strings of a request

`algorun::build` writes the name of a named projection and the `metric` parameter into
the query text as JSON strings. JSON escaping makes them safe, and no request can end
the string early. The text form would become an injection point if its escaping ever
changed, so `build` refuses a projection name that is not a valid catalog name and a
`metric` other than `jaccard` and `overlap`, with a test for each. Integer parameters
keep their exact value. An integer literal is read as an integer, and a decimal or
double is accepted for an integer parameter only when it is whole and at most 2^53.

### Projection export

A projection can leave the engine as Arrow tables, so that SQL, data frame, GPU and
machine learning libraries run analyses that Sparkles does not have. The server embeds no
runtime for this. `sparql/algoexport.rs` holds the export and `sparql/arrowipc.rs` writes
the Arrow IPC stream format, both from the public Arrow columnar format specification and
without a new dependency.

* **Contents.** The `nodes` table maps a dense `uint32` index to an IRI or a labelled blank
  node, and the `edges` table holds `src`, `dst` and an optional `float32` weight in the
  order of the compressed sparse rows. Direction, aggregation, weights, the commit and the
  definition are in the schema metadata of both tables, with a version for the layout.
  Parallel edges stay separate rows without an aggregation, and an undirected projection
  has a row for each direction.
* **Numbering.** The nodes are numbered in the order of their store identifiers. A
  compaction moves the terms of the delta into the sorted vocabulary and keeps the commit
  number, so two exports of one commit can number the nodes differently. A numbering that
  survives a compaction would need a sort of all names for each export. The index is
  therefore defined within one export only. Every surface gives both tables from one
  export, and both schemas have the same random UUID in `sparkles.export`. HTTP has no
  request for a single table. A batch cursor in Rust is bound to the export that made it.
* **Access and commit.** The export plans an algorithm call on the projection and does not
  run it. The edges therefore come from the same collector, graph view, triple masks and
  projection cache as those of an algorithm, on one snapshot. A graph that the caller may
  not read gives the same empty tables as a graph that does not exist.
* **Memory and control.** The projection is charged to the query and stays charged until
  the export is dropped. Each record batch of at most 65,536 rows is charged before it is
  allocated and released after it is written, so no table is ever held whole. A schema
  message is charged with the metadata it is made from, and sizes that the signed fields of
  the format cannot hold are refused before encoding. Cancellation and the deadline are
  checked before each batch and for every 4,096 rows of a column, and the time spent waiting
  for the reader is left out of the deadline. An export of a past state resolves it with
  `Store::snapshot_for_read`, which charges the replay to the budget of the export and
  takes its time from the same timeout.
* **Surfaces.** `Algorithms::export` and `export_of` return the export in Rust. `POST
  /$/algo/{ds}/export` streams both tables, under Read through Query, the Query limits,
  the memory pool and `--max-export-mb`. `sparkles algo export` writes and syncs two files
  under exclusively created names, replaces the earlier ones together and puts them back
  after a failure, which includes a failed sync of the directory. Nothing is replaced when
  the lock of the directory cannot be taken. A crash between the two renames can still
  leave files of different exports, which their UUIDs show. Python's `export_projection`
  gives tables with the Arrow PyCapsule interface, whose buffers point into the engine's
  messages.
* **Bridge.** Of the bridges that the roadmap named, the DuckDB one was built, as
  `register_duckdb` in the Python module `sparkles.projections`. `write_parquet` in the same
  module writes Parquet through pyarrow. DuckDB and pyarrow stay optional packages of the
  caller. A native Parquet writer, the GraphAr layout and a PostgreSQL loader were left out,
  because each can be made from the Arrow tables and would add a dependency to the server.
* **Tests.** The unit tests decode the streams with a reader of their own and compare fixed
  messages byte for byte. They cover directions, self-loops, multiplicity, weights, isolated
  and blank nodes, graph grants, triple masks, batch boundaries, a memory budget smaller than
  the tables, the charges of messages and of a replay, size limits, cancellation within a
  batch, commits and a compaction between two exports. The HTTP, CLI, Rust library and Python surfaces have tests of
  their own, and the Python tests read the tables with pyarrow and DuckDB when those are
  installed. No measurement of the export has been made.

Node.js and the JVM have no export call.
[Roadmap item 1794](../ROADMAP-DETAILS.md#tier-5-backlog) tracks it.

### Scope changes

**ML pipelines, model registries and collaborative filtering.** The non-goal in §1 excluded machine-learning pipelines. Integration with standard ML tools, and nothing that trains models inside Sparkles, is now planned under [ROADMAP](../ROADMAP.md) item 463 and [F28](F28-ml-and-probabilistic-integration/README.md).

**Incremental WCC, PageRank and label propagation.** The non-goal in §1 and the note in §13 left incremental maintenance of algorithm results out of this spec. Maintained views of these three algorithms are now planned under item 463 in this spec's Roadmap follow-ups, after the shared maintenance core of [F23](F23-reasoner-core/README.md).

### Roadmap follow-ups

#### Analytics library workstream

These phases belong to [ROADMAP](../ROADMAP.md) item 463, the analytics library workstream. Each phase gets its own numbered item when it is ready to start.

**DAG toolkit.** Add topological sort, cycle witness, longest or critical path and transitive reduction as algo: services. Dependency graphs and protocols are DAGs, and build order, depth tiers and cycle reports are core questions. SCC finds cycles only indirectly. It depends on item 8.

**Centrality pack.** Add closeness, harmonic, weighted directional degree, eigenvector, HITS and ArticleRank. Standard GDS and Neptune algorithms are absent from the 15-algorithm registry, which shows in head-to-head comparisons. They are cheap on the existing CSR and pool. It depends on item 8.

**Structural criticality.** Add articulation points, bridges, biconnected components and a Lengauer-Tarjan dominator tree from a root. They find single points of failure, and a dominator tree answers what depends only on X. It depends on item 8.

**Random walk with restart and batched personalized PageRank.** Return top-k per source with one vector per source in a batch, Pixie-style visit counts and an exposed `algo:randomWalk`. Personalized PageRank returns one full vector for one source set, and random walks are internal to node2vec. It depends on item 8.

**Branch and commit diff of algorithm results.** Run an algorithm on two commits or branches and return a joined, ranked delta. Branches give what-if sandboxes, but comparing results needs hand-written joins. It depends on item 340.

**Similarity metric breadth.** Add cosine over neighbourhoods or properties, weighted Jaccard, and filtered source and target sets to nodeSimilarity. `algo:metric` accepts only jaccard and overlap. It depends on item 8.

**Topological link prediction scores.** Add Adamic-Adar, common neighbours, preferential attachment, resource allocation, total neighbours and same community. They are cheap candidate-generation features for recommendation and entity resolution. It depends on item 8.

**kNN graph from a vector index.** Expose HNSW neighbour lists as an algo: projection or as edges. It enables community detection and label propagation over embeddings, and the embedding map already draws these lists. It depends on item 142.

**Minimum spanning tree, Steiner tree, max-flow and min-cut.** Add MST, Steiner tree, max-flow, min-cut and min-cost flow. Min-cut answers how many suppliers must fail, and Steiner trees give minimal explanation subgraphs. It depends on item 8.

**A* and delta-stepping SSSP.** Add A* with a geo or embedding heuristic and parallel delta-stepping for SSSP at scale. Graphalytics SSSP and GeoSPARQL routing both benefit. It depends on items 8 and 24.

**HashGNN and property-aware FastRP.** Use node properties in embeddings without training infrastructure. FastRP ignores properties today. It depends on item 8.

**Ontology semantic similarity.** Add Resnik, Lin, Jiang-Conrath and simGIC similarity using information content over the class hierarchy. Gene and phenotype similarity over HPO and GO and disease matching need it.

**Data-quality scores and numeric outlier detection.** Compute completeness, consistency and freshness scores per class or source and flag numeric outliers. Dashboards need scalars and trends. It depends on item 31.

**Incremental WCC, PageRank and label propagation.** Maintain these results as F13 views after each commit. F14 §13 mentions it as later work, and none of items 413 to 429 does it. It depends on items 413, 414 and 417.

**Small-graph summaries and partition scoring.** Add APSP for small graphs, eccentricity, diameter, radius, global clustering, k-truss, and modularity and conductance of a supplied partition. They give network summary statistics and community quality checks, such as on GraphRAG communities. It depends on item 8.

**DFS order output.** Expose DFS discovery and finish order. `path:search` lists paths but not DFS order. It depends on item 8.

**Seeded label propagation.** Accept seed labels for semi-supervised label propagation. The CDLP tie rule ships, but seeded or semi-supervised labels are missing. It depends on item 8.

**Motif and graphlet counting and frequent subgraph mining.** Count graphlets and mine frequent subgraphs. Fraud detection and recurring dependency patterns use them. It depends on item 8.
