---
description: Find each feature of the Sparkles web UI, from the query editor and graph explorer to ontology editing, reviews, agent memory and administration.
---

# Workbench and console features

The web UI is part of the server binary and opens at the server's address. This catalog
groups its features by task. Each entry leads to the guide, and the
[UI tour](../visualization/ui-tour.md) shows the same areas in screenshots.

An action appears when the build includes the feature and the caller has access to it. The
[workbench limits](../guides-limitations.md#web-workbench) cover graph size and editing.

## Queries and graphs

### Query

[See the Query page](../visualization/ui-tour.md#query-and-visual-patterns).

- **Editor:** [write and run SPARQL](../visualization/explore-and-query.md#query-page) with
  formatting and lint findings while typing.
- **Pattern pane:** [edit the query as a graph](../USAGE.md#the-pattern-pane) that stays in
  step with the text.
- **Profiler:** [compare estimated and actual rows](../USAGE.md#the-plan-on-the-pattern) on
  the pattern or in the plan tree.
- **Facets:** [filter by value or range](../USAGE.md#facets-and-use-in-query) and write the
  choice back into the query.
- **Reasoning selector:** [choose which inferences a query sees](../visualization/explore-and-query.md#reasoning-selector).

### Explore

[See the explorer](../visualization/ui-tour.md#resource-explorer-and-graph-analysis).

- **Neighbourhood graph:** [expand, filter and group](../visualization/explore-and-query.md#filter-and-expand-a-neighbourhood)
  the resources around a node. WebGL draws the larger graphs.
- **Lenses:** [size and colour nodes](../USAGE.md#lenses-on-the-graph) by degree, class or
  the result of a [graph algorithm](../USAGE.md#algorithm-lenses).
- **Paths:** [find routes between two resources](../USAGE.md#finding-paths-in-explore).
- **Proofs:** [follow an inference](../visualization/explore-and-query.md#follow-an-inference)
  back to the facts that support it, and preview the loss of one.
- **Maps:** [draw places and links](../visualization/explore-and-query.md#maps) on an offline
  basemap, or [project embeddings](../USAGE.md#the-embedding-map) to two dimensions.

## Modelling and data entry

### Ontology workbench

[See the ontology editor](../visualization/ui-tour.md#ontology-workbench).

- **Editor:** [edit classes, properties and individuals](../visualization/ontology-workbench.md#ontology-editor)
  beside the inferred hierarchy, with a preview before each commit.
- **DL queries:** ask for the classes and individuals that match a Manchester expression.
- **Browser:** [read and correct definitions](../visualization/ontology-workbench.md#ontology-browser)
  on a page made for domain experts.
- **Review:** [propose and discuss a change](../visualization/ontology-workbench.md#ontology-review)
  before it reaches the main branch.

### Shapes, vocabularies and forms

[See shapes and forms](../visualization/ui-tour.md#shacl-shapes-forms-and-validation) and
[the thesaurus](../visualization/ui-tour.md#skos-thesaurus).

- **Shapes:** [edit SHACL visually](../visualization/ontology-workbench.md#visual-shacl-shape-editor).
- **Thesaurus:** [manage SKOS concepts](../visualization/ontology-workbench.md#thesaurus-editor),
  labels and hierarchies.
- **Forms:** [enter data through a shape](../USAGE.md#editing-forms), on a branch when the
  change needs review.
- **Validation:** [run SHACL or ShEx](../reasoning/validation.md) and see violations on the
  graph.

## History, branches and reviews

[See history and merges](../visualization/ui-tour.md#history-diffs-and-branches).

- **Time slider:** [read an earlier commit](../USAGE.md#the-time-slider) and compare it with
  the current one.
- **Diffs:** [step through changes](../visualization/explore-and-query.md#history-and-time-travel)
  as rows or as a graph.
- **Branches:** [preview a merge](../storage/versioning.md), settle its conflicts and check
  its required tests.

## Ask, memory and GraphRAG

[See Ask and memory](../visualization/ui-tour.md#ask-graphrag-and-agent-memory).

- **Ask:** [ask in plain language](../ai/README.md#questions-in-plain-language) and inspect
  the query and rows behind the answer.
- **Memory:** [review saved facts](../ai/README.md#agent-memory), their sources and what
  replaced them.
- **Communities:** [read reports](../ai/graphrag-and-ingestion.md) on groups of related
  resources.

## Administration

[See the admin pages](../visualization/ui-tour.md#datasets-watches-and-administration).

- **Datasets:** upload data, manage indexes and quotas, and stop a running query.
- **Backups:** [back up, restore and manage repositories](../operations/README.md#backups).
- **Access:** create tokens and limit them to datasets.
- **Settings:** [configure models](../USAGE.md#changing-models-and-keys-at-runtime) and
  [notifications](../operations/README.md#settings-and-notifications).
- **Watches:** follow the commits that change part of an ontology.

[Replication](../operations/README.md#replication) is configured on each server and has no
page in the web UI.
