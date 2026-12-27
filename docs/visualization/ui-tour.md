---
description: Screenshot gallery of the Sparkles browser interface across querying, exploration, reasoning, ontology editing, forms, maps, history, AI and administration.
---

# Web UI tour and screenshot gallery

Every screen of the Sparkles browser interface at `/ui/` is grouped below by workflow,
linking to its guide for limits and controls.

## App shell and command palette

The shell adapts from desktop sidebar to tablet icon rail and phone drawer. Outside
inputs, `/` focuses the page-local search when present (otherwise opening the palette), and
`Ctrl+K` (`Cmd+K`) opens global search with prefix filters:

- **`@`:** entities.
- **`#`:** datasets and branches.
- **`?`:** saved queries.
- **`>`:** commands.

The top bar switches labels, prefixes and full IRIs while copying keeps the full IRI.

![Top bar search opened from a dataset page with Ctrl+K, filtering entities matching org in the results listbox.](../images/shell-search.png)

![Command palette on the Query page listing page commands, keyboard shortcuts, and navigation entries.](../images/palette.png)

![Command palette in command mode after typing >form, filtering to Format query.](../images/palette-commands.png)

![App shell at a 900-pixel viewport showing the compact icon rail beside the Person class in the ontology editor.](../images/shell-medium.png)

![Web UI on a phone with the navigation drawer, dataset switcher, server status, and theme controls open.](../images/shell-phone.png)

![Command palette opened as a full-width sheet on a phone over the ontology workbench.](../images/palette-phone.png)

## Query and visual patterns

The SPARQL editor pairs with synced visual patterns, plan profiling, faceted brushing,
path overlays and on-demand reasoning. See [Query page](explore-and-query.md#query-page).

![SPARQL query editor showing a grouped SELECT query, execution phase timings, and tabular results.](../images/query.png)

![CONSTRUCT query results rendered as a highlighted interactive graph.](../images/graph.png)

![The Pattern pane mapping the company, name, and optional home of each regional head to the SPARQL query and its seven result rows.](../images/pattern.png)

![Pattern pane displaying the schema-fed predicate picker while editing a triple edge.](../images/pattern-edit.png)

![Plan on pattern overlaying estimated and actual row counts beside the execution plan tree.](../images/plan-pattern.png)

![Query result graph shown beside weighted shortest paths between selected nodes.](../images/query-paths.png)

![Query page Facets tab brushing join years to insert a triple pattern and FILTER clause.](../images/query-facets.png)

![Query page Options menu enabling Demand RDFS reasoning with a 322-derived-facts badge.](../images/query-reasoning.png)

## Resource explorer and graph analysis

Explore opens any resource as an interactive graph with lenses, graph algorithms, facets,
filters, paged groups, WebGL rendering and shortest paths. See [Explore](explore-and-query.md#explore).

![Explore resource view rendering Atlas Open Data Foundation as an interactive graph beside its properties and incoming references.](../images/explore.png)

![Explore lenses encoding node degree, class membership, and inferred edges across the neighbourhood graph.](../images/explore-lenses.png)

![Explore with algorithm lenses sizing nodes by PageRank and colouring them by Leiden communities beside a score and community-size legend.](../images/explore-algo-lenses.png)

![Explore Facets panel brushing age and employer distributions across drawn resources.](../images/explore-facets.png)

![The Filters panel shows five of six nodes and four of five edges with the student predicate unchecked.](../images/explore-filters.png)

![The group panel beside Logic 101 lists the first 100 of 250 graduate students and offers Draw this page.](../images/explore-group.png)

![The WebGL graph shows Logic 101 and its students with 1,006 nodes and 1,005 edges.](../images/explore-webgl.png)

![Resource explorer with the Paths panel listing three shortest foaf:knows paths from Freya Lindqvist to Lukáš Novák across twelve people with numbered edge overlays.](../images/path-finder.png)

## Reasoning and proofs

Proof panels trace inferred types to premises, flag stale proofs, check hypotheses and
preview support removal. See [Inference proofs](explore-and-query.md#inference-proofs).

![The highlighted path from Alice Ng through Manager and Employee to Person matches the two steps in the Why proof panel.](../images/explore-why.png)

![Why panel flagging stale inferences that are two commits behind the active dataset state.](../images/explore-why-stale.png)

![Explore Why-not panel showing a verified hypothesis for a missing type assertion.](../images/explore-why-not.png)

![Previewing the removal of a supporting fact alongside the resulting reasoning changes.](../images/reasoning-support-preview.png)

## Ontology workbench

The ontology editor pairs class, property and individual trees with Manchester frames,
OWL 2 EL classification, DL queries, materialized property views, dry-run diffs, bulk
edits, imports, metrics and discussions. See [Ontology editor](ontology-workbench.md#ontology-editor).

![Ontology editor showing the expanded class tree beside the Manchester-syntax frame of Professor.](../images/ontology-editor.png)

![Ontology editor displaying asserted and OWL 2 EL classifier-inferred class trees side by side.](../images/ontology-inferred.png)

![The Diff view marks Professor under Employee and Teacher, and its frame lists the explicit restriction and both inferred direct parents.](../images/ontology-diff.png)

![DL Query tab answering a Manchester class expression beside the Professor frame.](../images/ontology-dl-query.png)

![The object property tree shows head of beneath works for, with Functional checked in the frame.](../images/ontology-properties.png)

![Ontology editor in Individuals mode showing the asserted individuals tree with Ada Lovelace selected.](../images/ontology-individuals.png)

![Ontology editor in materialized inferred Object Properties mode showing performs in under related to with materialized inferred axioms and completeness notices.](../images/ontology-materialized-properties.png)

![Ontology edit preview listing affected axioms and dry-run triple changes before committing.](../images/ontology-preview.png)

![Ontology Bulk edits tab showing a find-and-replace query over English labels from student to learner with two matching changes listed.](../images/ontology-bulk.png)

![Ontology Imports tab displaying the import map and closure with a cycle between two library graphs, an unresolved import, a mapped import, and a fetched graph.](../images/ontology-imports.png)

![Ontology header tab showing computed ontology metrics including the DL expressivity bound.](../images/ontology-metrics.png)

![Discussion thread for the selected Professor class alongside its place in the hierarchy.](../images/ontology-discussions.png)

## Ontology browser and inline editing

Browse offers read-focused term pages with cross-dataset matches and branch-aware inline
editing on desktop and mobile. See [Ontology browser](ontology-workbench.md#ontology-browser).

![Browse landing page showing top classes with descriptions and live search results for mitoch.](../images/browse-landing.png)

![Browse term page for mitochondrion with its hierarchy rail, definition, and cross-dataset lookup.](../images/browse-term.png)

![Browse individual page for Ada displaying read-only materialized inferred types Artist and Musician alongside materialized object assertions.](../images/browse-materialized-individual.png)

![Browse term page in branch-aware inline edit mode with an updated mitochondrion definition ready to preview.](../images/browse-edit.png)

![A curator adds ATP synthesis to the definition of mitochondrion, and the preview shows six triples removed and six added.](../images/browse-edit-preview.png)

![Browse term page for mitochondrion on a phone viewport with the hierarchy rail accessible below the definition.](../images/browse-phone.png)

![Browse inline edit mode on a phone viewport showing the Definition field and the bottom edit toolbar.](../images/browse-edit-phone.png)

## SKOS thesaurus

The thesaurus workspace edits polyhierarchical SKOS schemes with multilingual labels,
atomic moves and integrity checks. See [Thesaurus editor](ontology-workbench.md#thesaurus-editor).

![Thesaurus editor showing a polyhierarchical SKOS concept tree and multilingual preferred and alternative labels.](../images/thesaurus-editor.png)

![Moving Bats under Flying animals previews the atomic change to both sides of the hierarchy.](../images/thesaurus-move.png)

![Thesaurus validation flags a conflict between SKOS label types and offers to install a write guard.](../images/thesaurus-checks.png)

## SHACL shapes, forms, and validation

Shape authoring, shape-driven forms, schema browsing and dataset or graph-overlay
validation live in one workspace. See [SHACL editor](ontology-workbench.md#visual-shacl-shape-editor).

![The Employer shape shows the path from worksFor to organization beside Targets in the SHACL shape editor.](../images/shape-editor.png)

![SHACL shape edit preview showing a commit-pinned RDF patch before saving.](../images/shape-editor-preview.png)

![SHACL data entry form flagging an invalid email address with inline and server validation feedback.](../images/forms.png)

![Editing form on a session branch showing an inline age validation error.](../images/forms-branch.png)

![A nested SKOS label form shows the proposed changes before saving.](../images/forms-nested.png)

![SKOS collection form choosing an ordered member from an sh:or alternative.](../images/forms-list.png)

![Schema browser showing a class hierarchy, observed instance counts, and properties of the selected Person class.](../images/schema.png)

![Dataset Validate panel running a ShEx schema and shape map against the default graph with nonconformant node details beside OWL 2 RL consistency checks.](../images/validate.png)

![Resource explorer with SHACL violation badges on drawn nodes, the severity legend, and a suggested-fix preview checked against the write-time guard.](../images/validation-overlay.png)

## Maps and embeddings

Spatial results plot on an offline MapLibre basemap with great-circle arcs, and vector
indexes project to 2D scatter maps with lasso selection. See [Maps](explore-and-query.md#maps).

![GeoSPARQL query results plotted as points and features on the offline MapLibre basemap.](../images/map.png)

![Resource explorer showing a freight company graph on a world map with great-circle arcs from its head office in Dubai to offices, partners, and employees across six continents coloured by predicate.](../images/map-arcs.png)

![Query results drawn on the map as labelled great-circle freight routes.](../images/result-arcs.png)

![Embedding map projecting 6,000 64-dimensional freight shipment vectors to 2D by cargo class, with a lasso selecting 1,055 shipments for Use in query or Open as graph.](../images/embedding-map.png)

## History, diffs, and branches

Time sliders, commit and time-lapse diff graphs, entity history, branch graphs and
conflict-checked merge previews share retained commits. See [History](explore-and-query.md#history-and-time-travel).

![Query history marks Lea’s checkout row as removed and her platform row as added while Kai and Noor remain unchanged.](../images/time-slider.png)

![Explore time slider highlighting added edges and dashed ghost edges between two commits.](../images/time-slider-graph.png)

![Single-commit diff graph drawing a new employee, a new job title, and a move to Los Angeles in green alongside removed facts as dashed red ghosts.](../images/diff-graph.png)

![Multi-commit diff time-lapse stepping through commit additions and removals with running totals.](../images/diff-lapse.png)

![Entity history view listing commits that modified Professor with an expanded annotation diff and a button to revert commit 2.](../images/entity-history.png)

![Dataset page listing its branches above a commit history graph that includes a merge.](../images/branches.png)

![Merge page previewing a merge of one branch into main with two per-triple conflicts and a choice of which side to take for each.](../images/merge.png)

## Ask, GraphRAG, and agent memory

Ask answers with checked SPARQL and cited rows, while GraphRAG and Memory inspect
community summaries, quotes and supersession timelines. See [Ask and memory](explore-and-query.md#ask-graphrag-and-agent-memory).

![Ask shows the team query, Ana Lima and Kai Ito at commit 4, and a citation highlighting Ana’s row.](../images/ask-answer.png)

![Ask drawer opened with Shift+A beside the Browse page for Professor, offering context-aware suggested questions about the selected class.](../images/ask-drawer.png)

![Ask drawer docked beside the Query page while running, showing Summarizing after query results arrive with Stop beside the prompt field.](../images/ask-steps.png)

![Agent query handoff view showing the proposed query, stated assumptions, and verified term checks.](../images/handoff.png)

![Explore overview drawing seven GraphRAG communities of a freight network as circles sized by members and coloured by report status, with the head office selected beside its report, findings, sub-communities, and members.](../images/explore-communities.png)

![Dataset Communities tab drawing a GraphRAG hierarchy as a treemap sized by members and tinted by report status beside the selected community report.](../images/communities-map.png)

![Memory page showing fact, agent, source, and branch counts over a search with fact cards displaying review status, confidence, provenance, quotes, and conflict indicators.](../images/memory.png)

![Resource explorer Memory tab for Ana Lima with predicate provenance cards and a supersession timeline pairing the superseded team res:platform with res:payments.](../images/memory-facts.png)

## Datasets, watches, and administration

Dataset controls manage running queries (**Dataset activity**, targeting the chosen
registration even on colliding IDs), **Views** (up to 100-row WebSocket previews, halting
above 50,000 distinct or ordered rows), durable jobs, deliveries, reasoning imports,
**RDFS on read**, combined SHACL/ShEx write guards, branch suites and gate overrides
(head-pinned and invalidated if the candidate changes). Demo presets load starter queries;
watches track asserted or inferred ontology subtrees; server settings govern models and notifications.

### Release board

The read-only release board at `/ui/datasets/NAME/releases?source=BRANCH&target=BRANCH`
previews a merge's impact on stored queries and vocabulary locks. Gate-pinned queries
(evaluated with the suite's exact query text) appear separately from remaining queries,
with one state each: **Unchanged** (identical rows on both branches, or target already has
every change), **Changed** (row and statement diffs), **Blocked** (suite report),
**Unavailable** (answer cannot be read or judged, such as a missing catalog version or
when the target is ahead of source) and **Unsupported** (updates, un-defaulted parameters
or nondeterministic queries).

The board reads branch heads over asserted data; when the target lacks extra commits,
source head approximates the merged candidate except for gate run records (marked if they
differ). **Vocabulary upgrades** compares the old and new lock pins (version and digest)
of each lock proposal on the source branch. Boards mark out of date when branches, suites
or queries move. Separate audiences and merged-candidate evaluation are tracked in
[item 1767](../ROADMAP-DETAILS.md#tier-3-big-bets).

![Dataset overview page showing dataset statistics and storage controls.](../images/dataset.png)

### Sources and provenance

The **Sources** catalog lists registered sources, vocabularies and datasets, tracks fetched
files, schedules upstream checks, promotes mirrors and inspects version licences and imports.
Each dataset's **Sources** tab shows loaded graphs, load provenance manifests and withdrawal
impact previews. See [Sources](README.md#sources) and [resource catalog](../server/README.md#resource-catalog).

![Sources catalog listing versioned vocabularies and datasets, storage savings across shared compressed chunks, and licence acceptance badges.](../images/sources-catalog.png)

![Gene Ontology source detail showing catalog metadata, completed fetch and mirror promotion tasks, and registered versions with pin and retirement badges.](../images/sources-detail.png)

![Gene Ontology source detail scrolled to its upstream check schedule, proposed release version, dataset usage totals, and mirror promotion status.](../images/sources-upstream.png)

![Gene Ontology version 2026-11-15 showing pinned files with SHA-256 digests, licence obligations and NOTICE link, imported vocabularies, and consuming dataset graphs.](../images/sources-version.png)

![Dataset Sources tab listing graphs loaded from catalog resources, storage savings, and the commit 7 provenance manifest with reload and withdrawal controls.](../images/dataset-sources.png)

![Withdraw a source dialog categorizing dependent facts, inferences, and registered queries into Lost, Survives via other support, and Unknown or capped buckets with draft branch comparison and explicit consent.](../images/source-withdrawal.png)

![Load a demo dataset dialog listing the four demo presets and dataset options.](../images/ui-demo-presets-dialog.png)

![Load a demo dataset dialog showing starter queries and guided steps after loading ops-demo.](../images/ui-demo-presets-loaded.png)

![Watches page with a subtree watch on Professor expanded to list the commits that modified watched terms.](../images/watches.png)

![Server Models configuration form showing a reorderable allowlist of three models and typed per-model token, temperature, timeout, structured-output, and pricing cards.](../images/models-settings.png)

![Server Models configuration form displaying inline validation errors on context tokens and temperature.](../images/models-settings-errors.png)

![Server Notifications panel showing ntfy and webhook channels, event routes, active conditions, and recent deliveries.](../images/notifications-settings.png)
