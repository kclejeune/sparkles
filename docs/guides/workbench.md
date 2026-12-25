---
description: Find each feature of the Sparkles web UI, from the query editor and graph explorer to ontology editing, reviews, agent memory and administration.
---

# Workbench and console features

The web UI ships inside the server binary at `/ui/`. Controls appear when enabled in the
build and granted to the caller. See [web workbench limits](../guides-limitations.md#web-workbench)
for graph size and editing caps, and the [UI tour](../visualization/ui-tour.md) for every
screenshot.

## Navigation and queries

- **Shell and palette:** sidebar folds into an icon rail on tablets and a drawer on
  phones. Press `/` to search or `Ctrl+K` (`Cmd+K`) to jump across entities, datasets,
  branches, saved queries and commands. The top bar switches labels, prefixes and full
  IRIs while preserving full IRIs on copy.
- **SPARQL editor and Pattern pane:** [write queries](../visualization/explore-and-query.md#query-page)
  with live formatting, lint diagnostics and a synced visual graph editor (keeping
  unsupported clauses as locked text). **Build a query** opens the Pattern pane from a
  class in the Explore overview.
- **Plan profiler and facets:** [compare estimated and actual rows](../USAGE.md#the-plan-on-the-pattern),
  [watch and stop a running query](../USAGE.md#the-plan-of-a-running-query),
  [brush facets](../USAGE.md#facets-and-use-in-query),
  [pick entailment](../visualization/explore-and-query.md#reasoning-selector) and view
  result shortest paths.

![Plan on pattern overlaying estimated and actual row counts beside the execution plan tree.](../images/plan-pattern.png)

## Exploration, Ask and memory

### Graph exploration and analysis

- **Neighbourhood graph:** [expand, filter and group](../visualization/explore-and-query.md#filter-and-expand-a-neighbourhood)
  nodes; sigma.js WebGL renders large graphs past 1,000 visible nodes.
- **Lenses and paths:** apply [degree/class lenses](../USAGE.md#lenses-on-the-graph),
  [algorithm lenses](../USAGE.md#algorithm-lenses) (PageRank, Leiden) and
  [shortest paths](../USAGE.md#finding-paths-in-explore).
- **Proofs:** trace derived facts in [Why](../visualization/explore-and-query.md#inference-proofs),
  test hypotheses in Why-not and preview support removal.
- **Maps and embeddings:** plot [GeoSPARQL arcs](../visualization/explore-and-query.md#maps)
  offline or lasso clusters in the [embedding map](../USAGE.md#the-embedding-map).

![The WebGL graph shows Logic 101 and its students with 1,006 nodes and 1,005 edges.](../images/explore-webgl.png)

### Ask, memory and GraphRAG

- **Ask and handoff:** [ask in plain language](../ai/README.md#questions-in-plain-language)
  from the page or docked drawer (`Shift+A`) with cited rows and verified term checks.
- **Memory and communities:** inspect [cited facts](../ai/README.md#agent-memory) with
  supersession timelines and read [GraphRAG reports](../ai/graphrag-and-ingestion.md) as
  circles or treemaps.

![Ask shows the team query, Ana Lima and Kai Ito at commit 4, and a citation highlighting Ana’s row.](../images/ask-answer.png)

## Modelling, shapes and history

- **Ontology workbench:** [edit classes, properties and individuals](../visualization/ontology-workbench.md#ontology-editor)
  with OWL 2 EL diffs, DL Query, unsatisfiability debugging, import closures, bulk edits
  and [term discussions](../visualization/ontology-workbench.md#ontology-review).
- **Browse and inline edits:** [read term pages](../visualization/ontology-workbench.md#ontology-browser)
  and edit on session branches with triple diffs before commit.
- **SKOS, SHACL and forms:** [edit shapes visually](../visualization/ontology-workbench.md#visual-shacl-shape-editor),
  [curate thesauri](../visualization/ontology-workbench.md#thesaurus-editor) and enter data
  through [shape-driven forms](../visualization/ontology-workbench.md#nested-forms-lists-and-alternatives)
  with optimistic concurrency checks.
- **History and merges:** [scrub retained commits](../USAGE.md#the-time-slider), step
  through diffs, preview merges, check gates and inspect the
  [release board](../visualization/ui-tour.md#release-board).

![Ontology editor showing the expanded class tree beside the Manchester-syntax frame of Professor.](../images/ontology-editor.png)

## Administration

- **Demo datasets:** **Load a demo dataset** on `/ui/datasets` seeds any of the four
  [use-case presets](../use-cases/README.md) with starter queries and tours. Open
  `/ui/datasets?demo=geo-demo` (or `ops-demo`, `docqa-demo`, `bio-demo`) to jump straight
  to a preset. Creating a dataset requires server-admin access; loading into an existing
  dataset requires whole-dataset write access.
- **Datasets, views and jobs:** manage uploads, quotas, running queries, incremental
  views, durable jobs, reasoning imports, validation guards and gate overrides. **Admin > Server** lists the
  running queries of all datasets. Large
  restricted views count against [read-view preparation limits](../server/README.md#read-view-preparation-limits).
- **Backups, access and replication:** [verify restores](../deploy/backup-and-restore.md),
  issue scoped tokens, inspect replication lag and pause, resume, reseed, promote or
  demote replicas ([replication](../deploy/replication.md)).
- **Settings and watches:** manage [model allowlists](../USAGE.md#changing-models-and-keys-at-runtime),
  [notification channels](../deploy/monitoring.md) and watches on
  asserted or inferred ontology subtrees.

![Load a demo dataset dialog showing starter queries and guided steps after loading ops-demo.](../images/ui-demo-presets-loaded.png)

## Status and limits

The workbench runs only against a live Sparkles server (no offline WebAssembly store) and
has no UI page for GraphQL or stored mappings. See
[web workbench limits](../guides-limitations.md#web-workbench) for graph size, overlay,
Pattern pane and WebGL interaction caps.
