# C37: OpenTelemetry, eBPF, audit and SBOM threat correlation graph

> **Status:** implemented in part (Phase 1)

This specification defines an OTLP-compatible telemetry and security graph collector
inside Sparkles. The collector ingests batched runtime traces, logs, metrics, eBPF
process and socket events, `auditd` records, CrowdSec decisions, vulnerability feeds
and software bills of materials (SBOMs) into one versioned RDF 1.2 store. Standing
incremental views ([F13](../F13-incremental-views-and-provenance.md)), graph algorithms
([F14](../F14-graph-algorithms.md)), Tantivy full-text search
([F03](../F03-full-text-search/README.md)) and temporal snapshots
([F06](../F06-snapshots-and-point-in-time.md)) evaluate threats and attack paths over
correlated build and runtime evidence.

[Roadmap item 1825](../../ROADMAP-DETAILS.md#tier-3-big-bets) tracks post-`0.1.0`
Wave G delivery.

| Phase | Scope | Commitment | Status |
|---|---|---|---|
| 1 | Security, telemetry and SBOM ontology, OTLP HTTP/gRPC receiver, deferred tail sampler and 1 to 5 s group-commit batcher | Post-0.1.0 (Wave G) | [implemented](OUTCOME.md) for embedding servers |
| 2 | CycloneDX, SPDX, OSV, NVD, KEV, CrowdSec and GitHub connectors with C25 entity resolution and RDF 1.2 provenance | Post-0.1.0 (Wave G) | specified |
| 3 | F13 standing detection rules, OWL 2 RL/QL and rule evaluation, and F14 attack-path, blast-radius and anomaly analytics | Post-0.1.0 (Wave G) | specified |
| 4 | Threat Dashboard UI, optional Tier-2 raw log drill-down (VictoriaLogs or Quickwit) and F06 temporal forensic replay | Post-0.1.0 (Wave G) | specified |

High-volume info and debug log retention belongs to an optional Tier-2 raw log
sidecar linked by `trace_id`, service and time window. Sparkles retains 100% of
security, audit and eBPF events, 100% of `WARN`, `ERROR` and `FATAL` logs, 100% of
tail-sampled traces carrying `ERROR` spans, correlated elevated logs or anomalies, and
1 to 5% post-tail sampled normal `OK`/`UNSET` traces alongside aggregated topology edges.

Read the [design specification](SPEC.md), the
[two-tier ingestion model](SPEC.md#two-tier-ingestion-and-log-retention), the
[phased rollout](SPEC.md#phased-rollout-and-scope-commitment) and the
[acceptance examples](SPEC.md#acceptance-examples). Its
[Provenance](SPEC.md#provenance) records the design sources, and
[A02](../A02-nimbus-binary-cache-backend/README.md) defines the companion build-time
Nix closure bridge.
