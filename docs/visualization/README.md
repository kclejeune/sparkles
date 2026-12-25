---
description: Browser workbench overview covering app shell, querying, exploration, ontology editing, status and known gaps.
---

# Visualization and editing

The browser workbench at `/ui/` ships inside a server built with UI assets. It connects
query results, ontology reasoning, commit history and source provenance to the active
dataset snapshot. See the [UI tour](ui-tour.md) for every screenshot.

## App shell

Open `/ui/` and pick a dataset and branch in the top bar. Press `Ctrl+K`, `Cmd+K` or `/`
outside inputs to search across entities, datasets, saved queries and commands:

- **`@`:** entities in the active dataset.
- **`#`:** datasets and branches.
- **`?`:** saved queries.
- **`>`:** workbench commands.

The top bar switches between labels, prefixes and full IRIs; copying always keeps the full
IRI.

## Web UI tour

- **Ask and citations:** selecting a citation highlights its backing row at the read
  commit beneath the executed SPARQL query.
- **Commit and branch diffs:** **History** compares retained commits and flags
  conflicting edits across branches before merge ([versioning](../storage/versioning.md#branches-and-merges)).
- **Inferred hierarchies and proofs:** the [ontology editor](ontology-workbench.md#ontology-editor)
  diffs asserted and inferred trees, while **Why?** in [Explore](explore-and-query.md#explore)
  traces single triples.
- **Source withdrawals:** **Preview withdrawal** on a source or named graph lists
  affected facts, inferences and registered answers ([usage](../USAGE.md#withdrawing-a-source)).

![Ask query, Ana Lima and Kai Ito at commit 4, and highlighted citation.](../images/ask-answer.png)

## Web UI

- [Explore, query, maps and history](explore-and-query.md): SPARQL editor, Pattern pane,
  [GraphQL playground](explore-and-query.md#graphql-page), graph explorer, proofs, maps,
  time travel and Ask tracing.
- [Ontology and shape workbench](ontology-workbench.md): Browse, OWL editor, review
  tools, SKOS thesauri, visual SHACL editor and nested forms.
- [Web UI tour and gallery](ui-tour.md): screenshot index for every workspace screen.

## Completion status and known gaps

| Area | Status | Main gaps |
|---|---|---|
| App shell and palette | Complete | Requires a live server; no offline WebAssembly store. |
| Query and Pattern pane | Partial | Subqueries, `BIND`, `SERVICE`, `FILTER EXISTS`, nested unions and multi-variable `VALUES` stay locked text. |
| GraphQL | Partial | No past-commit selector or validation while typing, and a configuration's warnings appear only after it is installed. |
| Explore and WebGL | Partial | No server layout cache; WebGL omits clickable badges, parallel predicates and self-loops; overlays stop at 1,500 nodes. |
| Ontology, SKOS and SHACL | Core complete | Schema diagrams stay read-only; `skosxl:labelRelation` and multi-graph notes stay read-only; no co-edit broadcast. |
| Embedding map | Partial | Restricted callers get the PCA layout only. Projections of persistent datasets are kept on disk until the next commit. |
| History scrub and Ask | Partial | Scrub reads under current rules only; stored Ask threads drop rows and the reasoning choice. |

The dataset page includes the [Quality card](../USAGE.md#the-quality-card) of validation results over commits. Actions depend on branch permissions and grants. See
[web workbench limits](../guides-limitations.md#web-workbench) for the complete list.
