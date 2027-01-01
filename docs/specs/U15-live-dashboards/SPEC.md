# U15: User-defined live dashboards

> **Status:** implemented in part (Phase 1)
>
> **Phases:** Phase 1 shipped without its CLI commands. Four phases deliver the
> versioned schema, directory
> provisioning, ACL-scoped execution, CodeMirror F13 view authoring and result
> explorer, query-to-view-to-dashboard promotion, live subscription coalescing,
> observability panels, GeoSPARQL maps, GraphRAG and HNSW cluster views, provenance
> inspection and kiosk/export polish under
> [Item 1831](../../ROADMAP-DETAILS.md#graph-interaction-ui).
>
> This is the design as written before implementation. The [Outcome](#10-outcome)
> section records delivery status and departures.

## 1. Summary, goals and non-goals

Sparkles already stores versioned RDF graphs, evaluates stored parameterized queries
([C16](../C16-stored-queries.md)), maintains incremental views and WebSocket live
queries ([F13](../F13-incremental-views-and-provenance.md)), indexes GeoSPARQL
geometries ([G01](../G01-geosparql/README.md)) and HNSW embeddings
([F04](../F04-vector-search.md)), computes Leiden communities and cited GraphRAG
summaries ([F14](../F14-graph-algorithms.md),
[C22](../C22-graph-rag-community-summaries.md)), tracks SHACL and ShEx quality over
commits ([U07](../U07-data-quality-and-schema-diagram.md)) and records provenance and
justifications ([F18](../F18-explanations-and-entailment-diffs.md),
[C25](../C25-evidence-and-assessments.md)). Planned OpenTelemetry, eBPF, audit and SBOM
ingestion ([C37](../C37-otel-threat-correlation-graph/README.md)) adds high-rate
operational and security telemetry to the same store.

Today those views live on separate pages: Query, Explore, History, Validation, Similar
and Workbench. In addition, the dataset activity panel (`ViewsPanel.svelte`) exposes
incremental views only through a plain text area, raw JSON status text and a main-only
preview, without eligibility diagnostics, structured result exploration or direct
promotion into dashboard panels. Operators and analysts cannot compose these signals
into one live screen, author and inspect incremental views beside their queries, scrub
a shared time window across metrics and graph panels, overlay deployment or incident
annotations, or provision version-controlled operational boards alongside ad-hoc user
dashboards. Exporting RDF into external BI or time-series databases breaks single-store
provenance, drops graph and triple access controls ([C12](../C12-graph-access-control.md),
[C12b](../C12b-triple-access-control.md)) and duplicates storage.

This specification adds **user-defined live dashboards**, an upgraded **incremental
view authoring and result explorer workspace**, and a **one-click promotion loop**
between Query, Views and Dashboards to the Sparkles workbench and server runtime.
Dashboards unify three capabilities in one declarative model:
interactive BI charts and cross-filtering in the style of Metabase and Apache Superset,
operational observability panels, time-range controls, thresholds, annotations,
repeating rows and directory provisioning in the style of Grafana, and graph-native
panels for subgraphs, GraphRAG communities, HNSW clusters, GeoSPARQL layers and proof
inspection.

### Relationship to existing UI specifications

Notebooks ([U05](../U05-notebooks.md)) are a specified, unshipped design for linear,
commit-pinned narrative analyses stored in reserved RDF named graphs. Dashboards are
responsive grid layouts focused on live push updates, synchronized time-range
navigation, repeating operational rows, cross-filtering and kiosk displays. A dashboard
panel opens its resolved query directly in the existing Query editor, and optional
snapshot export into a U05 notebook is deferred until U05 Phase 1 lands.

Linked views ([U11](../U11-linked-views.md)) couple Explore's canvas to MapLibre map
arcs, server facets and Phase 3 HNSW embedding projections. U15 reuses those MapLibre,
facet and projection backends as composable dashboard panels with multi-query overlays,
thresholds and persistent layouts, while preserving U11's restricted-caller projection
rules.

[C37](../C37-otel-threat-correlation-graph/SPEC.md) Phase 4 retains its own Threat
Dashboard UI route, standing-view joins, Tier-2 drill-down and temporal forensic replay
acceptance commitments independently of U15. Once C37 Phases 1 through 3 provide OTLP,
inventory and standing-view feeds and U15 Phase 3 ships, U15 supplies provisioned OTel
and threat-correlation dashboard templates that complement C37 without replacing or
modifying C37 Phase 4's route or acceptance gates.

### Goals

1. Support both interactive drag-and-resize authoring in the workbench UI and
   declarative version 1 JSON or YAML files provisioned from GitOps directories, with
   clean refusal of unknown schema versions.
2. Execute every panel strictly under the viewing caller's authenticated identity and
   C09, C12 and C12b access controls, never escalating to the dashboard author's
   permissions.
3. Inject all dashboard parameters, time-range bounds and cross-filters through typed
   SPARQL `VALUES` clauses and algebra initial bindings, with zero string
   interpolation.
4. Stream live updates over F13 WebSocket and SSE endpoints with ACL-safe server-side
   subscription coalescing, bounded memory admission and graceful degradation under
   load.
5. Provide operational observability controls, including a global time-range picker,
   synchronized crosshairs, click-drag time zoom, thresholds, vertical event
   annotations, viewer-authorized alert-state badges, gauges, state timelines, live log
   tailing, multi-query panels, repeating rows and display overrides.
6. Provide graph-native panels for GeoSPARQL multi-layer maps, interactive subgraphs,
   GraphRAG Leiden community hierarchies, HNSW 2D vector-cluster projections,
   provenance drawers and SHACL or ontology governance summaries.
7. Run identically across Desktop ([U13](../U13-desktop-application/README.md)),
   single-binary embedded servers and multi-backend or Kubernetes deployments
   ([U14](../U14-unified-connections/README.md)), including shareable deep links and
   read-only kiosk displays.
8. Provide a CodeMirror-backed F13 incremental view authoring workspace with dry-run
   eligibility diagnostics, an interactive view result and witness explorer, and a
   one-click promotion loop linking `/query`, Views and `/dashboards` under strict
   caller permissions.

### Non-goals

* Arbitrary client-side scripting, custom HTML widgets or user-supplied JavaScript
  plugins inside panels. All visualizations, overrides and transforms are declarative.
* A separate alert query scheduler or outbound notification dispatcher. Alert-state
  indicators derive status from panel thresholds and F13 standing views through a
  viewer-authorized alert-status interface introduced by U15, while
  [C21](../C21-outbound-notifications.md) continues to own outbound delivery channels
  and `server-admin` notification history.
* Direct SQL or external BI database connectors inside dashboards. External relational
  data enters through F19 mappings and virtual graphs
  ([F19](../F19-mappings-and-virtual-graphs/README.md)).
* Real-time multi-user collaborative editing of one dashboard layout. Concurrent saves
  use optimistic concurrency (`If-Match` ETags) with explicit conflict resolution.

## 2. Authoring model, layout and portability

### Interactive workbench authoring

The workbench gains a **Dashboards** top-level route (`/dashboards` and
`/dashboards/{id}`), scoped to the active instance and optionally filtered by folder,
tag or dataset. Authorized users create dashboards from a blank canvas, duplicate a
provisioned template, pin an incremental view from the Views explorer or add the
current query directly from the Query page with **Add to dashboard**.

Dashboards use a 24-column responsive CSS grid on desktop viewports, collapsing to 12
columns on medium screens and a single vertical stack on 390 px mobile viewports. In
edit mode, panels drag and resize on grid snaps, keyboard controls move and resize
focused panels without a pointer, and collapsible **row** headers group related panels.
Clicking **Edit** on a panel opens a split panel editor drawer containing the live
rendered preview above tabbed controls for Queries, Visualization, Thresholds,
Overrides, Transforms, Links and Limits. Changes stay in local browser draft state
until **Save** writes a new version with an optional commit-style change message.

### Incremental view authoring workspace

U15 replaces the plain text area, raw JSON detail view and main-only preview in
`ui/src/lib/components/ViewsPanel.svelte` with a full incremental view authoring
workspace inside Dataset Activity (`/datasets/{name}`) and reachable directly from
`/query` and `/dashboards`. The workspace continues to use Sparkles' canonical
`/api/v1/datasets/{ds}/views` routes, extending the read routes with branch selection
and adding a dry-run explain endpoint.

Authoring reuses the workbench's existing CodeMirror 6 SPARQL editor
(`ui/src/lib/components/SparqlEditor.svelte`) with dataset prefix and schema
completion, inline lint diagnostics (`lintAny` and `POST /api/v1/tools/lint`), SPARQL
formatting (`formatAny`) and operator plan-range highlights (`planMarks`).

While an author edits a view query, the workspace runs debounced dry-run checks against
POST `/api/v1/datasets/{ds}/view-explain` (accepting an optional branch query parameter
defaulting to main). The route enforces branch-specific dataset read authorization on
the Query endpoint before parsing, compiling or disclosing diagnostics or budget
metadata. For authenticated callers, denied access to `main` on a visible dataset
returns HTTP 403. Hidden datasets and hidden non-`main` branches return HTTP 404.
Under the caller's own `GraphAccess`, the handler wraps `Runtime::explain` in
sparkles-incremental without creating or mutating view state.

Because `Runtime::explain` returns a query kind and operator plan (`(Kind, PlanNode)`)
and accepts ASK queries, the endpoint layers F13's named-view validation rules on top
of it: rejecting ASK and DESCRIBE queries, requiring CONSTRUCT for graph mode,
enforcing `ViewDef` constraints (exclusive query or storedQuery, custom graph and
`declassify: true` restricted to graph mode, valid output graph IRIs, asynchronous
maintenance for graph views, commit-time maintenance for reject onFailure, non-empty
branches, positive memoryBytes and the serialized definition size limit), compiling
graph views with their own output graph excluded from read access, and checking the
declassify-required rule on restricted datasets.

The diagnostics pane distinguishes
per-operator recompute nodes in the plan (such as correlated subqueries or unexpanded
paths) from whole-query `evaluationReason` fallbacks (such as materialized inferences,
RDFS on read, data-dependent triple protections or support-aware projection
visibility), and surfaces not-incremental refusals naming disallowed features
(non-deterministic functions NOW, RAND, UUID, STRUUID and BNODE, remote SERVICE calls,
search property functions or per-query extensions).

The authoring form exposes F13's `ViewDef` controls together with state-budget
guidance:

* Mode and output graph controls select between table views (SELECT or CONSTRUCT) and
  graph views (CONSTRUCT). In graph mode, authors configure a custom target IRI through
  the `graph` request field (distinct from the response-only `outputGraph` member,
  which PUT strips); omitting it defaults to `urn:x-sparkles:view:{name}`, validated as
  an absolute IRI without wildcards outside built-in managed or inferred graphs.

  In table mode, `ViewDef::check` rejects a custom graph or `declassify: true` and
  accepts `declassify: false`, the default. For graph views on datasets with read
  restrictions, the form explains F13's declassify-required refusal unless the author
  opts in.
* Dataset and branch targeting matches F13's stored view model, where each definition
  lives in dataset settings on the main branch and maintains per-branch state for every
  branch matched by `branches` (defaulting to main, supporting explicit branch names or
  globs such as `release-*`). The selector lists only datasets and branches visible to
  the caller. Requests for hidden datasets or hidden non-`main` branches return HTTP 404.
* Maintenance, provenance and memory controls configure `maintenance` (asynchronous or
  commit-time, restricting graph views to asynchronous maintenance per F13),
  `onFailure` (suspend or commit-time reject), `provenance` (none, count, why or
  lineage), keepCommits and `memoryBytes` (default 256 MiB). Budget feedback reports
  operator state shapes and, for unrestricted dataset administrators, dataset view-pool
  headroom. Restricted callers receive only non-disclosing budget limits without
  dataset-wide sizes or hidden graph statistics.

Listing and reading view definitions require dataset read access on the Info endpoint,
with `rows`, `stateBytes` and detailed suspension reasons redacted server-side for views
the caller may not read.

For view creation, updates, rebuilds and deletion, the authorization middleware in
`crates/sparkles-runtime/src/auth/routes.rs` first requires dataset `admin` on `main`.
The handlers in `crates/sparkles-http/src/views.rs` then check admin access on every
selected branch. Wildcard selectors require dataset-wide branch administration.
Updates check both the existing and incoming selectors.

For authenticated callers, denied `main` access on a visible dataset and unauthorized
definition selectors return HTTP 403. Hidden datasets return HTTP 404. Read-only
servers refuse mutations with HTTP 409.

Listing view-graph marks (`/api/v1/datasets/{ds}/view-graphs`), declassifying graphs
(`/api/v1/datasets/{ds}/view-graphs/declassify`) and graph-dropping deletion
(`?dropGraph=true`) require unrestricted dataset administration (`admin_everywhere`:
dataset admin on every branch with no graph restrictions). Server-mode enforcement
matches `operations.json`: read-only servers refuse all view mutations with HTTP 409,
definition PUT and DELETE are refused under locked configuration and replica fencing,
view rebuild permits locked configuration while refusing read-only servers and read
replicas, and graph declassification permits the replica fence while refusing read-only
servers and locked configurations. The UI enables authoring, rebuild, deletion and
graph-mark controls according to caller privileges and server state, keeps the
workspace read-only for other viewers and relies on server-side HTTP 403, 404 and 409
enforcement.

### Interactive view result explorer

Selecting a view opens a structured inspector and live result explorer in place of the
raw JSON status dump previously rendered by `ViewsPanel.svelte`. Because F13's existing
`/api/v1/datasets/{ds}/views` and `/api/v1/datasets/{ds}/views/{name}` GET routes
accept only the main branch, U15 Phase 1 extends those two read routes to accept an
optional branch query parameter under branch-scoped Info read authorization and
per-branch view-reader redaction. For authenticated callers, denied access to `main`
on a visible dataset returns HTTP 403. Hidden datasets and hidden non-`main` branches
return HTTP 404. View mutations remain on `main`.

The overview header displays the view's F13 lifecycle state for the inspected branch:
current when ready at head, behind with exact commit lag while catching up, building
with an unavailable or pending lag indicator when no applied commit is available yet,
suspended with its reason code, or failed with its caller-safe error message. It also
shows evaluation mode and whole-query fallback reason, row or triple count, commit lag
when a commit is present, state memory (`stateBytes` against `memoryBytes`), active
branch selector for multi-branch views and `outputGraph` (with undeclassified mark
indicators for unrestricted dataset admins). For viewers without read permission on a
view, the header honors server redaction and omits `rows`, state byte counts and
detailed suspension text.

Result browsing adapts to the view's mode while executing strictly under the viewer's
own C09, C12, C12b and named-view grants:

* Table-mode views (SELECT views and CONSTRUCT views using default table mode, which
  have no `outputGraph`) query rows or triples through the named view reader
  (`SERVICE view:read`) with typed `initial_bindings` and algebra `VALUES` filters,
  optional stale-read mode with commit badges when a view is behind, and clickable
  CURIE and IRI links. Table-mode SELECT views render a paginated, sortable and
  filterable result table, while table-mode CONSTRUCT views render both a paginated
  triple table and an interactive subgraph canvas from those triples.
* Graph-mode CONSTRUCT views render both a paginated, sortable and filterable triple
  table over the view's `outputGraph` and an interactive subgraph canvas reusing
  Sparkles' [U06](../U06-large-graph-rendering.md) WebGL sigma.js and Cytoscape
  renderers with clickable IRI links, honoring C12 graph grants and F13 undeclassified
  graph-view restrictions.
* Live-diff highlighting attaches the explorer to `/api/v1/datasets/{ds}/live/ws` (or
  the POST `/api/v1/datasets/{ds}/live` SSE fallback) for the selected view and branch,
  highlighting added rows or triples and fading removed entries with a pause toggle and
  reduced-motion fallback. Export controls download the bounded view result as CSV or
  JSON for SELECT table views and as Turtle, JSON or CSV for table-mode and graph-mode
  CONSTRUCT views.
* Witness inspection integrates directly into the explorer for views retaining why or
  lineage provenance. Selecting a row or triple in a table-mode view (SELECT or
  CONSTRUCT) queries retained witnesses through `SERVICE view:read` with witness and
  support-quad bindings, and selecting a derived ground triple in a graph-mode
  CONSTRUCT view queries support through `SERVICE view:why`. Consistent with the
  Provenance inspector drawer, witness inspection requires separate read permission on
  the underlying input triples and graphs and is never implied by a `view:{name}` grant
  or a declassified `outputGraph`. Restricted viewers without input-triple access
  receive a scoped HTTP 403 refusal without disclosing hidden triples, graph IRIs or
  witness counts.

### One-click promotion loop across Query, Views and Dashboards

U15 links `/query`, the Views workspace and `/dashboards` in a two-way promotion flow
that keeps every mutation under the caller's own permissions.

From `/query` or the Queries tab of a dashboard panel editor, **Promote to incremental
view** requires a writable server and dataset `admin` on `main` and the active branch.
Promotion from a non-`main` branch requires both grants even when the view targets
only that branch. The UI explains why the action is disabled when a requirement fails.

The promotion flow runs POST `/api/v1/datasets/{ds}/view-explain` first to display
F13 eligibility, recompute fallbacks or not-incremental errors. When a panel query
references dashboard parameters such as time bounds or filter variables,
the dialog warns that F13 view definitions are parameter-free and offers to project the
filtered columns into the materialized view while retaining typed VALUES and FILTER
clauses in the panel's `SERVICE view:read` query.

The dialog collects the view name, mode, target branches, provenance and memory budget.
Only graph-mode CONSTRUCT views may specify a custom `graph` or set `declassify: true`.
Table mode accepts the default `declassify: false`.

The UI submits a create-only PUT
`/api/v1/datasets/{ds}/views/{name}` under the caller's credentials. PUT strips the
response-only `outputGraph` field and requires `admin` first on `main` and then on
every selected branch.

To prevent silent overwrites under concurrent promotion, U15 extends view PUT to
support an atomic create-only `If-None-Match: *` precondition checked under the view
registry lock, returning HTTP 412 Precondition Failed if the view already exists and
leaving the existing definition and its `view:{name}` grants untouched. When started
from a dashboard panel editor, the panel keeps its original target, and the caller can
then rebind it to that new view (view target kind with live streaming mode) so the panel
switches immediately to F13 live streaming. A rebound target keeps the dataset, branch
and `at` pin of the original. The editor disables the rebind and gives the reason when
the query references a built-in variable or a dashboard parameter, when the view was
created from a different query, or when the view does not cover the target's branch. It
also disables the rebind for a graph view when the panel or its dashboard is pinned. Only a
commit after the pinned state fills the view's output graph, so the pinned panel would be
empty.
Promotion never modifies server authorization policy
or creates view grants automatically.

From the Views explorer, any readable view exposes **Pin to dashboard** whenever the
caller can write to at least one dashboard (a caller-owned private dashboard, a shared
dataset dashboard with dataset write or admin access, or a shared server dashboard with
`dashboard:write` or `server-admin`). The quick picker lists writable dashboards plus a
New dashboard action, pre-populates a live view-bound panel on the view's active branch
and infers a default visualization from the view's query kind and projected columns. A
scalar numeric result selects stat, a timestamp column paired with numeric measures
selects timeseries, GeoSPARQL WKT or coordinate columns select map, a CONSTRUCT or
graph view selects graph (with table fallback), and general multi-column SELECT views
select table. The destination dashboard opens in edit draft state and saves with
`If-Match` optimistic concurrency.

### Declarative provisioning and GitOps

Operators can declare one or more provisioning directories in the unified `sparkles.json`
configuration ([U14](../U14-unified-connections/SPEC.md#configuration-and-selection)):

```jsonc
{
  "version": 1,
  "dashboards": {
    "provisioning": {
      "dirs": ["/etc/sparkles/dashboards", "./dashboards"],
      "watch": true
    },
    "allowedLinkOrigins": ["https://logs.example.org"],
    "limits": {
      "maxPanelsPerDashboard": 64,
      "maxRepeats": 24,
      "maxTargetsPerPanel": 8,
      "maxRowsPerPanel": 10000,
      "maxConcurrentQueriesPerDashboard": 24
    }
  }
}
```

Each directory holds JSON, JSONC or YAML dashboard definitions and an optional
`_folder.yaml` metadata file naming the folder title and display order. A dedicated
dashboard provisioning loader (`dashboards/provision.rs`) decodes files with the shared
duplicate-key-rejecting JSONC and YAML 1.2 parser (`config::document::parse` and
`config::document::read_value`), separate from `Documents::read`, which composes root
`sparkles.json` configuration sections and include directives. Before reading any file,
`dashboards/provision.rs` canonicalizes each configured root directory and enforces
strict directory containment, refusing symlinks or relative paths that resolve outside
that root. Schema validation enforces the closed version 1 dashboard schema and
optional `_folder.yaml` schema, rejecting unknown fields, duplicate keys, YAML anchors
or aliases, private visibility in provisioned files, and any schema version other than
1. When watching is enabled, `config_watch.rs` reloads changed files atomically into a
new config generation. An invalid edit keeps the previous valid dashboard generation
active and emits a structured error diagnostic naming the file and field path.

Provisioned dashboards are read-only in the UI and HTTP API by default. An analyst can
adjust time ranges, refresh cadence and parameters interactively without mutating the
stored definition, or choose Save copy to fork a provisioned dashboard into a
user-saved dashboard under a new identifier. GitOps pipelines validate dashboard files
offline in CI before deployment:

```sh
sparkles dashboard validate ./dashboards
sparkles dashboard export otel-security-ops --format yaml
sparkles dashboard import ./dashboards/otel-security-ops.yaml
```

### Portability, deep links and kiosk mode

Dashboards run across all three Sparkles deployment modes without layout changes.

* On Desktop ([U13](../U13-desktop-application/README.md),
  [U14](../U14-unified-connections/README.md)), dashboards query local embedded
  catalogs and relayed remote servers through the same dashboard and dataset routes,
  showing U14's environment badge and stripping cross-origin credentials.
* On single-binary and air-gapped servers, all chart, graph and map renderers bundle
  inside the static UI assets. Geospatial map panels fall back to a bundled offline
  coastline and administrative-boundary vector layer when no external tile URL is
  configured.
* On multi-backend servers and Kubernetes, all routes honor U14's `deploymentPath`
  prefix and distinct-hostname session isolation. Helm charts mount ConfigMaps into
  `dashboards.provisioning.dirs`. Read replicas ([F10](../F10-replication.md)) serve
  read-only dashboards and live subscriptions from replicated commits without routing
  to the primary.

Shareable deep links encode dashboard state in the URL query string:

```text
/dashboards/sec-ops?ds=telemetry&branch=main&from=now-1h&to=now&refresh=live&var-service=payments&var-region=us-east&mode=kiosk
```

Deep links preserve dataset, branch, optional F06 point-in-time pin (commit or snapshot
reference), time window, refresh mode, repeating `var-<name>` parameter values and
display mode (view, tv or kiosk). Television mode hides the top navigation bar while
retaining the time picker and parameter bar. Kiosk mode hides all navigation, edit
buttons and chrome for wallboard screens, showing only the dashboard title, live status
indicator and panels. Neither mode bypasses authentication or dataset ACLs.
Unauthenticated viewers see a sign-in prompt unless the operator explicitly configured
anonymous read access on the target dataset.

## 3. Versioned dashboard schema

Every saved, provisioned, imported or exported dashboard is a version 1 document with
closed top-level fields. Readers refuse any document whose `version` is missing or not
equal to `1` with HTTP `400` or a CLI validation error naming the unsupported version.
An optional `$schema` string hint is accepted for editor completion without triggering
network fetches.

### Top-level fields

| Field | Type | Contract |
|---|---|---|
| `version` | integer | Must equal `1`. Readers refuse unknown versions before evaluating fields. |
| `id` | string | Stable slug matching `[a-z0-9][a-z0-9_-]{0,62}`. Unique within its scope. |
| `title` | string | Non-empty display title up to 160 characters. |
| `description` | string | Optional plain text or raw-HTML-free CommonMark description. |
| `scope` | string | `dataset` (bound to one dataset) or `server` (cross-dataset). |
| `visibility` | string | Optional visibility: `dataset`, `server` or `private`. Defaults to `scope`. `dataset` requires `scope: dataset`, `server` requires `scope: server`, and provisioned files refuse `private`. |
| `owner` | string | Optional server-assigned owner identity for `private` saved dashboards (`user:<name>`, `oidc:<subject>`, `token:tok_<id>` or `token:cfg-<name>`). Provisioned files reject `owner`. |
| `folder` | string | Optional folder slug for grouping in the dashboard index. |
| `tags` | string[] | Optional lowercase tags for search and filtering (at most 16). |
| `defaultDataset` | string | Default dataset name for targets that omit `dataset`. |
| `defaultBranch` | string | Optional default branch name; defaults to `main`. |
| `time` | object | Global time window, timezone, crosshair sync and drag-zoom settings. |
| `refresh` | object | Live push, polling cadence, coalescing window and background pause policy. |
| `parameters` | object[] | Ordered typed dashboard variables rendered in the filter bar. |
| `annotations` | object[] | Global vertical event annotation layers overlaid on time panels. |
| `rows` | object[] | Collapsible row sections with optional `repeatBy` variable expansion. |
| `panels` | object[] | Panel definitions with 24-column grid coordinates, targets and options. |
| `kiosk` | object | Optional default kiosk mode and allowed controls (`showTimePicker`, `showFilters`). |

### Time, refresh, parameters and annotations

| Section | Key fields | Contract |
|---|---|---|
| `time` | `from`, `to`, `timezone`, `syncCrosshair`, `allowZoom`, `at` | Accepts relative expressions (`now-15m`, `now-24h`, `now/d`) or RFC 3339 timestamps. `syncCrosshair` is `off`, `cursor` or `tooltip`. Optional `at` pins F06 history. |
| `refresh` | `mode`, `intervalSec`, `coalesceMs`, `pauseWhenHidden` | `mode` is `live`, `interval` or `manual`. `intervalSec` ranges from `5` to `3600`. `coalesceMs` ranges from `100` to `60000`. |
| `parameters[]` | `name`, `label`, `type`, `multi`, `includeAll`, `default`, `options`, `optionsQuery`, `hideInBar` | `type` reuses C16 types (`iri`, `string`, `integer`, `decimal`, `double`, `boolean`, `date`, `dateTime`, `literal`, `term`) plus `dataset`, `branch` and `tag`. |
| `annotations[]` | `id`, `name`, `target`, `timeField`, `endTimeField`, `labelField`, `tagsField`, `entityField`, `color`, `enabled` | Queries timestamps for vertical markers or shaded ranges on time-indexed panels. |
| `rows[]` | `id`, `title`, `collapsed`, `order`, `repeatBy`, `maxRepeats` | Groups child panels. `repeatBy` names a `multi` parameter and clones the row up to `maxRepeats` (default 24). |

### Panel fields

| Field | Type | Contract |
|---|---|---|
| `id` | string | Unique panel slug within the dashboard. |
| `title` | string | Panel header title; supports safe `$param` label interpolation in display text only. |
| `kind` | string | Visualization kind enumerated in section 5. |
| `rowId` | string | Optional parent row identifier. |
| `grid` | object | `{ x, y, w, h }` on the 24-column grid (`w` from `2` to `24`, `h` from `2` to `48`). |
| `repeatBy` | string | Optional `multi` parameter name cloning this panel per selected value up to `maxRepeats`. |
| `targets` | object[] | Ordered list of 1 to 8 data targets, each with a unique `refId` (`A`..`H`). |
| `transforms` | object[] | Optional pipeline of bounded client-side series transformations. |
| `thresholds` | object[] | Ordered `{ value, state, color, label }` rules (`ok`, `warning`, `critical`). |
| `overrides` | object[] | Field-name or regex display overrides (`unit`, `decimals`, `displayName`, `color`, `mappings`). |
| `alerts` | object | Optional alert-state binding for an F13 standing view or threshold breach (`pendingForSec`, `thresholdState`, `silenceId`) plus a `server-admin`-only C21 `notificationRoute` redacted from non-admin reads and mutations. |
| `interactions` | object[] | Cross-filter parameter bindings and drill-down link templates. |
| `limits` | object | Optional per-panel `maxRows`, `timeoutMs` and `coalesceMs`, strictly capped by server ceilings. |
| `options` | object | Kind-specific visualization settings validated against a closed per-kind schema. |

### Example version 1 dashboard document

```yaml
version: 1
id: otel-security-ops
title: Global Threat Intelligence and Service Operations
scope: dataset
folder: security
tags: [otel, security, geosparql]
defaultDataset: telemetry
defaultBranch: main
time:
  from: now-1h
  to: now
  timezone: utc
  syncCrosshair: tooltip
  allowZoom: true
refresh:
  mode: live
  intervalSec: 30
  coalesceMs: 1000
  pauseWhenHidden: true
parameters:
  - name: service
    label: Service
    type: iri
    multi: true
    includeAll: true
    optionsQuery:
      kind: storedQuery
      name: list_monitored_services
  - name: severity
    label: Min Severity
    type: string
    default: WARN
    options: [INFO, WARN, ERROR, CRITICAL]
annotations:
  - id: deployments
    name: Deployments
    color: "#3b82f6"
    enabled: true
    target:
      kind: storedQuery
      name: recent_deployments
    timeField: deployedAt
    labelField: releaseLabel
    entityField: service
rows:
  - id: per-service-slo
    title: "Service Health: $service"
    collapsed: false
    repeatBy: service
    maxRepeats: 12
panels:
  - id: threat-arcs-map
    title: Live Attack Origins and Targeted Services
    kind: map
    grid: { x: 0, y: 0, w: 14, h: 10 }
    targets:
      - refId: A
        kind: view
        name: active_ioc_attack_arcs
        mode: live
      - refId: B
        kind: storedQuery
        name: service_pop_locations
    options:
      layers:
        - targetRef: B
          layerKind: point
          geometryField: popWkt
          labelField: popName
        - targetRef: A
          layerKind: arc
          sourceField: originWkt
          targetField: targetWkt
          weightField: eventCount
          colorField: threatFamily
    interactions:
      - trigger: select
        field: service
        setParameter: service
  - id: alert-rate
    title: Security Alerts per Minute
    kind: timeseries
    grid: { x: 14, y: 0, w: 10, h: 6 }
    targets:
      - refId: A
        kind: view
        name: security_alert_rate_1m
        mode: live
    thresholds:
      - { value: 0, state: ok, color: "#16a34a", label: Normal }
      - { value: 25, state: warning, color: "#d97706", label: Elevated }
      - { value: 100, state: critical, color: "#dc2626", label: Critical }
    alerts:
      view: high_severity_alert_rule
      pendingForSec: 60
      thresholdState: critical
      notificationRoute: secops-pager # server-admin only; redacted for other callers
    overrides:
      - match: { field: rate }
        unit: ops/min
        decimals: 1
  - id: service-error-gauge
    title: Error Rate
    kind: gauge
    rowId: per-service-slo
    grid: { x: 0, y: 0, w: 6, h: 5 }
    targets:
      - refId: A
        kind: storedQuery
        name: service_error_ratio
    overrides:
      - match: { field: ratio }
        unit: percentunit
        decimals: 2
    thresholds:
      - { value: 0, state: ok, color: "#16a34a" }
      - { value: 0.01, state: warning, color: "#d97706" }
      - { value: 0.05, state: critical, color: "#dc2626" }
```

## 4. Data sources, parameterization and live engine

### Supported data targets

Each entry in a panel's `targets` array specifies a target kind and optional dataset,
branch and point-in-time overrides:

| Target `kind` | Execution backend | Live push support |
|---|---|---|
| `storedQuery` | [C16](../C16-stored-queries.md) stored query (`/api/v1/datasets/{ds}/stored-queries/{name}/run`) | Yes, when the stored query fits F13's live fragment |
| `view` | [F13](../F13-incremental-views-and-provenance.md) maintained incremental view | Yes, native incremental snapshot and commit diffs |
| `sparql` | Read-only `SELECT`, `ASK` or `CONSTRUCT` over `/api/v1/datasets/{ds}/sparql` | Yes, when the query fits F13's live fragment |
| `facets` | Server-computed histograms and top-k buckets (`POST /api/v1/datasets/{ds}/graph/facets`) | Commit-triggered refresh or interval polling |
| `embeddingMap` | HNSW 2D PCA or neighbor projection ([U11](../U11-linked-views.md)) | On demand or interval polling |
| `validationTimeline` | Per-commit SHACL/ShEx quality series (`GET /api/v1/datasets/{ds}/validation/timeline`) | Commit-triggered refresh or interval polling |
| `communities` | [C22](../C22-graph-rag-community-summaries.md) Leiden hierarchy and cited summaries | Commit-triggered refresh or interval polling |
| `events` | Live OTel/C37 log views or F06 `/api/v1/datasets/{ds}/change-feed` tail | Yes, continuous streaming tail |

Write operations (SPARQL updates such as INSERT, DELETE, LOAD, CLEAR and DROP) are
refused at schema validation time and again at execution time.

### Multi-query panels and bounded transforms

A single panel can combine up to 8 targets (reference identifiers A through H), even
across different datasets or branches that the viewer is authorized to read. Common
combinations include:

* Overlaying OTel metric series (target A) with RDF deployment or incident annotations
  (target B) on one time-series panel.
* Layering static GeoSPARQL infrastructure polygons (target A), live sensor points
  (target B) and C37 threat-intelligence attack arcs (target C) on one map panel.
* Joining a GraphRAG community summary table (target A) with live SHACL conformance
  counts (target B) by target entity IRI.

A `storedQuery` target that names a [governed metric](../../API.md#governed-metrics) runs
its newest approved version through the metric evaluator, with the same checks, refusals
and aggregation as `/stored-queries/{name}/run`. The panel receives one column for each
dimension, then `metric_value` and `metric_facts`, and never the facts of the metric's
query. A dashboard parameter named `by` chooses the dimensions. The metric takes only the
parameters that it declares.

Each target executes under its own dataset ACL, timeout and row cap. After targets
return bounded tabular or series frames, optional declarative `transforms` run
deterministically in the UI worker thread:

* `joinByField` performs an inner or outer join of two target frames on a shared IRI,
  string or timestamp key.
* `groupBy` computes client-side rollups (sum, avg, min, max, count or last) over
  bounded results.
* `calculateField` evaluates binary arithmetic or safe ratios between two numeric
  columns, producing null on division by zero.
* `filterFields` and `renameByRegex` select, reorder or relabel columns before
  rendering.
* `sortBy` and `limit` order rows and cap display cardinality.

Transforms never evaluate arbitrary expressions or scripts and operate solely on
already-bounded panel rows.

### Injection-proof parameterization

Dashboard parameters, global time bounds and cross-filter selections are never spliced
into raw SPARQL strings. The server resolves every parameter into validated `oxrdf::Term`
values using C16 §3.2 rules.

1. Built-in time and state variables bind automatically when referenced in a query:
   `?__from` and `?__to` as XSD dateTime literals, `?__intervalMs` as an XSD integer
   (derived from pixel width and time span for bucket sizing) and `?__commit` when
   pinned. `?__commit` holds the state that the target reads, which is the target's own
   `at` or else the dashboard's.
2. Single-value parameters bind via `QueryOptions::initial_bindings` directly on the
   parsed SPARQL algebra, identical to C16 stored-query execution.
3. Multi-value parameters and cross-filters from a map region, HNSW lasso or GraphRAG
   community inject a single-variable algebra `VALUES` node at the top of the query
   pattern after verifying that the variable is not assigned by BIND, VALUES or a
   projection alias. Blank nodes are refused, and cardinality is capped at
   `maxParamValues` (default 1,000, returning HTTP 400 with a truncation prompt in the
   UI if exceeded).
4. Structural selectors of type `dataset` or `branch` choose the target dataset route
   or branch outside the SPARQL parser and validate strictly against registered
   identifiers.

If a parameter value fails datatype validation or enum checks, the affected panel
returns HTTP 400 with a typed diagnostic without executing the query.

### Global time-range picker and synchronized interaction

The dashboard header displays a global time-range picker with relative presets (5m,
15m, 1h, 6h, 24h, 7d and 30d), custom absolute RFC 3339 start and end inputs, timezone
toggle (UTC or local), step-back and step-forward controls and an optional F06 commit
or snapshot pin integrated with [U01](../U01-time-slider.md).

Dragging horizontally across any time-series, heatmap or state-timeline panel performs
a click-drag time zoom. Zooming sets the dashboard's global window to the brushed
absolute interval, pauses live time-window sliding so the inspected range stays stable
and pushes the previous window onto a Zoom out history stack.

Hovering over a timestamp in any time-indexed panel broadcasts a synchronized crosshair
to sibling time-indexed panels on the same dashboard. When `syncCrosshair` is set to
`cursor`, sibling panels draw a vertical hairline at that timestamp. When set to
`tooltip`, sibling panels also display their nearest point values in a synchronized
readout.

### Live streaming, subscription coalescing and resource admission

Panels with live refresh enabled share one multiplexed WebSocket connection per dataset
(`/api/v1/datasets/{ds}/live/ws`), or one server-level multiplexed WebSocket
(`/api/v1/dashboards/live/ws`) for cross-dataset dashboards. When a proxy blocks
WebSockets, clients fall back to SSE. Because F13's existing
`GET /api/v1/datasets/{ds}/live` query string carries only plain query, cursor and
coalescing parameters, U15 adds `POST /api/v1/datasets/{ds}/live` and
`POST /api/v1/dashboards/live/sse` accepting the same JSON subscription body as the
WebSocket command frame below over fetch streaming.

Those SSE endpoints respond with `text/event-stream`, `Cache-Control: no-store` and
`Last-Event-ID` resume support, carrying stored-query names, view names, typed RDF term
parameters, multi-value `VALUES` lists, branch names, cursors, coalescing intervals and
row limits. Typed literals, IRIs and multi-value filters therefore survive SSE fallback
without URL length limits or lossy query-string coercion.

The existing F13 WebSocket command frame extends with optional stored-query, view,
typed parameter, values, branch and row-limit fields:

```json
{
  "id": "panel:alert-rate:A",
  "dataset": "telemetry",
  "branch": "main",
  "storedQuery": "security_alert_rate_1m",
  "view": null,
  "query": null,
  "params": {
    "__from": { "type": "literal", "value": "2026-12-31T10:00:00Z", "datatype": "http://www.w3.org/2001/XMLSchema#dateTime" },
    "severity": { "type": "literal", "value": "WARN" }
  },
  "values": {
    "service": [
      { "type": "uri", "value": "https://example.org/svc/payments" }
    ]
  },
  "after": "commit:1420",
  "coalesceMs": 1000,
  "maxRows": 10000
}
```

When a dashboard or panel sets an F06 point-in-time pin (`time.at`, a target pin
override, or a deep-link `at=commit:<N>` or `at=snapshot:<name>`), live streaming is
suspended for every pinned target. The client unsubscribes pinned targets from open
WebSocket or SSE streams, evaluates one-shot historical reads with `?at=`, and shows a
Pinned freshness indicator until the pin is cleared and live subscriptions resume from
the current head commit.

Targets whose queries fall outside F13's incremental-view fragment (such as algorithm
runs, path searches, federated `SERVICE` calls or full HNSW projections) run on the
dashboard's polling schedule or manual refresh, displaying a polled badge beside live
panels. When `pauseWhenHidden` is enabled, the browser pauses polling timers and
unsubscribes hidden tabs or collapsed rows, resuming from the last commit identifier
when visibility returns.

#### Server-side subscription coalescing

F13's incremental runtime already shares one underlying circuit across live queries and
views that ask the same question under identical access. The dashboard subscription hub
in `sparkles-runtime` (`dashboards/coalesce.rs`) sits above F13's circuit layer to
deduplicate dashboard-level work across concurrent tabs and wallboards by resolving
parameterized stored-query targets and algebra `VALUES` bindings once per unique key,
sharing `coalesceMs` diff-merging windows and inner result or delta payload
serialization across caught-up subscribers with matching effective row limits,
multiplexing cross-dataset subscriptions on `/api/v1/dashboards/live/ws`, and enforcing
per-dashboard admission and degradation policies.

Before attaching to any hub entry or computing `acl_fingerprint`, every incoming
subscriber must independently pass full authorization. That check covers C09 dataset
and endpoint access, branch binding via `LiveAccess::bind` (pinning the authorized
branch name, immutable branch UUID and rename epoch), endpoint-specific `GraphAccess`
resolution (`Principal::view(dataset, endpoint)`), and C12b triple-protection caller
binding resolution.

For named-view targets, attachment also enforces view read authorization through
grant-set dominance or an explicit `view:{name}` grant in `GraphAccess.views` and emits
the caller's own `view_access` audit record for declassified reads.

Authorized subscribers fan out from one hub entry only when every field of their
`CoalesceKey` matches byte for byte:

```text
CoalesceKey = (
  dataset_id,
  dataset_opening_gen,
  branch_uuid,
  branch_rename_epoch,
  endpoint_kind,
  canonical_query_or_view_hash,
  canonical_bindings_and_values_hash,
  reasoning_mode,
  acl_fingerprint,
  effective_max_rows,
  coalesce_bucket_ms
)
```

Shared payload caching applies strictly to the inner result or delta payload body after
per-subscriber catch-up, row-limit enforcement and transport framing are isolated. A
subscriber connecting with an older `after` or `Last-Event-ID` resume cursor, or
requiring an initial snapshot, runs independent per-subscriber catch-up under its own
`LiveAccess` until it reaches the hub's current live head commit, and only then joins
shared coalesced live diff fan-out.

Keying `CoalesceKey` on `effective_max_rows` (the subscriber's requested `maxRows` or
query limit clamped to the server ceiling) keeps row caps and truncation metadata
isolated across subscribers with different limits. Each subscriber's transport writer
wraps the shared inner payload in its own WebSocket envelope (subscription `id` and
per-subscription sequence or cursor fields) or SSE event frame (event identifier, event
name and data lines) so subscribers never cross-contaminate subscription identifiers,
cursor progressions or row limits.

The `acl_fingerprint` is a SHA-256 digest over the subscriber's effective authorization
and disclosure state on that dataset:

1. Effective C09 dataset access level and endpoint-specific authorization (such as the
   `query` endpoint grant versus an explicit named-view grant).
2. Canonical sorted representation of the caller's endpoint-resolved C12 `GraphAccess`
   read and write grant sets (default-graph access, named graph IRIs, IRI patterns and
   exclusions) plus explicit `ViewGrants` (`view:{name}` grants authorizing the target
   view).
3. Canonical identifiers, lifts, policy generation and resolved caller bindings for any
   active C12b triple-protection rules, including C12b's caller variables (`?user`,
   `?role` and `?group` from `Principal::caller`). Two principals whose resolved caller
   variable values differ never share a hub entry.
4. For restricted callers (`!GraphAccess::reads_everything()`), the pinned dataset
   disclosure and evidence visibility stamp (`managed_generation` and
   `evidence_visibility_stamp()`, refusing attachment when evidence visibility is
   `unavailable`).
5. Server security policy epoch (`access_epoch`).

Sharing a hub entry never weakens per-subscriber invalidation. Each attached subscriber
retains its own `LiveAccess` and runs F13's full `access_current()` check throughout
delivery, checking before every emitted frame, between snapshot pages and during diff
coalescing. Any change to the server security policy epoch, revocation or expiry
(including session idle timeout) of the subscriber's own credential, dataset opening
generation or offline state, branch UUID or rename epoch, or managed-registry and
evidence visibility state for restricted callers immediately drops queued or in-flight
events for that subscriber, detaches it from the hub and emits F13's existing
`access-changed` error event (`{"code": "access-changed", ...}`) so the client
reconnects under its new rules.

#### Resource admission and graceful degradation

Every dashboard query and coalesced subscription is charged against Sparkles' existing
memory pools ([C29](../C29-bounded-view-preparation/README.md),
[X08](../X08-disk-spill-and-server-memory.md),
[X19](../X19-charged-buffers/README.md)) and live transfer `Meter` bytes.

* Per-panel bounds enforce `maxRows` (default 10,000, hard server ceiling
  configurable), `PAGE_BYTES` (1 MiB per streamed frame) and `timeoutMs` (default
  15,000 ms, capped by the server query timeout).
* Per-dashboard and per-principal caps limit one dashboard to at most
  `maxConcurrentQueriesPerDashboard` (default 24) active requests or subscriptions.
  Server-wide per-principal live subscription quotas prevent one browser from
  exhausting shared slots.
* Under memory headroom or F13 circuit pressure, the hub degrades in order: first
  widening coalescing intervals up to 60 s with a coalesced status notice, then
  demoting non-pinned live panels to interval polling with a degraded badge, and
  finally rejecting new subscriptions while healthy sibling panels continue rendering.
* Admission rejection transport follows the active protocol. HTTP query requests, SSE
  stream starts and WebSocket upgrade handshakes return HTTP 429 or 507 with
  `Retry-After`. Once a WebSocket connection has upgraded (HTTP 101 Switching
  Protocols), individual subscription rejections cannot return an HTTP status. Instead,
  mirroring `crates/sparkles-http/src/live/ws.rs`, the server sends a per-subscription
  JSON error frame (`too-many-live-queries`, `rate-limited` or `over-budget` with
  retry-after metadata) so only the rejected panel enters its degraded retry state while
  sibling subscriptions on the same socket keep streaming:

```json
{
  "id": "panel:alert-rate:A",
  "event": "error",
  "data": {
    "code": "too-many-live-queries",
    "error": "per-principal live subscription limit reached",
    "retryAfterMs": 5000
  }
}
```

## 5. Composable panel and visualization library

Every panel renders inside a uniform `PanelFrame` with a title, freshness indicator
(live commit, polled, pinned commit or degraded), optional alert badge, full-screen
expand button, inspect menu (View SPARQL, Copy deep link, Download CSV or JSON, Open in
Query editor) and keyboard-accessible data-table fallback.

### Metrics, observability and chart panels

| Panel `kind` | Visual encoding and behavior | Key options |
|---|---|---|
| `stat` | KPI metric card with primary formatted value, comparison delta against prior window or target `B`, optional inline sparkline and threshold state color/icon. | `valueField`, `deltaMode`, `sparkline`, `colorMode` (`value`, `background`) |
| `gauge` | Radial arc gauge showing current metric against `min`, `max` and threshold arcs. | `valueField`, `min`, `max`, `showThresholdMarkers` |
| `bargauge` | Horizontal or vertical segmented bar gauges for comparing multiple series against thresholds. | `orientation`, `displayMode` (`basic`, `gradient`, `lcd`), `min`, `max` |
| `timeseries` | Multi-series line, area, stacked area or stepped plot over timestamp bindings with synchronized crosshairs, drag zoom, threshold bands and vertical event annotations. | `timeField`, `seriesField`, `valueFields`, `drawStyle`, `stacking`, `legend` |
| `bar` | Vertical or horizontal categorical bar and stacked bar chart with click-to-filter bars. | `categoryField`, `valueFields`, `orientation`, `stacking` |
| `scatter` | 2D scatter and bubble plot with numeric axes, optional bubble radius and category color, plus box/lasso selection. | `xField`, `yField`, `sizeField`, `colorField` |
| `histogram` | Distribution histogram from server-side `facets` bins or bounded client binning, supporting brush range filtering. | `valueField`, `bucketCount`, `bucketSize` |
| `heatmap` | 2D time-by-bucket or category-by-category matrix shaded by count or value with synchronized time hover. | `xField`, `yField`, `valueField`, `colorScale` |
| `statetimeline` | Horizontal continuous state strips over time (service status, SHACL verdicts, replica liveness) with hover duration readouts and synchronized crosshairs. | `timeField`, `entityField`, `stateField`, `mergeAdjacent` |
| `statushistory` | Compact grid of periodic status cells per entity across time slices or commits. | `timeField`, `entityField`, `stateField`, `cellLimit` |
| `logs` | Live tailing log and event stream (OTel logs, C37 security events, F06 quad changes) with severity pills, search/severity filter, pause-on-scroll, expandable RDF/JSON fields and Tier-2 raw log drill-down links. | `timeField`, `severityField`, `messageField`, `traceIdField`, `tier2LinkTemplate` |
| `table` | Sortable, filterable, paginated data and pivot table with clickable CURIE/IRI links, inline sparkline or bar-gauge cells, threshold cell coloring and CSV/JSON export. | `columns`, `pivot`, `pageSize`, `cellDisplay` |
| `text` | Static or parameter-interpolated CommonMark notes without raw HTML for runbook instructions and section summaries. | `content` |

### Geospatial map panels

The `map` panel builds on Sparkles' existing MapLibre GL JS integration (`MapView.svelte`
and `ArcMap.svelte`) and [G01](../G01-geosparql/README.md) GeoSPARQL bindings (WKT
literals, latitude/longitude columns and `POST /api/v1/tools/geo/convert` for non-WGS84
CRSs). A single map panel supports multiple ordered overlay layers bound to different
targets:

* Point layers plot geometries or polygon centroids sized and colored by numeric
  metric, category or threshold state.
* Cluster layers aggregate dense points at low zoom into count clusters with
  expand-on-click and capped browser feature transfer (default 50,000 features).
* Choropleth layers shade polygon or multipolygon regions by joined metric value with
  continuous or threshold color ramps and accessible hover readouts.
* Origin-destination arc layers draw directional great-circle curves between source and
  destination geometries, splitting arcs cleanly at the antimeridian, merging parallel
  edges by count or weight and coloring by predicate or threat category.

Selecting a point, polygon, cluster or arc cross-filters sibling panels by the feature's
entity IRI or region key. Enabling Filter by map viewport writes the current bounding
box as a `geo:wktLiteral` polygon parameter so sibling SPARQL panels can evaluate
`geof:sfWithin` or `geof:sfIntersects` directly in the spatial index.

### Graph and semantic panels

| Panel `kind` | Underlying Sparkles capability | Interactive behavior |
|---|---|---|
| `graph` | [U06](../U06-large-graph-rendering.md) WebGL sigma.js and Cytoscape renderers with [U10](../U10-canvas-lenses.md) lenses | Renders `CONSTRUCT` or `(s, p, o)` results up to 2,000 nodes per card (expandable to Explore), styles nodes and edges by severity, F14 centrality or inferred status, and cross-filters on node or edge click. |
| `communities` | [C22](../C22-graph-rag-community-summaries.md) Leiden hierarchy in `urn:x-sparkles:graphrag:reports` | Renders multi-level community hierarchies as an interactive treemap, sunburst or collapsible tree with summary previews, freshness badges and click-to-filter constituent entities and cited passages. |
| `embedding` | [F04](../F04-vector-search.md) HNSW index projections via [U11](../U11-linked-views.md) Phase 3 routes | Renders 2D PCA projections (filtered to readable vectors for restricted callers) or neighbor layouts (unrestricted callers only), density-shaded above 50,000 points, with click-to-inspect neighbors and box/lasso `VALUES` cross-filters. |
| `governance` | [U07](../U07-data-quality-and-schema-diagram.md), [F24](../F24-owl-classification/README.md) and [C31](../C31-checks-and-protected-merges/README.md) | Summarizes SHACL/ShEx conformance trends, violation counts by shape and severity, OWL classification status, unsatisfiable class counts and protected-branch merge-gate verdicts. |

### Provenance and proof inspector drawer

Any table row, map feature, KPI anomaly, graph edge, GraphRAG finding or AI claim can
trigger the Provenance inspector slide-over drawer. Without leaving the dashboard, the
drawer queries:

* Derivation trees and minimal justifications for inferred triples via
  `POST /api/v1/datasets/{ds}/reasoning/explain` and `/reasoning/justify`
  ([F18](../F18-explanations-and-entailment-diffs.md)).
* Incremental view witnesses ([F13](../F13-incremental-views-and-provenance.md)):
  `SERVICE view:read` queries retained table view witnesses (binding witness and
  support triple or graph columns), `SERVICE view:why` queries ground-triple support
  from a CONSTRUCT or graph view via `view:triple`, and `?provenance=why` on
  `/api/v1/datasets/{ds}/sparql` explains ad-hoc unordered incremental SELECT queries.
* Witness inspection requires separate read permission on the underlying input triples
  and graphs and is not implied by a readable view grant, such as an explicit
  `view:{name}` declassification grant or a declassified graph view. Restricted viewers
  who can read view results without access to the underlying input triples receive a
  scoped HTTP 403 refusal in the Provenance drawer without disclosing hidden supporting
  triples, graph IRIs or witness counts.
* Source revisions, quoted `ev:Passage` spans, `prov:wasAttributedTo` authors,
  supporting or contradicting `ev:EvidenceLink` records and `ev:ReviewDecision` history
  ([C25](../C25-evidence-and-assessments.md)).

### Thresholds, annotations, alerts, overrides and cross-filtering

* Every numeric panel supports ordered thresholds with ok, warning and critical states.
  Time-series and bar panels draw dashed threshold lines or shaded bands. Stat, gauge,
  bar-gauge and table panels apply semantic badges, icons and color states so state
  never depends on color alone.
* Global and per-panel event annotation queries overlay vertical lines for instant
  events or shaded intervals across all time-indexed panels. Hovering an annotation
  opens a popover with label, tags and a link to inspect the annotated entity or
  commit.
* Because [C21](../C21-outbound-notifications.md) currently exposes only `server-admin`
  notification status and delivery history (at `/api/v1/server/notifications`) and not
  named viewer-readable alert rules, U15 defines an explicit alert-state mapping and a
  viewer-authorized alert-status interface at `/api/v1/dashboards/{id}/alerts` and
  `/api/v1/datasets/{ds}/dashboards/{id}/alerts`.
* Each panel's `alerts` binding is evaluated strictly under the caller's own dataset
  and F13 view grants, mapping view non-emptiness or panel threshold breaches to Normal
  (no active breach), Pending (breach active for less than `pendingForSec`), Firing
  (breach sustained for at least that duration, or immediately when zero) and Silenced
  (covered by an active operator silence record). Viewers see only the derived header
  pill, transition timestamp and panel rule identifier for views they may read, never
  C21 channel targets, routes or delivery logs. The optional `notificationRoute` field
  is restricted to `server-admin` callers, is redacted from all non-admin GET,
  version-history, alert-status and export responses, and can be created, modified or
  removed only by a server administrator. Links to C21 notification delivery history
  render only for server administrators.
* Display and unit overrides match columns by exact name or regex to set unit
  formatting (milliseconds, seconds, bytes, binary sizes, percentages and rates),
  decimal precision, display labels, series colors and value mappings that translate
  IRIs or status codes into readable labels and badges.
* Clicking a chart series, bar, histogram brush, map feature, graph node, Leiden
  community or HNSW lasso writes validated RDF terms into one or more dashboard
  parameters. Active cross-filters appear as removable chips in the filter bar, and
  pressing Escape clears temporary cross-filters. Collapsible rows and individual
  panels with `repeatBy` expand across each selected value of a multi-value parameter
  (for example, one row per service, region or dataset), binding that iteration's
  single value into the cloned queries up to `maxRepeats` (default 24).

### Accessibility and 390 px layout

Every visual panel exposes a keyboard-focusable Table view toggle that renders its
underlying values in a semantic HTML table, alongside an `aria-live="polite"` status
region announcing refresh errors, degraded polling notices and active cross-filter
counts. Keyboard shortcuts navigate panels with Tab, open the time picker with `t`,
refresh with `r`, clear cross-filters with Escape and zoom out with Shift+Z. On 390 px
screens, the grid stacks to one column, the filter bar collapses into a drawer and lasso
tools toggle explicitly so one-finger drags scroll the page safely.

## 6. Security, access control, storage and HTTP API

### Viewer-scoped access control

Dashboards strictly separate definition visibility from data execution rights.

1. Every panel target, annotation query, option query, facet request, embedding
   projection and live subscription runs exclusively with the viewing caller's
   authenticated `Principal`. A dashboard never stores credentials and never runs with
   its creator's permissions.
2. Every query passes through Sparkles' standard C09 dataset authorization, C12
   filtered `GraphAccess` view and C12b triple-protection masking.
3. On a multi-dataset or multi-graph dashboard, a viewer who can read one dataset but
   not another sees authorized panels render normally while unauthorized panels display
   a scoped access-denied state without exposing row counts, state sizes or error
   internals. Consistent with [U11](../U11-linked-views.md), an `embedding` panel
   computes a filtered PCA projection for restricted callers using only the vectors
   readable under the caller's C12 and C12b view (returning `404` when no readable
   vectors exist or once the head commit advances, without disclosing hidden indexes),
   while neighbor-graph and force layouts remain forbidden (`403`) because HNSW links
   depend on every vector. Witness inspection in the Provenance drawer likewise
   enforces underlying input-triple read access separately from view-result grants,
   refusing restricted viewers (`403`) who can read a declassified view without reading
   its supporting input triples.
4. Markdown text panels disallow raw HTML and strip unsafe URI schemes. Panel
   drill-down links and Tier-2 raw log URLs permit only same-origin relative paths or
   origins listed in `dashboards.allowedLinkOrigins`, preventing phishing or
   credential-bearing redirect links from untrusted dashboard imports.

### Storage model, versioning and conflict handling

Sparkles keeps dashboard definitions outside RDF data graphs, following the same
architectural boundary as [C16 §2](../C16-stored-queries.md#2-storage-a-settings-file-not-a-reserved-graph):

| Storage tier | Location | Mutability | Backups and clones |
|---|---|---|---|
| Provisioned files | Directories in `dashboards.provisioning.dirs` | Read-only via UI and HTTP; updated via GitOps/ConfigMap reload | Managed with server deployment config |
| Dataset-saved dashboards | `<db>/dashboards.json` (version 1 envelope) | Mutable via API/UI (shared `dataset` by `write` or `admin`; `private` by authenticated reader owner) | Registered in F05's closed `ROOT_FILES` allowlist and C06 clones |
| Server-saved dashboards | `<catalog>/dashboards.json` (version 1 envelope) | Mutable via API/UI (shared `server` by `server-admin` or `dashboard:write`; `private` by authenticated owner) | Registered in whole-server F05 backup layout |

Storing UI-authored dashboards in versioned JSON files instead of reserved RDF named
graphs keeps layout edits out of RDF data commits, avoids triggering SHACL write guards
or marking OWL inferences stale, allows cross-dataset server dashboards and gives
exact round-trip parity with GitOps provisioning files. Because F05 enforces a closed
dataset file allowlist (`ROOT_FILES` in `crates/sparkles-backup/src/layout.rs` and
`valid_backup_path`), Phase 1 explicitly registers `dashboards.json` in `ROOT_FILES`,
adds `<catalog>/dashboards.json` to the whole-server backup layout, and includes
`dashboards.json` in C06 dataset clones while continuing to reject unregistered paths.

A clone copies a settings file of at most 64 MiB, so a write never leaves `dashboards.json`
above that size. The limit covers the shared and private dashboards together, and each of the
two has half of the space. A file from elsewhere can hold a larger half, so a write checks the
combined size as well as its own half. A write that would exceed either limit drops the
oldest superseded revisions first, from the shared dashboards
for a shared write and from the writer's own private dashboards for a private one. The
current revision of a dashboard is never dropped, and a write that still does not fit
answers HTTP 413 without changing the file.

#### Versioning, visibility, concurrency and auditability

Every mutation to a saved dashboard appends a version record (retaining at most the last
100 versions per dashboard, matching C16 §3.4, within the size limit above):

```json
{
  "version": 4,
  "parent": 3,
  "visibility": "dataset",
  "created": "2026-12-31T15:10:00Z",
  "author": "alice",
  "message": "Add deployment annotations and error rate thresholds",
  "digest": "sha256:9f84..."
}
```

Optimistic concurrency attaches an `ETag` derived from the dashboard's version digest
to GET responses. PUT and DELETE honor `If-Match` and `If-None-Match` headers and
return HTTP 412 Precondition Failed when another writer modified the dashboard
concurrently, prompting the UI to offer reload, JSON diff or saving a copy under a new
identifier.

Private dashboard visibility aligns with [C16](../C16-stored-queries.md)'s private
stored-query model. The server derives the owner identity from the authenticated
principal's kind and log name, using forms such as `user:<name>`, `oidc:<subject>`,
`token:tok_<id>` for minted tokens or `token:cfg-<name>` for static tokens. Basic-auth
logins and UI sessions for the same user share one owner, each token is its own owner,
and anonymous or unauthenticated local callers have no owner identity and cannot create
private dashboards.

Saved `dashboards.json` files store shared dashboards in a `dashboards` map keyed by
identifier and private dashboards in a separate `private` map keyed by owner then
identifier. Lookup resolves the caller's own private entry first and then shared saved
or provisioned dashboards. Another owner's private dashboard is invisible and returns
HTTP 404 without existence leaks. Creating a private dashboard whose identifier matches
a shared or provisioned dashboard, or creating a shared dashboard whose identifier
matches another owner's private dashboard, returns HTTP 409 so every caller resolves at
most one definition per identifier. Per-owner private dashboards are capped at 200 per
owner.

Any authenticated dataset reader with an owner identity may create, update and delete
their own private dataset dashboards, while shared dataset dashboards require dataset
write or admin permissions. On server scope, shared server dashboards require
`server-admin` or U15's new `dashboard:write` permission, while authenticated
principals with an owner identity may manage their own private server dashboards.

Dataset admins (on dataset scope) and `server-admin` callers (on server scope) may
inspect, edit, publish or delete another owner's private dashboard by supplying
`?owner=<id>` or the `Sparkles-Dashboard-Owner` header. Admin edits keep the existing
owner and return HTTP 404 without changes if that owner holds no private dashboard with
that identifier.

Each retained version record stores its own `visibility` (and `owner` when private).
Publishing a private dashboard changes its current visibility from private to dataset
or server (requiring shared write permission or admin) and moves the entry from the
owner's private map into `dashboards`, leaving prior revisions marked private. Version
history listings (`/versions`), rollbacks and exports filter retained revisions by each
revision's own visibility, so readers of a published dashboard never observe prior
private revisions, private payloads or private authors. Export commands refuse another
principal's private dashboard with HTTP 404 and omit internal owner metadata on shared
exports unless requested by an admin.

Panel `alerts.notificationRoute` bindings are restricted to `server-admin` across
storage, HTTP and CLI surfaces. Every dashboard GET, `/versions`, alert-status and CLI
export response omits the notification route for callers without server-admin
privileges, while continuing to derive `ETag` from the stored version digest so
optimistic concurrency works unchanged.

Creating, modifying or removing `notificationRoute` requires `server-admin`. Any PUT,
DELETE, import or rollback from a non-admin caller (including `dashboard:write`,
dataset write or admin writers, and private dashboard owners) that supplies a
notification route (non-empty or null) or removes a dashboard or panel carrying an
existing notification route returns HTTP 403 without naming the route or modifying the
dashboard. Ordinary non-admin edits that omit the field preserve existing server-side
route bindings on retained panels without reading or clobbering them.

If a provisioned file and a saved dashboard share an identifier, the server rejects the
collision at load time with an explicit diagnostic and keeps the provisioned definition
authoritative. Every create, update, delete, publish, rollback and provisioning-reload
event logs principal identity, dashboard ID, visibility, version number and digest,
emitting structured records to [C34](../C34-audit-and-erasure/README.md) audit streams
when enabled.

### HTTP API and CLI surfaces

U15 introduces one new server-level permission, `dashboard:write`, allowing operators
to delegate authoring of shared server-scoped dashboards without granting full
`server-admin` privileges. All endpoints register in `sparkles-openapi` and
`docs/API.md` and return `Cache-Control: no-store` on authenticated responses:

| Method | Path | Access | Behaviour |
|---|---|---|---|
| `GET` | `/api/v1/dashboards` | Authenticated reader | Lists readable provisioned, shared and caller-owned private dashboards with source class, visibility, folder, tags and version metadata. |
| `GET` | `/api/v1/dashboards/{id}` | Reader | Returns the version 1 dashboard as JSON (`application/json`) or YAML (`application/yaml`) with `ETag`, redacting `alerts.notificationRoute` for non-`server-admin` callers. |
| `PUT` | `/api/v1/dashboards/{id}` | `server-admin` or `dashboard:write` (shared); owner (private) | Validates and saves a server-scoped dashboard with `If-Match` / `If-None-Match`. Returns `403` on provisioned IDs or non-`server-admin` `notificationRoute` mutations, and `409` on collisions. |
| `DELETE` | `/api/v1/dashboards/{id}` | `server-admin` or `dashboard:write` (shared); owner (private) | Deletes a server-scoped saved dashboard with `If-Match`. Returns `403` for non-`server-admin` callers if any panel carries a `notificationRoute`. |
| `GET` | `/api/v1/dashboards/{id}/versions` | Reader | Lists retained revision metadata filtered by per-revision `visibility`, redacting authors per C16 rules and `notificationRoute` for non-`server-admin` callers. |
| `GET` | `/api/v1/dashboards/{id}/alerts` | Reader | Evaluates panel `alerts` bindings under the caller's own dataset and F13 view grants, returning `Normal`, `Pending`, `Firing` or `Silenced` states. |
| `POST` | `/api/v1/dashboards/validate` | Authenticated reader | Validates a version 1 JSON or YAML dashboard document without persisting it. |
| `GET/PUT/DELETE` | `/api/v1/datasets/{ds}/dashboards[/{id}]` | Dataset `read` (list/get/private) / `write` or `admin` (shared) | Dataset-scoped dashboard CRUD, `/versions` history and `/alerts` status, enforcing the same `server-admin` `notificationRoute` redaction and mutation rules. |
| `GET` | `/api/v1/dashboards/live/ws` | Authenticated reader | Cross-dataset multiplexed live WebSocket with ACL-safe subscription coalescing and per-subscription error frames. |
| `POST` | `/api/v1/dashboards/live/sse` | Authenticated reader | Cross-dataset SSE fallback accepting typed JSON subscription frames (`POST /api/v1/datasets/{ds}/live` for single-dataset fallback). |
| `POST` | `/api/v1/datasets/{ds}/view-explain` | Dataset `read` (Query endpoint, branch-scoped) | Dry-run F13 check wrapping `Runtime::explain` plus named-view validation, rejecting ASK, separating operator recompute from whole-query reasons and returning `404` on hidden targets. |

View authoring, inspection, rebuild, deletion and graph declassification continue to
use F13's canonical `/api/v1/datasets/{ds}/views`, `/api/v1/datasets/{ds}/views/{name}`,
`/api/v1/datasets/{ds}/views/{name}/rebuild`, `/api/v1/datasets/{ds}/view-graphs` and
`/api/v1/datasets/{ds}/view-graphs/declassify` routes under F13's branch-level dataset
admin and unrestricted `admin_everywhere` rules. U15 Phase 1 extends the two view GET
routes with an optional branch query parameter under branch-scoped Info authorization
and adds atomic `If-None-Match: *` create-only support to view PUT. Using the sibling
`view-explain` path avoids colliding with any existing view named `explain`.

The CLI adds a `sparkles dashboard` subcommand family covering listing, fetching,
offline schema validation, importing, exporting and deleting dashboards, and connects
remote view-explain CLI invocations to `POST /api/v1/datasets/{ds}/view-explain`.
Offline validation runs without starting a server so GitOps pipelines catch invalid
files before merge.

## 7. Example dashboard use-cases

The seven reference dashboards below combine BI charts, operational observability
controls and semantic graph panels. Each can be authored interactively in the UI or
provisioned as a version 1 YAML bundle.

### 7.1 Global threat intelligence and OpenTelemetry security operations

This dashboard joins [C37](../C37-otel-threat-correlation-graph/README.md) OTLP traces,
metrics, eBPF and audit events, and service topology with STIX and IOC threat feeds,
CrowdSec decisions and KEV advisories through F13 standing views and stored queries.

Its layout combines a multi-layer world map of attack origin points and great-circle
arcs to targeted services colored by threat family, an alert-rate time-series with
warning and critical threshold bands, deployment and incident vertical annotations, and
a viewer-authorized alert-state badge. A state timeline tracks collector and service
health beside a live log stream of high-severity eBPF and audit events with Tier-2
VictoriaLogs or Quickwit drill-down links. A subgraph panel renders
[F14](../F14-graph-algorithms.md) blast-radius reachability from a compromised
workload, and a repeating row displays per-service error-rate gauges.

Clicking an attack arc or service node sets the `?service` and `?ioc` parameters across
the log stream and blast-radius subgraph. Clicking any IOC row or alert triple opens
the Provenance drawer to inspect [C25](../C25-evidence-and-assessments.md) feed sources
alongside F13 `SERVICE view:read` table witnesses or `SERVICE view:why` ground-triple
witnesses when the caller has underlying input-triple read access.

### 7.2 Geospatial telemetry and asset operations

This dashboard monitors live IoT sensor readings, fleet positions and network asset
topologies indexed with [G01](../G01-geosparql/README.md) WKT geometries, F13 live
views and [F07](../F07-path-search.md) shortest-path dependency queries.

A regional or global GeoSPARQL map layers clustered asset markers, choropleth
outage-density polygons and upstream dependency arcs. Companion panels display outage
count and SLA stat cards with delta sparklines, a state timeline of asset availability,
repeating rows per operational region with latency bar-gauge strips, and a dependency
impact subgraph showing shortest failure propagation paths.

Panning with viewport filtering enabled binds a `geof:sfWithin` bounding polygon across
all KPI cards and asset tables. Clicking a degraded region cross-filters regional
metrics and highlights shortest-path failure propagation in the dependency subgraph.

### 7.3 GraphRAG topic and HNSW cluster observatory

This dashboard inspects document corpus entities,
[C22](../C22-graph-rag-community-summaries.md) Leiden community summaries
(`urn:x-sparkles:graphrag:reports`), [F04](../F04-vector-search.md) HNSW embeddings
through [U11](../U11-linked-views.md) projections and
[C25](../C25-evidence-and-assessments.md) source passages.

A Leiden communities hierarchy treemap presents multi-level clusters with summary
previews alongside a 2D HNSW PCA scatter plot colored by community or entity class. A
histogram tracks retrieval similarity scores, a table ranks constituent entities and
findings, and a stat row tracks community report freshness and token budget usage.

Clicking a Leiden community or lassoing an HNSW vector cluster injects the selected
entity IRIs via `VALUES` into sibling tables and histograms. Clicking any finding opens
the Provenance drawer to inspect span-verified `ev:Passage` quotes and
`ev:SourceRevision` digests.

### 7.4 Knowledge graph and ontology governance health

This dashboard tracks commit statistics ([CI](../CI-commit-identity.md)),
[F24](../F24-owl-classification/README.md) OWL 2 classification runs,
[U07](../U07-data-quality-and-schema-diagram.md) SHACL and ShEx validation timelines
and [C31](../C31-checks-and-protected-merges/README.md) protected-branch gate runs.

Quad and commit growth time-series overlay ontology-release vertical annotations beside
OWL classification latency gauges and memory headroom stat cards with threshold alerts.
A stacked bar and time-series panel breaks down SHACL and ShEx violations by shape and
severity, a status-history strip tracks protected-branch release gates, and a
governance table lists active failing shapes and unsatisfiable classes.

Drag-zooming across a spike in SHACL violations pins the window to the introducing
commit range through `/validation/introduced`. Clicking any failing shape opens the
Workbench editor or the Provenance drawer to inspect
[F18](../F18-explanations-and-entailment-diffs.md) entailment justifications.

### 7.5 Software supply chain and SBOM security dashboard

This dashboard correlates CycloneDX and SPDX SBOM graphs
([C37](../C37-otel-threat-correlation-graph/README.md),
[A02](../A02-nimbus-binary-cache-backend/README.md)), OSV, NVD and KEV vulnerability
feeds, build provenance attestations and SHACL compliance shapes.

Live affected-artifact and critical-CVE stat cards pair with CVSS severity bar gauges
and stacked bar panels. A subgraph panel visualizes transitive dependency exposure from
vulnerable packages to deployed services, a table flags missing-attestation SHACL
failures, and repeating rows group metrics by product or Nix closure.

Selecting a CVE or severity band cross-filters the transitive exposure subgraph and
affected-artifact table. Clicking a missing-attestation row opens the Provenance drawer
listing build derivations and SHACL violation paths.

### 7.6 AI agent memory and provenance monitor

This dashboard tracks agent-authored [C17](../C17-agent-memory.md) and
[C25](../C25-evidence-and-assessments.md) `ev:Claim`, `prov:Activity`,
`ev:Assessment` and `ev:ReviewDecision` triples together with F13 live feeds.

A live log stream tails incoming agent PROV-O claims and tool writes filtered by agent
principal and polarity. Companion panels show a confidence-score histogram, a
contradiction-rate time-series with threshold warnings, recall latency and citation
coverage stat cards, and a conflict and revision review inbox table.

Filtering by agent principal or claim polarity updates every chart and the live claim
stream. Clicking a conflicted claim opens the Provenance drawer displaying supporting
and contradicting `ev:EvidenceLink` records alongside review decisions.

### 7.7 Audit trail and access compliance explorer

This built-in compliance template tracks data access, mutations and agent activity
across the server. Access to the template and its backing audit queries defaults to
`server-admin` as the standing fallback; delegating read access to non-admin auditors
is an explicit template prerequisite contingent on introducing a dedicated audit-reader
permission alongside [C34](../C34-audit-and-erasure/SPEC.md). Unauthorized viewers are
refused without disclosing event counts or principal activity.

Sparkles distinguishes what is observable today, what
[C34](../C34-audit-and-erasure/SPEC.md) ([Roadmap item 466](../../ROADMAP-DETAILS.md#workstreams))
specifies, and what this template requires as explicit prerequisites. Current servers
emit structured JSON and OpenTelemetry `sparkles::audit` log records for administrative,
authentication and view events, alongside F06 commit history and W3C PROV-O agent
activity records in dataset graphs. C34 specifies a durable, queryable audit stream
recording queries, writes and MCP or agent tool calls with principal, query hash,
argument digest, touched graphs and outcome, with an optional hash chain.

Activating the full template carries three explicit prerequisites beyond baseline C34
delivery:

* Queryable audit coverage of queries, writes and tool calls from C34 (required to
  activate the template), with ACL-denial and token-lifecycle panels requiring those
  additional event classes to be emitted into the queryable audit stream; when
  ACL-denial or token records are absent, those panels display an unavailable-source
  state instead of fabricating zero counts.
* Hash-chain continuity verification when C34's optional hash chain is enabled; when
  hash chaining is disabled or unavailable on the server, the verification KPI stat
  card reports an explicit unavailable or disabled status instead of a healthy chain
  badge.
* Access enforcement defaulting to `server-admin`, with optional non-admin scoping only
  if a dedicated audit-reader permission is added.

Its layout pairs U15's global time-range picker with a live event and log stream panel
tailing query, write, tool-call and (when available) ACL-denial and token events, a
write and denial rate time-series panel with warning and critical anomaly thresholds, a
hash-chain verification status KPI stat card reporting chain continuity and latest
verified sequence (or unavailable status when chaining is disabled), and an
actor-to-resource access subgraph panel connecting principals, datasets, graphs and
outcomes.

Clicking a principal node, dataset edge or outcome pill in the access subgraph or log
tail cross-filters the live event stream, write and denial rate series and verification
cards by principal, dataset or outcome. Scrubbing the global time picker aligns
anomaly spikes, access graphs and audit stream entries to the same interval.

## 8. Phased delivery and acceptance

Delivery targets post-`v0.1.0` / `v0.2.0` under Wave G
([Item 1831](../../ROADMAP-DETAILS.md#graph-interaction-ui)). Each phase ships behind
complete schema, ACL and budget tests and updates `docs/API.md`, `docs/USAGE.md`,
`docs/FEATURES.md` and this spec's Outcome upon landing.

### Module ownership

Module paths below are relative to each named crate's `src` directory or `ui/src`:

| Layer | Crate and modules | Responsibility |
|---|---|---|
| Schema, storage and provisioning | `sparkles-runtime`: `dashboards/schema.rs`, `store.rs`, `provision.rs`, `coalesce.rs` | Version 1 closed schema, `dashboards.json` versioned storage, directory watcher, ACL-fingerprinted subscription hub |
| Backup and clone registry | `sparkles-backup`: `layout.rs` (`ROOT_FILES`, whole-server layout) | Closed backup allowlist registration for dataset and catalog `dashboards.json` files |
| HTTP and WebSocket routes | `sparkles-http`: `dashboards.rs`, `views.rs`, `live.rs`, `live/ws.rs` | Dashboard CRUD, `view-explain` dry-run check, visibility, `If-Match` ETags, `VALUES` injection, viewer alerts, multiplexed WS and typed SSE |
| OpenAPI and CLI | `sparkles-openapi`: `paths/dashboards.rs`, `paths/admin.rs`; `sparkles-cli`: `cli/commands/dashboard.rs`, `views.rs` | OpenAPI 3.1 parity, offline validation, dashboard import/export and remote view-explain support |
| Web UI and Desktop | `ui/src`: `routes/dashboards/`, `lib/components/dashboards/`, `ViewsPanel.svelte`, `lib/components/views/` | 24-column grid, panel editor, CodeMirror view authoring, live view explorer, promotion dialogs, charts, maps, semantic cards, provenance drawer |

### Phase 1. Schema, storage, provisioning, ACL execution and core panels

Phase 1 delivers the closed version 1 JSON and YAML schema with refusal of unknown
versions, private visibility and owner semantics, versioned `dashboards.json` storage
for dataset and server scopes with `If-Match` ETags, and registration of
`dashboards.json` in F05's closed `ROOT_FILES` allowlist and C06 clones. It adds the
dedicated `dashboards/provision.rs` directory loader with strict root containment and
atomic reload rollback, OpenAPI routes, `dashboard:write` permission support, POST
`/api/v1/datasets/{ds}/view-explain` dry-run eligibility checks, branch-scoped view
status GET queries, atomic `If-None-Match: *` create-only view PUT preconditions and
CLI commands.

On the query and UI layers, Phase 1 delivers typed `initial_bindings` and algebra
`VALUES` parameterization, the global time-range picker, F06 historical pin handling,
the 24-column drag-and-resize grid, multi-query panel execution up to 8 targets,
bounded client-side transforms, thresholds and display overrides, and the stat, gauge,
bar-gauge, time-series, bar, scatter, histogram, heatmap, table and text panels.

Phase 1 also upgrades `ViewsPanel.svelte` to the CodeMirror `SparqlEditor.svelte`
authoring workspace with live view-explain eligibility diagnostics, `graph` and
`declassify` controls, branch targeting, state-budget feedback, the structured
per-branch view overview header, paginated, sortable and filterable SELECT, table-mode
CONSTRUCT and graph-mode CONSTRUCT result browsing with clickable IRI links and CSV,
JSON and Turtle export, and the **Promote to incremental view** and **Pin to
dashboard** dialogs.

Phase 1 depends on [C09](../C09-dataset-access-control.md),
[C12](../C12-graph-access-control.md), [C12b](../C12b-triple-access-control.md),
[C16](../C16-stored-queries.md), [C19](../C19-layered-settings.md),
[F05](../F05-snapshot-repositories/README.md),
[F13](../F13-incremental-views-and-provenance.md) and
[U14](../U14-unified-connections/README.md).

Phase 1 passes when the following four acceptance gates succeed:

* `A1` checks version refusal and schema strictness. `POST /api/v1/dashboards/validate`
  and CLI validation accept valid version 1 JSON and YAML documents and reject version
  2, unknown fields, duplicate keys, YAML anchors or aliases, `private` visibility in
  provisioned files, update queries in targets and invalid relative time expressions.
* `A2` checks query-injection safety. Parameter fuzzing with quotes, braces, comments
  and SPARQL keywords never alters parsed algebra shape across both single-value
  `initial_bindings` and multi-value `VALUES` injection.
* `A3` checks viewer-scoped ACL and private-visibility isolation. An admin creates
  dashboards over restricted graphs and C12b-masked triples while separate users save
  private dashboards. Restricted viewers see only permitted data on readable panels,
  receive scoped access-denied cards on forbidden datasets without leaking counts or
  error details, receive HTTP 404 on another owner's private dashboard, receive HTTP
  409 on namespace collisions, and never see historical private revisions after a
  dashboard is published.
* `A4` checks provisioning, concurrency and F05 persistence. Symlinks escaping a
  provisioning root and invalid edits during watch reload are rejected while preserving
  the prior provisioned generation. HTTP mutations against provisioned IDs return HTTP
  403, stale `If-Match` edits return HTTP 412, and F05 backup/restore and C06 clones
  preserve dataset `dashboards.json` while continuing to reject unregistered files.

### Phase 2. Live streaming, subscription coalescing, observability and cross-filtering

Phase 2 extends F13 WebSocket commands with stored queries, views, typed parameters,
`VALUES` lists, branches and row limits, adds cross-dataset
`/api/v1/dashboards/live/ws` and typed JSON POST SSE fallback routes, and suspends live
subscriptions whenever F06 `at=` pins are active.

It introduces the `dashboards/coalesce.rs` subscription hub above F13's shared circuits
with independent pre-attachment subscriber authorization, `acl_fingerprint` and
`effective_max_rows` keying across C09, C12, C12b and explicit named-view grants plus
restricted disclosure stamps, independent per-subscriber cursor catch-up and envelope
framing, and continuous per-subscriber F13 access re-checks emitting `access-changed`.

Phase 2 also wires C29, X08 and X19 memory admission and degradation (coalescing
backoff, polling fallback, HTTP 429 or 507 before upgrade and per-subscription
WebSocket error frames after upgrade), synchronized crosshairs, click-drag time zoom,
event annotations, the viewer-authorized alert-state interface, collapsible and
repeating rows and panels, the live log tailing panel and cross-filtering across
sibling panels. For the incremental view workspace, Phase 2 adds live-diff highlighting
over F13 WebSocket and SSE streams, the interactive CONSTRUCT subgraph view reusing U06
renderers, live panel rebinding on **Promote to incremental view** to F13 live view
targets, and integrated `SERVICE view:read` and `SERVICE view:why` witness inspection
with strict underlying input-triple authorization.

Phase 2 depends on Phase 1, [F13](../F13-incremental-views-and-provenance.md),
[C21](../C21-outbound-notifications.md),
[C29](../C29-bounded-view-preparation/README.md),
[U06](../U06-large-graph-rendering.md),
[X08](../X08-disk-spill-and-server-memory.md) and
[X19](../X19-charged-buffers/README.md).

Phase 2 passes when the following five acceptance gates succeed:

* `A5` checks ACL-safe coalescing, pre-attachment authorization and delivery-state
  isolation. Twenty concurrent viewers with identical C09, C12, named-view, C12b grants
  and effective row limits at live head share one hub entry and underlying F13 circuit
  while receiving distinct per-subscriber WebSocket or SSE envelopes and emitting
  individual `view_access` audit records on declassified view attachment. Under mixed
  cursors and row limits with identical ACLs, a subscriber joining from an older
  resume cursor replays independently until reaching live head before joining shared
  fan-out, while subscribers with different `maxRows` limits allocate separate hub
  entries and observe their own row cap and truncation metadata. Viewers with different
  endpoint grants, C12 graph grants, C12b caller bindings or evidence visibility stamps
  allocate separate hub entries with distinct `CoalesceKey` values, and every
  subscriber observes the exact result set returned by an independently authorized
  query, including a restricted graph and triple-visibility case where the restricted
  caller omits denied rows that an unrestricted caller receives.
* `A6` checks live invalidation across all F13 access transitions. Changing policy
  epochs, revoking or expiring a subscriber's credential, renaming a branch, or
  altering managed-registry or evidence visibility state for a restricted viewer
  detaches that subscriber immediately and emits `access-changed` before any subsequent
  commit diff or remaining snapshot page.
* `A7` checks admission, degradation and transport semantics. Under a tight memory pool
  cap, excess live subscriptions widen coalescing or demote to interval polling with a
  degraded badge without crashing the server or stalling healthy sibling panels.
  Over-quota subscriptions on an upgraded WebSocket receive per-subscription JSON error
  frames without closing healthy sibling subscriptions, typed parameters survive `POST`
  SSE fallback, and setting `at=` suspends live updates cleanly.
* `A8` checks repeating rows, viewer-authorized alert badges, `notificationRoute`
  isolation and cross-filtering. Selecting 30 services enforces `maxRepeats` with a
  truncation notice, and brushing a histogram or dragging a time zoom updates sibling
  panels with zoom-out history. Ordinary viewers and `dashboard:write` callers read
  derived Normal, Pending, Firing and Silenced badges from the alerts endpoint without
  seeing server-admin C21 delivery configuration or logs, while the notification route
  is redacted from all non-admin GET, version-history and export responses. Attempts by
  non-admin writers (including dashboard-write and dataset write callers) to set,
  modify or remove the notification route, including supplying null or deleting a panel
  or dashboard carrying one, return HTTP 403, whereas ordinary non-admin edits omitting
  the field preserve existing server-side route bindings.
* `A14` checks incremental view authoring, result exploration, witness isolation and
  the one-click promotion loop across Phases 1 and 2. A dataset admin authors SELECT,
  table-mode CONSTRUCT and graph-mode CONSTRUCT views in the CodeMirror workspace.
  Graph mode accepts a custom target graph and `declassify: true`. In table mode,
  `ViewDef::check` rejects either option and accepts both the omitted flag and
  explicit `declassify: false`.

  POST `/api/v1/datasets/{ds}/view-explain` rejects ASK queries for named views,
  separates per-operator recompute modes from whole-query evaluation reasons,
  surfaces not-incremental refusals, requires
  branch-specific Query read authorization before disclosing diagnostics or budget
  metadata and omits dataset-wide pool headroom and hidden graph sizes for restricted
  callers. For authenticated callers, both view-explain and the view GET routes return
  HTTP 403 for denied `main` access on a visible dataset and HTTP 404 for hidden
  datasets or hidden non-`main` branches.

  The explorer reads per-branch status through branch-scoped view GET routes, renders
  pending lag when building lacks a commit, browses table-mode CONSTRUCT views via
  `SERVICE view:read` alongside graph-mode CONSTRUCT views over their output graph,
  streams live-diff updates and exports CSV, JSON and Turtle. Promoting from `/query`
  or a panel editor uses atomic `If-None-Match: *` on view PUT, where concurrent
  creation allows one HTTP 201, rejects collisions with HTTP 412 Precondition Failed
  and leaves the existing definition and its `view:{name}` grants untouched, while
  pinning to a writable dashboard applies inferred visualization defaults.

  Mutations check `admin` on `main` first and then on every selected branch, including
  both existing and incoming selectors on updates. For promotion targeting a single
  non-`main` branch, PUT returns HTTP 403 when the caller administers only that branch
  or only `main`. It succeeds with both grants. Hidden datasets return HTTP 404.
  Read-only servers refuse view mutations with HTTP 409.

  Unrestricted dataset administration governs `/api/v1/datasets/{ds}/view-graphs`,
  `/api/v1/datasets/{ds}/view-graphs/declassify` and drop-graph deletion (dropGraph set
  to true), view rebuild succeeds under locked configuration, graph declassification
  succeeds under the replica fence, and a restricted viewer holding a declassified view
  grant or readable output graph without underlying input-triple read access receives
  HTTP 403 when inspecting witnesses.

### Phase 3. Geospatial maps, state timelines and OTel/C37 observability templates

Phase 3 delivers the multi-layer GeoSPARQL map panel (point, cluster, choropleth and
antimeridian-splitting great-circle arcs, viewport `geof:sfWithin` filtering and a
bundled offline basemap fallback), the state-timeline and status-history panels, Tier-2
raw log drill-down links gated by `dashboards.allowedLinkOrigins`, and provisioned
template bundles for OTel and C37 security operations and geospatial asset monitoring.

Phase 3 depends on Phase 2, [G01](../G01-geosparql/README.md),
[U11](../U11-linked-views.md) Phase 1 and
[C37](../C37-otel-threat-correlation-graph/README.md) Phases 1 through 3 (for the OTel
and threat-correlation templates, leaving C37 Phase 4's own Threat Dashboard route and
acceptance gates unchanged).

Phase 3 passes when the following two acceptance gates succeed:

* `A9` checks multi-layer GeoSPARQL rendering. A single map panel overlays WKT
  polygons, clustered points and antimeridian-crossing arcs from separate targets,
  converts non-WGS84 CRSs through `POST /api/v1/tools/geo/convert`, renders offline
  without external tile access and injects a valid `geo:wktLiteral` viewport filter on
  pan.
* `A10` checks operational telemetry panels and safe links. State-timeline,
  status-history and log panels stay synchronized under crosshair hover and drag zoom,
  while Tier-2 log drill-down links reject origins outside
  `dashboards.allowedLinkOrigins` and reject non-HTTP(S) schemes.

### Phase 4. GraphRAG, HNSW clusters, subgraphs, provenance drawer and polish

Phase 4 delivers the interactive subgraph panel (sigma.js and Cytoscape with U10
lenses), the GraphRAG Leiden community hierarchy panel, the HNSW 2D cluster scatter
panel with box and lasso `VALUES` cross-filtering, the slide-over Provenance inspector
drawer (F18 justifications, F13 `SERVICE view:read` and `SERVICE view:why` witnesses
and C25 `ev:Passage` citations), the SHACL, OWL and C31 governance summary panel,
canonical deep links, television and kiosk display modes, JSON and YAML import and
export, and Desktop and U14 multi-backend verification. The provisioned Audit Trail and
Access Compliance Explorer template (section 7.7) activates once
[C34](../C34-audit-and-erasure/SPEC.md) ([item 466](../../ROADMAP-DETAILS.md#workstreams))
delivers the queryable audit stream and the template prerequisites in section 7.7 are
met.

Phase 4 depends on Phase 2, [U01](../U01-time-slider.md),
[U06](../U06-large-graph-rendering.md),
[U07](../U07-data-quality-and-schema-diagram.md), [U10](../U10-canvas-lenses.md),
[U11](../U11-linked-views.md) Phase 3, [U13](../U13-desktop-application/README.md),
[U14](../U14-unified-connections/README.md),
[C22](../C22-graph-rag-community-summaries.md),
[C25](../C25-evidence-and-assessments.md),
[C31](../C31-checks-and-protected-merges/README.md),
[C34](../C34-audit-and-erasure/SPEC.md) (for the Audit Trail and Access Compliance
Explorer template), [F04](../F04-vector-search.md),
[F14](../F14-graph-algorithms.md),
[F18](../F18-explanations-and-entailment-diffs.md) and
[F24](../F24-owl-classification/README.md).

Phase 4 passes when the following four acceptance gates succeed:

* `A11` checks semantic cross-filtering and U11 vector ACL parity. Lassoing an HNSW
  cluster or clicking a Leiden community updates sibling entity tables and score
  histograms via `VALUES` within bounded latency. A restricted caller receives a
  filtered PCA projection computed strictly from readable vectors (and HTTP 404 when
  no readable vectors exist), while neighbor-graph and force layout requests return
  HTTP 403 per [U11](../U11-linked-views.md).
* `A12` checks provenance inspection and witness authorization. Clicking an inferred
  edge, table view row, CONSTRUCT view triple or AI claim opens the Provenance drawer
  with exact F18 derivation steps, `SERVICE view:read` table witnesses,
  `SERVICE view:why` ground-triple witnesses or span-verified C25 source quotes. A
  restricted viewer who holds a declassified `view:{name}` grant without underlying
  input-triple read access can read the view panel but receives a scoped HTTP 403
  refusal when requesting witnesses, without disclosing hidden triples or counts.
* `A13` checks kiosk mode, deep links and accessibility. Opening a deep link restores
  dataset, branch, time window and parameters identically across web and Desktop. Kiosk
  mode hides all mutation controls while enforcing caller authentication, and every
  panel passes keyboard navigation, ARIA live-region and table-alternative Playwright
  checks.
* `A15` checks conditional activation, authorization and degraded states of the Audit
  Trail and Access Compliance Explorer template (section 7.7). Non-`server-admin`
  callers without an explicitly granted audit-reader permission are refused access to
  the template and its backing audit queries without disclosing event counts or
  principal activity. When C34's optional hash chain is disabled or unavailable, the
  chain-verification KPI stat card renders an explicit unavailable or disabled state
  instead of a healthy chain badge, and when ACL-denial or token-lifecycle records are
  not present in the queryable audit stream, those panels render an unavailable-source
  state instead of zero counts.

## 9. Provenance

This specification was authored clean-room from Sparkles' existing architecture and
public technical standards, with no external code copied.

Standards referenced are W3C SPARQL 1.1 and 1.2 Query Language and Protocol, OGC
GeoSPARQL 1.1, W3C SHACL and ShEx, W3C PROV-O, RFC 3339 timestamps, RFC 6265 cookie
isolation and WAI-ARIA Authoring Practices.

UI rendering foundations already present in Sparkles include MapLibre GL JS, sigma.js,
Cytoscape, Graphology and Svelte 5 components in `ui/src/lib/components/`. Design
concepts draw from public documentation only: Grafana's public documentation of its
dashboard JSON model, file-based directory provisioning, time-range picker, repeating
rows, thresholds, annotations and overrides, and Metabase and Apache Superset's public
documentation of interactive cross-filtering and BI cards.

Internal Sparkles specifications referenced are [CI](../CI-commit-identity.md),
[C09](../C09-dataset-access-control.md), [C12](../C12-graph-access-control.md),
[C12b](../C12b-triple-access-control.md), [C16](../C16-stored-queries.md),
[C17](../C17-agent-memory.md), [C19](../C19-layered-settings.md),
[C21](../C21-outbound-notifications.md),
[C22](../C22-graph-rag-community-summaries.md),
[C25](../C25-evidence-and-assessments.md),
[C29](../C29-bounded-view-preparation/README.md),
[C31](../C31-checks-and-protected-merges/README.md),
[C34](../C34-audit-and-erasure/README.md),
[C37](../C37-otel-threat-correlation-graph/README.md),
[F04](../F04-vector-search.md), [F05](../F05-snapshot-repositories/README.md),
[F06](../F06-snapshots-and-point-in-time.md), [F07](../F07-path-search.md),
[F10](../F10-replication.md), [F13](../F13-incremental-views-and-provenance.md),
[F14](../F14-graph-algorithms.md),
[F18](../F18-explanations-and-entailment-diffs.md),
[F24](../F24-owl-classification/README.md), [G01](../G01-geosparql/README.md),
[U01](../U01-time-slider.md), [U05](../U05-notebooks.md),
[U06](../U06-large-graph-rendering.md),
[U07](../U07-data-quality-and-schema-diagram.md),
[U10](../U10-canvas-lenses.md), [U11](../U11-linked-views.md),
[U13](../U13-desktop-application/README.md) and
[U14](../U14-unified-connections/README.md).

## 10. Outcome

Phase 1 is implemented except for the CLI commands. The server stores versioned dataset and
server dashboards with private ownership and conditional edits, runs panel queries with the
access of the viewer, and checks view eligibility before a create-only promotion. The web
workbench has the dashboard grid, global time controls, the Phase 1 panels, view authoring,
the view explorer and the pin dialogs. Dataset dashboards are part of backups and clones.

These points differ from the design or settle what it left open.

- **Provisioning configuration:** `dashboards.provisioning.dirs` is the only setting of the
  `dashboards` section. A relative path resolves against the file that declares it.
  `SPARKLES_DASHBOARD_DIRS` overrides the list, the repeatable `--dashboard-dir` flag of
  `serve` overrides both, and `pinned: ["dashboards"]` refuses a conflicting value. Startup
  requires each directory to exist, whichever source names it. The `watch`,
  `allowedLinkOrigins` and `limits` settings of the example are refused as unknown fields.
- **Reloading definitions:** the server reads the provisioned files again on each access, so
  an edit needs no watcher. An invalid file keeps the previous definitions. Changing the list
  of directories requires a restart.
- **Pinned graph views:** the editor keeps the original query of a pinned panel, because the
  output graph of a new view is filled only by a later commit.
- **Catalog size:** shared and private dashboards together stay within 64 MiB, which is the
  largest settings file that a clone copies.

The `sparkles dashboard` commands, the remaining provisioning settings and Phases 2 to 4 are
tracked under [Item 1831](../../ROADMAP-DETAILS.md#graph-interaction-ui).
