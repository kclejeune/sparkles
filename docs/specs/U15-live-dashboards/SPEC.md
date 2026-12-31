# U15: User-defined live dashboards

> **Status:** specified (post-`v0.1.0` / `v0.2.0`, Wave G)
>
> **Phases:** None shipped. Four phases deliver the versioned schema, directory
> provisioning, ACL-scoped execution, live subscription coalescing, observability
> panels, GeoSPARQL maps, GraphRAG and HNSW cluster views, provenance inspection and
> kiosk/export polish under
> [Item 1831](../../ROADMAP-DETAILS.md#graph-interaction-ui).
>
> This is the design as written before implementation. The [Outcome](#10-outcome)
> section records delivery status and any departures once implementation starts.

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
and Workbench. Operators and analysts cannot compose them into one live screen, scrub a
shared time window across metrics and graph panels, overlay deployment or incident
annotations, or provision version-controlled operational boards alongside ad-hoc user
dashboards. Exporting RDF into external BI or time-series databases breaks single-store
provenance, drops graph and triple access controls ([C12](../C12-graph-access-control.md),
[C12b](../C12b-triple-access-control.md)) and duplicates storage.

This specification adds **user-defined live dashboards** to the Sparkles workbench and
server runtime. Dashboards unify three capabilities in one declarative model:
interactive BI charts and cross-filtering in the style of Metabase and Apache Superset,
operational observability panels, time-range controls, thresholds, annotations,
repeating rows and directory provisioning in the style of Grafana, and graph-native
panels for subgraphs, GraphRAG communities, HNSW clusters, GeoSPARQL layers and proof
inspection.

### Relationship to existing UI specifications

Notebooks ([U05](../U05-notebooks.md)) store linear, commit-pinned narrative analyses
in reserved RDF named graphs. Dashboards are responsive grid layouts focused on live
push updates, synchronized time-range navigation, repeating operational rows,
cross-filtering and kiosk displays. A dashboard panel can open its resolved query in
the Query editor or export a snapshot into a U05 notebook.

Linked views ([U11](../U11-linked-views.md)) couple Explore's canvas to map arcs,
server facets and an embedding map. U15 reuses those MapLibre, facet and HNSW
projection backends as composable dashboard panels with multi-query overlays,
thresholds and persistent layouts.

The Threat Dashboard planned in [C37](../C37-otel-threat-correlation-graph/SPEC.md)
Phase 4 ships as a provisioned U15 dashboard bundle instead of a bespoke single-purpose
UI route, sharing U15's live streaming, multi-layer maps, alert badges and Tier-2 raw
log drill-down hooks.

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
5. Provide Grafana-class observability controls, including a global time-range picker,
   synchronized crosshairs, click-drag time zoom, thresholds, vertical event
   annotations, alert-state badges, gauges, state timelines, live log tailing,
   multi-query panels, repeating rows and display overrides.
6. Provide graph-native panels for GeoSPARQL multi-layer maps, interactive subgraphs,
   GraphRAG Leiden community hierarchies, HNSW 2D vector-cluster projections,
   provenance drawers and SHACL or ontology governance summaries.
7. Run identically across Desktop ([U13](../U13-desktop-application/README.md)),
   single-binary embedded servers and multi-backend or Kubernetes deployments
   ([U14](../U14-unified-connections/README.md)), including shareable deep links and
   read-only kiosk displays.

### Non-goals

* Arbitrary client-side scripting, custom HTML widgets or user-supplied JavaScript
  plugins inside panels. All visualizations, overrides and transforms are declarative.
* A separate alert evaluation engine. Alert state indicators read existing F13 standing
  views and C21 notification or watch rules ([C21](../C21-outbound-notifications.md)).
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
provisioned template or add the current query directly from the Query page with **Add
to dashboard**.

Dashboards use a 24-column responsive CSS grid on desktop viewports, collapsing to 12
columns on medium screens and a single vertical stack on 390 px mobile viewports. In
edit mode, panels drag and resize on grid snaps, keyboard controls move and resize
focused panels without a pointer, and collapsible **row** headers group related panels.
Clicking **Edit** on a panel opens a split panel editor drawer containing the live
rendered preview above tabbed controls for Queries, Visualization, Thresholds,
Overrides, Transforms, Links and Limits. Changes stay in local browser draft state
until **Save** writes a new version with an optional commit-style change message.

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
`_folder.yaml` metadata file naming the folder title and display order. The server
parses provisioning files through the existing closed-schema `Documents::read` loader,
rejecting unknown fields, duplicate keys, symlinks outside the configured root, and any
schema version other than 1. When watching is enabled, `config_watch.rs` reloads
changed files atomically into a new config generation; an invalid edit keeps the
previous valid dashboard generation active and emits a structured error diagnostic
naming the file and field path.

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
indicator and panels. Neither mode bypasses authentication or dataset ACLs;
unauthenticated viewers see a sign-in prompt unless the operator explicitly configured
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
| `alerts` | object | Optional link to an F13 standing view or C21 notification rule for header status badges. |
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
      notificationRule: secops-pager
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
   pinned.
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
`cursor`, sibling panels draw a vertical hairline at that timestamp; when set to
`tooltip`, sibling panels also display their nearest point values in a synchronized
readout.

### Live streaming, subscription coalescing and resource admission

Panels with live refresh enabled share one multiplexed WebSocket connection per dataset
(`/api/v1/datasets/{ds}/live/ws`), or one server-level multiplexed WebSocket
(`/api/v1/dashboards/live/ws`) for cross-dataset dashboards, falling back to SSE
(`/api/v1/datasets/{ds}/live`) when WebSockets are blocked by a proxy. The existing
F13 WebSocket command frame extends with optional stored-query, parameter, values,
branch and row-limit fields:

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

Targets whose queries fall outside F13's incremental-view fragment (such as algorithm
runs, path searches, federated `SERVICE` calls or full HNSW projections) run on the
dashboard's polling schedule or manual refresh, displaying a polled badge beside live
panels. When `pauseWhenHidden` is enabled, the browser pauses polling timers and
unsubscribes hidden tabs or collapsed rows, resuming from the last commit identifier
when visibility returns.

#### Server-side subscription coalescing

When many analysts or wallboard displays watch the same dashboard, running one F13
circuit per browser tab wastes CPU and memory. Sparkles introduces a dataset-scoped
live subscription hub in `sparkles-runtime` (`dashboards/coalesce.rs`) that fans out
one F13 `LiveQuery` or maintained view feed to multiple subscribers sharing an
identical execution key:

```text
CoalesceKey = (
  dataset_id,
  branch,
  canonical_query_or_view_hash,
  canonical_bindings_and_values_hash,
  reasoning_mode,
  acl_fingerprint,
  coalesce_bucket_ms
)
```

The `acl_fingerprint` is a SHA-256 digest of the caller's effective authorization state
on that dataset:

1. Effective dataset access level ([C09](../C09-dataset-access-control.md)).
2. Canonical sorted representation of the caller's resolved C12 `GraphAccess` grant set
   (exact graph IRIs, default-graph access, union visibility and deny rules).
3. Canonical identifier and policy generation of any active C12b triple-protection
   masking rules, including caller-bound attributes (`$caller` or OIDC group claims
   referenced by C12b patterns). If a C12b rule binds caller-specific attributes, those
   resolved attribute values are hashed into `acl_fingerprint` so two principals with
   different attribute bindings never share a hub entry.
4. Server security policy epoch.

Two viewers coalesce onto one underlying circuit if and only if every field of
`CoalesceKey` matches byte for byte. Any change to dataset roles, C12 grants, C12b
protections or principal session revocation increments the policy epoch, causing the
hub to detach affected subscribers immediately and emit an F13 error frame
(`access-policy-changed`) so clients re-authenticate and resubscribe under the new
policy.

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
  finally rejecting new subscriptions with HTTP 429 or 507 and `Retry-After` scoped to
  that panel while healthy sibling panels continue rendering.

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
literals, latitude/longitude columns and `/$/geo/convert` for non-WGS84 CRSs). A single
map panel supports multiple ordered overlay layers bound to different targets:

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
| `embedding` | [F04](../F04-vector-search.md) HNSW index projections via [U11](../U11-linked-views.md) Phase 3 routes | Renders 2D PCA or neighbor-layout scatter plots (density-shaded above 50,000 points), colored by class, Leiden community or property bucket, with click-to-inspect neighbors and box/lasso selection feeding `VALUES` cross-filters. |
| `governance` | [U07](../U07-data-quality-and-schema-diagram.md), [F24](../F24-owl-classification/README.md) and [C31](../C31-checks-and-protected-merges/README.md) | Summarizes SHACL/ShEx conformance trends, violation counts by shape and severity, OWL classification status, unsatisfiable class counts and protected-branch merge-gate verdicts. |

### Provenance and proof inspector drawer

Any table row, map feature, KPI anomaly, graph edge, GraphRAG finding or AI claim can
trigger the Provenance inspector slide-over drawer. Without leaving the dashboard, the
drawer queries:

* Derivation trees and minimal justifications for inferred triples via
  `POST /api/v1/datasets/{ds}/reasoning/explain` and `/reasoning/justify`
  ([F18](../F18-explanations-and-entailment-diffs.md)).
* Incremental view witnesses (`view:why`) explaining why a live view row appeared
  ([F13](../F13-incremental-views-and-provenance.md)).
* Source revisions, quoted `ev:Passage` spans, `prov:wasAttributedTo` authors,
  supporting or contradicting `ev:EvidenceLink` records and `ev:ReviewDecision` history
  ([C25](../C25-evidence-and-assessments.md)).

### Thresholds, annotations, alerts, overrides and cross-filtering

* Every numeric panel supports ordered thresholds with ok, warning and critical states.
  Time-series and bar panels draw dashed threshold lines or shaded bands; stat, gauge,
  bar-gauge and table panels apply semantic badges, icons and color states so state
  never depends on color alone.
* Global and per-panel event annotation queries overlay vertical lines for instant
  events or shaded intervals across all time-indexed panels. Hovering an annotation
  opens a popover with label, tags and a link to inspect the annotated entity or
  commit.
* Binding a panel's `alerts` block to an F13 standing view or a C21 notification rule
  displays a live header pill (Normal, Pending, Firing or Silenced), firing timestamp
  and link to rule details or notification history.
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
   internals. Consistent with [U11](../U11-linked-views.md) §5, an `embedding` panel
   refuses to render HNSW projections when the caller lacks read access to every graph
   covered by that vector index.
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
| Dataset-saved dashboards | `<db>/dashboards.json` (version 1 envelope) | Mutable via API/UI (`write` or `admin` on dataset; private drafts by owner) | Included automatically in F05 backups and C06 clones |
| Server-saved dashboards | `<catalog>/dashboards.json` (version 1 envelope) | Mutable via API/UI (server `admin` or `dashboard:write` grant) | Included in whole-server F05 backups |

Storing UI-authored dashboards in versioned JSON files instead of reserved RDF named
graphs keeps layout edits out of RDF data commits, avoids triggering SHACL write guards
or marking OWL inferences stale, allows cross-dataset server dashboards and gives
exact round-trip parity with GitOps provisioning files.

#### Versioning, concurrency and auditability

Every mutation to a saved dashboard appends a version record (retaining the last 100
versions per dashboard, matching C16 §3.4):

```json
{
  "version": 4,
  "parent": 3,
  "created": "2026-12-31T15:10:00Z",
  "author": "alice",
  "message": "Add deployment annotations and error rate thresholds",
  "digest": "sha256:9f84..."
}
```

* Optimistic concurrency attaches an `ETag` derived from the dashboard's version digest
  to GET responses. PUT and DELETE honor `If-Match` and `If-None-Match` headers and
  return HTTP 412 Precondition Failed when another writer modified the dashboard
  concurrently, prompting the UI to offer reload, JSON diff or save as a new dashboard.
* Mirroring C16's private stored-query visibility, a saved dashboard may set
  `visibility` to `private` so only its owner and admins can list or open it, returning
  HTTP 404 without existence leaks to other principals.
* If a provisioned file and a saved dashboard share an identifier, the server rejects
  the collision at load time with an explicit diagnostic and keeps the provisioned
  definition authoritative.
* Every create, update, delete, rollback and provisioning-reload event logs principal
  identity, dashboard ID, version number and digest, emitting structured records to
  [C34](../C34-audit-and-erasure/README.md) audit streams when enabled.

### HTTP API and CLI surfaces

All endpoints register in `sparkles-openapi` and `docs/API.md` and return
`Cache-Control: no-store` on authenticated responses:

| Method | Path | Access | Behaviour |
|---|---|---|---|
| `GET` | `/api/v1/dashboards` | Authenticated reader | Lists server-wide, provisioned and readable dataset dashboards with source class (`provisioned` or `saved`), folder, tags and version metadata. |
| `GET` | `/api/v1/dashboards/{id}` | Reader | Returns the version 1 dashboard as JSON (`application/json`) or YAML (`application/yaml`) with `ETag`. |
| `PUT` | `/api/v1/dashboards/{id}` | `admin` or `dashboard:write` | Validates and saves a server-scoped dashboard with `If-Match` / `If-None-Match`. Returns `403` on provisioned IDs. |
| `DELETE` | `/api/v1/dashboards/{id}` | `admin` or `dashboard:write` | Deletes a server-scoped saved dashboard with `If-Match`. |
| `GET` | `/api/v1/dashboards/{id}/versions` | Reader | Lists retained revision metadata (authors redacted per C16 rules). |
| `POST` | `/api/v1/dashboards/validate` | Authenticated reader | Validates a version 1 JSON or YAML dashboard document without persisting it. |
| `GET/PUT/DELETE` | `/api/v1/datasets/{ds}/dashboards[/{id}]` | Dataset `read` / `write` | Dataset-scoped dashboard CRUD and `/versions` history. |
| `GET` | `/api/v1/dashboards/live/ws` | Authenticated reader | Cross-dataset multiplexed live WebSocket with ACL-safe subscription coalescing. |

The CLI adds a `sparkles dashboard` subcommand family covering listing, fetching,
offline schema validation, importing, exporting and deleting dashboards. Offline
validation runs without starting a server so GitOps pipelines catch invalid files
before merge.

## 7. Example dashboard use-cases

The six reference dashboards below exercise the full combination of BI, Grafana-class
observability and semantic graph panels. Each can be authored interactively in the UI
or provisioned as a version 1 YAML bundle.

### 7.1 Global threat intelligence and OpenTelemetry security operations

* **Data sources:** [C37](../C37-otel-threat-correlation-graph/README.md) OTLP traces,
  metrics, eBPF/audit events and service topology joined with STIX/IOC threat feeds,
  CrowdSec decisions and KEV advisories via F13 standing views and stored queries.
* **Panels:** A multi-layer world map showing attack origin points and great-circle
  arcs to targeted services colored by threat family; an alert-rate time-series with
  warning and critical threshold bands, deployment and incident vertical annotations
  and a C21 alert-state badge; a state timeline of collector and service health; a live
  log stream of high-severity eBPF and audit events with Tier-2 VictoriaLogs or
  Quickwit drill-down links; a subgraph panel displaying
  [F14](../F14-graph-algorithms.md) blast-radius reachability from a compromised
  workload; and a repeating row per targeted service with error-rate gauges.
* **Interaction:** Clicking an attack arc or service node sets the `?service` and
  `?ioc` parameters, filtering the log stream and blast-radius subgraph, while clicking
  any IOC row opens the Provenance drawer showing
  [C25](../C25-evidence-and-assessments.md) feed sources and F13 `view:why` detection
  witnesses.

### 7.2 Geospatial telemetry and asset operations

* **Data sources:** Live IoT sensor readings, fleet positions and network asset
  topologies indexed with [G01](../G01-geosparql/README.md) WKT geometries, F13 live
  views and [F07](../F07-path-search.md) shortest-path dependency queries.
* **Panels:** A regional or global GeoSPARQL map layering clustered asset markers,
  choropleth outage-density polygons and upstream dependency arcs; outage count and SLA
  stat cards with delta sparklines; a state timeline of asset availability; repeating
  rows per operational region with latency bar-gauge strips; and a dependency impact
  subgraph showing shortest failure propagation paths.
* **Interaction:** Panning with viewport filtering enabled binds a `geof:sfWithin`
  bounding polygon across all KPI cards and asset tables; clicking a degraded region
  cross-filters regional metrics and triggers shortest-path impact highlighting.

### 7.3 GraphRAG topic and HNSW cluster observatory

* **Data sources:** Document corpus entities,
  [C22](../C22-graph-rag-community-summaries.md) Leiden community summaries
  (`urn:x-sparkles:graphrag:reports`), [F04](../F04-vector-search.md) HNSW embeddings
  via [U11](../U11-linked-views.md) projections and
  [C25](../C25-evidence-and-assessments.md) source passages.
* **Panels:** A Leiden communities hierarchy treemap showing multi-level clusters with
  summary previews; a 2D HNSW embedding scatter plot colored by community or entity
  class; a histogram of retrieval similarity scores; a table of constituent entities
  and ranked findings; and a stat row tracking community report freshness and token
  budget usage.
* **Interaction:** Clicking a Leiden community or lassoing an HNSW vector cluster
  injects the selected entity IRIs via `VALUES` into sibling tables and histograms;
  clicking any finding opens the Provenance drawer to inspect span-verified
  `ev:Passage` quotes and `ev:SourceRevision` digests.

### 7.4 Knowledge graph and ontology governance health

* **Data sources:** Commit statistics ([CI](../CI-commit-identity.md)),
  [F24](../F24-owl-classification/README.md) OWL 2 classification runs,
  [U07](../U07-data-quality-and-schema-diagram.md) SHACL and ShEx validation timelines
  and [C31](../C31-checks-and-protected-merges/README.md) protected-branch gate runs.
* **Panels:** Quad and commit growth time-series with ontology-release vertical
  annotations; OWL classification latency gauges and memory headroom stat cards with
  threshold alerts; a stacked bar and time-series chart of SHACL and ShEx violations by
  shape and severity; a status-history strip of protected-branch release gates; and a
  governance table of active failing shapes and unsatisfiable classes.
* **Interaction:** Drag-zooming across a spike in SHACL violations pins the time window
  to the introducing commit range (via `/validation/introduced`), and clicking any
  failing shape opens the Workbench editor or the Provenance drawer showing
  [F18](../F18-explanations-and-entailment-diffs.md) entailment justifications.

### 7.5 Software supply chain and SBOM security dashboard

* **Data sources:** CycloneDX and SPDX SBOM graphs
  ([C37](../C37-otel-threat-correlation-graph/README.md),
  [A02](../A02-nimbus-binary-cache-backend/README.md)), OSV, NVD and KEV vulnerability
  feeds, build provenance attestations and SHACL compliance shapes.
* **Panels:** Live affected-artifact and critical-CVE stat cards with threshold states;
  CVSS severity breakdown bar gauges and stacked bar panels; a subgraph panel
  visualizing transitive dependency exposure from vulnerable packages to deployed
  services; a table of missing-attestation SHACL failures; and repeating rows per
  product or Nix closure.
* **Interaction:** Selecting a CVE or severity band cross-filters the transitive
  exposure subgraph and affected-artifact list; clicking a missing-attestation row
  opens the Provenance drawer listing build derivations and SHACL violation paths.

### 7.6 AI agent memory and provenance monitor

* **Data sources:** Agent-authored [C17](../C17-agent-memory.md) and
  [C25](../C25-evidence-and-assessments.md) `ev:Claim`, `prov:Activity`,
  `ev:Assessment` and `ev:ReviewDecision` triples plus F13 live feeds.
* **Panels:** A live log stream of incoming agent PROV-O claims and tool writes
  filtered by agent principal and polarity; a confidence-score histogram and
  contradiction-rate time-series with threshold warnings; recall latency and citation
  coverage stat cards; and a conflict and revision review inbox table.
* **Interaction:** Filtering by agent principal or claim polarity updates all charts
  and the live claim stream; clicking a conflicted claim opens the Provenance drawer
  displaying supporting versus contradicting `ev:EvidenceLink` records and review
  decisions.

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
| HTTP and WebSocket routes | `sparkles-http`: `dashboards.rs`, `live/ws.rs` | CRUD, validation, `If-Match` ETags, parameterized `VALUES` injection, multiplexed dashboard WS |
| OpenAPI and CLI | `sparkles-openapi`: `paths/dashboards.rs`; `sparkles-cli`: `cli/commands/dashboard.rs` | OpenAPI 3.1 parity, offline validation, import/export and dashboard management commands |
| Web UI and Desktop | `ui/src`: `routes/dashboards/`, `lib/components/dashboards/` | 24-column grid, panel editor, time picker, charts, maps, graph/community/embedding cards, provenance drawer, kiosk mode |

### Phase 1. Schema, storage, provisioning, ACL execution and core panels

* **Scope:** Closed version 1 JSON and YAML schema with refusal of unknown versions;
  versioned `dashboards.json` storage (dataset and server scopes) with `If-Match`
  ETags; directory provisioning loader with hot-reload rollback; OpenAPI routes and CLI
  commands; typed `initial_bindings` and algebra `VALUES` parameterization; global
  time-range picker; 24-column drag-and-resize grid; multi-query panel execution (up to
  8 targets); bounded client-side transforms; thresholds and display/unit overrides;
  and stat, gauge, bar-gauge, time-series, bar, scatter, histogram, heatmap, table and
  text panels.
* **Dependencies:** [C09](../C09-dataset-access-control.md),
  [C12](../C12-graph-access-control.md), [C12b](../C12b-triple-access-control.md),
  [C16](../C16-stored-queries.md), [C19](../C19-layered-settings.md) and
  [U14](../U14-unified-connections/README.md).
* **Acceptance gates:**
  * `A1` Version refusal and schema strictness: `POST /api/v1/dashboards/validate` and
    CLI validation accept valid version 1 JSON and YAML and reject version 2, unknown
    fields, update queries in targets and invalid relative time expressions.
  * `A2` Zero query injection: parameter fuzzing with quotes, braces, comments and
    SPARQL keywords never alters parsed algebra shape across both single-value
    `initial_bindings` and multi-value `VALUES` injection.
  * `A3` Viewer-scoped ACL isolation: an admin creates a dashboard over restricted
    graphs and C12b-masked triples; a restricted viewer sees only permitted data on
    readable panels and receives scoped access-denied cards on forbidden datasets
    without leaking counts or error details.
  * `A4` Provisioning and concurrency: invalid file edits during watch reload preserve
    the prior provisioned generation; HTTP mutations against provisioned IDs return
    HTTP 403; stale `If-Match` edits on saved dashboards return HTTP 412.

### Phase 2. Live streaming, subscription coalescing, observability and cross-filtering

* **Scope:** Extended F13 WebSocket commands (stored queries, typed parameters, VALUES
  lists, branches and row limits) and cross-dataset `/api/v1/dashboards/live/ws`;
  server-side subscription coalescing keyed by canonical query, bindings and
  `acl_fingerprint`; immediate policy-epoch detachment on grant changes; C29, X08 and
  X19 memory admission and degradation (coalescing backoff, polling fallback and
  per-panel HTTP 429 or 507); synchronized crosshairs and click-drag time zoom; global
  and per-panel vertical event annotations; F13 and C21 alert-state header badges;
  collapsible and repeating rows and panels; live log tailing panel; and interactive
  cross-filtering across sibling panels.
* **Dependencies:** Phase 1, [F13](../F13-incremental-views-and-provenance.md),
  [C21](../C21-outbound-notifications.md),
  [C29](../C29-bounded-view-preparation/README.md),
  [X08](../X08-disk-spill-and-server-memory.md) and
  [X19](../X19-charged-buffers/README.md).
* **Acceptance gates:**
  * `A5` ACL-safe coalescing: 20 concurrent viewers with identical C09, C12 and C12b
    grants open the same live dashboard and share one F13 circuit; 2 viewers with
    different C12 graph grants or C12b caller attributes never share a circuit and
    observe strictly distinct rows.
  * `A6` Policy-epoch revocation: revoking a viewer's graph grant while a live
    dashboard is open detaches that viewer's coalesced subscription immediately and
    emits an `access-policy-changed` error frame before any subsequent commit diff.
  * `A7` Admission and degradation: under a tight memory pool cap, excess live
    subscriptions widen coalescing or demote cleanly to interval polling with a visible
    degraded badge without crashing the server or stalling healthy sibling panels.
  * `A8` Repeating rows and cross-filtering: selecting 30 services enforces `maxRepeats`
    cleanly with a truncation notice; brushing a histogram or dragging a time zoom
    updates sibling panels and preserves zoom-out history.

### Phase 3. Geospatial maps, state timelines and OTel/C37 observability templates

* **Scope:** Multi-layer GeoSPARQL map panel (point, cluster, choropleth, great-circle
  arcs with antimeridian splitting, viewport `geof:sfWithin` filter and bundled offline
  basemap fallback); state-timeline and status-history panels; Tier-2 raw log
  drill-down links gated by `dashboards.allowedLinkOrigins`; and provisioned template
  bundles for OTel and C37 security operations and geospatial asset monitoring.
* **Dependencies:** Phase 2, [G01](../G01-geosparql/README.md),
  [U11](../U11-linked-views.md) Phase 1 and
  [C37](../C37-otel-threat-correlation-graph/README.md) (for OTel and threat templates).
* **Acceptance gates:**
  * `A9` Multi-layer GeoSPARQL rendering: a single map panel overlays WKT polygons,
    clustered points and antimeridian-crossing arcs from separate targets, converts
    non-WGS84 CRSs via `/$/geo/convert`, renders offline without external tile access
    and injects a valid `geo:wktLiteral` viewport filter on pan.
  * `A10` Operational telemetry and safe links: state-timeline, status-history and log
    panels stay synchronized under crosshair hover and drag zoom; Tier-2 log drill-down
    links reject origins outside `dashboards.allowedLinkOrigins` and reject
    non-HTTP(S) schemes.

### Phase 4. GraphRAG, HNSW clusters, subgraphs, provenance drawer and polish

* **Scope:** Interactive subgraph panel (sigma.js and Cytoscape with U10 lenses);
  GraphRAG Leiden community hierarchy panel; HNSW 2D cluster scatter panel with box and
  lasso `VALUES` cross-filtering; slide-over Provenance inspector drawer (F18
  justifications, F13 `view:why` and C25 `ev:Passage` citations); SHACL, OWL and C31
  governance summary panel; canonical deep links; television and kiosk display modes;
  JSON and YAML import and export; and Desktop and U14 multi-backend verification.
* **Dependencies:** Phase 2, [U01](../U01-time-slider.md),
  [U06](../U06-large-graph-rendering.md),
  [U07](../U07-data-quality-and-schema-diagram.md), [U10](../U10-canvas-lenses.md),
  [U11](../U11-linked-views.md) Phase 3, [U13](../U13-desktop-application/README.md),
  [U14](../U14-unified-connections/README.md),
  [C22](../C22-graph-rag-community-summaries.md),
  [C25](../C25-evidence-and-assessments.md),
  [C31](../C31-checks-and-protected-merges/README.md), [F04](../F04-vector-search.md),
  [F14](../F14-graph-algorithms.md),
  [F18](../F18-explanations-and-entailment-diffs.md) and
  [F24](../F24-owl-classification/README.md).
* **Acceptance gates:**
  * `A11` Semantic cross-filtering and vector ACL parity: lassoing an HNSW cluster or
    clicking a Leiden community updates sibling entity tables and score histograms via
    `VALUES` within bounded latency; a caller with partial graph access sees a scoped
    refusal on the embedding panel per [U11](../U11-linked-views.md) §5.
  * `A12` Provenance inspection: clicking an inferred edge, live view alert or AI claim
    opens the Provenance drawer with exact F18 derivation steps, F13 witness triples or
    span-verified C25 source quotes.
  * `A13` Kiosk, deep links and accessibility: opening a deep link restores dataset,
    branch, time window and parameters identically across web and Desktop; kiosk mode
    hides all mutation controls while enforcing caller auth; every panel passes
    keyboard navigation, ARIA live-region and table-alternative Playwright checks.

## 9. Provenance

This specification was authored clean-room from Sparkles' existing architecture and
public technical standards:

* **Standards:** W3C SPARQL 1.1 and 1.2 Query Language and Protocol, OGC GeoSPARQL 1.1,
  W3C SHACL and ShEx, W3C PROV-O, RFC 3339 timestamps, RFC 6265 cookie isolation and
  WAI-ARIA Authoring Practices.
* **UI rendering foundations already in Sparkles:** MapLibre GL JS, sigma.js,
  Cytoscape, Graphology and Svelte 5 components in `ui/src/lib/components/`.
* **Design inspiration (public documentation only, zero code copied):** Grafana's
  public dashboard JSON model, file-based directory provisioning, time-range picker,
  repeating rows, thresholds, annotations and overrides; Metabase and Apache Superset's
  public documentation of interactive cross-filtering and BI cards.
* **Internal Sparkles specifications:** [CI](../CI-commit-identity.md),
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
  [F04](../F04-vector-search.md), [F06](../F06-snapshots-and-point-in-time.md),
  [F07](../F07-path-search.md), [F10](../F10-replication.md),
  [F13](../F13-incremental-views-and-provenance.md),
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

This specification is **specified** and unimplemented. No backend routes, storage
handlers or UI dashboard routes are implemented. Post-`v0.1.0` / `v0.2.0` phased
delivery is tracked under [Item 1831](../../ROADMAP-DETAILS.md#graph-interaction-ui).
