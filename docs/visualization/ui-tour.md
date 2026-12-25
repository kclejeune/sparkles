---
description: Visual tour of the Sparkles browser interface across querying, graph exploration, reasoning, ontology editing, SHACL forms, maps, history, Ask, agent memory, and server administration.
---

# Web UI tour and screenshot gallery

The Sparkles browser interface at `/ui/` brings SPARQL querying, graph exploration, OWL and SKOS curation, SHACL validation, versioned history, Ask, and server administration into one workspace. Every workflow screen is grouped below by task with links to its detailed guide.

## App shell and command palette

The application shell adapts from desktop sidebars to a compact icon rail and a mobile navigation drawer while keeping dataset, branch, and label-display controls in the top bar. Outside inputs, `/` focuses the active page search or opens the palette. Press `Ctrl+K` or `Cmd+K` to open the command palette with `@` for entities, `#` for datasets and branches, `?` for saved queries, and `>` for commands. The top bar switches between labels, prefixes, and full IRIs, while copying always preserves the full IRI.

![Top bar search opened from a dataset page with Ctrl+K, filtering entities matching org in the results listbox.](../images/shell-search.png)

![Command palette on the Query page listing page commands, keyboard shortcuts, and navigation entries.](../images/palette.png)

![Command palette in command mode after typing >form, filtering to Format query.](../images/palette-commands.png)

![App shell at a 900-pixel viewport showing the compact icon rail beside the Person class in the ontology editor.](../images/shell-medium.png)

![Web UI on a phone with the navigation drawer, dataset switcher, server status, and theme controls open.](../images/shell-phone.png)

![Command palette opened as a full-width sheet on a phone over the ontology workbench.](../images/palette-phone.png)

## Query and visual patterns

The Query workspace combines a SPARQL editor with synchronized visual pattern editing, execution plan inspection, faceted filtering, path views, and on-demand reasoning controls. See [Query page](explore-and-query.md#query-page) and [Querying](../querying/README.md).

![SPARQL query editor showing a grouped SELECT query, execution phase timings, and tabular results.](../images/query.png)

![CONSTRUCT query results rendered as a highlighted interactive graph.](../images/graph.png)

![The Pattern pane mapping the company, name, and optional home of each regional head to the SPARQL query and its seven result rows.](../images/pattern.png)

![Pattern pane displaying the schema-fed predicate picker while editing a triple edge.](../images/pattern-edit.png)

![Plan on pattern overlaying estimated and actual row counts beside the execution plan tree.](../images/plan-pattern.png)

![Query result graph shown beside weighted shortest paths between selected nodes.](../images/query-paths.png)

![Query page Facets tab brushing join years to insert a triple pattern and FILTER clause.](../images/query-facets.png)

![Query page Options menu enabling Demand RDFS reasoning with a 322-derived-facts badge.](../images/query-reasoning.png)

## Resource explorer and graph analysis

Explore opens any resource as an interactive neighbourhood graph alongside its properties, incoming links, visual lenses, graph algorithms, facets, and shortest-path overlays. See [Explore](explore-and-query.md#explore) and [Search and graph analysis](../search/README.md).

![Explore resource view rendering Atlas Open Data Foundation as an interactive graph beside its properties and incoming references.](../images/explore.png)

![Explore lenses encoding node degree, class membership, and inferred edges across the neighbourhood graph.](../images/explore-lenses.png)

![Explore with algorithm lenses sizing nodes by PageRank and colouring them by Leiden communities beside a score and community-size legend.](../images/explore-algo-lenses.png)

![Explore Facets panel brushing age and employer distributions across drawn resources.](../images/explore-facets.png)

![The Filters panel shows five of six nodes and four of five edges with the student predicate unchecked.](../images/explore-filters.png)

![The group panel beside Logic 101 lists the first 100 of 250 graduate students and offers Draw this page.](../images/explore-group.png)

![The WebGL graph shows Logic 101 and its students with 1,006 nodes and 1,005 edges.](../images/explore-webgl.png)

![Resource explorer with the Paths panel listing three shortest foaf:knows paths from Freya Lindqvist to Lukáš Novák across twelve people with numbered edge overlays.](../images/path-finder.png)

## Reasoning and proofs

Explore traces inferred types back to their asserted premises, flags inferences whose supporting commit has moved on, checks hypotheses for missing types, and previews what removing a support fact would change. See [Follow an inference](explore-and-query.md#follow-an-inference) and [Reasoning and rules](../reasoning/README.md).

![The highlighted path from Alice Ng through Manager and Employee to Person matches the two steps in the Why proof panel.](../images/explore-why.png)

![Why panel flagging stale inferences that are two commits behind the active dataset state.](../images/explore-why-stale.png)

![Explore Why-not panel showing a verified hypothesis for a missing type assertion.](../images/explore-why-not.png)

![Previewing the removal of a supporting fact alongside the resulting reasoning changes.](../images/reasoning-support-preview.png)

## Ontology workbench

The ontology editor pairs class, property, and individual hierarchies with Manchester-syntax frames, OWL 2 EL classification, DL queries, materialized property views, dry-run edit previews, bulk replacements, import closure management, metrics, and discussions. See [Ontology editor](ontology-workbench.md#ontology-editor) and [OWL 2 classification](../reasoning/owl-classification.md).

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

Browse presents a read-focused reference view of classes, individuals, definitions, and cross-dataset matches, with branch-aware inline editing and dry-run previews on desktop and mobile viewports. See [Ontology browser](ontology-workbench.md#ontology-browser).

![Browse landing page showing top classes with descriptions and live search results for mitoch.](../images/browse-landing.png)

![Browse term page for mitochondrion with its hierarchy rail, definition, and cross-dataset lookup.](../images/browse-term.png)

![Browse individual page for Ada displaying read-only materialized inferred types Artist and Musician alongside materialized object assertions.](../images/browse-materialized-individual.png)

![Browse term page in branch-aware inline edit mode with an updated mitochondrion definition ready to preview.](../images/browse-edit.png)

![A curator adds ATP synthesis to the definition of mitochondrion, and the preview shows six triples removed and six added.](../images/browse-edit-preview.png)

![Browse term page for mitochondrion on a phone viewport with the hierarchy rail accessible below the definition.](../images/browse-phone.png)

![Browse inline edit mode on a phone viewport showing the Definition field and the bottom edit toolbar.](../images/browse-edit-phone.png)

## SKOS thesaurus

The thesaurus workspace manages polyhierarchical SKOS concept schemes with multilingual labels, atomic drag-and-drop moves, and SKOS integrity checks. See [Thesaurus editor](ontology-workbench.md#thesaurus-editor).

![Thesaurus editor showing a polyhierarchical SKOS concept tree and multilingual preferred and alternative labels.](../images/thesaurus-editor.png)

![Moving Bats under Flying animals previews the atomic change to both sides of the hierarchy.](../images/thesaurus-move.png)

![Thesaurus validation flags a conflict between SKOS label types and offers to install a write guard.](../images/thesaurus-checks.png)

## SHACL shapes, forms, and validation

Sparkles provides a visual SHACL shape editor, shape-driven data entry forms with branch review and nested structures, a schema browser, and dataset-wide or graph-overlay validation. See [Visual SHACL shape editor](ontology-workbench.md#visual-shacl-shape-editor) and [SHACL and ShEx](../reasoning/validation.md).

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

Spatial queries and located graph links render on an offline MapLibre basemap with great-circle arcs, while high-dimensional embeddings project to an interactive 2D scatter map with lasso selection. See [Maps](explore-and-query.md#maps) and [Vector search and embeddings](../search/README.md#vector-search-and-embeddings).

![GeoSPARQL query results plotted as points and features on the offline MapLibre basemap.](../images/map.png)

![Resource explorer showing a freight company graph on a world map with great-circle arcs from its head office in Dubai to offices, partners, and employees across six continents coloured by predicate.](../images/map-arcs.png)

![Query results drawn on the map as labelled great-circle freight routes.](../images/result-arcs.png)

![Embedding map projecting 6,000 64-dimensional freight shipment vectors to 2D by cargo class, with a lasso selecting 1,055 shipments for Use in query or Open as graph.](../images/embedding-map.png)

## History, diffs, and branches

Commit-pinned history powers row and graph comparisons across retained commits, single-commit and time-lapse diff graphs, per-entity annotation history, branch graphs, and conflict-resolving merge previews. See [History and time travel](explore-and-query.md#history-and-time-travel) and [Versions and branches](../storage/versioning.md).

![Query history marks Lea’s checkout row as removed and her platform row as added while Kai and Noor remain unchanged.](../images/time-slider.png)

![Explore time slider highlighting added edges and dashed ghost edges between two commits.](../images/time-slider-graph.png)

![Single-commit diff graph drawing a new employee, a new job title, and a move to Los Angeles in green alongside removed facts as dashed red ghosts.](../images/diff-graph.png)

![Multi-commit diff time-lapse stepping through commit additions and removals with running totals.](../images/diff-lapse.png)

![Entity history view listing commits that modified Professor with an expanded annotation diff and a button to revert commit 2.](../images/entity-history.png)

![Dataset page listing its branches above a commit history graph that includes a merge.](../images/branches.png)

![Merge page previewing a merge of one branch into main with two per-triple conflicts and a choice of which side to take for each.](../images/merge.png)

## Ask, GraphRAG, and agent memory

Ask answers plain-language questions with checked SPARQL queries and cited rows from either a dedicated page or a context-aware docked drawer, while GraphRAG community views and agent memory panels inspect summaries, provenance, and supersession timelines. See [Ask, GraphRAG, and agent memory](explore-and-query.md#ask-graphrag-and-agent-memory) and [AI and agents](../ai/README.md).

![Ask shows the team query, Ana Lima and Kai Ito at commit 4, and a citation highlighting Ana’s row.](../images/ask-answer.png)

![Ask drawer opened with Shift+A beside the Browse page for Professor, offering context-aware suggested questions about the selected class.](../images/ask-drawer.png)

![Ask drawer docked beside the Query page while running, showing Summarizing after query results arrive with Stop beside the prompt field.](../images/ask-steps.png)

![Agent query handoff view showing the proposed query, stated assumptions, and verified term checks.](../images/handoff.png)

![Explore overview drawing seven GraphRAG communities of a freight network as circles sized by members and coloured by report status, with the head office selected beside its report, findings, sub-communities, and members.](../images/explore-communities.png)

![Dataset Communities tab drawing a GraphRAG hierarchy as a treemap sized by members and tinted by report status beside the selected community report.](../images/communities-map.png)

![Memory page showing fact, agent, source, and branch counts over a search with fact cards displaying review status, confidence, provenance, quotes, and conflict indicators.](../images/memory.png)

![Resource explorer Memory tab for Ana Lima with predicate provenance cards and a supersession timeline pairing the superseded team res:platform with res:payments.](../images/memory-facts.png)

## Datasets, watches, and administration

**Dataset activity** lists running queries by ID. Cancellation targets the
selected registration even when two callers use the same ID. **Views** lists
definitions and starts a WebSocket preview on main. The preview displays
up to 100 rows and stops above 50,000 distinct or ordered rows. Administrators
can create and delete views, inspect jobs and deliveries, cancel jobs and retry
eligible failures.

The reasoning panel selects data and ontology graphs, sets import policy,
accepts JSON location mappings and refreshes imports. **RDFS on read** takes
a dataset graph or a schema file. **Write validation** saves SHACL and ShEx
guards together with independent sources, modes and baselines.

Branch settings list required suites and gate runs. A merge preview distinguishes
a gate refusal from a write guard report. An administrator can preview an
override with a reason for the listed checks. The override applies to the two
reviewed heads and expires when the candidate changes.

### Release board

The release board shows what a merge would do to the dataset's stored queries before
anyone merges it. It opens from **Release board** on the merge page, at
`/ui/datasets/NAME/releases?source=BRANCH&target=BRANCH`, and it only reads.

Each required gate suite has a table of the answers that its checks pin, and the remaining
stored queries follow in a table of their own. Every answer has one state.

- **Unchanged:** the query returns the same rows on both branches, or the target already has
  every change.
- **Changed:** the rows differ. Opening the state lists the added and removed rows, and
  **Statements** lists the changed statements that name a term of one row.
- **Blocked:** a check of the suite refuses the merge. Opening the state shows its report.
- **Unavailable:** the answer could not be read or judged, and the board gives the reason.
- **Unsupported:** the definition cannot be compared, as with an update, a required
  parameter without a default or a query whose answer changes on every run.

The gate judges the merged candidate, while the answers are read from the two branch heads
over asserted data. When the target has commits that the source lacks, the board reports the
gate verdict and leaves the other answers unavailable until the target is merged into the
source. Otherwise the source head holds the candidate's data except the gate run records,
which a merge leaves on their own branch. If the heads hold different run records, or the
board cannot compare them, it says that its states compare the branch heads and not the merge
candidate. The run records that the merge itself writes are never part of the comparison.

An answer that a gate pins is read with the exact query text that the suite names. It is
unavailable when the catalog no longer holds that version or holds another query under the
same version number. The audience column shows the
visibility of the stored query.

**Vocabulary upgrades** compares the old and new locks of each
[lock proposal](../API.md#source-manager) on the source branch, with the version and digest
of every changed pin. The impact table below covers all changes of the branch, because a
proposal records locks and loads no vocabulary. A board whose branches, suites or queries
have changed is marked out of date and keeps describing the commits it names. Separate
audiences and answers on a merged candidate are
[item 1767](../ROADMAP-DETAILS.md#tier-3-big-bets).

Dataset overview pages summarize top classes and storage controls, the **Load a demo dataset** dialog seeds sample presets with prefilled starter queries, Watches track commits touching watched ontology subtrees, and Server administration configures model allowlists and notification channels. See [Deployment and operations](../operations/README.md) and [model settings](../USAGE.md#changing-models-and-keys-at-runtime).

![Dataset overview page showing dataset statistics and storage controls.](../images/dataset.png)

![Load a demo dataset dialog listing the four demo presets and dataset options.](../images/ui-demo-presets-dialog.png)

![Load a demo dataset dialog showing starter queries and guided steps after loading ops-demo.](../images/ui-demo-presets-loaded.png)

![Watches page with a subtree watch on Professor expanded to list the commits that modified watched terms.](../images/watches.png)

![Server Models configuration form showing a reorderable allowlist of three models and typed per-model token, temperature, timeout, structured-output, and pricing cards.](../images/models-settings.png)

![Server Models configuration form displaying inline validation errors on context tokens and temperature.](../images/models-settings-errors.png)

![Server Notifications panel showing ntfy and webhook channels, event routes, active conditions, and recent deliveries.](../images/notifications-settings.png)
