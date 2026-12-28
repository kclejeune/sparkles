---
description: Visual walkthrough of the Sparkles web workbench across navigation, querying, graph exploration, ontology authoring, history, AI, and administration.
---

# UI tour and gallery

The Sparkles web workbench ships inside the server binary at `/ui/`. Controls appear automatically when enabled in the build and permitted by the caller's grants. Start `sparkles serve` and open `/ui/datasets?demo=ops-demo` to load a populated dataset and try these screens directly.

## Shell and command palette

The layout adapts from a desktop sidebar to a tablet icon rail and a phone navigation drawer. Press `/` to focus page search, or press `Ctrl+K` (`Cmd+K`) to open global search with prefix filters:

- **`@`:** entities.
- **`#`:** datasets and branches.
- **`?`:** saved queries.
- **`>`:** commands.

The top bar switches display modes between labels, prefixes, and full IRIs while preserving full IRIs on copy.

![Global search opened with Ctrl+K filtering matching entities in the top bar](../images/shell-search.png)

![Command palette filtering page actions to Format query](../images/palette-commands.png)

## Querying, exploration, and maps

The Query workspace pairs a formatted SPARQL editor with a synced visual Pattern pane, execution plan overlays, facet brushing, and on-demand reasoning. Explore renders any resource neighbourhood as an interactive graph with lenses, shortest paths, WebGL scaling past 1,000 nodes, offline GeoSPARQL maps, and 2D embedding scatter plots. See [Query, explore, and analytics](ui-query-and-explore.md).

![SPARQL query editor with grouped results and execution phase timings](../images/query.png)

![Synced Pattern pane mapping triple patterns to SPARQL and result rows](../images/pattern.png)

![Plan on pattern comparing estimated and actual rows beside the plan tree](../images/plan-pattern.png)

![Explore algorithm lenses sizing nodes by PageRank and colouring Leiden communities](../images/explore-algo-lenses.png)

![Explore Paths panel highlighting three shortest paths across a social graph](../images/path-finder.png)

![Explore Why panel tracing an inferred type through its derivation steps](../images/explore-why.png)

![World map drawing predicate-coloured great-circle arcs between located entities](../images/map-arcs.png)

![Embedding map projecting 6,000 shipment vectors to 2D with lasso selection](../images/embedding-map.png)

## Ontologies, thesauri, and shapes

Browse serves read-focused term pages with inline session-branch editing on desktop and mobile. The Workbench groups the OWL 2 ontology editor, SKOS thesaurus editor, visual SHACL shape editor, stored mappings, and shape-driven data entry forms. See [Ontology and schema workbench](ui-ontology-workbench.md).

![Ontology Diff view marking inferred superclasses beside a Manchester frame](../images/ontology-diff.png)

![Browse inline edit preview showing removed and added triples before commit](../images/browse-edit-preview.png)

![Thesaurus editor previewing an atomic drag-and-drop concept move](../images/thesaurus-move.png)

![Visual SHACL shape editor displaying a property path and target classes](../images/shape-editor.png)

![Nested SKOS label form previewing validated changes before saving](../images/forms-nested.png)

## History, branches, and AI

Time sliders move queries and graphs across retained commits, while diff graphs and merge previews visualize changes before publication. Grounded Ask, GraphRAG community treemaps, and agent memory consoles share the active dataset snapshot. See [Versions and branches](versions-and-branches.md) and [MCP server and grounded Ask](mcp-and-ask.md).

![Single-commit diff graph showing added triples in green and removals as dashed ghosts](../images/diff-graph.png)

![Merge preview showing two conflicts with per-conflict resolution choices](../images/merge.png)

![Ask answering a question with verified SPARQL and highlighted row citations](../images/ask-answer.png)

![Memory console displaying cited facts with provenance, quotes, and review status](../images/memory.png)

## Datasets, sources, and administration

Dataset screens manage uploads, demo presets, running queries, incremental views, write guards, and release boards. Dedicated consoles track the Sources catalog, entity watches, backups, replication, tokens, models, and notifications. See [Datasets, branches, and admin](ui-datasets-and-admin.md).

![Dataset overview displaying quad statistics, branches, and storage controls](../images/dataset.png)

![Sources catalog showing versioned vocabularies, shared chunk savings, and licences](../images/sources-catalog.png)

![Load a demo dataset dialog offering four starter presets](../images/ui-demo-presets-dialog.png)

![Server Models configuration form with allowlist order and per-model cards](../images/models-settings.png)

For graph rendering caps and editing limits across these screens, see [Limits and tradeoffs](../reference/limits.md).
