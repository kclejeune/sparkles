---
description: Find each feature of the Sparkles web UI, from the query editor and graph explorer to ontology editing, reviews, agent memory and administration.
---

# Workbench and console features

The web UI ships inside the server binary and opens at `/ui/` on the server's address. This
catalog lists every surface by task and links to its guide and screenshots in the
[UI tour](../visualization/ui-tour.md).

Actions appear when the build enables the feature and the caller holds the required grant.
For graph size and editing caps, see [workbench limits](../guides-limitations.md#web-workbench).

## Navigation and queries

### App shell and palette

[See the shell screenshots](../visualization/ui-tour.md#app-shell-and-command-palette).

- **Responsive shell:** desktop sidebars fold to an icon rail on tablets and a navigation
  drawer on phones, keeping dataset, branch and label controls in the top bar.
- **Display modes:** switch labels, prefixes and full IRIs in the top bar; copying always
  keeps the full IRI.
- **Command palette:** press `/` for search or `Ctrl+K` to jump across entities, datasets,
  branches, saved queries and commands (see prefixes in the
  [UI tour](../visualization/ui-tour.md#app-shell-and-command-palette)).

### Query, pattern and profiler

[See the Query screenshots](../visualization/ui-tour.md#query-and-visual-patterns).

- **SPARQL editor:** [write and run queries](../visualization/explore-and-query.md#query-page)
  with live formatting, lint diagnostics and phase timings.
- **Pattern pane:** [edit the query as a graph](../USAGE.md#the-pattern-pane) synchronized
  with the SPARQL text and a schema-fed predicate picker.
- **Plan profiler:** [compare estimated and actual rows](../USAGE.md#the-plan-on-the-pattern)
  on the pattern overlay or in the execution plan tree.
- **Facets:** [brush values and ranges](../USAGE.md#facets-and-use-in-query) to insert
  filters back into the query.
- **Reasoning selector:** [pick query-time entailment](../visualization/explore-and-query.md#reasoning-selector)
  and inspect the derived-fact count badge.
- **Result paths:** inspect weighted shortest paths between selected result nodes.

## Graph exploration and analysis

[See Explore screenshots](../visualization/ui-tour.md#resource-explorer-and-graph-analysis),
[proofs](../visualization/ui-tour.md#reasoning-and-proofs), and
[maps](../visualization/ui-tour.md#maps-and-embeddings).

- **Neighbourhood graph:** [expand, filter and group](../visualization/explore-and-query.md#filter-and-expand-a-neighbourhood)
  nodes around any resource. WebGL draws the larger graphs smoothly.
- **Visual lenses:** [size and colour nodes](../USAGE.md#lenses-on-the-graph) by degree,
  class or inferred edges, or apply [algorithm lenses](../USAGE.md#algorithm-lenses) such
  as PageRank and Leiden communities.
- **Path finder:** [trace shortest paths](../USAGE.md#finding-paths-in-explore) between two
  resources with numbered edge overlays.
- **Inference proofs:** [follow a derived fact](../visualization/explore-and-query.md#follow-an-inference)
  in the Why panel, spot stale proofs, test hypotheses in Why-not and preview support removal.
- **Maps and embeddings:** [plot GeoSPARQL points and arcs](../visualization/explore-and-query.md#maps)
  on an offline basemap, or lasso clusters in the [embedding map](../USAGE.md#the-embedding-map).

## Modelling, shapes and history

### Ontology workbench

[See the ontology editor](../visualization/ui-tour.md#ontology-workbench) and
[browser screenshots](../visualization/ui-tour.md#ontology-browser-and-inline-editing).

- **Class and property editor:** [edit classes, properties and individuals](../visualization/ontology-workbench.md#ontology-editor)
  in Manchester frames beside OWL 2 EL inferred hierarchies and dry-run previews.
- **Diff and DL queries:** compare asserted and inferred parents, or evaluate Manchester
  class expressions directly.
- **Materialized views and imports:** inspect materialized property axioms, manage import
  closures, run bulk label replacements and read DL expressivity metrics.
- **Ontology browser:** [read and edit definitions](../visualization/ontology-workbench.md#ontology-browser)
  on a domain-expert view with branch-aware previews on desktop and phone.
- **Discussions:** [review and comment](../visualization/ontology-workbench.md#ontology-review)
  on terms before changes merge to `main`.

### Shapes, SKOS and forms

[See shapes and forms](../visualization/ui-tour.md#shacl-shapes-forms-and-validation) and
[the thesaurus](../visualization/ui-tour.md#skos-thesaurus).

- **SHACL shape editor:** [edit shapes visually](../visualization/ontology-workbench.md#visual-shacl-shape-editor)
  with commit-pinned RDF Patch previews before saving.
- **SKOS thesaurus:** [manage polyhierarchical concepts](../visualization/ontology-workbench.md#thesaurus-editor),
  multilingual labels, atomic moves and SKOS integrity checks.
- **Editing forms:** [enter data through shapes](../USAGE.md#editing-forms), including
  nested structures and `sh:or` choices, on a review branch.
- **Validation overlays:** [run SHACL or ShEx](../reasoning/validation.md) across a graph,
  inspect node badges and preview suggested fixes against write guards.

### History, branches and reviews

[See history and branch screenshots](../visualization/ui-tour.md#history-diffs-and-branches).

- **Time slider:** [inspect earlier commits](../USAGE.md#the-time-slider) as changed result
  rows or ghost edges in the graph.
- **Commit diffs:** [step through changes](../visualization/explore-and-query.md#history-and-time-travel)
  across a single commit, a multi-commit time lapse or one entity's history with revert.
- **Branches and merges:** [preview merges](../storage/versioning.md), resolve per-triple
  conflicts and check required gate runs before landing on `main`.

## Ask, memory and GraphRAG

[See Ask and memory screenshots](../visualization/ui-tour.md#ask-graphrag-and-agent-memory).

- **Ask workspace and drawer:** [ask in plain language](../ai/README.md#questions-in-plain-language)
  from the dedicated page or docked drawer (`Shift+A`), with cited rows and live query steps.
- **Query handoff:** inspect proposed agent queries, stated assumptions and verified term checks.
- **Agent memory:** [review saved facts](../ai/README.md#agent-memory), source quotes,
  confidence, conflict indicators and supersession timelines.
- **GraphRAG communities:** [browse community reports](../ai/graphrag-and-ingestion.md) as
  packed circles in Explore or as a dataset treemap.

## Administration

[See the admin screenshots](../visualization/ui-tour.md#datasets-watches-and-administration).

- **Datasets and activity:** upload data, tune indexes and quotas, inspect statistics and
  cancel running queries by registration.
- **Views, jobs and gates:** manage incremental view previews, durable jobs, reasoning
  imports, write guards and branch override reasons.
- **Backups:** [create, verify and restore repositories](../deploy/backup-and-restore.md).
- **Access:** create scoped tokens and limit callers to specific datasets.
- **Settings and notifications:** [configure models](../USAGE.md#changing-models-and-keys-at-runtime),
  channels and delivery status ([monitoring](../deploy/monitoring.md)).
- **Watches:** follow commits that touch a watched ontology subtree.

[Replication](../deploy/replication.md) is configured on each server process and has no
page in the web UI.
