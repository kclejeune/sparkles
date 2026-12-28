---
description: Browser administration for datasets, demo presets, branches, merge conflict resolution, release boards, resource catalogs, watches, AI consoles, and server settings.
---

# Datasets, branches, and admin

Dataset owners and server administrators can operate datasets, review branch merges, govern external data sources, and configure server services directly from `/ui/`. Every control follows the caller's server and dataset grants, hiding administrative actions from read-only sessions.

## Datasets and demo presets

The catalog at `/ui/datasets` lists readable datasets with quad counts, storage usage, and quick actions. Click **Load a demo dataset** or open one of four direct preset URLs to seed a ready-to-explore graph with starter queries and guided tours:

- `/ui/datasets?demo=ops-demo` loads a software operations graph for commits, branches, and incident tracing.
- `/ui/datasets?demo=geo-demo` loads a geospatial network for MapLibre arcs and weighted shortest paths.
- `/ui/datasets?demo=docqa-demo` loads a document QA graph with a full-text index on passage quotes.
- `/ui/datasets?demo=bio-demo` loads a biomedical ontology pack for OWL 2 classification and term browsing.

![Load a demo dataset dialog listing the four starter presets](../images/ui-demo-presets-dialog.png)

Opening `/ui/datasets/{name}` organizes dataset operations into **Overview**, **Sources**, **Communities**, and **Settings** tabs. From these screens, owners upload RDF files, monitor and cancel live queries in **Dataset activity**, inspect **Views** with 100-row WebSocket previews, manage durable background jobs and deliveries, configure reasoning imports or **RDFS on read**, and install combined SHACL and ShEx write guards.

![Dataset overview page showing statistics, branch controls, and storage actions](../images/dataset.png)

## Branches, merges, and releases

Every dataset overview plots its branch list and commit history graph, including merge commits and pinned snapshots. Protected branches display their configured gate suites (SHACL, ShEx, reasoning diagnostics, and pinned stored queries) and record audited gate overrides pinned to the exact candidate head.

### Interactive merge resolver

Opening `/ui/datasets/{name}/merge` previews merging a source branch into a target branch. Conflicts group by graph and subject so reviewers can choose a resolution per triple or per group, inspect the signed N-Quads diff, and enter a commit message. The page sends both displayed branch heads with the merge request; if either branch moved concurrently, the server refuses the merge and the page reloads the new preview.

![Merge preview showing two conflicts with side-by-side resolution choices](../images/merge.png)

### Release board

The read-only **Release board** at `/ui/datasets/{name}/releases` compares stored query answers and vocabulary lock proposals between a source branch and target branch before merging. Gate-pinned queries appear separately from remaining stored queries, marked as **Unchanged**, **Changed** (with row and statement diffs), **Blocked**, **Unavailable**, or **Unsupported**. **Vocabulary upgrades** compares old and new version pins and SHA-256 digests, and the board flags itself out of date whenever either branch or suite changes.

## Sources catalog and watches

### Sources and withdrawal previews

The **Sources** catalog at `/ui/sources` manages versioned external vocabularies and datasets, tracks fetched mirrors and storage savings across shared compressed chunks, schedules upstream release checks, and displays licence obligations. Each dataset's **Sources** tab records commit-level provenance manifests and opens a **Withdraw a source** dialog that classifies dependent facts, inferences, and stored queries as **Lost**, **Survives via other support**, or **Unknown or capped** before removal.

![Sources catalog listing versioned vocabularies, shared storage savings, and licence badges](../images/sources-catalog.png)

### Watches and AI consoles

The **Watches** console at `/ui/watches` tracks asserted or inferred ontology subtrees and highlights unread commits matching watched terms, linking straight into entity history. Dedicated `/ui/ask` and `/ui/memory` pages host full-screen grounded Q&A threads, GraphRAG community treemaps, and agent memory review inboxes showing claim provenance, confidence, and conflict indicators.

![Watches console showing an expanded subtree watch with matching commits](../images/watches.png)

## Server administration

Administrators manage cluster-wide configuration and runtime health across six screens under `/ui/admin/`:

| Route | Scope |
|---|---|
| `/ui/admin/server` | Server status, memory pool, OpenAPI links, **Models**, and **Notifications** |
| `/ui/admin/storage` | Per-dataset disk usage, quotas, compaction status, and segment tiering |
| `/ui/admin/backups` | **Backups**, **Repositories**, **Policies**, and **Activity** tabs |
| `/ui/admin/replication` | Primary-to-replica lag, contact age, and dataset sync status |
| `/ui/admin/tokens` | Scoped bearer token issuance, expiry, and revocation |
| `/ui/admin/sources` | Server-level source catalog entry point |

The **Models** panel configures provider allowlists, token budgets, timeouts, structured output, and pricing with inline validation. The **Notifications** panel wires webhook, ntfy, and email channels to server or dataset events and tracks delivery history.

![Server Models configuration form showing model order and per-model parameter cards](../images/models-settings.png)

![Server Notifications panel listing webhook and ntfy channels, routes, and recent deliveries](../images/notifications-settings.png)

## Reference and next steps

- **Operations and security:** [Configuration and sizing](../deploy/configure.md), [Access control and security](../deploy/access-control.md), and [Backup, restore, and replication](../deploy/backup-and-replication.md) cover production setup.
- **API and limits:** [HTTP and protocol API](../reference/http-api.md) documents admin routes; [Limits and tradeoffs](../reference/limits.md) covers view preview and release-board boundaries.
