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

### Sources

**Sources** in the navigation manages the [resource catalog](../server/README.md#resource-catalog).
The entry and its pages exist only for callers with a [catalog grant](../API.md#catalog-grants).
A reader inspects every record they may see, and controls that change a record appear only
where the grant allows the change.

The Sources page lists resources with their licence, the graphs loaded from them and their
logical and stored bytes. Its **By dataset** view groups the same figures by dataset, and its
**Tasks** view lists transfers and promotions. The pages of a source and of a version show
files and pins, the graphs and mirrors that use them, the schedule, the last check and a
proposed version.

A load reviews its files and asks for a confirmation before it replaces a graph that holds
data. Its task shows the received and total bytes and can be cancelled. A retry resumes the
transfer and shows the offset it started from. Cancelling and retrying a task take the same
grant on each of its sources as starting it. The task list names only the source that a load
transfers now, so a load can be cancelled from the tab that started it or by an administrator.

The **Sources** tab of a dataset links each graph to its source version, and reads and
reloads the manifest of a load. It previews a withdrawal for callers with write access to
the dataset, and confirms one only when they can also load the sources of the graph and the
usage of every visible source has been read. Server administrators
find the savings, pinned and reclaimable bytes of the source store under **Admin > Storage**.

The dataset tab reads the usage of each visible resource in turn, and a source page shows
only the last check. Item [1817](../ROADMAP-DETAILS.md#tier-3-big-bets) covers both.

![Sources catalog listing versioned vocabularies and datasets, storage savings across shared compressed chunks, and licence acceptance badges.](../images/sources-catalog.png)

![Gene Ontology source detail showing catalog metadata, completed fetch and mirror promotion tasks, and registered versions with pin and retirement badges.](../images/sources-detail.png)

![Gene Ontology version 2026-11-15 showing pinned files with SHA-256 digests, licence obligations and NOTICE link, imported vocabularies, and consuming dataset graphs.](../images/sources-version.png)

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
