---
description: Visual walkthrough of the Sparkles web workbench across navigation, querying, graph exploration, reasoning, ontology authoring, forms, maps, history, AI, and administration.
---

# UI tour and gallery

The Sparkles web workbench ships inside the server binary at `/ui/`. Controls appear automatically when enabled in the build and permitted by the caller's grants. Start `sparkles serve` and open `/ui/datasets?demo=ops-demo` to load a populated dataset and inspect these screens directly.

## App shell and command palette

The layout adapts from a desktop sidebar to a tablet icon rail and a phone navigation drawer. Outside inputs, `/` focuses page search when present, `?` opens the keyboard shortcuts reference, and `Ctrl+K` (`Cmd+K`) opens global search with prefix filters:

- **`@`:** entities.
- **`#`:** datasets and branches.
- **`?`:** saved queries.
- **`>`:** commands.

When a server [publishes other workbenches](../deploy/configure.md#published-workbenches),
its name and environment appear in the top bar or phone drawer. The switcher
shows each destination URL before navigation. Each host has its own sign-in
and dataset selection, even when the dataset names match.

The **Display** menu in the top bar groups entity name rendering (labels, prefixed names, and full IRIs), **Raw RDF**, theme selection, interface density, language preferences, and the keyboard shortcuts dialog while preserving full IRIs on copy.

Values display in human-readable form by default, with exact RDF syntax available on hover or copy:

- **Readable formatting:** strings hide quotes, five-digit or larger numbers use digit groups, dates and durations render in words, and booleans, languages, and other datatypes appear as small chips. Ill-typed literals keep their written form and name the datatype.
- **Hover and copy:** hovering shows exact RDF syntax, and copying always yields that syntax.
- **Raw RDF toggle:** **Raw RDF** in the **Display** menu switches every value to RDF 1.2 syntax with datatypes and full IRIs. The browser saves the choice while keeping current results, sort order, column widths, and scroll position.

![Unified Display menu opened over the dataset overview tabs showing entity name rendering, Raw RDF, theme, and density controls](../images/display-menu.png)

![Top bar search opened with Ctrl+K filtering entities matching org in the results listbox](../images/shell-search.png)

![Command palette on the Query page listing page commands, keyboard shortcuts, and navigation entries](../images/palette.png)

![Command palette in command mode filtering actions to Format query](../images/palette-commands.png)

![Keyboard shortcuts dialog opened over the Query page with scope filters, current-page bindings, and palette prefix hints](../images/shortcuts-dialog.png)

![App shell at a 900-pixel viewport showing the compact icon rail beside the Person class in the ontology editor](../images/shell-medium.png)

![Web UI on a phone with the navigation drawer, dataset switcher, server status, and theme controls open](../images/shell-phone.png)

![Command palette opened as a full-width sheet on a phone over the ontology workbench](../images/palette-phone.png)

## Query and visual patterns

The SPARQL editor pairs with synced visual patterns, plan profiling, faceted brushing, path overlays, and on-demand reasoning. See [Query, explore, and analytics](ui-query-and-explore.md#query-and-graphql-editors).

![SPARQL query editor showing a grouped SELECT query, execution phase timings, and tabular results](../images/query.png)

![CONSTRUCT query results rendered as a highlighted interactive graph](../images/graph.png)

![Synced Pattern pane mapping triple patterns to the SPARQL query and its seven result rows](../images/pattern.png)

![Pattern pane displaying the schema-fed predicate picker while editing a triple edge](../images/pattern-edit.png)

![Plan on pattern overlaying estimated and actual row counts beside the execution plan tree](../images/plan-pattern.png)

![Query result graph shown beside weighted shortest paths between selected nodes](../images/query-paths.png)

![Query page Facets tab brushing join years to insert a triple pattern and FILTER clause](../images/query-facets.png)

![Query page Options menu enabling Demand RDFS reasoning with a 322-derived-facts badge](../images/query-reasoning.png)

## Resource explorer and graph analysis

Explore opens any resource as an interactive graph with lenses, graph algorithms, facets, filters, paged groups, WebGL rendering, and shortest paths. See [Query, explore, and analytics](ui-query-and-explore.md#graph-exploration-and-analysis).

![Explore resource view rendering Atlas Open Data Foundation beside its properties and incoming references](../images/explore.png)

![Explore lenses encoding node degree, class membership, and inferred edges across the neighbourhood graph](../images/explore-lenses.png)

![Explore algorithm lenses sizing nodes by PageRank and colouring Leiden communities beside a score legend](../images/explore-algo-lenses.png)

![Explore Facets panel brushing age and employer distributions across drawn resources](../images/explore-facets.png)

![Explore Filters panel showing five of six nodes and four of five edges with the student predicate unchecked](../images/explore-filters.png)

![Group panel beside Logic 101 listing the first 100 of 250 graduate students with Draw this page](../images/explore-group.png)

![WebGL graph rendering Logic 101 and its students with 1,006 nodes and 1,005 edges](../images/explore-webgl.png)

![Explore Paths panel listing three shortest foaf:knows paths across twelve people with numbered edge overlays](../images/path-finder.png)

## Reasoning and proofs

Proof panels trace inferred types to asserted premises in nested trees or interactive SVG proof flow graphs with path highlighting and Mermaid export, flag stale proofs after new commits, test missing-fact hypotheses, and preview support removal on a branch. See [Reasoning and rules](reasoning-and-rules.md#explanations-diagnostics-and-entailment-diffs).

![Explore Why panel highlighting the two derivation steps from Alice Ng through Manager and Employee to Person](../images/explore-why.png)

![Explore Why panel in Flow mode drawing the interactive SVG derivation graph from Alice Ng to Person with an active path highlighted and a Copy Mermaid button](../images/explore-why-flow.png)

![Why panel flagging stale inferences two commits behind the active dataset state](../images/explore-why-stale.png)

![Explore Why-not panel showing a verified hypothesis for a missing type assertion](../images/explore-why-not.png)

![Preview of removing a supporting fact on a branch alongside the resulting reasoning diff](../images/reasoning-support-preview.png)

## Ontology workbench

The ontology editor pairs class, property, and individual trees with Manchester frames, OWL 2 EL classification, DL queries, materialized property views, dry-run diffs, bulk edits, imports, metrics, and discussions. See [Ontology and schema workbench](ui-ontology-workbench.md#owl-2-ontology-editor-and-review).

![Ontology editor showing the expanded class tree beside the Manchester-syntax frame of Professor](../images/ontology-editor.png)

![Ontology editor displaying asserted and OWL 2 EL classifier-inferred class trees side by side](../images/ontology-inferred.png)

![Ontology Diff view marking Professor under Employee and Teacher beside its Manchester frame and inferred parents](../images/ontology-diff.png)

![DL Query tab answering a Manchester class expression beside the Professor frame](../images/ontology-dl-query.png)

![Object property tree showing head of beneath works for with Functional checked in the frame](../images/ontology-properties.png)

![Ontology editor in Individuals mode showing the asserted individuals tree with Ada Lovelace selected](../images/ontology-individuals.png)

![Ontology editor in materialized inferred Object Properties mode showing performs in under related to with completeness notices](../images/ontology-materialized-properties.png)

![Ontology edit preview listing affected axioms and dry-run triple changes before committing](../images/ontology-preview.png)

![Ontology Bulk edits tab showing a find-and-replace over English labels from student to learner](../images/ontology-bulk.png)

![Ontology Imports tab displaying the import map and closure with cycles, unresolved imports, mapped imports, and fetched graphs](../images/ontology-imports.png)

![Ontology Header tab showing computed ontology metrics including the DL expressivity bound](../images/ontology-metrics.png)

![Discussion thread for the Professor class alongside its place in the hierarchy](../images/ontology-discussions.png)

## Ontology browser and inline editing

Browse serves read-focused term pages with cross-dataset lookups and branch-aware inline editing on desktop and mobile. See [Ontology and schema workbench](ui-ontology-workbench.md#ontology-browser-and-inline-editing).

![Browse landing page showing top classes with descriptions and live search results for mitoch](../images/browse-landing.png)

![Browse term page for mitochondrion with its hierarchy rail, definition, and cross-dataset lookup](../images/browse-term.png)

![Browse individual page for Ada showing read-only materialized inferred types Artist and Musician beside object assertions](../images/browse-materialized-individual.png)

![Browse term page in branch-aware inline edit mode with an updated mitochondrion definition ready to preview](../images/browse-edit.png)

![Browse inline edit preview showing six removed triples and six added triples before committing](../images/browse-edit-preview.png)

![Browse term page for mitochondrion on a phone viewport with the hierarchy rail below the definition](../images/browse-phone.png)

![Browse inline edit mode on a phone viewport showing the Definition field and bottom edit toolbar](../images/browse-edit-phone.png)

## SKOS thesaurus

The thesaurus workspace edits polyhierarchical SKOS schemes with multilingual labels, atomic drag-and-drop moves, and integrity checks. See [Ontology and schema workbench](ui-ontology-workbench.md#skos-thesaurus-and-visual-shacl-shapes).

![Thesaurus editor showing a polyhierarchical SKOS concept tree and multilingual preferred and alternative labels](../images/thesaurus-editor.png)

![Thesaurus editor previewing an atomic drag-and-drop move of Bats under Flying animals](../images/thesaurus-move.png)

![Thesaurus validation flagging a SKOS label conflict with an action to install a write guard](../images/thesaurus-checks.png)

## SHACL shapes, forms, and validation

Shape authoring, shape-driven data entry forms, schema browsing, and dataset or graph-overlay validation share one workspace. See [SHACL, ShEx, and write guards](validation-and-guards.md) and [Ontology and schema workbench](ui-ontology-workbench.md#stored-mappings-and-nested-forms).

![Visual SHACL shape editor displaying the Employer shape path from worksFor to organization beside Targets](../images/shape-editor.png)

![SHACL shape edit preview showing a commit-pinned RDF patch before saving](../images/shape-editor-preview.png)

![SHACL data entry form flagging an invalid email address with inline and server validation feedback](../images/forms.png)

![Editing form on a session branch displaying an inline age validation error](../images/forms-branch.png)

![Nested SKOS label form previewing validated changes before saving](../images/forms-nested.png)

![SKOS collection form choosing an ordered member from an sh:or alternative](../images/forms-list.png)

![Schema browser showing a class hierarchy, observed instance counts, and properties of the Person class](../images/schema.png)

![Dataset Validate panel showing ShEx validation results with a schema editor, shape map, and nonconformant node details](../images/validate.png)

![Resource explorer with SHACL violation badges on drawn nodes, severity legend, and a guard-checked fix preview](../images/validation-overlay.png)

## Maps and embeddings

Spatial results plot on an offline MapLibre basemap with great-circle arcs, and vector indexes project to 2D scatter maps with lasso selection. See [Query, explore, and analytics](ui-query-and-explore.md#spatial-and-embedding-maps).

![GeoSPARQL query results plotted as points and features on the offline MapLibre basemap](../images/map.png)

![World map drawing predicate-coloured great-circle arcs between located freight offices, partners, and employees](../images/map-arcs.png)

![Query results drawn on the map as labelled great-circle freight routes](../images/result-arcs.png)

![Embedding map projecting 6,000 freight shipment vectors to 2D by cargo class with a 1,055-shipment lasso selection](../images/embedding-map.png)

## History, diffs, and branches

Time sliders move queries and graphs across retained commits, while diff graphs, time-lapse views, entity history, branch graphs, and conflict-checked merge previews visualize changes before publication. See [Versions and branches](versions-and-branches.md).

![Query history highlighting Lea's removed checkout row and added platform row beside unchanged rows](../images/time-slider.png)

![Explore time slider highlighting added edges and dashed ghost edges between two commits](../images/time-slider-graph.png)

![Single-commit diff graph showing added facts in green alongside removed facts as dashed red ghosts](../images/diff-graph.png)

![Multi-commit diff time-lapse stepping through commit additions and removals with running totals](../images/diff-lapse.png)

![Entity history view listing commits that modified Professor with an expanded annotation diff and revert action](../images/entity-history.png)

![Dataset page listing branches above a commit history graph containing a merge commit](../images/branches.png)

![Merge preview showing two per-triple conflicts with per-conflict resolution choices](../images/merge.png)

## Ask, GraphRAG, and agent memory

Ask answers with verified SPARQL and cited rows, while GraphRAG and Memory inspect community hierarchies, human-readable memory cards, source quotes, supersession timelines, and entity resolution match proposals. See [MCP server and grounded Ask](mcp-and-ask.md) and [Agent memory, GraphRAG, and ingestion](agent-memory-and-graphrag.md).

![Ask answering a question with verified SPARQL at commit 4 and a citation highlighting Ana's row](../images/ask-answer.png)

![Ask drawer opened with Shift+A beside Browse for Professor with context-aware suggested questions](../images/ask-drawer.png)

![Ask drawer docked beside Query while summarizing results with a Stop control beside the prompt](../images/ask-steps.png)

![Agent query handoff view showing the proposed SPARQL query, stated assumptions, and verified term checks](../images/handoff.png)

![Explore overview drawing seven GraphRAG communities sized by members beside the selected community report](../images/explore-communities.png)

![Dataset Communities tab drawing a GraphRAG hierarchy as a treemap tinted by report status beside the selected report](../images/communities-map.png)

![Memory console showing fact, agent, source, and branch counts over cited fact cards with review status and conflict indicators](../images/memory.png)

![Resource explorer Memory tab for Ana Lima showing predicate provenance cards and a supersession timeline](../images/memory-facts.png)

![Memory Entity matches tab comparing candidate entity resolution proposals side by side with attribute agreement scores and review actions](../images/memory-matches.png)

## Datasets, sources, and administration

Dataset consoles group overview statistics, data and branches, validation, reasoning and views, governance and operations, sources, communities, and settings into tabbed panels alongside demo presets. Dedicated server screens track the Sources catalog, external registry previews, source withdrawals, ontology subtree watches, model allowlists, and notification channels. See [Datasets, branches, and admin](ui-datasets-and-admin.md) and [Limits and tradeoffs](../reference/limits.md#web-workbench).

![Dataset overview showing grouped navigation tabs, quad statistics, top predicates, and storage controls](../images/dataset.png)

![Sources catalog listing versioned vocabularies and datasets, shared chunk storage savings, and licence badges](../images/sources-catalog.png)

![Sources External registries tab previewing OBO Foundry ontologies with catalog-matched metadata for registered entries, single OWL distributions, and fetch or install actions](../images/sources-registries.png)

![Gene Ontology source detail showing catalog metadata, fetch and mirror promotion tasks, and pinned versions](../images/sources-detail.png)

![Gene Ontology source detail showing upstream check schedule, proposed release version, dataset usage, and mirror status](../images/sources-upstream.png)

![Gene Ontology version 2026-11-15 showing pinned files with SHA-256 digests, licence obligations, imports, and consuming graphs](../images/sources-version.png)

![Dataset Sources tab listing graphs loaded from catalog resources, storage savings, and commit 7 provenance manifest](../images/dataset-sources.png)

![Withdraw a source dialog categorizing dependent facts, inferences, and queries with draft branch comparison and consent](../images/source-withdrawal.png)

![Load a demo dataset dialog offering four starter presets and dataset options](../images/ui-demo-presets-dialog.png)

![Load a demo dataset dialog showing starter queries and guided steps after loading ops-demo](../images/ui-demo-presets-loaded.png)

![Watches page with a subtree watch on Professor expanded to list commits that modified watched terms](../images/watches.png)

![Server Models configuration form with a reorderable allowlist and typed per-model token, timeout, and pricing cards](../images/models-settings.png)

![Server Models configuration form displaying inline validation errors on context tokens and temperature](../images/models-settings-errors.png)

![Server Notifications panel showing ntfy and webhook channels, event routes, conditions, and recent deliveries](../images/notifications-settings.png)
