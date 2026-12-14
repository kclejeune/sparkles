---
description: Browser workspaces for SPARQL querying, visual query patterns, graph exploration, lenses, Why derivations, GeoSPARQL maps, embedding maps, time travel, branches, and AI views.
---

# Explore, query, maps, and history

Start with a [query](#query-page) when the question is precise. To investigate
a resource and its neighbours, open [Explore](#explore).

## Query page

Open **Options** to choose a branch, a point in time and a row limit.
Use `Alt+P` to see the graph pattern beside the SPARQL. In this query, the
dashed outline around the home city marks an optional match. A person without
a city still appears in the table.

![The Pattern pane maps the company, name and optional home of each regional head to the SPARQL and its seven result rows.](../images/pattern.png)

**Plan on pattern** puts row counts on the joins. If a query produces too
many rows, brush a range in **Facets** to [add a filter](../USAGE.md#facets-and-use-in-query).

### Save a graph answer or rerun the query

For graph answers the table and history comparison include the graph of each statement.
The graph view labels named edges and filters by graph. **Raw** previews up to 500 rows
across the whole answer. **Save received JSON** saves every row the browser received,
up to the display limit. N-Quads, TriG and JSON-LD preserve named graphs.

The format buttons rerun the original request without the display limit at the
commit the query read. The workbench preserves the default and named graph selectors
and verifies the graph scope, including the union setting, alongside the dataset and
branch identities. For a stored query it also checks the version and definition digest.
It keeps bindings in memory and sends them in the request body. Reruns can differ
when expressions depend on time, external data or settings. If the original revision,
graph scope or definition is unavailable, the workbench keeps the received answer
and never retries at the latest revision.

### Check what reasoning contributes

Run the same read twice against the same snapshot. Choose **Off** beside
**Explain** to read asserted data alone. Then choose **Demand**, select a
profile and run again. An extra row can reflect a rule, even though nobody
inserted a triple.

- **Materialized** reads stored inferences. **Auto** checks the profile,
  rules, input graphs and read permissions. By default it uses compatible,
  fresh inferences where they answer the query and derives the rest on demand.
  The dataset can explicitly allow stale results.
- **Dataset default** follows the dataset’s setting. Updates have no reasoning selector.
- **Explain** shows the plan without executing the query. For an OWL 2 QL
  rewrite, open **QL Rewrite Inspector** and check which axioms fell outside
  the profile. Those axioms did not contribute to the rewrite.

[Query syntax](../querying/README.md#sparql-queries-and-updates) · [Reasoning modes](../reasoning/README.md)

## Explore

Explore inspects resources, nearest vector neighbours, `text:query` hits, and nearby geographic features, opening on a class-and-predicate overview rendered with sigma.js WebGL and ForceAtlas2 (list view `L` for accessibility; Cytoscape fallback without WebGL; [large graph rendering](../specs/U06-large-graph-rendering.md), [USAGE.md](../USAGE.md#the-explore-overview)). The canvas holds 100,000 nodes under a 5,000-node draw budget (switching to WebGL past 1,000 visible nodes), collapses high-fan-out predicates (>25 edges) into paged group nodes, and filters locally via **Filters** (`Shift+G`).

| Panel or overlay | Shortcut and behavior | Reference |
|---|---|---|
| Paths | `Shift+P` finds one, all, or k shortest paths with length, direction, predicate, hub, and reifier-weight filters. | [path finder](../specs/U09-path-finder.md), [USAGE.md](../USAGE.md#finding-paths-in-explore) |
| Lenses | `Shift+L` maps degree, class colour, and dashed inferred edges, or runs PageRank, betweenness, k-core, triangles, WCC, Louvain, Leiden, and GraphRAG communities with **Cancel**. | [graph lenses](../specs/U10-canvas-lenses.md), [USAGE.md](../USAGE.md#algorithm-lenses) |
| Why? derivations | Clicking a dashed edge or pressing `W` opens derivation trees, highlights premises via **Show on graph**, cycles up to five proofs, and flags stale inferences. | [USAGE.md](../USAGE.md#why-is-this-inferred) |
| Facets and Validation | `Shift+F` brushes facet distributions and emits up to 1,000 entities into `VALUES` via **Use in query**. The validation overlay badges SHACL/ShEx findings and previews fixes via **Suggest fix**. | [linked views](../specs/U11-linked-views.md#outcome), [validation overlays](../specs/U07-data-quality-and-schema-diagram.md#outcome) |

### Follow an inference

Alice is a manager. The schema makes every manager an employee and every
employee a person. Select the dashed relationship to **Person** and open
**Why?**. Choose **Show on graph** to trace both subclass steps. Check the
commit in the explanation before relying on a stored inference.

![The highlighted path from Alice Ng through Manager and Employee to Person matches the two steps in the proof.](../images/explore-why.png)

If two identifiers refer to the same resource, inspect the identity
derivation in the **Why?** drawer. For a missing relationship, see
[how to investigate an absent inference](../USAGE.md#why-is-this-inferred).

A suggested fix can become stale while its preview is open. The
[reviewed update request](../API.md#reviewed-updates-and-uploads) ties an explicit
write to the preview's dataset, branch and head. A stale review requires another
preview, even if a replacement branch starts at the same commit number.

## Maps

GeoSPARQL results open a **Map** tab rendered with MapLibre GL JS over a bundled offline Natural Earth basemap (`serve --map-style-url` overrides it; [Search guide](../search/README.md#geosparql)). CRS84, EPSG:4326, and Web Mercator decode in the browser; other CRSs convert via `POST /$/geo/convert`. Explore (`Shift+M`) and query results render located links as predicate-coloured great-circle arcs ([USAGE.md](../USAGE.md#arcs-on-the-map)).

### Embedding map

`/ui/similar/map` projects vector indexes to 2D via PCA or force layout (sampling above 50,000 entities; up to four cached projections under 1 GiB) with lasso selection into **Use in query** or **Open as graph** ([USAGE.md](../USAGE.md#the-embedding-map), [API: Embedding map](../API.md#embedding-map)).

[Follow a geographic route](../search/README.md#geosparql) or
[select a cluster of similar resources](../USAGE.md#the-embedding-map).

## History and time travel

A time slider moves Query, Explore, Schema, and Memory across retained commits, compares two commits or branch heads, plays history, and follows new commits ([USAGE.md](../USAGE.md#the-time-slider), [Storage guide](../storage/README.md#versioning-and-history)). Commit diffs render as graphs and time-lapses ([USAGE.md](../USAGE.md#commit-diffs-on-the-graph)), while History plots branch graphs alongside conflict-checked merge previews.

To distinguish a proposed edit from a committed one, compare branch heads
before merging. The [payments team example](README.md#commit-and-branch-comparisons)
shows how a change in membership appears in the results.

## Ask, GraphRAG, and agent memory

Grounded **Ask** threads, agent query handoffs, GraphRAG community views, and cited agent memory integrate into Query and Explore ([AI guide](../ai/README.md#ai-and-agents)). The Ask bar supports **Preview first**, **Run, then show**, `[n]` row citations, and follow-ups ([USAGE.md](../USAGE.md#the-ask-bar)).

Follow a citation to its row in the [Ask example](README.md#team-membership-queries).
Open the resource’s **Memory** tab to check the source of a claim and whether
another claim has superseded it. [Review memory and evidence](../ai/README.md).

## Known gaps

| Area | Current limitation |
|---|---|
| Pattern pane | `UNION`, `GRAPH`, inline `VALUES`, `MINUS` and `FILTER NOT EXISTS` stay locked as text, without a server formatting fallback. **Plan on pattern** shows completed or explained plans. |
| Graph rendering | Layout runs in the browser without server caching or binary transfer. The overview does not group by named graph. WebGL omits interactive badges, parallel predicates and self-loops. |
| Linked views and maps | Explore maps and facets read only `main`. Date facets group by year. The Pattern pane locks `VALUES` blocks from **Use in query**. |
| Embedding map | The map lacks colouring by saved Leiden communities and the `Shift+M` shortcut. It requires unrestricted access. |
| Validation | The overlay revalidates up to 1,500 drawn nodes and requires unrestricted access. It lacks quality timelines and schema diagrams. |
| Reasoning | Ask checks, empty-result diagnostics and facets read materialized inferences. They do not derive facts at query time. |
