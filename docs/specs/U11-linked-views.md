# U11: Linked views beside the graph

> **Status:** implemented, Phases 1, 2 and 3.
>
> **Phases:** Located-entity arcs, server facets, linked graph and map selections and
> the embedding map are available, with projections on disk and a listing for restricted
> callers. The [Outcome](#outcome) records the limits, which item 1795 follows up.
>
> **User docs:** [Arcs on the map](../USAGE.md#arcs-on-the-map),
> [facets](../USAGE.md#facets-and-use-in-query),
> [the embedding map](../USAGE.md#the-embedding-map),
> [facets API](../API.md#facets) and [embedding API](../API.md#embedding-map).
>
> This is the design as written before implementation. The [Outcome](#outcome) records
> what shipped and the remaining work.

This design was written from the Sparkles code and specs: GeoSPARQL and the UI's maps
([G01](G01-geosparql/README.md)), vector search and indexes ([F04](F04-vector-search.md)), local
embeddings ([F12](F12-local-embeddings.md)), graph algorithms
([F14](F14-graph-algorithms.md)), large-graph rendering and its groups route
([U06](U06-large-graph-rendering.md)), the visual query builder
([U08](U08-visual-query-builder.md)), canvas lenses ([U10](U10-canvas-lenses.md)), the time
slider ([U01](U01-time-slider.md)), and graph and triple access control
([C12](C12-graph-access-control.md), [C12b](C12b-triple-access-control.md)). It also used
B. Shneiderman's "Dynamic Queries for Visual Information Seeking" (IEEE Software, 1994) and
Becker and Cleveland's "Brushing Scatterplots" (Technometrics, 1987) for brushing and
linking, K. Pearson's 1901 paper on principal components and the public description of
UMAP (McInnes, Healy and Melville, 2018) for projections, the MapLibre GL JS documentation
of line layers, and the WAI-ARIA Authoring Practices for the slider and listbox patterns.

## 1. Summary, goals, non-goals

The graph canvas shows how entities connect. Three other pictures of the same entities
answer questions the canvas cannot. A map shows where connected entities are. A histogram
shows how a property's values are spread, and brushing it narrows the graph to a range. An
embedding map shows which entities a model considers alike, whether or not they are linked.
Sparkles has maps of geometries (G01), vector indexes (F04) and grouping by property values
(U06), but none of these views is linked to the canvas or to each other.

This spec adds the three views and one shared selection. Selecting entities in any of them
selects them in the others, and a selection can become part of the query.

**Goals**

1. Arcs on the map for relations between located entities, from the Explore graph and
   from a query result.
2. Histograms of the literal properties of the canvas's entities, computed on the server
   for every matching entity, not only the drawn ones.
3. Brushing a histogram filters the canvas at once and can add the equivalent `FILTER`
   to the query text through U08.
4. A projection of a vector index to two dimensions, coloured by class or community, where
   a lasso selects entities and the selection becomes a `VALUES` block.
5. One selection model for the canvas, the map, the histograms and the embedding map.
6. Bounded transfers. No view moves more than its cap of points, arcs or bins to the
   browser, and larger sets arrive aggregated.

**Non-goals**

- A general charting tool. Notebooks (U05) have chart cells for that.
- Routing or geodesic analysis on the map. GeoSPARQL functions answer spatial questions.
- Training or changing embeddings. The projection reads vectors that F04 and F08 already
  keep.
- A projection of vectors that are not in an index.

## 2. User-visible behaviour

### 2.1 The shared selection

The canvas, the map, the facet panel and the embedding map read and write one selection,
a set of entity terms. A selection made in one view highlights the same entities in the
others and dims the rest. The selection bar under the toolbar names its size and its
source, such as "41 selected by the lasso", with **Clear**, **Open as graph**, which draws
the selected entities in Explore, and **Use in query**, which writes them into the query
as a `VALUES` block (§2.4). `Escape` clears it from any view.

### 2.2 Arcs on the map (Phase 1)

Explore's graph toolbar gets **Map**, which shows the drawn graph on MapLibre. Each drawn
entity with a geometry becomes a point at the geometry's point, or at its centroid for
lines and polygons. Each drawn edge between two located entities becomes an arc.

```
┌─ Explore · map ─────────────────────────────────── 84 located · 12 not ──┐
│ Arcs [ex:worksIn ☑] [ex:knows ☑] [ex:partOf ☐]   width by count ▾        │
│                                                                           │
│        ●Lyon ═══════ 14 ═══════╗                                          │
│                                 ╚═══ 6 ═══●Paris                          │
│                                                                           │
│ Not located: ex:acme, ex:beta, … (12)                                     │
└───────────────────────────────────────────────────────────────────────────┘
```

- **Arcs.** Arcs are great-circle curves, raised slightly from the straight line so that
  arcs in both directions between two places stay apart, with an arrowhead at the target.
  Arcs that cross the antimeridian are split there. Colour is by predicate, with a legend
  and a checkbox per predicate.
- **Aggregation.** When several arcs join the same pair of places, as when many people work
  in one city, they are drawn as one arc whose width and label give the count. At low zoom,
  points closer than 20 px are clustered and their arcs merged.
- **Not located.** Entities without a geometry are listed below the map, and their edges are
  not drawn.
- **Query results.** The query page's Map tab gets **Arcs** when a result has two columns
  with geometries, or two entity columns whose entities have geometries. Each row is an
  arc from the first column to the second, labelled by a third column when one is chosen.
- **Time.** The slider's compare mode marks added and removed arcs with the same tokens as
  map features, as U01 Phase 3 already does for features.

### 2.3 Facet histograms (Phase 2)

The canvas gets a **Facets** panel, shortcut `Shift+F`, beside the properties panel on a
wide screen.

```
┌─ Facets · 3,980 people ───────────────────────── [+ facet] ─┐
│ ex:age               ▁▂▅█▇▅▃▂▁   18 ━━[30 ▓▓▓▓ 45]━━ 90     │
│ ex:joined (date)     ▂▃▅▆█▇▆▅▃   2001 ━━━━━━━━━━━━━ 2026     │
│ ex:country           FR ████ 1,204  DE ███ 980  … 14 more    │
│ 1,102 of 3,980 match · [Apply to query] [Clear]             │
└─────────────────────────────────────────────────────────────┘
```

- **The set.** In Explore the set is the class of the focused entity, or the drawn
  entities when they have no single class. On the query page it is the values of a chosen
  variable of the result's query, all of them rather than the rows on screen.
- **Facets.** The panel offers the literal-valued properties of the set, ranked by the share
  of the set that has a value, from class profiles. A number or a date becomes a histogram of
  up to 40 bins of round width. A string, a language-tagged string or an IRI becomes a bar
  list of its 12 most frequent values and "other".
- **Brushing.** Dragging across a histogram selects a range, and clicking bars of a bar list
  selects values. The canvas dims the drawn entities outside the brush at once, from values
  the panel already fetched for them. Every other facet redraws for the brushed set, so the
  facets filter each other, and the count line says how many of the set match.
- **Apply to query.** On the query page, **Apply to query** adds, for each brushed facet, a
  triple that binds the property and a `FILTER` over it. It goes through U08's splices, so
  the rest of the text stays as it was, and U08's canvas shows the filter as a chip on its
  variable. In Explore, **Apply to query** opens the query page with a query for the set and
  its filters.

### 2.4 The embedding map (Phase 3)

The dataset page's Vector indexes card, Explore and the Similar page get **Embedding map**
for an index.

```
┌─ Embedding map · ex:abstractVec · 184,220 points ──── colour by [class ▾] ──┐
│  ·::.     ..:::.      PCA ▾   showing 50,000 of 184,220 · density shaded    │
│ .:::::.  ::Person::                                                         │
│   ':'      ':::'      ◌ lasso            ●Org   ●Place   ●Person   other     │
│ 312 selected · [Use in query] [Open as graph] [Clear]                       │
└─────────────────────────────────────────────────────────────────────────────┘
```

- **Points.** Each point is one entity with a vector in the index. An entity with several
  vectors under the predicate is placed at the mean of their projections. Above 50,000
  points, the map draws a density shading of all points and a sample of 50,000 on top, and
  zooming into a region fetches that region's points at full detail, at most 50,000 at a
  time.
- **Colour.** By class, by a written-back F14 community predicate, by a U10 kept Leiden run
  over the same entities, or by a literal property's facet buckets. The legend lists the
  categories with their counts.
- **Lasso and box.** Drawing a lasso or a box selects the points inside it, which become the
  shared selection. `Shift` adds to the selection and `Alt` removes from it.
- **Hover.** A point's tooltip shows its label, class and nearest neighbours from the index,
  and clicking opens the entity in Explore.
- **Use in query.** The selection becomes `VALUES ?x { … }` through U08's inline `VALUES`
  form, with the variable the person picks. Selections above 1,000 entities offer the first
  1,000 by distance from the selection's centre and say how many were left out.
- **Method.** PCA is the default. **Neighbour layout** uses the index's neighbour graph and
  places alike entities closer, which separates clusters better at a higher cost, and it runs
  as a task with progress.

### 2.5 Keyboard

| Key | Action |
|---|---|
| `Shift+F` | Open the facet panel. |
| `Shift+M` | Open the map, or the embedding map when the canvas shows one. |
| Arrow keys on a histogram | Move the focused bin. `Shift` with arrows extends the brush. `Enter` brushes the focused bin. |
| `Space` on a bar list value | Toggle the value in the brush. |
| `Tab` on a map | Move through points in order of size, and `Enter` selects one. |
| `Escape` | Clear the selection or the brush. |

Each histogram is a set of two sliders in the WAI-ARIA slider pattern for the brush's ends,
with `aria-valuetext` such as "age from 30 to 45, 1,102 entities", and a **Table** toggle
that lists the bins. The map and the embedding map have list alternatives that list the
points, arcs and clusters in view with their counts. A polite live region announces each
selection change. Colours always come with legend text, and a brush is shown by shading and
handles as well as colour.

### 2.6 The 390 px layout

The facet panel, the map and the embedding map open as full-screen tabs beside the graph,
sharing the selection bar at the bottom. A histogram is brushed by dragging its two handles,
each with a 44 px target, and a bar list by tapping values. The lasso is a one-finger draw
after tapping **Lasso**, so a plain drag still pans. **Use in query** opens the query page's
text tab.

### 2.7 Empty and error states

| Case | What the view shows |
|---|---|
| No drawn entity has a geometry | "None of these entities has a geometry", with the predicates the map looks for. |
| A set without literal properties | "These entities have no literal properties to facet." |
| A facet request over the budget | The route's `507`, and that facet shows its reason while the others stay. |
| No vector index | **Embedding map** is absent, with a link to the Vector indexes card for admins. |
| A caller whose access covers part of the dataset | **Embedding map** is absent with "Embedding maps need access to every graph" (§5). |
| A projection still being computed | A progress bar with **Cancel**, and the last projection, if any, dimmed. |

## 3. Server and API changes

### 3.1 Phase 1

Phase 1 needs no server change. Geometries come from the queries the map card already uses
(`geometryQuery` in `lib/geo.ts`), batched with `VALUES` over 200 entities at a time, and
from `POST /$/geo/convert` for geometries the browser cannot read. Arcs come from the drawn
edges or the result rows.

### 3.2 Phase 2 prerequisite, a facets route

U06's groups route already buckets a class's instances by a property's values into ranges of
round width or most frequent values. Phase 2 generalizes that code into
**`POST /$/graph/{ds}/facets`**.

```ts
type FacetsRequest = {
  within: { class: string } | { nodes: string[] }            // up to 20,000 terms
        | { query: string; variable: string };               // a SELECT whose variable gives the set
  facets: { property: string; bins?: number; top?: number }[];   // at most 6 facets, bins up to 40, top up to 12
  filters?: { property: string; range?: [Lit, Lit]; values?: Term[] }[];  // the brushes
  candidates?: boolean;                                      // also list the literal properties of the set
  at?: string; branch?: string; reasoning?: boolean;
};
type FacetsAnswer = {
  commit: number; size: number; matching: number;
  facets: { property: string; kind: "numeric" | "date" | "values";
            bins?: { from: Lit; to: Lit; count: number }[];
            values?: { value: Term; count: number }[]; other?: number; missing: number }[];
  candidates?: { property: string; share: number; kind: string }[];
  truncated: boolean;
};
```

- **Filters.** Each facet counts the set filtered by every brush except its own, which is
  what lets the facets filter each other while a facet still shows what a wider brush on it
  would add.
- **Query sets.** A `query` set runs the query once under the caller's budgets and keeps the
  distinct values of the variable. A set above 1,000,000 values is a `507`.
- **Cost.** One pass over each facet property's values for the set, through the same scans
  as the groups route. It runs under the caller's view, timeout and memory budget, through
  the query memory pool, and it shares the groups route's answer cache, keyed by branch,
  commit, view and request.

The route is added to `docs/API.md`, the route table and the OpenAPI description, and it is
in the library as the groups computation already is (`sparkles::overview`).

**Filters in the query.** The text that **Apply to query** writes is the same filter the route
applied, in SPARQL, such as `?x ex:age ?age . FILTER(?age >= 30 && ?age < 45)`, so the query's
count equals the panel's `matching`. The tests check that equality.

### 3.3 Phase 3 prerequisite, a projection route

No route returns vectors in bulk or a projection. Phase 3 adds
**`POST /$/vector/{ds}/{name}/projection`**, which computes a two-dimensional projection of
an index's vectors and keeps it.

- **Methods.** `pca` computes the two leading principal components from a sample of up to
  100,000 vectors and projects every vector onto them. It runs in the request for indexes of
  up to a million vectors and as a task above that. `neighbours` lays out the index's own
  neighbour graph, the bottom layer of its HNSW graph, with a ForceAtlas2 layout seeded by
  the PCA positions, and always runs as a task. It needs no new dependency.
- **Answer.** `GET /$/vector/{ds}/{name}/projection` returns the projection's method, commit,
  point count and bounds, a density grid of 256 by 256 cells, and up to 50,000 points as
  `{entity, x, y, class?}`. A `bbox` parameter returns the points inside a region, again at
  most 50,000, sampled evenly when there are more. `Accept: application/x-sparkles-points`
  returns the points as a dictionary of terms followed by `Float32` coordinates and `Uint32`
  class indexes, for large answers. `colour=` with a predicate returns that predicate's value
  per point for written-back communities or property buckets.
- **Keeping it.** A projection is kept in memory per index, keyed by the index's commit and
  method, at most four per server and 1 GiB in all, charged to the server memory pool. It is
  about 12 bytes per vector, so ten million vectors take 120 MiB. A projection older than the
  index's commit is served with `stale: true` until a new one is computed. Projections are not
  written to disk in this spec (§10).

The routes need `read`. They are added to the `whole_dataset` list with `/$/vector/{ds}`, so a
caller whose access covers part of the dataset gets `403`, for the reason of §5. They are
added to `docs/API.md`, the route table, the OpenAPI description and `/metrics`.

## 4. Limits and budgets

| View | Cap |
|---|---|
| Map | 20,000 points and 20,000 arcs before aggregation, the `MAX_DRAWN` of `ResultMap`. Geometry lookups in batches of 200, four in flight. |
| Facets | 6 facets, 40 bins or 12 values each, sets of up to 1,000,000 entities, one request per brush change after a 200 ms pause. |
| Embedding map | 50,000 points per answer, a 256 by 256 density grid, 1,000 entities in a `VALUES` block. |
| Selection | 20,000 entities. A larger lasso selects the first 20,000 by distance from its centre and says so. |

## 5. Access, coverage, branches and past states

The map and the facets read under the caller's view. Geometry lookups are ordinary queries,
and the facets route computes over the view as the groups route does, so counts never include
hidden triples, and `missing` counts entities whose value is hidden as entities without a
value.

The embedding map is different. A vector index holds the vectors of every entity in the
dataset, and F04 builds it without regard to views. A point in the projection would reveal
that an entity exists and what it is like, even when the caller cannot read its triples. The
projection routes therefore follow the vector status routes and answer `403` to a caller whose
grants or protections cover part of the dataset, and the UI does not offer the map to them.
Serving a projection filtered by view is open question 1. The class colouring reads the class
of each point under the caller's view, which for an unrestricted caller is the whole dataset.

Facets and the map read at the canvas's `at` and branch, and move with U01's slider. Vector
indexes answer at the head only, and F04 falls back to exact scans at past states, so the
embedding map is offered at the head of the branch that holds the index, and at other states
it says "The embedding map shows the head".

## 6. Architecture

| Part | Where |
|---|---|
| Shared selection | `ui/src/lib/selection.svelte.ts` (new) |
| Arcs, great circles, aggregation | `ui/src/lib/arcs.ts` (new), and a line layer in `MapView.svelte` |
| Explore map tab, result arcs | `routes/explore/+page.svelte`, `ResultMap.svelte` |
| Facet panel, brushes, filter text | `ui/src/lib/components/FacetPanel.svelte` and `ui/src/lib/facets.ts` (new) |
| Facets route | `sparkles-server`'s graph module beside the groups route, and `sparkles::overview` |
| Embedding map | `ui/src/lib/components/EmbeddingMap.svelte` (new), drawn with WebGL points through sigma's node programs as `LargeGraphView` does |
| Projection routes | `sparkles-server`'s vector module and `sparkles-core`'s vector index code |
| Apply to query and Use in query | U08's splices in `ui/src/lib/pattern.ts` |

## 7. Phases

1. **Phase 1.** The shared selection, arcs on the map for the Explore graph and for query
   results, aggregation and clustering, and the list alternative. No server change.
2. **Phase 2.** First the facets route. Then the facet panel, brushing with cross-filtering,
   dimming on the canvas, and **Apply to query**, which needs U08 Phase 2's splices.
3. **Phase 3.** First the projection routes with PCA, then the embedding map, colouring, the
   lasso, **Use in query**, which needs U08 Phase 3's inline `VALUES`, and the neighbour
   layout.

## 8. Acceptance examples

- **A1. Arcs.** With ten people located in Lyon and four in Paris who all `ex:worksIn` an
  organization in Paris, Explore's map draws one arc from Lyon to Paris labelled 10 and the
  Paris people as a local cluster.
- **A2. Result arcs.** A `SELECT ?from ?to` over two geometry columns draws one arc per row,
  and a route across the antimeridian is split there.
- **A3. Facet counts.** For 3,980 people with ages from 18 to 90, the age facet's bins sum to
  the people with an age, and `missing` equals those without one.
- **A4. Cross-filtering.** Brushing ages 30 to 45 changes the country facet's counts to those
  of the brushed people, and the age facet keeps its own counts.
- **A5. Round trip.** After A4, **Apply to query** adds the triple and filter of §3.2, the
  query's count equals the panel's `matching`, and the rest of the text is byte-identical.
- **A6. Projection.** For an index of 10,000 vectors in three separated clusters with
  classes, the PCA projection's points of each class fall in three regions that a lasso can
  separate, and the class colouring matches the classes.
- **A7. Lasso to VALUES.** Lassoing one region selects its entities in the canvas, and **Use in
  query** writes a `VALUES` block with those entities, up to 1,000.
- **A8. Restricted caller.** A caller whose grants hide one graph gets `403` from the projection
  routes and sees no **Embedding map**, while the map and the facets work and their counts
  leave out the hidden graph.
- **A9. Frame time.** The embedding map with 50,000 points and density shading pans at 30
  frames per second or more on the reference machine of U06 A2, and a lasso over 20,000
  points updates the selection within 100 ms.
- **A10. Keyboard and phone.** A4 can be done with the keyboard alone, and at 390 px with taps
  alone, without horizontal scrolling.

## 9. Testing

- **Rust.** The facets route against SPARQL `GROUP BY` queries over the same data, for each
  set kind, cross-filtering, missing values, round widths, limited views and budgets. The
  projection's PCA against a reference computation on a fixed sample, the neighbour layout's
  determinism with a seed, the density grid, `bbox` answers, the binary format, the memory
  bound, staleness after a commit, and the `403`.
- **Router.** Both routes' parameters, their `400` and `507` answers, OpenAPI equality, and
  the `whole_dataset` rule for the projection routes.
- **Vitest.** `lib/arcs.ts` for great circles, the antimeridian split, offsets for arcs both
  ways and aggregation. `lib/facets.ts` for brushes, filter text and the equality with the
  route's filters. `lib/selection.svelte.ts` for selection sync and caps.
- **Playwright against the mock server.** A1, A2, A4, A7 and A10, and the empty states, with
  the mock serving facet and projection answers.
- **Playwright against a real server.** A1, A3, A5, A6 and A8.
- **Performance.** A9 in the performance project of U06.

## 10. Open questions

1. Whether a projection should be served to callers with partial access, filtered to the
   entities they can read. The filtering is cheap, but the positions of visible points were
   computed with hidden vectors, which reveals a little about them. *Resolved.* Such a caller
   gets a projection computed from the vectors it reads and no others, as the
   [Outcome](#outcome) describes.
2. Whether projections should be written to disk beside the index, which would need a
   versioned file and a refusal of unknown versions, so a restart does not recompute them.
   *Resolved.* They are, as [Projections on disk](#outcome) in the Outcome describes.
3. Whether facets should also offer counts of IRI-valued properties by the class of the value,
   such as "works for an Org in France", which needs a join per facet.

## Provenance

This record preserves design sources, licensing and adoption decisions at the
stages recorded below. Delivery statements in the record are historical. Current
capabilities and remaining work are described by the spec status and Outcome.

- **Spec:** [`U11-linked-views.md`](U11-linked-views.md), written on 2026-10-23 independently from:
  - B. Shneiderman, "Dynamic Queries for Visual Information Seeking", IEEE Software, 1994,
    and R. A. Becker and W. S. Cleveland, "Brushing Scatterplots", Technometrics, 1987;
  - K. Pearson, "On Lines and Planes of Closest Fit to Systems of Points in Space", 1901,
    and the public description of UMAP by L. McInnes, J. Healy and J. Melville, 2018;
  - the MapLibre GL JS documentation of line layers and the WAI-ARIA slider and listbox
    patterns;
  - the Sparkles code (`MapView`, `ResultMap`, `lib/geo.ts`, the groups route, the vector
    index) and specs C12, C12b, F04, F12, F14, G01, U01, U06, U08 and U10.
- **Implementation:** not built. No new dependency is planned. The map uses MapLibre GL JS
  and the embedding map uses sigma.js, which the UI already ships.
- **Rejected:** none recorded. The spec's open questions keep the alternatives for access
  and storage open.

## Outcome

Phase 1 shipped on 2026-10-23 under [ROADMAP](../ROADMAP.md) item 107, with no server
change. Phases 2 and 3 shipped on 2026-10-24, and their sections below describe them. Item
1795 holds the follow-ups.

**Selection.** `ui/src/lib/selection.svelte.ts` holds one selection of entity terms, keyed
by their SPARQL form, with the name of the view that made it. It keeps at most 20,000
entities, keeps the first ones given when a larger set arrives, and counts the rest so that
the selection bar can say so. The map and Explore's graph canvas read and write it. A click,
or `Enter` on a focused marker, selects the entities the marker or arc stands for. `Shift`
adds them and `Alt` removes them. A click on a node of the canvas selects that node. The
selection bar under the toolbar names the count and the source and has **Clear** and, in
Explore, **Open as graph**, which draws up to 1,500 selected entities as nodes and expands
the first 25 of them. `Escape` clears the selection from any view that has no dialog or
field open. The canvas dims the nodes outside the selection and the edges that do not join
two selected nodes, and the map dims its markers and arcs and draws the selected ones again
in the accent colour. Phase 1 offered no **Use in query**, and the query page's graph views did not
read the selection, so a selection made on a result's map ended when the Map tab closed.
Phase 2 added both, as its section says.

**Arcs.** `ui/src/lib/arcs.ts` is a pure module that the maps feed with places and links.
An arc is the great circle between two positions, raised toward the left of its direction by
12 percent of its length, and by 7 percent more for each further predicate between the same
two markers, so that the arcs of the two directions stay apart. An arc that crosses the
antimeridian is cut there into two parts that end on it at one latitude. The arrowhead sits
the marker's radius and 8 px before the end of the arc, so that the marker does not cover it.
Places within 20 px of the seed of a cluster at the current zoom merge into one marker, in
the order the places were given, so that the same input always gives the same markers. The
links between places of one marker are counted on the marker and not drawn. The remaining
links merge by marker pair, direction, predicate and change into one arc whose width is
`1.6 + 2.2 log2(count)` pixels up to 14, with the count as its label, or the caption of its
single link when a result names a labelling column. Colours come from an eight-colour
palette by predicate, and arcs added or removed between two states of the time slider use
the same tokens as map features, green and a plus sign, red, dashed and a minus sign. The
layout is recomputed when the map stops moving, because it depends on the zoom.

**Places.** `ui/src/lib/locate.ts` finds the position of an entity with the routes of the
map card, an own geometry literal, a geometry reached through `geo:hasGeometry` or
`geo:hasDefaultGeometry`, or WGS84 latitude and longitude. One query with a `VALUES` block
asks for 200 entities, four requests run at once, and the first literal that can be drawn
stands for an entity with several. The row limit of a batch is shared by its entities, so
when an answer comes back full, the entities it has no row for are asked again in a batch of
their own. A line or a polygon stands at its centroid, weighted by
length or area with holes taken out. The queries run through `api.select` on the dataset and
branch of the page, at the `at` of the slider or of the result, and under the caller's
view, so an entity whose geometry the caller may not read is simply not located and is
listed under the map. The map never asks for relations. Explore's arcs are the edges the
graph already holds, and a result's arcs are its own rows.

**Maps.** Explore has **Graph** and **Map** beside its toolbar's other buttons, and
`Shift+M` toggles them. A result with two geometry columns, or with two entity columns, has
**Points** and **Arcs** on its Map tab, with **From**, **To** and **Label** columns. A
result with entity columns and no geometry column gets the tab only when a lookup of its
first 200 entities finds a geometry, so a result of plain resources does not grow a useless
tab. The bundled basemap has no glyphs, so counts, labels and arrowheads are canvas images
that MapLibre asks for by name when a layer needs one. Tab walks the markers in view,
largest first, `Enter` selects one and a list of the markers and arcs in view below the map
is the alternative for a screen reader and for taps. At 390 px the controls are 44 px
targets, the map takes the page's width and the page scrolls to the details below it.

**Caps.** A map draws 20,000 places and 20,000 links. A result of more rows reads the first
20,000, and a map of more places keeps the first 20,000 and leaves out the links that end in
the others. Both say so under the map. Clustering wraps at the antimeridian, so places at 179 and -179
degrees merge when they are within 20 px across the seam.

**Tests.** The Vitest suites for `arcs.ts`, `selection.svelte.ts`, `locate.ts`,
`result-arcs.ts` and the centroid and lookup query of `geo.ts` cover great circles, the
antimeridian split, the bow in both directions, clustering at several zooms, aggregation,
the caps, the cap and counts of the selection, batching and failure of lookups. The
Playwright suite `ui/tests/mock/arcs.spec.ts` runs A1, A2 and the keyboard and phone parts
of A10 against the mock's `flows` dataset, with the empty state, a caller who cannot read
the people's geometries, a past state, a branch and the 390 px layout. The mock runs real
SPARQL through Oxigraph, but not Sparkles' engine, so A1 against a real server is not
automated.

**Measurements.** `ui/tests/mock/arcs-perf.spec.ts` draws 20,000 distinct arcs between 300
places from one query and pans the map for 90 frames. Headless Chromium draws with WebGL in
software, so the frame times are an upper bound for a machine with a GPU. The run below
was repeated three times on a 16 thread laptop that was also building other work, with a load
average between 20 and 40, and the table gives the median of the three means.

| View | Arcs drawn | Layout | Mean frame while panning |
|---|---|---|---|
| World, 27 clusters | 425 | 8 to 16 ms | 42 ms, about 24 frames per second. |
| Zoom 3.5, 300 clusters | 20,000 | 160 to 210 ms | 144 ms, about 7 frames per second. |
| Zoom 8, 300 clusters | 20,000 | 120 to 185 ms | 16.6 ms, 60 frames per second. |

The slow case is 20,000 distinct arcs drawn at once under software rendering, which a result
seldom reaches because arcs between the same two clusters merge into one. A result with a
few hundred distinct cluster pairs pans at the world row. The layout figure is the time to
cluster the places and aggregate the links after a zoom, and it is the same work on a machine
with a GPU.

**Limits.** The explicit frame-rate gate of this spec, A9, belongs to the embedding map of
Phase 3. The frame times above were measured in software rendering on a busy machine and
are not a published figure. The layout of 20,000 distinct arcs runs on the main thread and
takes about 100 to 220 ms, which is felt as a pause after a zoom, and moving it to a worker
is a later option. Explore's map follows the branch selected in Explore. In compare mode with a branch, the nodes that only the other branch
had are listed as not located. On the query page, the entities that only removed rows use are
located at the state of the left side, and an entity that moved between the two states is
drawn at its current position. The lookup that offers the Map tab to a result of plain
resources does not run while the time slider is open, because it would be one more read of
every state the slider visits, so such a result gets the tab once the bar is closed. Colours are read from the theme when a map opens, so
a change of theme shows at the next map. Markers at one position stay merged at
every zoom, and there is no spiral that opens them.

### Phase 2

**The route.** `POST /$/graph/{ds}/facets` is `sparkles::overview::facets_at`, beside the
groups computation, and `ds.graph().facets` in the library. Like the groups route, every
count is a SPARQL query run under the caller's options, so the view, the budgets, the
deadline, the memory pool and the cancellation apply to each, and the answers share the
groups route's cache under a key that adds the request's prefixes and base. A class set is
`?s rdf:type <C>`, a node set is a `VALUES` block, and a query set nests the parsed
`SELECT`, written back out by spargebra with every IRI in full, inside two subqueries, so
that its variables never meet those of the counts. A query set may not have `FROM`, and
it runs again inside each count instead of being kept, which the cache softens. A brush is
`FILTER EXISTS { ?s <p> ?f . FILTER(…) }`, and its inner condition is the text that
**Apply to query** writes, `?v >= a && ?v < b`, `YEAR(?v) >= a && YEAR(?v) < b` or
`?v IN (…)`, so the distinct count of the applied query equals `matching`, which the router
tests and the real-server Playwright test check. A histogram's bin of a value is the sum of
`IF(?x >= e, 1, 0)` over its inner edges, written as the same literals as the filters, so a
value on an edge falls in the same bin in both. The route sizes the set first and answers
`507` with the rows budget above 1,000,000 entities. A facet whose own queries exceed a
budget carries an `error` with the budget's name while the others stay, and a budget
exceeded while the set is counted answers `507` for the whole request.

**Decisions where the spec left room.** A literal of the spec's request and answer is a
JSON number, and a date facet counts the calendar year of `xsd:date`, `xsd:dateTime` and
`xsd:dateTimeStamp` values, in round widths of whole years. A facet and a brush may name
their `kind`, which the route otherwise tells from a sample of 500 values, numeric or date
when nine in ten of them are. The ranges and the bar list's values are computed over the
whole set, not over the brushed set, so that a histogram keeps its bins while others are
brushed, and a request can hand back the `edges` or `bars` of an earlier answer with the
facet's `kind`, which skips the two queries that find them. `missing` counts the entities
without a value of the facet's kind, and `other` the entities whose values are all outside
the bar list. The branch and reasoning are query parameters, as on the groups route, and a
`branch` or `reasoning` member of the body is a `400`. The candidates come from the
properties of the first 1,000 entities of the set rather than from class profiles, since a
node or query set has no class, and leave out the label properties, the class of a class
set and properties whose values are nearly all different. IRI-valued properties are
candidates too, as bar lists with their labels. `truncated` says that the candidates came
from a sample smaller than the set or were cut to 40.

**The panel.** `ui/src/lib/components/FacetPanel.svelte` draws the facets and
`ui/src/lib/facets.ts` holds the requests, the brushes, the filter text and the test of a
drawn entity's values. The panel asks for the candidates, opens the first three and asks
for about twice the square root of the set's size in bins, from 8 to 40. A brush change is
counted after a 200 ms pause, with the frames of the earlier answer, and a newer request
aborts the older one. The count line says "Counting…" until the answer for the current
brushes arrives. Faint bars behind a histogram show its counts while no other facet is
brushed. A histogram is a focusable group with a cursor, where the arrows move, `Shift`
with an arrow brushes from the anchor, `Enter` brushes the cursor's bin and `Escape`
clears, and below it two handles follow the WAI-ARIA slider pattern with the brush and its
count as `aria-valuetext`. **Table** lists the bins, and a bar list's values are toggle
buttons. A polite live region announces each count.

**Explore.** The panel counts the instances of a class of the selected entity, or the drawn
entities, and **Count** picks one when both apply. The default is the class when the entity
has exactly one, else the drawn entities. To dim the canvas, the panel reads the values of
each brushed property for the drawn entities, 200 to a query, keeps them per property and
`at`, and hands the entities every brush keeps to the shared selection with the source "the
facets". The canvas and the map then dim the rest as they do for any selection. **Apply to
query** opens a new Query tab with a query for the set, a triple and a `FILTER` per brush,
and the labels. `&facets=1` in the address keeps the panel open, and `Shift+F` toggles it.

**The query page.** A `SELECT` result has a **Facets** tab whose panel counts the values of a
chosen variable of the query that ran. The default is the column with the most IRIs,
read from the result alone, so the selection that the brushes make never moves the facets
to another column. **Apply to query** edits the editor's text through
U08's edits, an `add-many` of one triple per brush in the `WHERE` group itself, never in
an `OPTIONAL` that holds a triple of the variable, followed by a `filter-add` per brush,
made one after another with a parse between them. Each step must parse strictly and pass
U08's R3 check, or nothing is changed, and the composed change goes to the editor as one
undoable edit. A new variable takes the property's local name and a number when any
variable token of the text has that name, including those that only a filter or a modifier
names. A brush written inside the `WHERE` group filters before the query's own result
boundary, so **Apply to query** refuses a query with `LIMIT`, `OFFSET`, `GROUP BY` or
`HAVING`, and a variable that no triple of the `WHERE` group or of a plain group nested in
it binds, and says why. A
variable bound only inside an `OPTIONAL`, a subquery, `BIND` or `VALUES` may be unbound in
some rows, where the brush's triple would bind it to other entities. The editor's text and tab are read again after the parser loads, and a change made
in between cancels the edit. The panel reads with the result's `reasoning=false` when the
result was read without inferences. The result entities of the chosen variable that every
brush keeps become the shared selection, so the graph and map tabs dim the rest. A brush
that keeps none of them leaves an empty selection that stays active, so that the views dim
every entity rather than none, and the selection bar reads "None selected by the facets".
The graph views now read and write the shared selection. The canvas dims what the
selection does not hold, the WebGL view rings the selected nodes, and a click on a node
selects it. The selection lasts across the result's views and ends with the next run, so
the result map no longer clears it when its tab closes, and its own selection bar gave way
to the page's.

**Use in query.** U08 Phase 3's inline `VALUES` was not built, so Phase 2 added a `values-add`
edit to `ui/src/lib/pattern-edits.ts`. It writes `VALUES ?v { … }` as the first item of the
`WHERE` group, six terms to a line in a long block, and R3 checks that the only change is
that one block. U08 Phase 3 has since given the block a panel on the Pattern canvas. The selection bar's **Use in query** takes the first 1,000 selected IRIs in the
order they were selected, since only the embedding map has a centre to measure distance
from, and says how many were left out. On the query page it binds the variable chosen
beside the button. The choice follows the result column that holds the most selected
entities until the person picks a variable, and follows it again once the selection is
cleared. In Explore it opens a new query of the entities and their labels.

**Tests.** The router tests in `crates/sparkles-http/src/graph/facets_tests.rs`
compare every bin with a SPARQL count of the same range (A3), check cross-filtering against
a `GROUP BY` over the brushed people (A4), the count of the applied filter text against
`matching` (A5), date and bar list facets, handed-back frames, node and query sets with
their errors, candidates, the request checks, a facet over its budget, the `507` and the
`408`, a handed-back bar list that keeps its zero bars, and a query set that projects the
helper variable's name. `router_tests::auth::overview` runs A8's part for the facets: a caller limited to
one graph counts its half, a protected predicate counts as missing and offers no
candidate, and a grant of the info endpoint gets `403`. The Vitest suite `facets.test.ts`
covers the filter text, the bins, the toggles, the test of drawn values, the requests and
the variable names, numbers without exponents, and against the browser module Apply to
query and Use in query, with the original text kept byte for byte, variables that only a
filter names and the refused query shapes. `selection.test.ts` covers an empty selection
that stays active. The Playwright suite `ui/tests/mock/facets.spec.ts`
runs A4 and the keyboard part of A10 in Explore, a bar list, the table, Apply to query from
Explore and from the query page with the count of the applied query, Use in query from a
result map's selection and the variable that follows it, the selection reaching the
graph tab from a map and from the query page's facets, the empty state and A10 at 390 px
with taps. The mock counts the facets with the route's queries through oxigraph.
`ui/tests/e2e/facets.spec.ts` runs A3 and A5 against a real server.

**On a phone.** At widths up to 760 px, opening the facets in Explore shows a tab list,
**Views of the entities**, with **Graph**, **Map** and **Facets**. The **Facets** tab fills the
screen below the page's headers. The canvas stays mounted while another tab is open, so the
layout, the camera and the selection are kept, and one selection bar stays at the bottom of all
three tabs. The arrow keys, `Home` and `End` move between the tabs, which are 44 px high.
Closing the facets brings the toolbar back and returns the focus to the button that opened
them.

**Limits.** Explore refines short date spans to monthly counts of distinct entities.
Query result facets retain year bins. A query set runs again inside each of
the route's counts, which costs one run of the query per count until the answer is cached,
and the route was not measured on a set near its 1,000,000 cap. The candidates are an
estimate from 1,000 entities. Explore's facets and map share the selected branch. Explore's
facets count with the reasoning mode that the Query page and Ask share, their header has its
selector, and a badge names a mode other than the dataset's default. A change of mode clears
the brushes. Brushes on several values of one property use `IN`, which compares literals by
value where the bar list counts terms, so two spellings of one number would count apart
but filter together. Open question 3, facets of IRI values by the class of the value, is
still open. The panel keeps its brushes while it stays open on one set. In Explore a new
set, such as another class or a change to the drawn entities when they are the set,
clears the brushes, and on the query page the brushes end when another tab of the result
opens, while the selection they made stays. **Apply to query** on the query page cannot
keep the counts of a query with `LIMIT`, `OFFSET`, `GROUP BY` or `HAVING`, so it refuses
those queries rather than wrapping them in a subquery. The library call
`ds.graph().facets` is bound in Python as `Dataset.graph.facets`, and `bindings.toml`
marks the Node.js and JVM bindings as planned.

### Phase 3

**The routes.** `POST /$/vector/{ds}/{name}/projection` computes a projection of an index
and keeps it, and `GET` on the same path answers the kept one. The core is
`crates/sparkles-core/src/vector/projection.rs`, reached through
`Store::vector_projection` and the library call `ds.indexes().vector().projection`, and the
server part is `crates/sparkles-runtime/src/projection.rs`. PCA learns its two axes from at
most 100,000 vectors by randomized subspace iteration, a block of eight directions refined
over eight rounds and then diagonalised by Jacobi rotations, and projects every vector onto
them. Under the cosine metric the vectors are normalised first. An entity with several
vectors sits at the mean of their projections. A PCA of up to a million vectors runs in the
request with the request's timeout, and a larger one runs as a `vector-projection` task
that the 202 answer names with a `Location` header. The neighbour layout always runs as a
task. It starts from the PCA positions and runs a force layout over the bottom layer of the
index's HNSW graph, with springs along the links and a repulsion from the mass of the cells
of a grid, for 100 rounds by default. It is a simplified ForceAtlas2 that needs no new
dependency, and it gives the same positions for the same seed. Its edges include the links
of nodes that the live layer added to the graph after its build, as far as the snapshot
holds their rows, so an entity inserted since is pulled toward its neighbours as well. A
task can be cancelled by anyone with `read` on the whole dataset, which is who can start
one, and a request's projection stops when its client goes away. An index created before
its predicate had any vector finds the predicate in the snapshot, so the vectors inserted
since are projected. The choice between the request and a task counts the vectors inserted
since the index's base as well as the base rows.

**The answer.** `GET` returns the method, the commit and generation, `stale`, the counts,
the bounds, the variance the two PCA axes explain, a 256 by 256 density grid of every entity
in the region as base64 `Uint32` counts, the classes with their counts, and up to 50,000
points. A `bbox` parameter answers one region and `limit` lowers the cap. When a region holds
more entities than the cap, the answer keeps those of lowest priority, a hash of each subject
fixed when the projection is built, so the sample is even, it stays the same between
requests, and a zoomed region keeps the points the whole view showed. `colour=` names a
predicate whose first object per entity is returned as an index into a list of values with
their counts. `Accept: application/x-sparkles-points` returns a binary answer that starts
with the magic `SPKPTS`, a zero byte and the format version 1, then the length and text of a
JSON header, the entities joined by newlines and padded to four bytes, `Float32` x and y
pairs, `Uint32` class indexes and, with `colour=`, `Uint32` value indexes, where
`0xFFFFFFFF` means none. The UI refuses any other version and says to update it. A class is
the first `rdf:type` of an entity in the store's order.

**Keeping projections.** The server keeps at most four projections and 1 GiB of them, the
least recently used dropped first. The query memory pool pays for the computation before
it allocates. The store computes an upper bound of the working memory from the same
snapshot and build that the computation then reads, counting the rows, the sample, the
PCA's blocks and its accumulators, which it keeps to one per thread by splitting the
sample into one part per thread, the points and, for the neighbour layout, the copy of the
live layer and the edges, and passes it to an admission callback. The layout copies only
the live nodes of pairs the snapshot inserted, so a live layer that grew after the
admission cannot make the copy larger than what was admitted. In the
request the callback charges the request's admission grant, and the charge lives in the
blocking worker, so it stays paid for while a computation whose client went away runs to
its next cancellation check. A task waits in the pool's queue for a grant of its own,
since it may start before the request that started it lets go of its admission grant, and
hands that grant to the kept projection, which gives back all of it but the projection's
own bytes. The bytes are charged and not only granted, because the pool clamps a grant to
its capacity, so a computation larger than the pool answers `507` before it reads a
vector. A kept projection
and its grant are one shared value, so a reader still answering from a projection that was
just replaced keeps its memory paid for until it is done. A projection is keyed by the
dataset, the branch, the index and the method, and it also records the predicate,
dimension and metric of the build it read, so an index replaced under the same name
forgets it. PCA copies no part of the live layer, which only the neighbour layout reads. A projection takes 24
bytes per entity, not the 12 the spec estimated, because each point keeps its subject's id
and its sampling priority beside its coordinates and class, so ten million entities take
about 230 MiB. That is memory spent so that a region and its sample are answered without a
second pass over the index. A kept projection also holds the store snapshot it was built
from, so its class and colour lookups read the state it projected, and that snapshot keeps
one older generation alive until the projection is replaced or dropped. `stale` is true once
the dataset has any commit after the projection's, which is more cautious than the index's
own commit and costs a recompute after writes that leave the vectors alone. `/metrics`
reports `sparkles_vector_projections` and `sparkles_vector_projection_bytes`. Both routes
need `read`. The rate limiter counts them as queries.

**Restricted callers.** This replaces the `403` of §3.3, §5 and A8. A caller whose grants or
protections cover part of the dataset gets a projection computed from the vectors its view
through the query endpoint reads, which answers open question 1 without its leak. The store
binds the view to the head, takes the snapshot without the triples the view hides and skips
the rows of graphs it does not read, before the PCA's sample is drawn, so the axes, the
positions, the counts, the classes and the `colour=` values depend on nothing hidden.
Filtering the points of a full projection was rejected, because their positions depend on
every vector. The neighbour layout answers `403`, since the HNSW links were chosen among all
vectors. The computation always runs in the request, because a task is listed to other
callers of the dataset. A kept projection is keyed by the view's graphs, its protections and
the exemptions of its guards at the snapshot it read, so two callers share one only when they
read the same quads. It is answered only while the head is at its commit, and a later `GET`
gives `404` instead of `stale: true`, because a commit may put an entity under a protection.
An index that is missing, still being built or without a readable vector gives one and the
same `404`. The view is prepared under a `Preparation` with a pool grant of its own, which
admits the bound policy, the mask, the set of readable graphs, the view's key, the set of
deleted vectors and the computation before each is allocated. The projection retains the
credit of what it keeps, the text of the cache's key included, and the grant returns to the
pool when the last reader drops it. Kept projections, of views or of the whole dataset, stay
within the pool less one initial grant, so that they never lock out the request that would
evict them. A pool no larger than an initial grant therefore keeps none and answers `507`.
The wait for a view's grant is bounded by the request's deadline, which answers `408`. A
refusal for lack of memory is one `507` that names no size, because hidden quads count among
the bytes. The preparation's cancellation and deadline stop the guards, the mask, the
counting of the rows and their collection. The evidence configuration is pinned with the head
before the mask is built, and the key is computed from the same pinned head and the same bound
policy, so a configuration that changes meanwhile gives another key. The cost is
one computation per distinct view instead of one per index, and the views share the four kept
projections with everyone else. `GET /$/vector/{ds}` still answers `403`, because its counts
cover every vector. `GET /$/vector-projections/{ds}` lists the indexes a caller can project
instead, with the methods open to it, which include the neighbour layout only for an index with
an HNSW graph. For a restricted caller it names an index only when the view reads a vector that
the projection would hold. One function decides for both whether an inserted value is a vector
of the index's dimension, so the listing and the `404` of the projection agree, and an index that is hidden, being built or failed is left out in the same
way. It binds the view under the same `Preparation`, on the request's own grant, and gives no
counts. It stops at the first readable vector of each index, so an index whose rows are all hidden
is read through on every request, which item 1795 follows up.

**Projections on disk.** Open question 2 is decided for writing them. A projection of the whole
dataset is a derived file, `gen-NNNN/vectors/<index>.<method>.spkp`, written and read by
`crates/sparkles-core/src/vector/projection_file.rs`. It starts with the magic `SPKPROJ\0`
and the format version 1, then a JSON header, the columns and a CRC-32 of everything before
it. The header records the dataset, the branch, the generation, the commit with its time and
counts, and the predicate, metric and dimension of the index. A file is used only when all of
them match the head, because the subjects are ids of one state's vocabulary and commit numbers
repeat between copies of a dataset. The reader refuses an unknown version before it reads
further, and it checks the file's length against the header's counts before it allocates. An
unusable file is left in place, `sparkles check` reports it as a warning, and the next
projection replaces it. The file is written to a temporary name, synced and renamed. A write
that fails is logged and does not fail the request, since the projection is already in memory.
A `GET` that finds no kept projection opens the file once. It compares the header with the head
and the index, then takes a grant of the pool for the header's counts, and then reads the
columns from the same descriptor, so a file renamed over the path meanwhile is not read under
that grant. The request's cancellation and deadline are checked between pieces of 8,192 values
and before the result is kept, and they end the request without counting as damage.
`sparkles check --full` applies the same rules to the columns in pieces and keeps none. Dropping the index or replacing it with a
rebuild removes the file, and compaction removes it with its generation. A branch neither
writes, reads nor removes one, before or after a compaction unlinks it from its base, and
dropping a vector index on a linked branch leaves the base's index file. Restricted callers,
branches, linked datasets and in-memory stores write none, and backups and replicas do not
carry it. A stale projection is not served from disk after a restart, and a restricted caller
is never answered from a file.

**The map.** `/ui/similar/map?ds=…&index=…&method=…&colour=…` is
`ui/src/routes/similar/map/+page.svelte`, and `ui/src/lib/components/EmbeddingMap.svelte`
draws the points with WebGL through sigma, as `LargeGraphView` does, over a canvas of the
density shading and under a canvas that draws the lasso or the box. `ui/src/lib/embedding.ts`
reads the binary format and holds the shape tests, the legend, the numeric ranges and the
order of a large selection. The page computes a PCA when no projection is kept, follows a
task with a progress bar and **Cancel** while the last projection stays dimmed, and offers
**Recompute** with a **Stale** badge. The camera's frame is the whole projection's bounds, so
a region's answer replaces the sample without moving the view. Zooming below 80 percent of
the bounds of a sampled projection fetches the region in view with a margin of a quarter on
each side, and zooming back out fetches the whole projection again. A lasso in a sampled view
selects at once from the drawn points and then fetches the shape's bounding box and selects
every entity inside the shape. A selection above 20,000 entities keeps those nearest the
centre of what was drawn. The colour is the class by default, or a predicate's values, with
the eight largest categories in the legend and the rest as "other", and numbers with more
than eight distinct values in up to five ranges of equal count. Points outside an active
selection are drawn in their own colour mixed most of the way into the background, so the
map keeps its shape. Hovering a point waits 400 ms and then shows its label, class and five
nearest neighbours from `spk:vectorSearch`, and a click opens it in Explore. **Use in query**
opens a new query of the selected entities and their labels, the 1,000 nearest the
selection's centre, and **Open as graph** opens Explore with `selection=1`, which draws the
shared selection. **List** shows the first 200 points in view with a checkbox each. `L` and
`B` toggle the lasso and the box. At 390 px the pointer modes give way to a **Lasso** toggle.
The dataset page's index cards, Explore's graph toolbar and the Similar page link to the map,
Explore when the caller can project an index, and the Similar page when it can read the vector
status.
When the query page reads a past state, the map says that it shows the head.

**Decisions where the spec left room.** The spec's `{entity, x, y, class?}` points carry a
`colour?` index as well, and the class list rides in the header rather than per point.
Colouring by a written-back community predicate works through `colour=`. **Leiden
communities** under **Colour by** starts a view-only Leiden run of U10 at the projection's
commit, over every relation, typed predicates or a stored projection, and reads the
communities of the drawn entities from the kept result, again for each region. The run is the
map's own rather than one chosen in Explore's lens menu, and since the server keys a kept run
by its request, equal settings share one. The address keeps the settings.
`ui/src/lib/embedding-communities.svelte.ts` holds the state and
`ui/src/lib/components/CommunityControls.svelte` the controls. On the embedding map `Shift+M`
toggles this colouring, and in Explore it keeps toggling the geographic map. §2.5 asked for it
to open the embedding map when the canvas shows one, which no canvas does. The page
reads the listing, so a restricted caller chooses among the indexes it can project. It is
offered the PCA alone and told that the map holds only what it reads. **Use in query** opens a
new query with `?entity` rather than editing a query, because the map has no query of its own.

**Tests.** `crates/sparkles-core/src/vector/projection.rs` checks the PCA axes against the
exact eigenvectors of a fixed sample and the Jacobi step. The router tests in
`crates/sparkles-http/tests/runtime_tests/projection.rs` build three clusters in 16 dimensions and
check that PCA separates the classes (A6), the density grid, regions, limits and colours, the
binary answer against the JSON one, staleness after a commit, the neighbour task's
determinism, the cap of four projections with `/metrics`, the request checks, a branch's
projection, a replaced index, an index created before its vectors, and the memory pool's
refusals and grants, including the PCA workspace of one vector of 16,384 dimensions.
`crates/sparkles-core/tests/global_alloc_audit/projection_memory.rs` measures the PCA's peak memory with a
counting allocator on 16 threads against the bound it is admitted with, and a unit test
checks that the layout's edges include the live nodes the snapshot holds.
`router_tests::auth::tasks` checks that a reader may cancel a projection task.
`router_tests::auth::overview` compares a restricted caller's projection with that of a
dataset that holds only what the caller reads, with the hidden vectors in the index file and in
the delta, and checks the refusals, that a commit drops the projection and that the listing
names an index exactly when the caller can project it. `vector_index.rs` checks that a
projection file is read only for its own state, that a damaged file and an unknown version are
refused, and that an in-memory store writes none, and `runtime_tests/projection.rs` reads one
back after a restart. The Python
binding is checked in `test_admin.py`. The Vitest suite `embedding.test.ts` covers the binary
format and its version refusal, the lasso and the box, the order by distance, the legend, the
numeric ranges, the density grid, the community colours and the `VALUES` text, and
`embedding-communities.svelte.test.ts` the Leiden run's settings, its address, superseded,
cancelled and failed runs, and the controls. The Playwright suite
`ui/tests/mock/embedding.spec.ts` runs A7 with `Shift` and `Alt`, **Open as graph**, a task
with progress and **Cancel**, the legend and the list, staleness and **Recompute**, the states
without an index and with partial access, the entry links, and the page at 390 px, against
`ui/mock/projection.mjs`, which computes a real PCA of `foaf`'s vectors and invents 6,000
shipments for `world`. `ui/tests/e2e/embedding.spec.ts` runs A6 on 10,000 vectors and A8
against a real server.

**A9.** `mise run ui:perf:gpu` runs `ui/tests/perf/linked-views.gpu.ts` against a production
build of the UI and the mock with 50,000 points. It fails on a software WebGL renderer instead of
measuring it. It fails when the median of five pans is below 30 frames per second, or when the
median of five lassos, after a first one that is recorded but not judged, takes more than 100 ms
from the release of the button to the next painted frame. No CI task runs it, because the CI
hosts have no GPU.

Both targets are met. The host was a laptop with an Intel Core i7-12800H, whose Iris Xe graphics
drew the WebGL through ANGLE's OpenGL ES back end in headless Chromium 158 at 1440 by 900. Other
work kept its load average between 9 and 21, so the figures are upper bounds and not published
ones. In three runs of five pans with the density shading, each pan averaged 57 to 60 frames per
second on a display of 60, with a 95th percentile of 16.8 ms between frames. The median lasso over
20,000 of the 50,000 points took 51, 69 and 64 ms. The first lasso after the page opened, which
also compiles the code and makes the entities' keys, took 121 to 154 ms.

An earlier GPU run missed the lasso target with a median of 175 ms. A CPU profile put about 135 ms
in making and hashing the term key of every point twice. The keys of a projection are now made
once, a selection reads only the points it found, and the redraw changes sigma's copy of a
point's attributes instead of copying it again. Kept keys hold one string per drawn point, at
most 50,000. Earlier changes came from the same kind of profile. The projection is held in a raw
state, so reading its columns does not go through proxies, the order by distance computes each
distance once, and the density grid is drawn once into an image of one pixel per cell.

**Limits.** A9 was measured on a laptop under other load and not on a dedicated runner. A
restricted caller has no neighbour layout. The Similar page reads the vector status, which such a
caller cannot, so it offers that caller no link to the map, while Explore does. Item 1795 covers
that link, the first lasso of an opened map and the cost of the listing. The
library call is bound in Python as `Dataset.indexes.vector.projection`, and `bindings.toml`
marks the Node.js and JVM bindings as planned.

### Roadmap follow-ups

#### Developer ecosystem and UI workstream

These phases belong to [ROADMAP](../ROADMAP.md) item 468, the developer ecosystem and UI workstream. Each phase gets its own numbered item when it is ready to start.

**Relationship facets by value class.** Facet IRI-valued properties by the class of the value, with a budget per facet. Entity browsing needs relationship facets.

**Facet and Apply-to-query correctness.** Make `IN` brushes agree with bar-list counts and support queries with `LIMIT`, `OFFSET`, `GROUP BY` and `HAVING`. U11 records two such mismatches.

**Arc layout in a worker and a UMAP projection.** Move arc clustering off the main thread and add UMAP beside PCA. Arc layout stalls 100–220 ms per zoom. It depends on item 29.
