---
description: Overview of the embedded Sparkles SvelteKit browser workbench at /ui/, covering curator workflows, the app shell, command palette, rendering preferences, and administration panels.
---

# Visualization and editing capabilities

Sparkles embeds a SvelteKit browser workbench at `/ui/` that pairs ontology and vocabulary authoring with live OWL 2 classification, SHACL 1.2 validation, inference explanations, SPARQL querying, graph exploration, and Git-style branching. The [capability matrix](../CAPABILITIES.md#capability-status) records delivery status for each area, and the [ontology curation walkthrough](../GETTING-STARTED.md#browse-and-curate-an-ontology) steps through loading an ontology, branching, running DL Query, and merging.

| Guide | Focus |
|---|---|
| This page | Embedded `/ui/` architecture, curator workflows, app shell, command palette, rendering preferences, and administration panels. |
| [Ontology and shape workbench](ontology-workbench.md) | OWL 2 Editor, DL Query, OLS-style Browse, SKOS Thesaurus, Visual SHACL Shape Editor, and nested editing forms. |
| [Explore, query, maps, and history](explore-and-query.md) | Query Editor, Pattern Pane, Graph Explorer, lenses, Why derivations, GeoSPARQL Maps, Embedding Map, Time Slider, branches, and AI views. |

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

Curated screenshots are grouped beside each workspace guide across this section:

| Curator workflow | Embedded workspace | Direct guide |
|---|---|---|
| OWL 2 ontology authoring | Edits asserted and inferred class trees, Manchester frames, live DL Query, imports, discussions, and bulk changes. | [Ontology editor](ontology-workbench.md#ontology-editor) |
| SKOS thesauri and term browsing | Manages polyhierarchical SKOS trees, SKOS-XL labels, drag moves, Reference checks, and OLS-style term pages. | [Thesaurus editor](ontology-workbench.md#thesaurus-editor), [Ontology browser](ontology-workbench.md#ontology-browser) |
| SHACL 1.2 shapes and data forms | Authors node and property shapes with live sample checks beside schema-driven, branch-aware data forms. | [Visual SHACL shape editor](ontology-workbench.md#visual-shacl-shape-editor), [Nested forms](ontology-workbench.md#nested-forms-lists-and-alternatives) |
| SPARQL querying and visual patterns | Pairs formatted SPARQL editing with synchronized visual graph patterns, execution plans, and result facets. | [Query page](explore-and-query.md#query-page) |
| Graph exploration, maps, and explanations | Traverses large graphs with WebGL lenses, shortest paths, Why derivation trees, GeoSPARQL maps, and 2D vector embeddings. | [Explore](explore-and-query.md#explore), [Maps](explore-and-query.md#maps) |
| Branches, diffs, and AI workflows | Compares retained commits with a time slider, resolves merge conflicts, and runs grounded Ask and agent memory views. | [History and time travel](explore-and-query.md#history-and-time-travel), [Ask and memory](explore-and-query.md#ask-graphrag-and-agent-memory) |

## Web UI

The SvelteKit UI compiles directly into the server binary at `/ui/`. URL query parameters capture active tabs and controls via `ui/src/lib/routes.ts` so reloads and shared links restore exact state.

### App shell

Every page shares a top bar containing the brand, a centered search field with a dataset switcher and active branch indicator, connection status, theme toggle, rendering preferences, and account controls. The side rail groups working pages above a divider (Query, Explore, Browse, Workbench, Similar, Memory) and administration pages below it (Datasets, Admin). **Workbench** hosts Ontology, Thesaurus, and SHACL shapes and hides editing controls for read-only callers, while **Similar** hosts Search and Map and **Admin** hosts Server, Backups, and Tokens.

| Component | Behavior and bounds |
|---|---|
| Responsive breakpoints | Above 1,200 px the rail displays labels; below 1,200 px it collapses to icon tooltips ([medium width](../images/shell-medium.png)); at 760 px or narrower it moves into a drawer and dialogs dock as bottom sheets. |
| Command palette | `Ctrl+K` or `Cmd+K` opens the palette anywhere, and `/` opens it outside text fields ([phone](../images/palette-phone.png)). Typing searches [entities](../search/README.md#entity-search), commands, datasets, branches, and saved queries ([search](../images/shell-search.png)), with prefixes `>` (commands; [commands](../images/palette-commands.png)), `@` (entities), `#` (datasets/branches), and `?` (saved queries). |
| Rendering preferences | The top bar selects **Label**, **Prefixed name**, or **Full IRI** plus a language fallback list across editors, Browse, and query tables. Preference updates preserve unsaved drafts, and copying always preserves the underlying IRI. |
| Design tokens and routes | `ui/src/app.css` enforces light and dark contrast (4.5:1), and pages register palette actions in `ui/src/lib/launcher.svelte.ts`. Key admin routes include `/ui/admin/server`, `/ui/admin/backups`, and `/ui/admin/tokens`. |

| ![Command palette on the Query page listing page commands, shortcuts, and navigation entries](../images/palette.png) | ![Web UI on a phone with the navigation drawer, dataset switcher, status, and theme controls open](../images/shell-phone.png) |
|---|---|
| `Ctrl+K` opens the command palette for commands, entities, datasets, and saved queries. | Narrow viewports move navigation into a drawer and expand search across the top bar. |

### Administration, validation, and schema

Dataset and server administration panels configure indexes, quotas, validation guards, models, and notifications without editing config files manually ([Operations guide](../operations/README.md#settings-and-notifications)).

| Panel | Capabilities |
|---|---|
| Dataset administration | Manages full-text, vector (with recall checks), and spatial indexes, document uploads, settings with field-source indicators, quotas, and compaction state. |
| Schema and Validate | Reads `/$/schema` with graph selection, inference toggle, observed counts beside SHACL constraints, **Compare** diffs, and **Draft shapes**. The Validate panel runs SHACL and ShEx with shape maps beside OWL 2 RL consistency checks. |
| Server, Models, and Notifications | Reports readiness, caches, and backups, edits provider allowlists and per-model options via OpenAPI-generated typed forms with inline validation and an **Advanced** JSON editor ([USAGE.md](../USAGE.md#changing-models-and-keys-at-runtime)), and configures webhook, ntfy, and email notification routes. |

| ![Server Models form showing a reorderable allowlist and typed per-model option cards](../images/models-settings.png) | ![Model configuration form showing inline validation errors on context tokens and temperature](../images/models-settings-errors.png) |
|---|---|
| Typed Models forms manage provider allowlists and per-model options. | Client and server validation errors appear beside offending configuration fields. |
| ![Server Notifications panel showing ntfy and webhook channels, routes, and recent deliveries](../images/notifications-settings.png) | ![Dataset Validate panel running a ShEx schema and shape map beside OWL 2 RL checks](../images/validate.png) |
| The Notifications panel manages channels, event routes, and delivery logs. | The Validate panel runs SHACL and ShEx schemas beside OWL 2 RL consistency checks. |

![The schema browser showing a class hierarchy, instance counts, and selected class properties](../images/schema.png)

*The schema browser pairs observed class counts and properties with declared constraints.*

## Configuration and usage

Detailed workflows live in [USAGE.md](../USAGE.md) (covering the [Ask bar](../USAGE.md#the-ask-bar), [Pattern pane](../USAGE.md#the-pattern-pane), [Explore overview](../USAGE.md#the-explore-overview), [lenses](../USAGE.md#lenses-on-the-graph), [Why? derivations](../USAGE.md#why-is-this-inferred), [facets](../USAGE.md#facets-and-use-in-query), [maps](../USAGE.md#arcs-on-the-map), and [editing forms](../USAGE.md#editing-forms)), and exact HTTP contracts live in [API.md](../API.md).

## Known gaps

### Web UI

Workspace-specific limitations are tabulated in [Ontology and shape workbench](ontology-workbench.md#known-gaps) and [Explore, query, maps, and history](explore-and-query.md#known-gaps). A standalone desktop application is planned in [U13](../specs/U13-desktop-application/README.md) ([roadmap item 746](../ROADMAP.md)).

## Roadmap

Remaining UI governance, presence, workbench, forms, and rendering items live in the [central roadmap](../ROADMAP.md) and its [completion paths](../ROADMAP.md#completion-paths-for-partially-complete-specs).
