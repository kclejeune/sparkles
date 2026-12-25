---
description: Browser workspaces for SPARQL querying, visual query patterns, graph exploration, lenses, Why derivations, GeoSPARQL maps, embedding maps, time travel, branches, and AI views.
---

# Explore, query, maps, and history

Sparkles provides the [Query page](#query-page) for precise SPARQL queries and [Explore](#explore) for interactive graph traversal, maps, time travel, and AI inspection.

## Query page

Sparkles pairs a SPARQL editor with branch/time/limit **Options**, a synced visual **Pattern** pane (`Alt+P`) that edits triples, filters, `OPTIONAL`, `UNION`, `GRAPH`, `VALUES`, `MINUS` and `FILTER NOT EXISTS`, **Plan on pattern** join row counts, [operator-to-pattern highlighting](../USAGE.md#from-an-operator-to-its-patterns), and **Facets** range brushing ([USAGE.md](../USAGE.md#facets-and-use-in-query)).

![The Pattern pane maps the company, name and optional home of each regional head to the SPARQL and its seven result rows.](../images/pattern.png)

**Live** opens a WebSocket preview for a SELECT or ASK query on main with
the dataset defaults. Closing the preview ends the subscription. The dataset
page also opens a live query from a view definition.

### Graph answers and reruns

Graph results include statement graphs in tables, history diffs, and graph views. **Raw** previews up to 500 rows; **Save received JSON** exports browser-received rows up to the display limit; N-Quads, TriG, and JSON-LD preserve named graphs.

Format export buttons rerun the original request without the display limit at the exact commit read, preserving default and named graph selectors, union mode, dataset and branch identities, stored-query version and digest, and in-memory bindings. Reruns can still differ when expressions depend on time, external data, or settings. If the revision, scope, or definition is unavailable, the workbench keeps the received answer rather than rerunning at head.

### Reasoning selector

Select **Off**, **Demand**, **Materialized**, **Auto**, or **Dataset default** beside **Explain** on read queries (updates omit the selector). **Auto** uses compatible fresh inferences (or stale when configured) and derives the rest on demand; **Explain** inspects plans without execution, and **QL Rewrite Inspector** lists axioms outside OWL 2 QL.

Ask checks, empty-result diagnosis, facets and graph lenses use the selected
reasoning mode and profile. A result row offers **Why?** when its bindings
identify a triple in a derivation step. The panel opens on that triple.

[Query syntax](../querying/README.md#sparql-queries-and-updates) · [Reasoning modes](../reasoning/README.md)

## Explore

The branch selector applies to the graph, map and facets. Changing branches
clears the comparison and selection. Date facets spanning at most two calendar
years show distinct entity counts by month.

Explore shows resource neighbourhoods, vector neighbours, `text:query` hits and
nearby features. Select **List** to switch between the graph and the list of drawn nodes.

### Filter and expand a neighbourhood

Open **Filters** (`Shift+G`) to choose which nodes and edges appear on the canvas.
In this example, clearing `c:student` hides the group of students enrolled in
Logic 101. **Reset** restores the group without reloading the course.

![The Filters panel shows five of six nodes and four of five edges with the student predicate unchecked.](../images/explore-filters.png)

When more than 25 neighbours share a predicate in one direction, Explore
draws a dashed group node. Select **1,000 via c:student** to see the
students in pages of 100. Selecting **c:Graduate** narrows the list to
250 students. **Draw** adds one student to the graph.

![The group panel beside Logic 101 lists the first 100 of 250 graduate students and offers Draw this page.](../images/explore-group.png)

Clear the class selection and choose **Draw this page** on each of the ten
pages. The graph now has 1,006 nodes, including the course and the group.
The toolbar shows **WebGL** once the graph exceeds 1,000 visible nodes.

![The WebGL graph shows the course and its 1,000 students fanned around it with 1,006 nodes and 1,005 edges.](../images/explore-webgl.png)

Explore stops expanding resources once it holds more than 100,000 nodes and draws up to 5,000 by default.
Large graphs use sigma.js and the ForceAtlas2 layout. Without WebGL,
Explore uses Cytoscape and limits the drawing to 1,000 nodes.
[Graph rendering](../specs/U06-large-graph-rendering.md) · [Explore overview](../USAGE.md#the-explore-overview)

### Inspect the graph

- Paths (`Shift+P`) find one, all, or `k` shortest paths with length, direction, predicate, hub, and reifier-weight filters ([spec](../specs/U09-path-finder.md), [USAGE.md](../USAGE.md#finding-paths-in-explore)).
- Lenses (`Shift+L`) map degree, class colour, dashed inferred edges, or cancellable PageRank, betweenness, k-core, triangles, WCC, Louvain, Leiden, and GraphRAG communities ([spec](../specs/U10-canvas-lenses.md), [USAGE.md](../USAGE.md#algorithm-lenses)).
- Why? derivations (`W` or a dashed edge) open derivation trees, highlight premises via **Show on graph**, cycle up to 5 proofs, and flag stale inferences ([USAGE.md](../USAGE.md#why-is-this-inferred)).
- Facets and Validation (`Shift+F`) brush facets into up to 1,000 `VALUES` entities (**Use in query**), badge SHACL and ShEx findings, and preview **Suggest fix** updates ([linked views](../specs/U11-linked-views.md#outcome), [validation overlays](../specs/U07-data-quality-and-schema-diagram.md#outcome)).

### Follow an inference

Select a dashed inferred edge (e.g., `Alice → Person` via `Manager` and `Employee`), open **Why?**, and choose **Show on graph** to trace each step and verify the commit. **Why?** also inspects identity derivations; see [investigating absent inferences](../USAGE.md#why-is-this-inferred).

![The highlighted path from Alice Ng through Manager and Employee to Person matches the two steps in the proof.](../images/explore-why.png)

A SHACL guard preview checks the selected node even when other findings remain.
[Reviewed updates](../API.md#reviewed-updates-and-uploads) bind a fix to one graph,
the dataset, branch UUID and head. Replacing a branch invalidates a review even
when the new branch has the same commit number.

## Workbench trees

In **Workbench → Ontology**, the **Tree** tab pairs each selection with its
axioms in the **Frame** pane. In the university ontology, the asserted
**Classes** tree places **Professor** under **Employee**. The frame also
shows the restriction `teaches some Course`.

![The expanded class tree shows the path from Agent through Person and Employee to Professor.](../images/ontology-editor.png)

Switch to **Object properties** and expand **member of**, then **works for**.
The frame for **head of** identifies **works for** as its superproperty
and **Department** as its range.

![The object property tree shows head of beneath works for, with Functional checked in the frame.](../images/ontology-properties.png)

Switch to **Individuals** and expand the classes. Select **Ada Lovelace**
to see the assertion that she teaches **Logic 101**. The
[ontology editor guide](ontology-workbench.md#ontology-editor) explains
how to compare asserted and inferred hierarchies.

![The individuals tree groups Ada Lovelace under Professor and her frame lists Logic 101 under object property assertions.](../images/ontology-individuals.png)

## Maps

GeoSPARQL results open a **Map** tab powered by MapLibre GL JS and an offline Natural Earth basemap (`serve --map-style-url` overrides; [Search guide](../search/README.md#geosparql)). CRS84, EPSG:4326, and Web Mercator decode in-browser; other CRSs convert via `POST /$/geo/convert`. Explore (`Shift+M`) and query results render located links as predicate-coloured great-circle arcs ([USAGE.md](../USAGE.md#arcs-on-the-map)).

### Embedding map

`/ui/similar/map` projects vector indexes to 2D via PCA or force layout (sampling above 50,000 entities; up to 4 cached projections under 1 GiB) with lasso selection into **Use in query** or **Open as graph** ([USAGE.md](../USAGE.md#the-embedding-map), [API: Embedding map](../API.md#embedding-map)).

## History and time travel

A time slider moves Query, Explore, Schema, and Memory across retained commits, compares commits or branch heads, plays history, and follows new commits ([USAGE.md](../USAGE.md#the-time-slider), [Storage guide](../storage/README.md#versioning-and-history)). Commit diffs render as graphs and time-lapses ([USAGE.md](../USAGE.md#commit-diffs-on-the-graph)), while History plots branch graphs with conflict-checked merge previews ([payments team example](ui-tour.md#history-diffs-and-branches)). **Scrub** in the History panel shows how each commit changed the class hierarchy, entailments and shape violations, and marks the commits that changed ontology, rules or shapes ([USAGE.md](../USAGE.md#scrubbing-through-meaning)). It reads commits under current rules and shapes only (item 1769).

## Ask, GraphRAG, and agent memory

**Ask** threads, agent handoffs, GraphRAG community views, and cited memory integrate into Query and Explore ([AI guide](../ai/README.md)). The Ask bar supports **Preview first**, **Run, then show**, `[n]` citations, and follow-ups ([USAGE.md](../USAGE.md#the-ask-bar), [Ask example](ui-tour.md#ask-graphrag-and-agent-memory)), and the resource **Memory** tab shows claim sources and supersession.

A cited sentence of an answer opens **Where this comes from**, and **Trace sources** opens it for a finding of a community report. The dialog leads from the sentence to its facts, the passage or document that states the selected fact, the source and the commit, and links to the entity in Explore at that commit. The facts are a sample that `recall` reads around the cited rows, so a fact in the list supports the row but does not prove how the query derived it. `recall` reads the main branch only, so an answer on another branch shows its rows and commit without passages. Rows are not kept with a stored thread, so a reopened answer has to run again before its sentences can be traced. On the Query page an answer belongs to the result it was written from, and running the query again removes it until **Summarize again**. When a sentence of a global answer names no finding of a report, the report's facts are shown as context and not as what the sentence cites.

A **Stale** badge marks an answer or a community report when the graph changed after the commit it was read or built from. The commits that GraphRAG writes for its own reports do not count as a change. A global answer is compared by the commit of each report it cites, since an incremental build keeps older reports, and one stale report is enough for the badge. When none is known to be stale and one of those commits is not known, the answer carries no badge.
