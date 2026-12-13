---
description: Browser workspaces for SPARQL querying, visual query patterns, graph exploration, lenses, Why derivations, GeoSPARQL maps, embedding maps, time travel, branches, and AI views.
---

# Explore, query, maps, and history

Sparkles pairs its SPARQL query editor and visual pattern builder with WebGL graph exploration, analytical lenses, inference explanations, GeoSPARQL maps, 2D vector projections, commit time travel, branch merges, and grounded AI views. Return to the [Visualization overview](README.md) for the app shell and administration panels.

## Query page

The query editor provides prefix completion, browser formatting and linting, and table, graph, facet, or execution-plan views ([Querying guide](../querying/README.md#sparql-queries-and-updates)). **Options** configures branch, point-in-time reads, history slider, row limits, and reasoning (**Dataset default**, **Off**, **Materialized**, **Demand**, or **Auto**, badging derived counts from `Sparkles-Reasoning`).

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

`Alt+P` toggles the synchronized **Pattern pane** with schema-fed predicate pickers and **Plan on pattern** row-count overlays ([U08](../specs/U08-visual-query-builder.md), [U04](../specs/U04-live-query-profiling.md)). Graph results switch to WebGL past 2,000 nodes (up to 100,000), the path finder overlays shortest routes on results, and **Facets** writes brushed ranges back into the query as triple patterns and `FILTER` clauses ([USAGE: Facets](../USAGE.md#facets-and-use-in-query)).

| ![SPARQL query editor with formatting and tabular results](../images/query.png) | ![CONSTRUCT results rendered as a highlighted graph](../images/graph.png) |
|---|---|
| SPARQL editor with completion, timings, and tabular results. | `CONSTRUCT` results rendered as an interactive graph. |
| ![Query editor beside the synchronized Pattern pane](../images/pattern.png) | ![Pattern pane schema-fed predicate picker](../images/pattern-edit.png) |
| Synchronized Pattern pane beside formatted SPARQL text. | Schema-fed predicate pickers edit query edges visually. |
| ![Plan on pattern showing estimated vs actual row counts](../images/plan-pattern.png) | ![Query result graph beside weighted shortest paths](../images/query-paths.png) |
| **Plan on pattern** flags misestimates and join order. | Shortest paths weighted by edge reifiers over results. |
| ![Query Facets tab brushing values into a FILTER](../images/query-facets.png) | ![Query Options menu running Demand RDFS reasoning](../images/query-reasoning.png) |
| Brushing facets inserts triple patterns and `FILTER` clauses. | **Options** selects reasoning modes and badges derived counts. |

## Explore

Explore inspects resources, nearest vector neighbours, `text:query` hits, and nearby geographic features, opening on a class-and-predicate overview rendered with sigma.js WebGL and ForceAtlas2 (list view `L` for accessibility; Cytoscape fallback without WebGL; [U06](../specs/U06-large-graph-rendering.md), [USAGE.md](../USAGE.md#the-explore-overview)). The canvas holds 100,000 nodes under a 5,000-node draw budget (switching to WebGL past 1,000 visible nodes), collapses high-fan-out predicates (>25 edges) into paged group nodes, and filters locally via **Filters** (`Shift+G`; [scale measurements](../benchmarks/web-ui-scale/RESULTS.md)).

| Panel or overlay | Shortcut and behavior | Reference |
|---|---|---|
| Paths | `Shift+P` finds one, all, or k shortest paths with length, direction, predicate, hub, and reifier-weight filters. | [U09](../specs/U09-path-finder.md), [USAGE.md](../USAGE.md#finding-paths-in-explore) |
| Lenses | `Shift+L` maps degree, class colour, and dashed inferred edges, or runs PageRank, betweenness, k-core, triangles, WCC, Louvain, Leiden, and GraphRAG communities with **Cancel**. | [U10](../specs/U10-canvas-lenses.md), [USAGE.md](../USAGE.md#algorithm-lenses) |
| Why? derivations | Clicking a dashed edge or pressing `W` opens derivation trees, highlights premises via **Show on graph**, cycles up to five proofs, and flags stale inferences. | [USAGE.md](../USAGE.md#why-is-this-inferred) |
| Facets and Validation | `Shift+F` brushes facet distributions and emits up to 1,000 entities into `VALUES` via **Use in query**. The validation overlay badges SHACL/ShEx findings and previews fixes via **Suggest fix**. | [U11](../specs/U11-linked-views.md#outcome), [U07](../specs/U07-data-quality-and-schema-diagram.md#outcome) |

| ![Resource explorer showing local graph and properties](../images/explore.png) | ![Explore lenses encoding degree, class, and inferred edges](../images/explore-lenses.png) |
|---|---|
| Resource explorer with properties and incoming links. | Canvas lenses encode degree, class, and inferred edges. |
| ![Algorithm lenses sizing PageRank and colouring Leiden communities](../images/explore-algo-lenses.png) | ![Explore Facets brushing age and employer distributions](../images/explore-facets.png) |
| Algorithm lenses compute PageRank and Leiden communities. | Brushing facet charts filters the canvas locally. |
| ![Paths panel overlaying three shortest foaf:knows routes](../images/path-finder.png) | ![Validation overlay badging SHACL findings with fix preview](../images/validation-overlay.png) |
| Paths panel overlays numbered shortest paths. | Validation overlay badges violations and previews fixes. |
| ![Why panel showing Alice's inferred Person proof tree](../images/explore-why.png) | ![Why panel flagging stale inferences two commits old](../images/explore-why-stale.png) |
| **Why?** displays derivation trees and highlights premises. | Stale inferences carry explicit commit notices. |

A suggested fix can become stale while its preview is open. The
[reviewed update request](../API.md#reviewed-updates-and-uploads) ties an explicit
write to the preview's dataset, branch and head. A stale review requires another
preview, even if a replacement branch starts at the same commit number.

## Maps

GeoSPARQL results open a **Map** tab rendered with MapLibre GL JS over a bundled offline Natural Earth basemap (`serve --map-style-url` overrides it; [Search guide](../search/README.md#geosparql)). CRS84, EPSG:4326, and Web Mercator decode in the browser; other CRSs convert via `POST /$/geo/convert`. Explore (`Shift+M`) and query results render located links as predicate-coloured great-circle arcs ([USAGE.md](../USAGE.md#arcs-on-the-map)).

### Embedding map

`/ui/similar/map` projects vector indexes to 2D via PCA or force layout (sampling above 50,000 entities; up to four cached projections under 1 GiB) with lasso selection into **Use in query** or **Open as graph** ([USAGE.md](../USAGE.md#the-embedding-map), [API: Embedding map](../API.md#embedding-map)).

| ![GeoSPARQL results plotted on the offline MapLibre basemap](../images/map.png) | ![Explore rendering located links as great-circle arcs](../images/map-arcs.png) |
|---|---|
| GeoSPARQL results over a bundled offline MapLibre basemap. | Explore maps located edges as great-circle arcs. |
| ![Query results drawn as labelled great-circle freight routes](../images/result-arcs.png) | ![Embedding map lasso-selecting 1,171 projected shipment vectors](../images/embedding-map.png) |
| Query rows plot as labelled great-circle arcs. | Embedding map projects vectors to 2D with lasso selection. |

## History and time travel

A time slider moves Query, Explore, Schema, and Memory across retained commits, compares two commits or branch heads, plays history, and follows new commits ([USAGE.md](../USAGE.md#the-time-slider), [Storage guide](../storage/README.md#versioning-and-history)). Commit diffs render as graphs and time-lapses ([USAGE.md](../USAGE.md#commit-diffs-on-the-graph)), while History plots branch graphs alongside conflict-checked merge previews.

| ![Query time slider diffing rows between two commits](../images/time-slider.png) | ![Explore time slider highlighting added and ghost edges](../images/time-slider-graph.png) |
|---|---|
| Compare mode diffs query results across two commits. | Explore marks additions in green and removals as dashed ghosts. |
| ![Single-commit diff graph of additions and removals](../images/diff-graph.png) | ![Multi-commit diff time-lapse with running totals](../images/diff-lapse.png) |
| Single-commit diffs render as addition/removal graphs. | Time-lapse steps through commits with running totals. |
| ![Dataset branches above a commit history graph](../images/branches.png) | ![Merge preview resolving two per-triple conflicts](../images/merge.png) |
| Dataset branches displayed above their commit graph. | Merge previews resolve per-triple conflicts before writing. |

## Ask, GraphRAG, and agent memory

Grounded **Ask** threads, agent query handoffs, GraphRAG community views, and cited agent memory integrate into Query and Explore ([AI guide](../ai/README.md#ai-and-agents)). The Ask bar supports **Preview first**, **Run, then show**, `[n]` row citations, and follow-ups ([USAGE.md](../USAGE.md#the-ask-bar)).

| ![Ask page showing checked SPARQL, rows, and cited memory](../images/ask-answer.png) | ![Docked Ask drawer streaming execution and summarization](../images/ask-steps.png) |
|---|---|
| Ask answers questions with checked SPARQL and cited rows. | Docked Ask drawer streams query and synthesis progress. |
| ![Agent query handoff open with assumptions and term checks](../images/handoff.png) | ![Explore GraphRAG community overview beside its report](../images/explore-communities.png) |
| Agent handoffs open with assumptions and term checks. | Explore groups GraphRAG communities beside reports. |
| ![Communities tab treemap tinted by report status](../images/communities-map.png) | ![Memory page listing fact counts, provenance, and conflicts](../images/memory.png) |
| Communities tab renders GraphRAG hierarchies as a treemap. | Memory page tracks agent facts, provenance, and conflicts. |

![Resource Memory tab pairing provenance cards with a supersession timeline](../images/memory-facts.png)

*Resource Memory tabs pair provenance cards with a newest-first supersession timeline.*

## Known gaps

| Area | Current limitation | Roadmap |
|---|---|---|
| Pattern pane and profiling | `UNION`, `GRAPH`, inline `VALUES`, `MINUS`, and `FILTER NOT EXISTS` stay locked text blocks without server formatting fallback; **Plan on pattern** shows completed or explained plans rather than live updates. | [Items 27, 101](../ROADMAP-DETAILS.md#contents) |
| Large-graph rendering | Layouts run client-side without server caching or binary transfer, GPU rates lack GPU-runner coverage, overview omits named-graph grouping, and WebGL drops badge interaction, parallel predicates, and self-loops (validation caps at 1,500 nodes). | [Items 29, 737–739](../ROADMAP-DETAILS.md#contents) |
| Linked views and maps | Date facets group by whole years, Explore maps/facets read `main` only, and **Use in query** `VALUES` stay locked in Pattern. Embedding map omits kept-Leiden colouring, `Shift+M`, and partial-access support. | [Items 140–142](../ROADMAP-DETAILS.md#graph-interaction-ui) |
| Validation overlay and reasoning | The overlay re-validates drawn nodes instead of reading guard results, lacks partial-grant support, quality timelines, and schema diagrams. Ask checks, empty-result diagnosis, and facets read materialized inferences rather than running query-time derivation. | [Items 31, 75, 120, 121, 986](../ROADMAP-DETAILS.md#contents) |
