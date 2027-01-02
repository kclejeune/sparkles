---
description: Browser administration for datasets, demo presets, branches, merge conflict resolution, release boards, resource catalogs, watches, AI consoles, and server settings.
---

# Datasets, branches, and admin

Dataset owners and server administrators manage datasets, review branch merges, govern external data sources, and configure server services directly from `/ui/`. Every control follows the caller's server and dataset grants, hiding administrative actions from read-only sessions.

## Datasets and demo presets

The catalog at `/ui/datasets` lists readable datasets with quad counts, storage usage, and quick actions. Click **Load a demo dataset** or open a preset URL to load a starter graph with sample queries and guided tours:

- `/ui/datasets?demo=ops-demo` loads a software operations graph for commits, branches, and incident tracing.
- `/ui/datasets?demo=geo-demo` loads a geospatial network for MapLibre arcs and weighted shortest paths.
- `/ui/datasets?demo=docqa-demo` loads a document QA graph with a full-text index on passage quotes.
- `/ui/datasets?demo=bio-demo` loads a biomedical ontology pack for OWL 2 classification and term browsing.

![Load a demo dataset dialog listing the four starter presets](../images/ui-demo-presets-dialog.png)

Opening `/ui/datasets/{name}` organizes dataset operations into **Overview**, **Sources**, **Communities**, and **Settings**. Owners upload RDF files, monitor or cancel live queries in **Dataset activity**, inspect **Views** with 100-row WebSocket previews, manage durable background jobs and deliveries, configure reasoning imports or **RDFS on read**, and install combined SHACL and ShEx write guards.

![Dataset overview page showing statistics, branch controls, and storage actions](../images/dataset.png)

## Branches, merges, and releases

Every dataset overview plots its branch list and commit history graph, including merge commits and pinned snapshots. Protected branches display their configured gate suites (SHACL, ShEx, reasoning diagnostics, and pinned stored queries) and record audited gate overrides pinned to the exact candidate head.

### Merge resolver

Opening `/ui/datasets/{name}/merge` previews merging a source branch into a target branch. Conflicts group by graph and subject so reviewers can resolve them per triple or per group, inspect the signed N-Quads diff, and write a commit message.

The page sends both displayed branch heads with the merge request. If either branch moves before the merge commits, the server rejects the merge and the page reloads a fresh preview.

![Merge preview showing two conflicts with side-by-side resolution choices](../images/merge.png)

### Release board

The read-only **Release board** at `/ui/datasets/{name}/releases` compares stored query answers and vocabulary lock proposals between a source branch and target branch before merging:

- **Query checks:** separates gate-pinned queries from other stored queries, marking each **Unchanged**, **Changed** (with row and statement diffs), **Blocked**, **Unavailable**, or **Unsupported**.
- **Vocabulary upgrades:** compares old and new version pins alongside SHA-256 digests. The board flags itself stale whenever either branch or gate suite changes.

## Sources catalog and watches

### Sources and withdrawal previews

The **Sources** catalog at `/ui/sources` manages versioned external vocabularies and datasets. It tracks fetched mirrors and shared compressed-chunk storage savings, schedules upstream release checks, and displays licence obligations.

The **External registries** tab browses the built-in and configured [source registries](../API.md#source-registries), including a pack of W3C and core vocabularies that needs no network. Each candidate can be registered, fetched or installed into a dataset.

For a candidate without a published checksum, **Fetch & pin checksum** asks the server to download the file once, record its SHA-256 digest and size, and verify every later load against them. It registers the version immediately, and a download that fails or is cancelled leaves the version registered without a checksum until it is pinned. **Check size** asks the origin how large a file is before the download. [Trust on first use](../API.md#trust-on-first-use) describes the limits.

Each dataset's **Sources** tab records commit-level provenance manifests. Its **Withdraw a source** dialog classifies dependent facts, inferences, and stored queries as **Lost**, **Survives via other support**, or **Unknown or capped** before removal.

![Sources catalog listing versioned vocabularies, shared storage savings, and licence badges](../images/sources-catalog.png)

### Watches and AI consoles

The **Watches** console at `/ui/watches` tracks asserted or inferred ontology subtrees and highlights unread commits matching watched terms, linking straight into entity history. Dedicated `/ui/ask` and `/ui/memory` pages host full-screen grounded Q&A threads, GraphRAG community treemaps, and agent memory review inboxes showing claim provenance, confidence, and conflict indicators.

![Watches console showing an expanded subtree watch with matching commits](../images/watches.png)

## Server administration

Administrators manage cluster-wide configuration and runtime health under `/ui/admin/`:

| Route | Scope |
|---|---|
| `/ui/admin/server` | Server status, memory pool, OpenAPI links, **Network**, **Models**, **Registries**, and **Notifications** |
| `/ui/admin/storage` | Per-dataset disk usage, quotas, compaction status, and segment tiering |
| `/ui/admin/backups` | **Backups**, **Repositories**, **Policies**, and **Activity** tabs |
| `/ui/admin/replication` | Primary-to-replica lag, contact age, and dataset sync status |
| `/ui/admin/tokens` | Scoped bearer token issuance, expiry, and revocation |
| `/ui/admin/sources` | Server-level source catalog entry point |

In Desktop, **Server** also shows the [Danger Zone](../../desktop/README.md#local-recovery)
for a writable workspace that Desktop created. Reset Config clears local
preferences and history. Wipe Data replaces every dataset with one empty
persistent `main`. Both actions require confirmation in Desktop.

The **Network** panel holds the offline switch, and the **Models** panel starts with the switch for the AI features that call a provider. The **Registries** panel turns source registries on or off, points one at a mirror, resets it to its public address and adds new ones. A field that the server's configuration or a command-line flag locks is shown with a lock and without a control. The [kill switches](../API.md#kill-switches) describe what each switch refuses.

The **Models** panel configures provider allowlists, token budgets, timeouts, structured output, and pricing with inline validation. Model fields of official providers offer a bundled offline catalog, and **Fill unset fields** copies limits without changing set or locked values. The **Notifications** panel wires webhook, ntfy, and email channels to server or dataset events and tracks delivery history.

![Server Models configuration form showing model order and per-model parameter cards](../images/models-settings.png)

![Server Notifications panel listing webhook and ntfy channels, routes, and recent deliveries](../images/notifications-settings.png)

## Reference

- **Operations and security:** [Configuration and sizing](../deploy/configure.md), [Access control and security](../deploy/access-control.md), and [Backup, restore, and replication](../deploy/backup-and-replication.md) cover production setup.
- **API and limits:** [HTTP and protocol API](../reference/http-api.md) documents admin routes; [Limits and tradeoffs](../reference/limits.md) covers view preview and release-board boundaries.
