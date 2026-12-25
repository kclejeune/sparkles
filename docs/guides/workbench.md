---
description: Find each feature of the Sparkles web UI, from the query editor and graph explorer to ontology editing, reviews, agent memory and administration.
---

# Workbench and console features

The web UI ships inside the server binary at `/ui/`. Actions appear when enabled in the
build and granted to the caller. See [workbench limits](../guides-limitations.md#web-workbench)
for graph size and editing caps, and the [UI tour](../visualization/ui-tour.md) for the
full screenshot gallery.

## Navigation and queries

### App shell and palette

![Command palette on the Query page listing page commands, keyboard shortcuts, and navigation entries.](../images/palette.png)

- **Responsive shell:** desktop sidebar folds into a tablet icon rail and phone drawer.
- **Display modes:** switch labels, prefixes and full IRIs; copying keeps full IRIs.
- **Command palette:** press `/` to search or `Ctrl+K` to jump across entities, datasets,
  branches, saved queries and commands ([UI tour](../visualization/ui-tour.md#app-shell-and-command-palette)).

### Query, pattern and profiler

![Plan on pattern overlaying estimated and actual row counts beside the execution plan tree.](../images/plan-pattern.png)

- **SPARQL editor:** [write and run queries](../visualization/explore-and-query.md#query-page)
  with live formatting, lint checks and phase timings.
- **Pattern pane:** [edit the query as a graph](../USAGE.md#the-pattern-pane) synced with
  SPARQL text and predicate pickers.
- **Plan profiler:** [compare estimated and actual rows](../USAGE.md#the-plan-on-the-pattern)
  on the pattern or in the plan tree.
- **Facets and reasoning:** [brush values](../USAGE.md#facets-and-use-in-query),
  [select entailment](../visualization/explore-and-query.md#reasoning-selector) and view
  result shortest paths.

See all [Query screenshots](../visualization/ui-tour.md#query-and-visual-patterns).

## Graph exploration and analysis

![The WebGL graph shows Logic 101 and its students with 1,006 nodes and 1,005 edges.](../images/explore-webgl.png)

- **Neighbourhood graph:** [expand, filter and group](../visualization/explore-and-query.md#filter-and-expand-a-neighbourhood)
  nodes around a resource; WebGL renders large graphs.
- **Lenses and paths:** [size and colour nodes](../USAGE.md#lenses-on-the-graph), run
  [algorithm lenses](../USAGE.md#algorithm-lenses) (PageRank, Leiden) and
  [trace shortest paths](../USAGE.md#finding-paths-in-explore).
- **Proofs:** [trace derived facts](../visualization/explore-and-query.md#follow-an-inference)
  in Why, test hypotheses in Why-not and preview support removal.
- **Maps and embeddings:** [plot GeoSPARQL arcs](../visualization/explore-and-query.md#maps)
  offline or lasso clusters in the [embedding map](../USAGE.md#the-embedding-map).

See [Explore](../visualization/ui-tour.md#resource-explorer-and-graph-analysis),
[proofs](../visualization/ui-tour.md#reasoning-and-proofs) and
[maps](../visualization/ui-tour.md#maps-and-embeddings).

## Modelling, shapes and history

### Ontology workbench

![Ontology editor showing the expanded class tree beside the Manchester-syntax frame of Professor.](../images/ontology-editor.png)

- **Editor and browser:** [edit classes, properties and individuals](../visualization/ontology-workbench.md#ontology-editor)
  with OWL 2 EL diffs and DL queries, or [browse definitions](../visualization/ontology-workbench.md#ontology-browser)
  inline on branches.
- **Imports and reviews:** manage import closures, bulk label replacements, metrics and
  [term discussions](../visualization/ontology-workbench.md#ontology-review).

See [editor](../visualization/ui-tour.md#ontology-workbench) and
[browser screenshots](../visualization/ui-tour.md#ontology-browser-and-inline-editing).

### Shapes, SKOS and forms

![The Employer shape shows the path from worksFor to organization beside Targets in the SHACL shape editor.](../images/shape-editor.png)

- **SHACL and SKOS:** [edit shapes visually](../visualization/ontology-workbench.md#visual-shacl-shape-editor)
  and [manage concept schemes](../visualization/ontology-workbench.md#thesaurus-editor) with
  atomic moves and checks.
- **Forms and validation:** [enter data through shapes](../USAGE.md#editing-forms) on
  branches and [run SHACL or ShEx](../reasoning/validation.md) overlays with fix previews.

See [shapes and forms](../visualization/ui-tour.md#shacl-shapes-forms-and-validation) and
[thesaurus screenshots](../visualization/ui-tour.md#skos-thesaurus).

### History, branches and reviews

![Merge page previewing a merge of one branch into main with two per-triple conflicts and a choice of which side to take for each.](../images/merge.png)

- **Time slider and diffs:** [read earlier commits](../USAGE.md#the-time-slider) and
  [step through diffs](../visualization/explore-and-query.md#history-and-time-travel) per
  commit, time lapse or entity.
- **Branches and merges:** [preview merges](../storage/versioning.md), resolve conflicts
  and check required gates before landing on `main`.

See [history and branch screenshots](../visualization/ui-tour.md#history-diffs-and-branches).

## Ask, memory and GraphRAG

![Ask shows the team query, Ana Lima and Kai Ito at commit 4, and a citation highlighting Ana’s row.](../images/ask-answer.png)

- **Ask and handoff:** [ask in plain language](../ai/README.md#questions-in-plain-language)
  from the page or drawer (`Shift+A`) and inspect cited rows and proposed queries.
- **Memory and communities:** [review saved facts](../ai/README.md#agent-memory) with
  supersession timelines, and read [GraphRAG reports](../ai/graphrag-and-ingestion.md) as
  circles or treemaps.

See [Ask and memory screenshots](../visualization/ui-tour.md#ask-graphrag-and-agent-memory).

## Administration

![Dataset overview page showing dataset statistics and storage controls.](../images/dataset.png)

![Load a demo dataset dialog showing starter queries and guided steps after loading ops-demo.](../images/ui-demo-presets-loaded.png)

- **Demo datasets:** **Load a demo dataset** on the Datasets page fills a new or existing
  dataset with one of four small examples from the [use cases](../use-cases/README.md) and
  offers starter queries and guided tours. It needs server administrator access to create
  a dataset, or write access to a whole one. A link to `/ui/datasets?demo=geo-demo` opens
  the dialog on that preset.
- **Datasets, views and jobs:** upload data, tune quotas, cancel running queries, preview
  incremental views and manage jobs, reasoning imports, guards and gate overrides.
- **Backups and access:** [verify and restore repositories](../deploy/backup-and-restore.md)
  and issue dataset-scoped tokens.
- **Replication:** shows role, lag, last contact and known replicas; server admins can
  pause, resume, reseed, promote or demote ([replication](../deploy/replication.md)).
- **Storage:** shows disk use, quota, compaction progress, generations and bytes per
  branch.
- **Settings and watches:** [configure models](../USAGE.md#changing-models-and-keys-at-runtime),
  [notifications](../deploy/monitoring.md) and ontology subtree watches.

See [admin screenshots](../visualization/ui-tour.md#datasets-watches-and-administration).
