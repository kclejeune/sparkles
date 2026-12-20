---
description: Browser workspaces for SPARQL querying, visual query patterns, graph exploration, lenses, Why derivations, GeoSPARQL maps, embedding maps, time travel, branches, and AI views.
---

# Explore, query, maps, and history

Sparkles provides the [Query page](#query-page) for precise SPARQL queries and [Explore](#explore) for interactive graph traversal, maps, time travel, and AI inspection.

## Query page

Sparkles pairs a SPARQL editor with branch/time/limit **Options**, a synced visual **Pattern** pane (`Alt+P`, dashed outlines mark `OPTIONAL`), **Plan on pattern** join row counts, and **Facets** range brushing ([USAGE.md](../USAGE.md#facets-and-use-in-query)).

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

Sparkles renders resource neighbourhoods, vector neighbours, `text:query` hits, and nearby features in Explore using sigma.js WebGL and ForceAtlas2 (`L` list view; Cytoscape fallback without WebGL; [spec](../specs/U06-large-graph-rendering.md), [USAGE.md](../USAGE.md#the-explore-overview)). The canvas holds 100,000 nodes under a 5,000-node draw budget (WebGL past 1,000 visible nodes), groups >25 fan-out predicates into paged nodes, and filters locally via **Filters** (`Shift+G`).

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

## Maps

GeoSPARQL results open a **Map** tab powered by MapLibre GL JS and an offline Natural Earth basemap (`serve --map-style-url` overrides; [Search guide](../search/README.md#geosparql)). CRS84, EPSG:4326, and Web Mercator decode in-browser; other CRSs convert via `POST /$/geo/convert`. Explore (`Shift+M`) and query results render located links as predicate-coloured great-circle arcs ([USAGE.md](../USAGE.md#arcs-on-the-map)).

### Embedding map

`/ui/similar/map` projects vector indexes to 2D via PCA or force layout (sampling above 50,000 entities; up to 4 cached projections under 1 GiB) with lasso selection into **Use in query** or **Open as graph** ([USAGE.md](../USAGE.md#the-embedding-map), [API: Embedding map](../API.md#embedding-map)).

## History and time travel

A time slider moves Query, Explore, Schema, and Memory across retained commits, compares commits or branch heads, plays history, and follows new commits ([USAGE.md](../USAGE.md#the-time-slider), [Storage guide](../storage/README.md#versioning-and-history)). Commit diffs render as graphs and time-lapses ([USAGE.md](../USAGE.md#commit-diffs-on-the-graph)), while History plots branch graphs with conflict-checked merge previews ([payments team example](ui-tour.md#history-diffs-and-branches)).

## Ask, GraphRAG, and agent memory

**Ask** threads, agent handoffs, GraphRAG community views, and cited memory integrate into Query and Explore ([AI guide](../ai/README.md)). The Ask bar supports **Preview first**, **Run, then show**, `[n]` citations, and follow-ups ([USAGE.md](../USAGE.md#the-ask-bar), [Ask example](ui-tour.md#ask-graphrag-and-agent-memory)), and the resource **Memory** tab shows claim sources and supersession.
