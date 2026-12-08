---
description: Tour of the embedded browser workbench for OWL 2 ontology authoring, SKOS curation, SHACL shape and form editing, inference explanations, SPARQL querying and graph exploration.
---

# Visualization and editing capabilities

Sparkles embeds a SvelteKit browser workbench at `/ui/` that pairs ontology and vocabulary authoring with live OWL 2 classification, SHACL 1.2 validation, inference explanations and Git-style branching. The sections below cover the [Web UI tour](#web-ui-tour), [capability notes](#web-ui), [known gaps](#known-gaps), [configuration and usage](#configuration-and-usage) and [roadmap](#roadmap) links. The [capability matrix](../FEATURES.md#capability-status) records delivery status for each area, and the [ontology curation walkthrough](../GETTING-STARTED.md#browse-and-curate-an-ontology) steps through loading an ontology, branching, running DL Query and merging.

| Curator workflow | Embedded workspace | Direct section |
|---|---|---|
| OWL 2 ontology authoring | Edits asserted and inferred class trees, Manchester frames, live DL Query, imports, discussions and bulk changes. | [Ontology editor](#ontology-editor) |
| SKOS thesauri and term browsing | Manages polyhierarchical SKOS trees, SKOS-XL labels, drag moves, Reference checks and OLS-style term pages. | [Thesaurus editor](#thesaurus-editor), [Ontology browser](#ontology-browser) |
| SHACL 1.2 shapes and data forms | Authors node and property shapes with live sample checks beside schema-driven, branch-aware data forms. | [Visual SHACL shape editor](#visual-shacl-shape-editor), [Nested forms](#nested-forms-lists-and-alternatives) |
| Branches, diffs and explanations | Stages edits on session branches with dry-run triple previews, conflict-checked merges and Why derivation trees. | [History and time travel](#history-and-time-travel), [Paths, validation, and derivation explanations](#paths-validation-and-derivation-explanations) |

```mermaid
flowchart LR
    subgraph browser["Browser SvelteKit UI (/ui/)"]
        query["Query, Pattern Pane, and Ask"]
        explore["Explore, Linked Views, Maps, and Embeddings"]
        workbench["Browse and Ontology, SKOS, SHACL Workbench"]
        forms["Shape Forms, Memory, and Admin"]
    end
    api["Sparkles HTTP and SSE APIs (SPARQL, /$/ontology, /$/schema, /$/coedit, /$/asks)"]
    engine["Dataset Storage, Reasoning, Validation, and Search Engine"]
    query <--> api
    explore <--> api
    workbench <--> api
    forms <--> api
    api <--> engine
```

## Web UI tour

This visual gallery organizes the embedded web UI by workspace area, linking each set of screenshots to its technical reference below and to the corresponding feature guide.

| Workspace area | Visual gallery | Technical reference |
|---|---|---|
| Query and Pattern | [Querying, visual patterns, and profiling](#querying-visual-patterns-and-profiling) | [Query page](#query-page), [Querying guide](../querying/README.md#sparql-queries-and-updates) |
| History and Diffs | [Time travel, commit diffs, and branches](#time-travel-commit-diffs-and-branches) | [History and time travel](#history-and-time-travel), [Storage guide](../storage/README.md#versioning-and-history) |
| Explore and Lenses | [Graph exploration, lenses, maps, and embeddings](#graph-exploration-lenses-maps-and-embeddings) | [Explore](#explore), [Maps](#maps), [Search guide](../search/README.md#search) |
| AI and Memory | [AI, GraphRAG, and agent memory](#ai-graphrag-and-agent-memory) | [AI guide](../ai/README.md#ai-and-agents) |
| Ontology and Thesaurus | [Ontology authoring, browsing, and SKOS thesauri](#ontology-authoring-browsing-and-skos-thesauri) | [Ontology editor](#ontology-editor), [Ontology browser](#ontology-browser), [Thesaurus editor](#thesaurus-editor) |
| Shapes and Forms | [SHACL shapes, editing forms, and schema](#shacl-shapes-editing-forms-and-schema) | [Visual SHACL shape editor](#visual-shacl-shape-editor), [Nested forms](#nested-forms-lists-and-alternatives) |
| Shell and Settings | [Navigation, administration, and mobile layout](#navigation-administration-and-mobile-layout) | [App shell](#app-shell), [Datasets, validation and editing](#datasets-validation-and-editing) |

### Querying, visual patterns, and profiling

The [Query page](#query-page) combines SPARQL editing, synchronized visual patterns, execution plans, path overlays, and interactive result facets ([Querying guide](../querying/README.md#sparql-queries-and-updates)).

| ![A CONSTRUCT query's results drawn as a graph of people, who they know and where they work, with one person's neighborhood highlighted](../images/graph.png) | ![The query editor with a SPARQL query and its results](../images/query.png) |
|---|---|
| CONSTRUCT results rendered as an interactive graph with neighborhood highlighting. | The SPARQL query editor with syntax completion, formatting, and table results. |
| ![Query editor beside the Pattern pane showing variable nodes, triple edges, an optional dashed hull, a filter chip, a locked BIND block, and seven result rows](../images/pattern.png) | ![The Pattern pane adding an edge from ?person, with the predicate picker listing the predicates that instances of ex:Person use, with their counts](../images/pattern-edit.png) |
| The Pattern pane renders a SPARQL query's graph pattern beside its text. | Schema-fed pickers build and edit query edges directly on the canvas. |
| ![The Pattern tab of a query that ran with Plan on pattern, each edge labelled with its estimated and actual rows, ex:memberOf marked as a misestimate, numbered join badges on the variables and the plan tree beside it](../images/plan-pattern.png) | ![Graph of 37 freight flights beside the Paths panel listing three shortest Vancouver-to-Auckland routes weighted by ex:km reifiers, with numbered path overlays on the edges](../images/query-paths.png) |
| Plan on pattern overlays estimated and actual row counts and highlights misestimates. | Weighted shortest paths computed from edge reifiers drawn over a query result graph. |

![The query page's Facets tab counting the values of ?person in every solution, with a brush on the years people joined and the editor above holding the triple and FILTER that Apply to query added](../images/query-facets.png)

*Brushing a result facet writes the corresponding triple pattern and FILTER into the query.*

### Time travel, commit diffs, and branches

[History and time travel](#history-and-time-travel) views inspect retained commits, animate per-commit graph diffs, and preview branch merges before writing ([Storage guide](../storage/README.md#versioning-and-history)).

| ![The query page with the time slider in compare mode, marking one team membership as added and one as removed between two commits](../images/time-slider.png) | ![The resource explorer with the time slider in compare mode, drawing a new edge in green and a removed one as a dashed ghost](../images/time-slider-graph.png) |
|---|---|
| The time slider compares query results between two retained commits. | Compare mode highlights added edges in green and removed edges as dashed ghosts in Explore. |
| ![The diff graph of one commit, drawing a new employee, a new job title and a move to Los Angeles in green and the removed job title, home city and acquaintance as dashed red ghosts](../images/diff-graph.png) | ![A time-lapse over four commits with ghosts kept, showing the changes of each commit added in green and removed ones as dashed ghosts, with a running total of changes since the start](../images/diff-lapse.png) |
| A commit diff drawn as a graph of additions and removals. | A time-lapse steps through commits one diff at a time with running totals. |
| ![A dataset page listing its branches above a commit history graph that includes a merge](../images/branches.png) | ![The merge page previewing a merge of one branch into main, with two conflicts and a choice of which side to take for each](../images/merge.png) |
| Dataset branches displayed above their commit history graph. | Branch merge previews resolve per-triple conflicts before committing. |

### Graph exploration, lenses, maps, and embeddings

[Explore](#explore) and [Maps](#maps) pair interactive graph traversal with degree and algorithm lenses, derivation inspection, spatial layers, and vector projections ([Search guide](../search/README.md#search)).

#### Resource graph, lenses, and facets

Explore opens individual resources or class overviews and applies degree, class, inference, algorithm, and facet filters directly on the canvas.

| ![The resource explorer showing one resource as a graph, with its properties and the resources that refer to it](../images/explore.png) | ![The resource explorer with lenses on, sizing nodes by their degree in the dataset, colouring them by class, badging the nodes with inferred edges and drawing those edges dashed, with the legend beside the graph](../images/explore-lenses.png) |
|---|---|
| The resource explorer inspects a node's properties, incoming links, and local graph. | Canvas lenses size nodes by degree, colour by class, and draw inferred edges dashed. |
| ![The resource explorer with algorithm lenses, sizing nodes by PageRank over the drawn graph and colouring them by Leiden communities, with the legend giving the score ranges and each community's size](../images/explore-algo-lenses.png) | ![Resource explorer with the Facets panel brushing an age histogram and one employer, counting 41 matching people across facets while dimming non-matching nodes on the graph](../images/explore-facets.png) |
| Algorithm lenses size nodes by PageRank and colour them by Leiden community. | Brushing facet histograms and bar lists filters the explored graph interactively. |

#### Paths, validation, and derivation explanations

Diagnostic overlays trace shortest paths, highlight SHACL constraint violations with suggested fixes, and step through inference derivation trees.

| ![Resource explorer with the Paths panel listing three shortest foaf:knows paths from Freya Lindqvist to Lukáš Novák across ten people, drawn with numbered edge overlays](../images/path-finder.png) | ![The resource explorer with validation badges on three people, the validation lens's legend grouping the nodes by their worst severity, and a results panel previewing an update that adds a missing name](../images/validation-overlay.png) |
|---|---|
| The Paths panel finds and overlays the k shortest paths between two entities. | The validation lens badges SHACL results on the graph and previews a suggested fix. |
| ![Resource explorer with the Why panel explaining Alice's inferred Person type via rdfs9 from Manager and Employee subclass rules, highlighting every premise on the graph](../images/explore-why.png) | ![Why panel flagging inferences two commits stale as computed at commit 2, showing the second derivation of Alice as Employee via rdfs3 from reportsTo range](../images/explore-why-stale.png) |
| The Why panel shows an inferred edge's derivation tree and highlights its premises on the graph. | Stale inferences carry an explicit commit notice alongside alternate derivations. |

#### Maps, geographic arcs, and vector embeddings

GeoSPARQL results and located graph edges render over a bundled MapLibre basemap, while the embedding map projects high-dimensional vector indexes into 2D.

| ![GeoSPARQL query results drawn on a map beside a list of the places](../images/map.png) | ![The resource explorer showing a freight company's graph as a world map, with arcs from its head office in Dubai to its offices, partners and employees on six continents, coloured by predicate](../images/map-arcs.png) |
|---|---|
| GeoSPARQL query results plotted on a bundled MapLibre basemap. | Located graph relations rendered as predicate-coloured great-circle arcs in Explore. |
| ![A query result drawn as labelled great-circle arcs for 37 freight routes between cities on six continents, beside the list of rows](../images/result-arcs.png) | ![Embedding map projecting 6,000 64-dimensional freight shipment vectors to 2D by cargo class, with a lasso selecting 1,171 shipments for Use in query or Open as graph](../images/embedding-map.png) |
| Query result rows drawn as labelled great-circle arcs between places. | The embedding map projects vector indexes to 2D with lasso selection into SPARQL or Explore. |

### AI, GraphRAG, and agent memory

Grounded plain-language Ask threads, GraphRAG community views, and cited agent memory integrate directly into the workbench ([AI guide](../ai/README.md#ai-and-agents)).

| ![The Ask page with a thread's answer, its checked query, its rows and its sources, with the first cited row marked and the memory facts about it quoted](../images/ask-answer.png) | ![The Ask drawer docked beside the Query page while it works, showing Summarizing after the query results have arrived, with Stop beside the field](../images/ask-steps.png) |
|---|---|
| The Ask page answers plain-language questions with checked SPARQL queries and cited rows. | The docked Ask drawer streams progress through query generation, execution, and summarization. |
| ![A query handed over by an agent, open in the query editor with its question, assumptions, the terms it uses and a clean check](../images/handoff.png) | ![The Explore overview drawing seven GraphRAG communities of a freight network as circles sized by their members and coloured by report status, with the head office selected and its report, findings, sub-communities and members beside the picture](../images/explore-communities.png) |
| Agent-authored queries open for review with their question, assumptions, and term checks. | Explore maps GraphRAG communities by member count and report status beside each report. |
| ![A dataset's Communities tab drawing the GraphRAG hierarchy of a freight network as a treemap, with a box for each community sized by its members and tinted by its report's status, and the report of the Gulf head office selected](../images/communities-map.png) | ![Memory page showing fact, agent, source, and branch counts over a payments-team search, with fact cards displaying review status, confidence, provenance, quotes, and a date conflict](../images/memory.png) |
| The Communities tab renders the GraphRAG hierarchy as a treemap tinted by report status. | The Memory page tracks agent-recorded facts with provenance, review status, and conflicts. |

![The resource explorer's Memory tab for Ana Lima, with a card for each predicate showing the values agents recorded with their review status, confidence, agent, source and quote, and under them a timeline whose entry pairs the superseded team res:platform, struck through, with the res:payments that replaced it](../images/memory-facts.png)

*A resource's Memory tab pairs each fact's provenance with a timeline of superseded values.*

### Ontology authoring, browsing, and SKOS thesauri

[Browse and the Workbench](#browse-and-the-workbench) separate reference term pages from full tree-and-frame editors for OWL 2 ontologies and SKOS thesauri ([Reasoning guide](../reasoning/README.md#owl-2-ontologies)).

#### Ontology workbench and DL Query

The [Ontology editor](#ontology-editor) combines asserted and classifier-inferred class trees, Manchester-syntax frames, DL Query evaluation, and dry-run commit previews.

| ![The ontology editor with the class tree of a university ontology and the frame of Professor, listing its labels in French and English, its superclasses Employee and teaches some Course, its instance and an axiom on its range, each with an add field](../images/ontology-editor.png) | ![The ontology editor with the asserted and inferred class trees side by side, the EL classifier placing Professor under Teacher, which is defined as a Person who teaches some Course](../images/ontology-inferred.png) |
|---|---|
| The ontology editor pairs class and property trees with an entity's Manchester-syntax frame. | Asserted and classifier-inferred class hierarchies appear side by side in the ontology editor. |
| ![DL Query tab answering Person and (teaches some Course) completely via the OWL 2 EL classifier, showing equivalent, super, sub, and instance answers beside the Professor frame](../images/ontology-dl-query.png) | ![The preview of an ontology edit that creates the class teaching assistant, listing the declaration, label and subclass axioms it adds, the three triples it writes and the commit message](../images/ontology-preview.png) |
| DL Query evaluates Manchester class expressions and labels the reasoning tier that answered. | Every ontology edit previews its exact axiom and triple changes before committing. |

#### Term reference browser and inline editing

The [Ontology browser](#ontology-browser) presents OLS-style landing and term reference pages with optional branch-aware inline editing and dry-run previews.

| ![Ontology browser landing page for a cell organelle ontology showing its header metadata, search matches for mitoch, top classes with definitions and child counts, and entity counts](../images/browse-landing.png) | ![Ontology browser page for mitochondrion with summary counts, a lead definition with its property chip, disclosed secondary texts, uniform sections, and a metadata/hierarchy rail](../images/browse-term.png) |
|---|---|
| An ontology landing page in Browse with full-width search, top classes, and entity counts. | Each entity page in Browse combines definitions, linked axioms, metadata, and hierarchy. |
| ![Ontology browser page for mitochondrion in edit mode, showing the branch edit bar with undo/redo/session controls, an editable definition with source chips, and inline synonym and annotation editors](../images/browse-edit.png) | ![Browse edit-mode preview showing the removed and added definitions with source annotations, six removed and six added dry-run triples, and the commit button](../images/browse-edit-preview.png) |
| In-place edit mode on a Browse term page supports session branches, undo, and redo. | Browser edits preview dry-run triple diffs before writing a commit. |

#### SKOS thesauri and subtree watches

The [Thesaurus editor](#thesaurus-editor) manages polyhierarchical SKOS trees, multilingual and SKOS-XL labels, integrity checks, and entity or subtree watches.

| ![Thesaurus editor showing a polyhierarchical animals concept tree with 2-broader badges on Whales and Penguins beside a multilingual label table with edit, remove, and SKOS-XL controls](../images/thesaurus-editor.png) | ![Thesaurus drag preview moving Bats under Flying animals, removing its Mammal broader/narrower links and adding Flying animals links above the commit message](../images/thesaurus-move.png) |
|---|---|
| The thesaurus editor manages polyhierarchical SKOS trees and multilingual or SKOS-XL labels. | Dragging a concept to a new broader term previews both hierarchy directions as one commit. |
| ![The checks of the thesaurus editor, listing the concept Owls as breaking S13 because one label is both preferred and alternative, with a button that enforces the SKOS rules on writes](../images/thesaurus-checks.png) | ![The Watches page with a subtree watch on Professor opened, listing the commits that put a class below it and labelled it](../images/watches.png) |
| Built-in SHACL shapes verify SKOS Reference integrity conditions and can guard writes. | Entity and subtree watches list the commits that modified watched terms. |

### SHACL shapes, editing forms, and schema

The [visual SHACL shape editor](#visual-shacl-shape-editor), schema browser, and shape-driven editing forms author constraints and validate updates before commit (see [Nested forms, lists and alternatives](#nested-forms-lists-and-alternatives) for nested blank-node and ordered-list form screenshots).

| ![The SHACL shape editor with a tree of a Person node shape and its Email, Employer and Name property shapes, and the form of the Employer shape with a sequence path of worksFor and organization, its targets and its name](../images/shape-editor.png) | ![The preview of a shape edit that raises the minimum count of the Name property shape from 1 to 2, with the RDF patch pinned to the source commit, the one triple it removes and the one it adds, and a button that commits it](../images/shape-editor-preview.png) |
|---|---|
| The SHACL shape editor displays shapes in a tree and edits targets, paths, and constraints in forms. | Every shape edit previews an exact RDF patch pinned to the source commit before saving. |
| ![Resource explorer beside a SHACL-generated editing form flagging an invalid email pattern inline and a server check reporting a non-company employer](../images/forms.png) | ![Standalone editing form saved to session branch edits.anonymous.20261024 while main is protected, showing a Review and merge banner and an inline minimum-age validation error](../images/forms-branch.png) |
| SHACL-generated forms validate values in the browser and against the server. | When main is protected, form saves commit to a session branch with a link to review and merge. |

![The schema browser with a class hierarchy, instance counts and the properties of the selected class](../images/schema.png)

*The schema browser combines observed class counts and properties with declared constraints.*

### Navigation, administration, and mobile layout

The shared [App shell](#app-shell) adapts from desktop to phone viewports with a keyboard command palette alongside server model, notification, and validation panels ([Operations guide](../operations/README.md#settings-and-notifications)).

| ![The command palette on the Query page with nothing typed, listing the page's commands with their shortcuts and the pages of the shell](../images/palette.png) | ![The web UI on a phone, with the drawer open over a dataset page, holding the dataset switcher, the pages, the connection status and the theme](../images/shell-phone.png) |
|---|---|
| Ctrl+K opens the command palette for page commands, entities, datasets, and saved queries. | On narrow viewports, navigation moves into a drawer and search expands across the top bar. |
| ![Server Models configuration form showing a reorderable list of three allowed models and two per-model option cards with typed token, temperature, timeout, structured-output, and pricing fields](../images/models-settings.png) | ![The Notifications section of the Server page showing ntfy and webhook channels, event routes, active conditions and recent deliveries](../images/notifications-settings.png) |
| The server Models page edits provider allowlists and per-model options in typed forms. | The Notifications panel manages webhook, ntfy, and email channels, routes, and delivery logs. |
| ![The dataset Validate panel running a ShEx schema and shape map against the default graph with nonconformant node details beside OWL 2 RL consistency checks](../images/validate.png) | ![Model configuration form showing a new model card with two inline validation errors on context tokens and temperature above the provider-and-model role lists](../images/models-settings-errors.png) |
| The Validate panel runs SHACL and ShEx schemas beside OWL 2 RL consistency checks. | Client and server validation errors appear directly beside the offending configuration fields. |

## Web UI

The SvelteKit UI is embedded in the server binary at `/ui/`. The sections below document each workspace's controls, bounds, and keyboard shortcuts.

### App shell

Every page shares a top bar holding the brand, a centered search field with a leading dataset switcher and active branch indicator, connection status, theme, IRI formatting (**Prefixed** or **Full IRIs** using dataset plus conventional `rdf`, `owl`, `skos`, and `dcterms` prefixes), and account controls.

The side navigation rail groups working pages above a rule (Query, Explore, Browse, Workbench, Similar, Memory) and administration pages below it (Datasets, Admin). Workbench holds Ontology, Thesaurus, and SHACL shapes and appears only when the caller has write access, leaving readers with Browse; Similar holds Search and Map; Admin holds Server, Backups, and Tokens. Switching datasets reopens the active page on the new dataset, and each page uses at most one tab row.

| Component | Behaviour and bounds |
|---|---|
| Responsive breakpoints | Above 1,200 px the rail displays labels; below 1,200 px it collapses to icon tooltips; at 760 px or narrower it moves into a drawer and dialogs dock as bottom sheets ([medium width](../images/shell-medium.png), [phone](../images/shell-phone.png)). Query drops toolbar labels below 1,200 px and Explore below 860 px. |
| Command palette | `Ctrl+K` or `Cmd+K` opens the palette anywhere, and `/` opens it outside text fields unless the page owns its own search input; `Escape` restores focus ([palette](../images/palette.png), [phone](../images/palette-phone.png)). Typing queries [entity search](../search/README.md#entity-search), commands, datasets, branches, and saved queries ([search](../images/shell-search.png)). |
| Type prefixes and ranking | Prefixes `>` (commands), `@` (entities), `#` (datasets and branches), and `?` (saved queries) filter results, with touch chips and single-step `Escape` clearing ([commands](../images/palette-commands.png)). Local matching ranks exact, prefix, word start, initials (such as `fq`), and single-typo hits on 5+ characters. |
| Extensibility and design tokens | Pages register commands via `ui/src/lib/launcher.svelte.ts`. `ui/src/app.css` defines light and dark tokens with tested 4.5:1 text contrast, a 4 px scale, responsive gutters, and scrolling tables that collapse on phones. |

Recent palette picks persist in browser local storage per dataset and degrade cleanly when storage is blocked. On Explore, the top bar field acts as a resource finder offering matching entities, an **Open** row for typed IRIs or prefixed names, and **Ask a question…** when enabled.

### Query page

The query editor provides declared-prefix completion, browser-side linting and formatting, and table, graph, or execution-plan views. The toolbar holds query kind and endpoint selectors, **Examples**, **Saved**, **Options** (grouping branch, point-in-time reads, history slider, row limits, and reasoning), the pattern pane toggle, **Format**, **Explain**, and **Run**.

| Feature | Details | Reference |
|---|---|---|
| Reasoning selector | Sets `reasoning` to **Dataset default**, **Off**, **Materialized**, **Demand**, or **Auto** (with a **Profile** override under Demand/Auto). Derived results show a badge from `Sparkles-Reasoning` reporting mode, derived count, and cached tables. Tracked in roadmap item 986. | [API.md](../API.md#query-time-reasoning) |
| Streaming results | Uses the server's default streaming execution; hitting the row limit displays a `+` suffix (`1,000+`) until raised or downloaded from **Raw**. Time-slider comparisons read both commits eagerly. | [USAGE.md](../USAGE.md#incremental-query-execution) |
| Saved queries and Ask bar | **Saved** builds typed parameter forms and lets administrators save or delete queries. The Ask bar supports **Preview first**, **Run, then show**, clickable `[n]` row citations, clarifications, follow-ups, and **Summarize again**. | [USAGE.md](../USAGE.md#the-ask-bar) |
| Pattern pane and plans | `Alt+P` renders and edits graph patterns beside SPARQL text with single-step undo ([pattern](../images/pattern.png), [predicate picker](../images/pattern-edit.png)). **Plan on pattern** overlays estimated vs. actual rows and join order ([screenshot](../images/plan-pattern.png)). | [U08](../specs/U08-visual-query-builder.md), [U04](../specs/U04-live-query-profiling.md) |
| Large graph results and paths | Graph results past 2,000 nodes switch to WebGL (up to 100,000 nodes), and the path finder operates directly over result graphs ([screenshot](../images/query-paths.png)). | [USAGE.md](../USAGE.md#finding-paths-on-the-query-page) |

Under query-time reasoning modes, Ask bar checks, empty-result diagnosis, and facets still read materialized inferences without deriving new facts, and graph lenses use the dataset's default mode.

![The query page's Options menu with Demand reasoning and the RDFS profile, over a result whose badge reports 322 derived facts](../images/query-reasoning.png)

### Explore

Explore inspects an entity's properties, nearest vector neighbours, ranked `text:query` hits, and a Nearby map card, while the Similar page searches from an entity or pasted vector. The graph toolbar's **View** menu toggles literals and `rdf:type` edges.

#### Overview, canvas rendering, and client filters

Explore opens on a class-and-predicate overview rendered with sigma.js on WebGL and ForceAtlas2 in a web worker ([U06](../specs/U06-large-graph-rendering.md), [USAGE.md](../USAGE.md#the-explore-overview), [API.md](../API.md#graph-overview)). Opening a class loads its members or groups instances above 5,000 by community or highest-splitting property; **Group by** can display GraphRAG communities beside their reports ([screenshot](../images/explore-communities.png)). A list view (`L`) provides keyboard and screen-reader parity, and non-WebGL browsers fall back to Cytoscape.

The canvas holds up to 100,000 nodes in memory under a 5,000-node draw budget, switching from Cytoscape to WebGL past 1,000 visible nodes and back below 700. Clicks, double-click expansion, context menus, derivation inspection, selection, lenses, and path overlays work in both renderers. High-fan-out nodes (>25 edges per predicate and direction) collapse into **N via predicate** group nodes paging 100 members at a time with filtering and class splitting. The **Filters** panel (`Shift+G`) filters classes, edge types, degree, leaves, communities, and draw budgets locally without server round-trips, trading page memory for instant filtering ([measurements](../benchmarks/web-ui-scale/RESULTS.md)). In WebGL mode, time-slider diffs tint nodes instead of fading, validation badges are non-interactive, parallel predicates collapse to one line, and self-loops are omitted.

#### Paths, lenses, explanations, facets, maps, and embeddings

| Panel or overlay | Shortcut and behaviour | Reference |
|---|---|---|
| Paths | `Shift+P` finds one, all, or k shortest paths with length, direction, predicate, hub, and reifier-weight filters ([screenshot](../images/path-finder.png)). | [U09](../specs/U09-path-finder.md), [USAGE.md](../USAGE.md#finding-paths-in-explore) |
| Canvas and algorithm lenses | `Shift+L` maps size, colour, badges, and dashed inferred edges ([lenses](../images/explore-lenses.png)). Algorithm lenses compute PageRank, betweenness, BFS depth, k-core, triangles, WCC, label propagation, Louvain, Leiden, or GraphRAG communities in the background with **Cancel** ([screenshot](../images/explore-algo-lenses.png)). | [U10](../specs/U10-canvas-lenses.md), [USAGE.md](../USAGE.md#algorithm-lenses), [API.md](../API.md#view-only-runs) |
| Why? derivations | Clicking a dashed edge or pressing `W` opens the derivation tree, highlights premises via **Show on graph**, cycles up to five derivations, and flags stale inferences ([derivation](../images/explore-why.png), [stale notice](../images/explore-why-stale.png)). | [USAGE.md](../USAGE.md#why-is-this-inferred) |
| Facets and Use in query | `Shift+F` counts ranges, years, or top 12 values in Explore and `SELECT` results; brushing dims non-matches, **Apply to query** writes a triple and `FILTER`, and **Use in query** emits up to 1,000 entities in `VALUES` ([screenshot](../images/explore-facets.png)). | [U11](../specs/U11-linked-views.md#outcome), [USAGE.md](../USAGE.md#facets-and-use-in-query), [API.md](../API.md#facets) |
| Arcs and embedding map | `Shift+M` draws predicate-coloured great-circle arcs ([USAGE.md](../USAGE.md#arcs-on-the-map)). `/ui/similar/map` projects vector indexes via PCA or force layout (sampling above 50,000 entities; ~24 bytes/entity, up to four cached projections capped at 1 GiB) with lasso selection ([screenshot](../images/embedding-map.png)). | [USAGE.md](../USAGE.md#the-embedding-map), [API.md](../API.md#embedding-map) |
| Validation overlay | Badges SHACL and ShEx violations on drawn nodes, highlights offending triples, and previews dry-run updates via **Suggest fix** ([screenshot](../images/validation-overlay.png)). | [U07](../specs/U07-data-quality-and-schema-diagram.md#outcome), [USAGE.md](../USAGE.md#the-validation-overlay) |

### Maps

Results containing geometry literals open a Map tab with per-row popups, decoding CRS84, EPSG:4326, and Web Mercator in the browser and converting other CRSs via `POST /$/geo/convert`. The dataset Spatial index panel reports status, CRSs, and memory use, configures or rebuilds the index, and renders indexed geometries in view. Maps render through MapLibre GL JS over a bundled Natural Earth basemap with zero external network requests unless `serve --map-style-url URL` overrides the style.

### History and time travel

The UI surfaces commit history, write receipts, per-commit diffs, named snapshots, and point-in-time reads. A time slider moves query results, entity properties, Explore, Schema, and Memory across retained commits, compares two commits or branch heads, plays through history, and follows new commits ([USAGE.md](../USAGE.md#the-time-slider)). Commit diffs render as graphs (grouped by class on large commits) and play back as time-lapses ([USAGE.md](../USAGE.md#commit-diffs-on-the-graph), [diff graph](../images/diff-graph.png), [time-lapse](../images/diff-lapse.png)). The History panel plots all branches as a commit graph alongside conflict-checked branching and merge previews.

### Datasets, validation and editing

| Area | Capabilities | Reference |
|---|---|---|
| Dataset administration | Manages full-text, vector (with recall checks), and spatial indexes, document uploads, settings with field-source indicators, quotas, and compaction state. | [USAGE.md](../USAGE.md) |
| Schema and validation | Reads `/$/schema` with graph selection, inference toggle, observed counts beside SHACL constraints, **Compare** diffs, and **Draft shapes**. The Validate panel runs SHACL and ShEx with shape maps and write guards. | [API.md](../API.md) |
| SHACL editing forms | Opens from Explore's **Edit** button or `/datasets/{name}/edit?iri=…`, merging shapes via `sh:group`, `sh:order`, `sh:name`, and DASH widgets with live client/server checks, **Preview**, and **Save** to `main` or a session branch ([screenshot](../images/forms.png)). Exposed in Rust (`Dataset::forms()`) and Python (`Dataset.forms`). | [U02](../specs/U02-shape-driven-forms/SPEC.md#outcome), [USAGE.md](../USAGE.md#editing-forms), [API.md](../API.md#editing-forms) |
| Memory and GraphRAG UI | Resource Memory tabs pair predicate fact cards with a newest-first supersession timeline ([screenshot](../images/memory-facts.png)). The Memory page adds counts, search recall ([screenshot](../images/memory.png)), and batch Inbox controls; the Communities tab draws GraphRAG hierarchies as a tree or treemap ([screenshot](../images/communities-map.png)). | [AI guide](../ai/README.md#agent-memory) |
| Server and Models page | Displays readiness, requests, caches, backups, and OpenAPI-generated `ModelsSettings` forms with reorderable allowlists, per-model cards, inline validation, and an **Advanced** JSON editor ([form](../images/models-settings.png), [errors](../images/models-settings-errors.png)). | [USAGE.md](../USAGE.md#changing-models-and-keys-at-runtime) |

Form validation follows shape dependencies past a fixed graph radius, refuses incomplete discovery, and invalidates prior browser approval if a recheck fails. Blank-node `sh:node` fields render nested forms, SHACL 1.2 lists render ordered editors, and `sh:or`/`sh:xone` offer per-value selectors ([nested forms](../images/forms-nested.png), [lists](../images/forms-list.png)).

### Nested forms, lists and alternatives

A property shape with `sh:node` renders each blank-node value as a nested form across every reaching `sh:node` declaration, showing shared children once and referencing cycles in place. **Add** initializes children from templates, removing a child deletes its edge and unreferenced visible triples beneath it, and one save commits root and nested changes atomically under the writer lock while reporting concurrent parent-field conflicts.

SHACL 1.2 list fields edit `rdf:List` entries in order with live checks for `sh:minListLength`, `sh:maxListLength`, `sh:uniqueMembers`, and member shapes. Path-free `sh:or` and `sh:xone` value shapes offer a **Kind of** selector per value and flag unmatched or ambiguous values.

![A SKOS concept's form with its stored SKOS-XL label edited and a new label added as nested forms](../images/forms-nested.png)

![A SKOS collection's form with a member chosen among the sh:or alternatives and the ordered member list after a move](../images/forms-list.png)

Rust exposes nested forms via `dataset.forms().nested_model(&request, &options)`, HTTP accepts `nested=true` on reads and `nested` entries on checks and saves, and Python accepts `nested=True`. One request admits at most 64 nested identities, 512 generated field views, 512 parent anchors, and 16 discovery levels, falling back to a flat model with read-only nested values if the preparation allowance is exceeded. Complex nested paths, visible blank-named graph contexts, and matching composite range bounds remain refused pending controlled admission; physical reader and mask admission are tracked in [roadmap item 395](../ROADMAP.md) ([unit calculation](../specs/U02-shape-driven-forms/SPEC.md#231-nested-read-models-in-the-rust-library)).

### Browse and the Workbench

Reading and authoring live in distinct spaces. **Browse** gives each term a read-focused reference page with optional in-place editing, while **Workbench** hosts tree-and-frame editors for ontologies, thesauri, and SHACL shapes. Links cross-navigate between Browse and Workbench with the selected IRI revealed, and read-only callers can open Workbench trees, DL Query, headers, history, and validation with editing controls hidden.

URL query parameters capture every active tab and control via `ui/src/lib/routes.ts` so reloads, shared links, and browser history preserve exact state.

| Address | View |
|---|---|
| `/ui/browse?ds=NAME&iri=IRI` | Term page for an entity. `edit=1` opens edit mode and `view=graph` opens the term's graph. |
| `/ui/workbench/ontology?ds=NAME` | Ontology editor tree. `kind=ObjectProperty`, `DataProperty`, `AnnotationProperty`, or `NamedIndividual` picks the tree, `iri` selects an entity, and `view=usage` opens usage. |
| `/ui/workbench/ontology?ds=NAME&tab=dlquery` | DL Query tab with the query in `dl`. `tab=header` opens the header and `tab=history` opens history. |
| `/ui/workbench/thesaurus?ds=NAME` | Thesaurus editor tree. `kind=collections` lists collections, `scheme` selects a scheme, and `view` chooses labels, relations, members, or notes. |
| `/ui/workbench/thesaurus?ds=NAME&tab=history` | Thesaurus history. `tab=validation` opens the SKOS validation report. |
| `/ui/similar?ds=NAME` and `/ui/similar/map?ds=NAME` | Similar Search and Embedding Map pages. |
| `/ui/admin/server`, `/ui/admin/backups`, and `/ui/admin/tokens` | Admin pages. `tab=repositories`, `policies`, or `activity` selects a Backups tab. |

Both editor trees virtualize rows with full-tree keyboard navigation (Arrow keys, Home, End, Page Up/Down, type-ahead, Enter) as one ARIA tab stop, indenting 14 px for the first four levels and 6 px below with sticky ancestor headers, breadcrumbs, and **Show more** pagination past 1,000 children. Virtualization holds DOM size constant on million-class ontologies at the memory cost of tracking open node IDs. Edit previews and history tabs share one subject-grouped change-set view with an **N-Quads** tab.

### Rendering preferences

The top bar's **Rendering preferences** button (and phone drawer) chooses **Label**, **Prefixed name**, or **Full IRI** across editors, Browse, and query results alongside a comma-separated language preference list. An empty list uses browser languages; regional tags fall back to primary language, untagged literals, English, any language, prefixed name, and full IRI. Preferences persist in browser storage, and the thesaurus editor's **Label language** overrides the order locally.

Preference changes preserve unsaved drafts and open pickers, failed label refreshes keep current state, query tables fetch labels in batches at the result's commit, and copying or navigation always preserves the underlying IRI.

### Visual SHACL shape editor

**SHACL shapes** (`/ui/workbench/shapes`, [editor screenshot](../images/shape-editor.png)) edits node and property shapes (including anonymous and nested shapes) on a selected branch and shapes graph (empty selects the stored default graph; reserved default/union query selectors are disallowed). Shared or recursive references display as link leaves up to 5,000 repeated leaves. Forms cover Core targets, implicit class targets, severity, deactivation, metadata, all SHACL Core constraints, the four SHACL 1.2 draft list constraints, logical constraints, and recursive paths while retaining custom severities, datatypes, language tags, and base direction.

Local drafts keep up to 30 undo/redo states. **Preview commit** displays up to 50 changed triples ([screenshot](../images/shape-editor-preview.png)) and commits against the captured source UUID and commit precondition; **Undo commit** and **Redo commit** preserve stored blank-node identities, and protected branches offer **Start session**. Sample validation checks up to 100 explicit focus nodes or declared targets at the source commit with debouncing, cancellation, a 100-row cap, a 5 s server deadline, and a 10 s client deadline.

The editor caps complete graphs at 5,000 triples and decoded responses at 2 MiB, refuses incomplete, oversized, or triple-filtered views, nests paths up to 64 levels (1,000 expanded steps), keeps unrecognized RDF under **Additional RDF** and **View Turtle**, and copies Turtle to the dataset validator via **Use in text validator** without altering active write guards.

### Ontology editor

The **Ontology** editor (`/ui/workbench/ontology`) browses and edits OWL ontologies across classes, properties, and individuals ([U12](../specs/U12-ontology-workbench/SPEC.md#outcome), [reasoning guide](../reasoning/README.md#owl-2-ontologies), [screenshot](../images/ontology-editor.png)). Entity add fields accept Manchester syntax (with completion and parse underlines) or functional-style syntax. Tabs span **Tree**, **DL Query**, **Header**, **History**, **Discussions**, **Bulk edits**, **Patterns**, and **Imports**, paired with a frame, usage, history, and discussion control on the entity panel.

#### Loading, individuals, metrics, and reasoning

Opening the editor fetches only header summaries, entity counts, and top tree levels; full axiom counts load on demand. Pickers preload up to 5,000 entities before switching to server search. The Individuals tree groups named individuals by asserted type (100 per page plus Untyped; anonymous individuals excluded; [screenshot](../images/ontology-individuals.png)), rejects entities with over 1,000 named types or 100,000 buckets, and mirrors Python (`Dataset.ontology.individuals`), Node.js, and JVM (`SparklesOnt.individuals`). Historical name search is tracked in item 658 and server scan bounds in items 736 and 749.

On-demand **Ontology metrics** ([screenshot](../images/ontology-metrics.png)) in Header (with local imports) and Browse (single graph) count mapped axioms and signature entities, stream assertions, check all four OWL 2 profiles (up to 100 violations each), and report conservative DL expressivity up to SROIQ(D), refusing graphs above one million axioms, assertions, or entities. **DL Query** evaluates Manchester class expressions and labels whether OWL 2 EL classification or OWL 2 RL rules answered ([screenshot](../images/ontology-dl-query.png)). **Inferred** shows kept class hierarchies beside asserted trees ([screenshot](../images/ontology-inferred.png)), while **Classify tree** computes a full taxonomy through bounded POST pages.

#### Collaboration, governance, bulk edits, patterns, and imports

| Workflow | Behaviour and bounds | Reference |
|---|---|---|
| Previews and co-editing | Every edit runs a dry-run preview ([screenshot](../images/ontology-preview.png)) on the active or session branch. Entity frame edits opt into axiom-level merge (`merge: true`, `ifHead`) with presence badges and live deltas via `/$/ontology/{ds}/coedit/presence` and `/coedit/stream`, prompting on `409 coedit-conflict`. Store-wide broadcasts and historical delta pool charging are items 1630 and 1631. | [API.md](../API.md#ontology) |
| Entity history | Pages commits touching triples naming the entity (200 entries per position per page; [screenshot](../images/entity-history.png)), expands diffs via `GET /$/ontology/{ds}/diff?entity=`, and reverts commits for full-branch writers while placing bulk/old commits at the end. | [API.md](../API.md#ontology) |
| Discussions | WebProtégé-style comment threads with `@name` mentions and resolve/reopen (up to 1,000 items; [screenshot](../images/ontology-discussions.png)), stored as W3C Web Annotation RDF in sibling named graphs (`urn:x-sparkles:discussions:<graph-iri>`). Optional unversioned storage is item 769. | [API.md](../API.md#ontology) |
| Watches | Watches entities or asserted subtrees with depth limits ([screenshot](../images/watches.png)), updating unread badges at most once per minute (anonymous and static-token callers excluded) and batching verified email digests every five minutes via `watchers` [notification](../operations/README.md#operations) channels. | [API: Watches](../API.md#watches) |
| Change requests | Lists governed vocabularies, caller roles, and branch change requests with server-enforced **Comment**, **Approve**, **Ask for changes**, **Merge**, **Withdraw**, and **Reject** actions alongside branch diffs. | [API: Change requests](../API.md#change-requests) |
| Bulk edits | Single-commit **Find and replace**, **Set annotation**, **Remove annotation**, and **Move classes** across up to 1,000 entities ([screenshot](../images/ontology-bulk.png)), refusing >1,000 changes, graphs over 100,000 axioms, >10,000 moved axioms, empty regexes, and cycles (larger edits are item 770). | [API.md](../API.md#ontology) |
| Patterns | Generates OWL 2 axioms from CSV/TSV via ROBOT-template columns or DOSDP/Cellfie `${col}` Manchester and functional rules, bounded to 2 MiB, 5,000 rows, and 50,000 axioms with dry-run diffs. | [API.md](../API.md#ontology) |
| Imports | Draws the `owl:imports` closure tree ([screenshot](../images/ontology-imports.png)), resolves via import map, graph IRI, and resource catalog, loads OASIS XML catalogs, and fetches HTTP imports via outbound policy while keeping reads offline (items 559 and 772). | [API.md](../API.md#ontology) |

### Ontology browser

The **Browse** page (`/ui/browse`) serves OLS- and Ontobee-style reference pages for ontologies and SKOS thesauri using the `hierarchy` and `term` routes of [API.md](../API.md#ontology) to keep page cost constant on large ontologies like GO and ChEBI ([U12](../specs/U12-ontology-workbench/SPEC.md#ontology-browser), [screenshot](../images/browse-term.png)). Components live in `ui/src/lib/components/browse`.

The landing page (`/ui/browse?ds=NAME`) displays ontology header metadata, a graph picker, full-width search with kind filters, top classes (`IAO_0000700` roots or parentless classes) with definitions and child counts, entity counts, and on-demand metrics ([screenshot](../images/browse-landing.png)). Term pages (`&iri=IRI`, with optional `graph`, `branch`, `at`) show label, short form, kind, formatted IRI (copied in full), non-zero summary counts, deprecation notice, and actions (**Open in Explore**, **Open in Ontology** or **Thesaurus**, **Ask about this**, **Edit**).

Below the header, the main column presents one lead definition (`obo:IAO_0000115`, `skos:definition`, description, comment, scope note, or note) with property and datatype chips, closed disclosures for secondary texts, **Logical definition**, **Synonyms** or SKOS **Labels**, linked Manchester **Axioms**, **See also**, **Mappings**, **What links here**, **In other datasets** (up to 20 readable datasets), **Similar terms**, and **All other statements**. The sticky right rail holds **Metadata**, **Identifiers** (linking Wikipedia, PubMed, DOI locally), serialization downloads (Turtle, RDF/XML, OWL functional syntax, JSON-LD), and the **Hierarchy** card toggling between **Tree** and local **Graph** (stacking below 1,100 px and opening on demand on phones; [screenshot](../images/browse-phone.png)).

#### Kept classification, materialized frames, and in-place editing

Named-class frames read direct parents and equivalences from the kept entity report at the active branch and commit, paging **Kept taxonomy axioms** under the same pin while reporting unavailability, staleness, or outcome; **Classify** requests a bounded projection and **Read fresh materialized axioms** reads an existing materialization. Property and individual pages report kept coverage and read frames and hierarchies from fresh RDFS or OWL RL producers with exact revision pins, inferred badges, and universal entailments like `owl:Thing`, refusing stale reads conservatively when change logs are disabled or inputs revert ([materialized property view](../images/ontology-materialized-properties.png), [individual page](../images/browse-materialized-individual.png)).

Writers toggle in-place edit mode with **Edit** or `E` to update definitions, synonyms, annotations, parents, Manchester axioms, and SKOS labels/links directly on the term page ([screenshot](../images/browse-edit.png), [phone](../images/browse-edit-phone.png)). The edit bar displays target branch, **Undo**, **Redo**, **Start session**, and **Done**, shares undo/redo history with Workbench, previews dry-run triple diffs (`Mod+S`, `Esc` to exit, `S`/`P`/`A` for add rows; [screenshot](../images/browse-edit-preview.png)), preserves axiom annotations, and locks protected branches until a session starts.

### Thesaurus editor

The **Thesaurus** editor (`/ui/workbench/thesaurus`) manages SKOS concept schemes, concepts, collections, and SKOS-XL labels ([U12](../specs/U12-ontology-workbench/SPEC.md#thesaurus-editor), [screenshot](../images/thesaurus-editor.png)). The tree expands `skos:broader` and `skos:narrower` lazily from top concepts, badging polyhierarchical concepts and unlinked non-top concepts, with multilingual label search across preferred, alternative, and hidden labels (including SKOS-XL), a local language override, and tabs for **Tree**, **History**, and **Validation**.

Dragging a concept onto another moves it (holding `Ctrl` or `Alt` adds a broader parent), previewing both directions as one commit ([screenshot](../images/thesaurus-move.png)) and refusing cycles; dropping onto the top zone promotes it to a top concept. The resource panel switches between **Labels** (with SKOS-XL conversion and clash detection), **Relations** (repairing one-way links and cross-dataset mappings), **Members** (`skos:memberList` via [editing forms](#nested-forms-lists-and-alternatives)), and **Notes**. **Validation** runs built-in SKOS Reference SHACL shapes ([screenshot](../images/thesaurus-checks.png), [API reference](../API.md#skos-shapes)) and can install them as the write guard.

Tree, label, and link edits share the [ontology editor](#ontology-editor) session model (`skos.<user>.<date>` branches, `If-Match` dry-run previews, commit-reverting undo/redo, live reload, protected-branch locks). Notes and members inherit the general editing-forms limits, staying editable only in single-graph datasets without partial-graph grants and read-only on non-main branches for non-administrators under auth.

## Known gaps

These limits name the roadmap items that address them. Current priorities and dependencies are tracked in the [central roadmap](../ROADMAP.md).

### Web UI

| Area | Current limitation | Roadmap |
|---|---|---|
| Editing forms | Node-level `sh:or`/`sh:xone` sub-forms, complex nested paths, blank-named graph contexts, blank-node lists, ShEx forms, and graph-reading target filters are unsupported. Validation admits up to 500 affected targets without a SHACL heap cap. | [Items 395, 612–615](../ROADMAP.md) |
| Pattern pane and profiling | `UNION`, `GRAPH`, inline `VALUES`, `MINUS`, and `FILTER NOT EXISTS` stay locked text blocks without a server formatter fallback. Plan on pattern displays completed or explained plans rather than live updates. | [Items 27, 101](../ROADMAP.md) |
| Large-graph rendering | Layouts run client-side without server caching or binary transfer, GPU frame rates lack GPU-runner coverage, Explore overview omits named-graph grouping, and WebGL badge interaction, validation past 1,500 nodes, and large-expansion rebuild costs remain open. | [Items 29, 737–739](../ROADMAP.md) |
| Linked views and facets | Date facets group by whole years, facets stack below graphs on phones, Explore maps and facets read `main` only, and `VALUES` blocks from **Use in query** remain locked in Pattern. | [Item 140](../ROADMAP.md) |
| Embedding map | The embedding map omits kept-Leiden colouring and `Shift+M`, has software-rendered frame-rate measurements only, and keeps projections in memory without partial-access support. | [Items 140–142](../ROADMAP.md) |
| Validation overlay | The overlay re-validates drawn nodes instead of reading guard results, cannot prove a fix clears all violations, is unavailable under partial-graph grants, and lacks per-commit quality timelines and schema diagrams. | [Items 31, 75, 120, 121](../ROADMAP.md) |
| Ontology editor and DL Query | Classifier-backed property and individual entailments wait on F24. IRI policy stays in browser storage, rename skips IRIs inside triple terms, and automatic DL Query outside EL copies into memory for RL rules. | [Items 457, 610, 662, 1380](../ROADMAP.md) |
| Derived trees and explanations | Inferred named-class frames cap at 1,000 rows per part, materialized sources report unknown completeness, explanation links wait on F24 justifications, and **Classify tree** uses explicit POST pages. | [Item 1381](../ROADMAP.md) |
| Thesaurus editor | Caps at 2,000 narrower concepts per concept, 5,000 roots per scheme, and 100 search matches. Cross-dataset mappings show local IRIs only, `skosxl:labelRelation` is unedited, and SKOS write guards replace existing guards. | [Items 638–642](../ROADMAP.md) |
| Branch grants and entity history | Ontology writes check dataset-level access rather than branch-only grants, and undo/revert requires whole-branch writes. Entity History omits blank-node-only commits and reads the graph twice. | [Items 611, 765](../ROADMAP.md) |
| Browse edit mode and search | Browse edit defers SKOS-XL, collections, property assertions, keys, and chains, waits on full axiom loads, and keeps derived frames read-only. Search reads branch head only, and deleting a selected entity can leave a tree-reveal rejection ([term publishing](../server/README.md#linked-data-publishing)). | [Items 658, 660, 706, 707, 751](../ROADMAP.md) |

Notes and members forms in the Thesaurus editor stay read-only in multi-graph datasets, duplicate-text blank-node SKOS-XL labels render read-only, and Thesaurus label search and DL Query completion use separate name lookups rather than entity search.

## Configuration and usage

The following guides describe configuration and supported UI, command-line, HTTP, and library workflows. Exact HTTP contracts live in the [API reference](../API.md).

* [The Ask bar](../USAGE.md#the-ask-bar)
* [The Pattern pane](../USAGE.md#the-pattern-pane)
* [Finding paths on the query page](../USAGE.md#finding-paths-on-the-query-page)
* [The Explore overview](../USAGE.md#the-explore-overview)
* [Finding paths in Explore](../USAGE.md#finding-paths-in-explore)
* [Lenses on the graph](../USAGE.md#lenses-on-the-graph)
* [Algorithm lenses](../USAGE.md#algorithm-lenses)
* [Why is this inferred?](../USAGE.md#why-is-this-inferred)
* [Facets and Use in query](../USAGE.md#facets-and-use-in-query)
* [Arcs on the map](../USAGE.md#arcs-on-the-map)

## Roadmap

A standalone desktop application is planned, with its framework comparison and parity requirements in [U13](../specs/U13-desktop-application/README.md) ([roadmap item 746](../ROADMAP.md)). The current interface is served by the Sparkles server.

The remaining UI work includes governance items 1655–1659, presence and query-pool items 1630 and 1631, and items 27, 29, 31, 75, 101, 120, 121, 140–142, 395, 457, 610–615, 638–642, 658, 660, 662, 706, 707, 736–739, 749, 751, 765, 769, 770, 772, 986, 1380, and 1381 in the [central roadmap](../ROADMAP.md). The central roadmap owns priorities and dependencies, and its [completion paths](../ROADMAP.md#completion-paths-for-partially-complete-specs) link partially complete specs to their remaining work and acceptance criteria.
