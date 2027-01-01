---
description: Browser workspaces for SPARQL and GraphQL querying, synced visual patterns, WebGL graph exploration, lenses, proofs, spatial maps, embeddings, and time travel.
---

# Query, explore, and analytics

Sparkles pairs an exact SPARQL and GraphQL editor with an interactive graph explorer over the selected dataset, branch, and commit. Start `sparkles serve` and open `/ui/datasets?demo=geo-demo` or `/ui/datasets?demo=ops-demo` to inspect a populated graph.

## Query and GraphQL editors

The Query workspace at `/ui/query` provides live formatting (`Shift+Alt+F`), semantic lint diagnostics, saved query history, branch and time **Options**, and **Live** WebSocket previews for `SELECT` or `ASK` queries on `main`.

The synced **Pattern** pane (`Alt+P`) builds and edits triple patterns, filters, and graph clauses visually while unsupported SPARQL clauses stay locked as text. From any class in Explore, **Build a query** opens the Pattern pane seeded with that class.

![Synced Pattern pane mapping triple patterns to SPARQL and result rows](../images/pattern.png)

During or after execution, **Plan on pattern** maps each physical operator back to its source triple patterns and compares estimated against actual row counts. The **Facets** tab brushes numeric, date, and categorical distributions directly into query filters, and **Paths** (`Shift+P`) overlays shortest paths across graph results.

![Plan on pattern overlaying estimated and actual rows beside the execution plan tree](../images/plan-pattern.png)

### Exports and reasoning modes

**Raw** previews up to 500 rows. Format exports (CSV, TSV, JSON-LD, N-Quads, TriG) rerun the query without the display cap at the exact commit so exported files match the revision shown on screen.

Read queries offer **Dataset default**, **Off**, **Demand**, **Materialized**, and **Auto** reasoning beside **Explain** and the **QL Rewrite Inspector**. Rows that bind a derived triple expose a **Why?** button, and a badge labels any answer overriding the dataset default.

### GraphQL playground and configuration

The GraphQL workspace at `/ui/graphql` operates on the active dataset and branch:

- **Playground:** offers schema-aware autocompletion, variable JSON editing, tabular or JSON results, and **Show SPARQL** to inspect generated queries.
- **Schema:** renders and downloads the SDL.
- **Configuration:** lets administrators draft mappings from SHACL shapes or observed data, toggle generated mutations with **Preview changes**, and inspect stored versions with optimistic concurrency checks.

### Dashboards

The Dashboards workspace at `/ui/dashboards` arranges query and view panels on a grid with global time controls. Panels include stat, gauge, time-series, bar, scatter, histogram, heatmap, table and text types. Each panel reads data with the access of its viewer.

Dashboards belong to a dataset or the server, can be private to their owner, and keep up to 100 revisions. Operators can add read-only definitions from [provisioned directories](../reference/configuration.md#dashboard-directories).

**Promote to incremental view** creates a view from a panel's query, and **Pin to dashboard** adds a query or view to a dashboard. Live streaming, map panels and command-line management remain open under [item 1831](../ROADMAP-DETAILS.md#graph-interaction-ui).

## Graph exploration and analysis

Explore at `/ui/explore` opens any resource as an interactive neighbourhood graph alongside its properties and incoming links. **Filters** (`Shift+G`) toggle classes, predicates, and nodes without reloading data.

When more than 25 neighbours share a predicate in one direction, Explore collapses them into a dashed group node paged by 100 items with class filters and **Draw this page**.

Past 1,000 visible nodes, Explore switches automatically from Cytoscape to a sigma.js WebGL canvas with ForceAtlas2 layout, drawing 5,000 nodes by default and holding up to 100,000 nodes. Browsers without WebGL 2 stay on Cytoscape up to 1,000 nodes.

- **Lenses (`Shift+L`):** size and colour nodes by degree, class, inferred edges, PageRank, betweenness, k-core, triangles, WCC, Louvain, Leiden, or GraphRAG communities.
- **Paths (`Shift+P`):** find one, all, or k shortest paths with length, direction, predicate, hub, and RDF 1.2 reifier-weight filters.
- **Facets and validation (`Shift+F`):** brush up to 1,000 entities into **Use in query**, badge SHACL or ShEx violations on nodes, and preview suggested fixes.

![Explore algorithm lenses sizing nodes by PageRank and colouring Leiden communities](../images/explore-algo-lenses.png)

Select any dashed inferred edge or press `W` to open **Why?** derivation proofs with graph highlighting, up to five alternative proofs, and stale-inference badges. **Why-not** tests hypotheses for missing facts, and support-removal previews show which inferences vanish before committing a deletion.

![Explore Why panel highlighting derivation steps from Alice Ng to Person](../images/explore-why.png)

## Spatial and embedding maps

GeoSPARQL results open a **Map** tab built on MapLibre GL JS with an offline Natural Earth basemap (overridable via `--map-style-url`). CRS84, EPSG:4326, and Web Mercator decode directly in the browser, while other coordinate reference systems convert through the server. Pressing `Shift+M` in Explore or opening query result arcs plots located relationships as predicate-coloured great-circle arcs.

![World map showing predicate-coloured great-circle arcs from Dubai across six continents](../images/map-arcs.png)

The **Embedding map** at `/ui/similar/map` projects vector indexes to 2D using PCA or force layout, sampling above 50,000 entities and caching projections on disk for persistent datasets. Points colour by class, predicate value, or Leiden community (`Shift+C`), and lasso selection sends clusters straight to **Use in query** or **Open as graph**.

![Embedding map projecting 6,000 freight shipment vectors to 2D with lasso selection](../images/embedding-map.png)

## Time travel and AI inspection

The time slider (`Shift+H` for the graph, `H` for the selected resource) scrubs Query, Explore, Schema, and Memory across retained commits. Single-commit diff graphs draw additions in green and removals as dashed red ghosts, and multi-commit time-lapses step through changes with running totals.

**Scrub** tracks class hierarchy, entailment, and shape violation deltas across history under the current rules and shapes.

![Single-commit diff graph showing additions in green and removed facts as dashed ghosts](../images/diff-graph.png)

Press `Shift+A` from any workspace to dock the **Ask** drawer beside the current screen with context-aware suggested questions, verified SPARQL previews, `[n]` row citations, and **Trace sources** links into agent memory and GraphRAG community reports.

## Reference

- **Visual overview:** [UI tour and gallery](ui-tour.md) shows screenshots across every screen.
- **SPARQL and search guides:** [SPARQL, protocols, and execution](sparql-and-execution.md) and [Text, vector, entity, and spatial search](search-and-spatial.md) cover the underlying query syntax.
- **Limits:** [Limits and tradeoffs](../reference/limits.md) lists graph rendering caps, facet bounds, and trace caveats.
