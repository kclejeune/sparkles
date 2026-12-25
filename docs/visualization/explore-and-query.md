---
description: Browser workspaces for SPARQL querying, visual query patterns, graph exploration, lenses, proofs, maps, time travel and AI tracing.
---

# Explore, query, maps, and history

Sparkles pairs the [Query page](#query-page) for exact SPARQL authoring with
[Explore](#explore) for interactive graph traversal, proofs, maps, history and AI
inspection over the selected dataset and branch.

## Query page

The editor provides formatting, lint checks, branch/time/limit **Options**, **Facets**
range brushing ([usage](../USAGE.md#facets-and-use-in-query)) and **Plan on pattern**
operator highlighting ([plan profiling](../USAGE.md#from-an-operator-to-its-patterns)).
The synced **Pattern** pane (`Alt+P`) edits triple patterns, filters and SPARQL graph or
set clauses (OPTIONAL, UNION, GRAPH, VALUES, MINUS and FILTER NOT EXISTS); remaining
clauses stay locked text. **Build a query** opens the Pattern pane from a class in the
Explore overview.

![The Pattern pane maps the company, name and optional home of each regional head to the SPARQL and its seven result rows.](../images/pattern.png)

**Live** opens a WebSocket preview for `SELECT` or `ASK` queries on `main` using dataset
defaults; closing it stops the subscription. The dataset page can also launch a live
query from a view definition.

### Graph answers and reruns

**Raw** previews up to 500 rows, and **Save received JSON** exports browser-received rows
up to the display limit. Format exports (N-Quads, TriG, JSON-LD and table formats) rerun
the request without the display limit at the exact commit, preserving graph selectors,
union mode, branch identity, stored-query digest and bindings. Reruns can still differ
when expressions depend on time, external data or settings. If that revision or
definition is unavailable, the UI keeps the received answer instead of rerunning at head.

### Reasoning selector

Read queries offer **Off**, **Demand**, **Materialized**, **Auto** and **Dataset default**
beside **Explain** (updates hide the selector). **Auto** reads compatible fresh inferences
(or stale inferences when `stale: "allow"` is set) and derives the rest on demand;
**Explain** prints plans without executing, and **QL Rewrite Inspector** lists axioms
outside OWL 2 QL. Ask, empty-result diagnosis, facets and lenses follow the chosen mode.
The Ask field and Explore's facets show the same selector, and a badge names the mode of
each answer or count that does not use the dataset's default. Rows whose bindings identify
a derived triple offer **Why?**. The server's Ask history does not store the mode, so an
answer reopened from it shows no badge and **Show rows** reads the dataset default.

## GraphQL page

The GraphQL page works on the selected dataset and branch in three tabs. Each branch has
its own configuration, and a new branch starts without one.

- **Playground** has an editor with completion from the installed schema and a JSON editor
  for the variables. An operation selector appears when the document has several
  operations. Results show as JSON or as one table per list of objects, and an error links
  to its line in the document. **Show SPARQL** adds the queries that the request ran as.
- **Schema** lists the types, fields and arguments of the API schema, and shows, copies
  and downloads the SDL. A query or mutation field can be opened in the playground as a
  starting document.
- **Configuration** shows the mapping schema, the graphs read, the limits, whether
  mutations are generated, whether readers may run only
  [stored queries](../API.md#stored-graphql-queries), and the kept versions. Changing it needs admin access. An
  admin can draft a schema from shapes or data, edit it and save it. **Draft options**
  choose the shapes graph, or the graph, classes, fewest instances, support and inferences
  of a draft from data. A save is refused when another version was installed since the form
  was opened, and the edits are kept.

The browser keeps the document and its variables for each account, dataset and branch.
Unsaved configuration edits are kept the same way until the page is reloaded.

A mutation runs directly or from **Preview changes**, which shows the triples it would
add and remove and commits only if the branch still has the commit that was previewed. The
result links to the new commit. The **Reasoning** selector here changes the mode
that queries, Ask and facets share. It offers the dataset default, **Off** and
**Materialized**, since a GraphQL request reads stored inferences and does not derive while
it reads. While the shared mode is **Demand** or **Auto**, a request uses the dataset
default, and the selector says so.

## Explore

The branch selector drives the graph, map and facets; switching branches clears the
current comparison and selection. Date facets spanning at most two calendar years bucket
counts by month. **List** toggles between canvas and drawn-node table.

### Filter and expand a neighbourhood

**Filters** (`Shift+G`) toggles visible nodes and edges without reloading data; **Reset**
restores hidden groups. When more than 25 neighbours share a predicate in one direction,
Explore collapses them into a dashed group node paged by 100 items, with class filters and
**Draw this page**.

![The Filters panel shows five of six nodes and four of five edges with the student predicate unchecked.](../images/explore-filters.png)

![The group panel beside Logic 101 lists the first 100 of 250 graduate students and offers Draw this page.](../images/explore-group.png)

Past 1,000 visible nodes, Explore switches to sigma.js WebGL with ForceAtlas2 layout. It
holds up to 100,000 nodes and draws 5,000 by default. Without WebGL, Cytoscape caps at
1,000 nodes.

![The WebGL graph shows the course and its 1,000 students fanned around it with 1,006 nodes and 1,005 edges.](../images/explore-webgl.png)

### Lenses, paths and overlays

- **Paths (`Shift+P`):** find one, all or `k` shortest paths with length, direction,
  predicate, hub and reifier-weight filters ([path finder](../USAGE.md#finding-paths-in-explore)).
- **Lenses (`Shift+L`):** encode degree, class colour, dashed inferred edges or cancellable
  PageRank, betweenness, k-core, triangles, WCC, Louvain, Leiden and GraphRAG communities
  ([algorithm lenses](../USAGE.md#algorithm-lenses)).
- **Facets and Validation (`Shift+F`):** brush up to 1,000 `VALUES` entities into **Use in
  query**, badge SHACL/ShEx findings and preview **Suggest fix** updates.

### Inference proofs

Selecting a dashed inferred edge or pressing `W` opens **Why?** with derivation trees,
**Show on graph** highlights, up to 5 alternative proofs and stale-inference flags
([proof guide](../USAGE.md#why-is-this-inferred)). Identity derivations appear here too.

![The highlighted path from Alice Ng through Manager and Employee to Person matches the two steps in the proof.](../images/explore-why.png)

SHACL guard previews check the selected node even while other findings remain.
[Reviewed updates](../API.md#reviewed-updates-and-uploads) bind fixes to one graph,
dataset, branch UUID and head commit; replacing a branch invalidates the review.

## Maps

### Spatial maps

GeoSPARQL results open a **Map** tab built on MapLibre GL JS and an offline Natural Earth
basemap (`--map-style-url` overrides; [GeoSPARQL](../search/README.md#geosparql)). CRS84,
EPSG:4326 and Web Mercator decode in-browser; other CRSs convert via `POST /$/geo/convert`.
Explore (`Shift+M`) and query results plot located links as predicate-coloured
great-circle arcs ([map arcs](../USAGE.md#arcs-on-the-map)).

### Embedding map

The **embedding map** at `/ui/similar/map` projects vector indexes to 2D via PCA or force
layout (sampling past 50,000 entities; 4 cached projections under 1 GiB) with lasso
selection into **Use in query** or **Open as graph** ([usage](../USAGE.md#the-embedding-map)).
Points take the colour of their class, of a predicate's value or of their Leiden community,
which `Shift+M` toggles. Persistent datasets keep projections on disk for a restart. A caller
limited to some graphs or triples picks among the indexes it reads vectors of and sees a map
computed from those vectors.

## History and time travel

The time slider moves Query, Explore, Schema and Memory across retained commits, compares
branch heads, plays history and renders commit diff graphs or time-lapses
([time slider](../USAGE.md#the-time-slider)). **Scrub** in History shows how each commit
changed the class hierarchy, entailments and shape violations while marking ontology, rule
and shape commits. It evaluates past commits under current rules and shapes only;
recorded-meaning evaluation remains unsupported ([item 1769](../ROADMAP-DETAILS.md#tier-3-big-bets)).

## Ask, GraphRAG, and agent memory

**Ask** threads, docked drawers, GraphRAG community views and cited memory share the
active snapshot ([AI guide](../ai/README.md)). The Ask bar offers **Preview first**,
**Run, then show**, `[n]` citations and follow-ups; resource **Memory** tabs display
claim sources and supersession timelines.

- **Trace caveats:** **Where this comes from** and **Trace sources** follow cited Ask
  sentences and report findings through `recall` on `main` (sampling supporting facts, not
  a full derivation proof) to source passages, commits and Explore links. Reopened
  threads drop cached rows and must rerun before tracing. Query-page answers clear on
  rerun until **Summarize again**. Global sentences without a named finding show report
  facts as context only.
- **Stale badge rules:** answers and community reports turn **Stale** after any graph
  commit newer than their source commit, excluding GraphRAG's own report writes. Global
  answers check each cited report commit and omit the badge when none is known stale and
  one commit is unknown.
