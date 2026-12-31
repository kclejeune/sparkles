# U15. User-defined live dashboards

> **Status:** specified (post-`v0.1.0` / `v0.2.0`, Wave G)

This specification defines composable, live-updating dashboards in Sparkles across
web workbenches, Desktop ([U13](../U13-desktop-application/README.md)) and multi-backend
server or Kubernetes deployments ([U14](../U14-unified-connections/README.md)).
Dashboards combine interactive BI panels, Grafana-class operational observability
controls and graph-native semantic views directly over stored SPARQL queries
([C16](../C16-stored-queries.md)), incremental views and WebSocket live queries
([F13](../F13-incremental-views-and-provenance.md)), GeoSPARQL geometries
([G01](../G01-geosparql/README.md)), OpenTelemetry and security telemetry
([C37](../C37-otel-threat-correlation-graph/README.md)), GraphRAG Leiden communities
([C22](../C22-graph-rag-community-summaries.md)), HNSW vector indexes
([F04](../F04-vector-search.md), [U11](../U11-linked-views.md)), SHACL and OWL
governance signals ([U07](../U07-data-quality-and-schema-diagram.md),
[C31](../C31-checks-and-protected-merges/README.md)) and provenance proofs
([F18](../F18-explanations-and-entailment-diffs.md),
[C25](../C25-evidence-and-assessments.md)).

[Roadmap item 1831](../../ROADMAP-DETAILS.md#graph-interaction-ui) tracks phased
post-`v0.1.0` / `v0.2.0` delivery under Wave G.

| Phase | Scope | Commitment | Status |
|---|---|---|---|
| 1 | Version 1 dashboard schema, saved storage and directory provisioning, ACL-scoped execution, global time-range picker, multi-query grid, KPI, gauge, chart and table panels, thresholds, overrides and transforms | Post-`v0.1.0` / `v0.2.0` (Wave G) | specified |
| 2 | Live WebSocket and SSE streaming over F13, ACL-safe subscription coalescing, admission degradation, synchronized crosshairs, drag zoom, event annotations, alert badges, repeating rows, live log stream and cross-filtering | Post-`v0.1.0` / `v0.2.0` (Wave G) | specified |
| 3 | Multi-layer GeoSPARQL maps (point, cluster, choropleth and origin-destination arcs), state-timeline and status-history strips, Tier-2 log drill-down and OTel/C37 observability templates | Post-`v0.1.0` / `v0.2.0` (Wave G) | specified |
| 4 | GraphRAG Leiden community hierarchy, HNSW 2D vector-cluster scatter, interactive subgraph panels, provenance inspector drawer, SHACL/ontology governance cards, deep links, kiosk mode and JSON/YAML import/export | Post-`v0.1.0` / `v0.2.0` (Wave G) | specified |

Read the [design specification](SPEC.md), the
[versioned dashboard schema](SPEC.md#3-versioned-dashboard-schema), the
[live update and coalescing engine](SPEC.md#4-data-sources-parameterization-and-live-engine),
the [panel library](SPEC.md#5-composable-panel-and-visualization-library), the
[example use-cases](SPEC.md#7-example-dashboard-use-cases) and the
[phased acceptance plan](SPEC.md#8-phased-delivery-and-acceptance). Its
[Provenance](SPEC.md#9-provenance) records the design sources.
