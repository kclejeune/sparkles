# C37: OpenTelemetry, eBPF, audit and SBOM threat correlation graph

> **Status:** specified (post-0.1.0, Wave G).
>
> **Roadmap:** [item 1825](../../ROADMAP-DETAILS.md#tier-3-big-bets) tracks post-`0.1.0`
> Wave G delivery so this work does not expand or delay `v0.1.0-rc.1`.
>
> **Landing page:** [README.md](README.md) · **Related specs:**
> [A01](../A01-shared-entity-representation/README.md),
> [A02](../A02-nimbus-binary-cache-backend/README.md),
> [C01](../C01-observability-and-budgets.md),
> [C10](../C10-write-time-validation.md),
> [C12](../C12-graph-access-control.md),
> [C12b](../C12b-triple-access-control.md),
> [C25](../C25-evidence-and-assessments.md),
> [C27](../C27-valid-time-profiles.md),
> [C29](../C29-bounded-view-preparation/README.md),
> [F03](../F03-full-text-search/README.md),
> [F06](../F06-snapshots-and-point-in-time.md),
> [F13](../F13-incremental-views-and-provenance.md),
> [F14](../F14-graph-algorithms.md),
> [F17](../F17-query-time-reasoning.md),
> [F23](../F23-reasoner-core/README.md),
> [U01](../U01-time-slider.md),
> [X09](../X09-group-commit-by-default.md)

## 1. Context and scope

### Problem and operational context

Security investigations cross system boundaries that conventional monitoring stacks
store in separate silos. Runtime traces live in an APM backend, Linux kernel socket
and process events live in an eBPF agent stream, package inventories live in CI
artifacts, and vulnerability advisories live in external feeds. Answering whether a
newly published KEV vulnerability is reachable through an internet-facing service that
also spawned an unexpected outbound socket requires joining build provenance, runtime
topology, identity grants and threat feeds by hand across four tools.

Sparkles already owns versioned RDF 1.2 storage, group commit ([X09](../X09-group-commit-by-default.md)),
Tantivy full-text indexing ([F03](../F03-full-text-search/README.md)), incremental
materialized views ([F13](../F13-incremental-views-and-provenance.md)), graph
algorithms ([F14](../F14-graph-algorithms.md)), OWL 2 RL/QL and rule evaluation
([F17](../F17-query-time-reasoning.md), [F23](../F23-reasoner-core/README.md)) and
point-in-time snapshots ([F06](../F06-snapshots-and-point-in-time.md)). Sparkles
lacks an OTLP-compatible ingestion receiver, a bounded telemetry distillation pipeline,
a shared security and SBOM ontology, standing detection rules and a threat
investigation view that correlates high-signal runtime events with build inventories
without turning the RDF store into a raw debug log lake.

### Goals

- **OTLP receiver and batched ingestion:** accept OTLP HTTP/protobuf and gRPC traffic
  at `/v1/traces`, `/v1/logs` and `/v1/metrics`, sustaining 5,000 to 10,000 distilled
  events per second in 1 to 5 s group-committed batches without stalling concurrent
  analytical readers.
- **Two-tier telemetry retention:** retain all security, audit and eBPF events, all
  `WARN`, `ERROR` and anomalous tail-sampled traces, and 1 to 5% head-sampled normal
  traces inside Sparkles with Tantivy full-text search, while linking optional Tier-2
  raw logs (VictoriaLogs or Quickwit on S3 or R2) by `trace_id`, service and time
  window.
- **Correlated build and runtime graph:** map CycloneDX and SPDX SBOMs, OSV, NVD, CISA
  KEV, CrowdSec decisions, GitHub advisories and deployment inventories onto one RDF
  1.2 ontology with quoted-triple provenance and [C25](../C25-evidence-and-assessments.md)
  entity resolution.
- **Standing detection and graph analytics:** run standing [F13](../F13-incremental-views-and-provenance.md)
  incremental views alongside OWL 2 RL/QL and SHACL-AF rules to emit witnessed alerts,
  paired with [F14](../F14-graph-algorithms.md) attack-path, blast-radius, PageRank,
  weakly connected component (WCC) and anomaly-scoring queries.
- **Temporal forensic replay and UI:** provide a Threat Dashboard view in the web UI
  with direct drill-down into optional Tier-2 raw logs and
  [F06](../F06-snapshots-and-point-in-time.md) historical snapshot replay.

### Out of scope

- **Raw firehose `INFO`/`DEBUG` log storage in RDF:** Sparkles does not store every
  high-volume debug or access log line as RDF quads. An external Tier-2 log engine
  (VictoriaLogs or Quickwit over object storage) remains authoritative for raw bulk log
  retention.
- **Endpoint detection and response (EDR) enforcement:** Sparkles correlates telemetry
  and raises alerts or [C21](../C21-outbound-notifications.md) notifications; it does
  not kill processes, modify firewall rules or run kernel eBPF probes itself. External
  agents (such as Tetragon, Falco, `auditd` and CrowdSec) remain authoritative for
  collection and host enforcement.
- **Full SIEM replacement for compliance log archiving:** long-term cold compliance log
  vaults and proprietary SIEM query languages remain outside Sparkles.
- **Release `0.1.0` blocking scope:** all phases of C37 are scoped to post-`0.1.0` Wave
  G and add zero prerequisites to `v0.1.0-rc.1`.

### Alternatives considered

- **External log lake and SIEM without a graph store:** VictoriaLogs, Quickwit or
  OpenSearch handle high-volume log ingestion at lower byte cost than RDF. However,
  multi-hop joins across transitive SBOM dependencies, runtime service edges, CrowdSec
  bans and historical deployment states require repeated full scans or denormalized
  ETL pipelines that drop provenance when advisories are withdrawn. The two-tier design
  keeps bulk logs in the log store and moves only distilled graph relationships and
  high-signal logs into Sparkles.
- **Per-event synchronous RDF commits:** writing every incoming OTLP span or eBPF event
  as its own durable transaction saturates fsync latency well below 5,000 events/sec
  and inflates commit metadata. Micro-batching in 1 to 5 s windows on top of
  [X09](../X09-group-commit-by-default.md) group commit amortizes WAL sync and index
  delta publication while bounding alert latency to seconds.
- **Dedicated property-graph database beside an RDF store:** running a second graph
  engine for security analytics duplicates deployment state, loses W3C OWL 2 RL/QL
  reasoning and SHACL validation, and breaks direct joins with build-time Nix closure
  graphs ([A02](../A02-nimbus-binary-cache-backend/README.md)) and shared entity
  records ([A01](../A01-shared-entity-representation/README.md)).

## 2. Architecture and data model

### Two-tier ingestion and log retention

How do high-volume runtime logs stay queryable for incident forensics without
overwhelming RDF quad storage? The collector splits traffic at the OpenTelemetry
Collector boundary into a distilled Tier-1 graph path inside Sparkles and an optional
Tier-2 raw log archive.

```mermaid
flowchart LR
    Agents["eBPF, auditd, CrowdSec, App OTel SDKs"] --> OtelCol["OTel Collector (dual export)"]
    Feeds["CycloneDX/SPDX SBOMs, OSV, NVD, KEV, GitHub"] --> Connectors["Batch & Webhook Connectors"]

    OtelCol -->|"Security, audit, eBPF (100%), WARN/ERROR traces (100%), normal traces (1-5%)"| OtlpRx["Sparkles OTLP Receiver + Sampler"]
    OtlpRx -->|"1-5 s group-committed batches"| RdfStore["Sparkles RDF 1.2 Store + Tantivy"]
    Connectors --> RdfStore

    OtelCol -.->|"Optional Tier-2: 100% INFO/DEBUG firehose"| RawLogs["VictoriaLogs / Quickwit (S3/R2)"]

    RdfStore --> Ivm["F13 Standing Views + OWL/Rules"]
    RdfStore --> GraphAlgo["F14 Graph Analytics (sparkles-graph)"]
    Ivm --> Dash["Threat Dashboard UI + C21 Alerts"]
    GraphAlgo --> Dash
    Dash -.->|"Drill-down by trace_id, service, time window"| RawLogs
```

Tier 1 operates standalone with zero external log dependencies up to 5,000 to 10,000
distilled events per second, using Tantivy full-text search over retained high-signal
logs. Adding Tier 2 requires only a second exporter in the OTel Collector and a
configured query template in Sparkles; no raw log bodies cross into Sparkles during
normal operation, and Tier-2 outages never disrupt Tier-1 ingestion or detection.

### Security, telemetry and SBOM ontology

The threat graph uses the `sec:` namespace (`urn:x-sparkles:security:`) with explicit
named graphs separating volatile telemetry, build inventories, external threat feeds
and derived detections so retention policies and [C12](../C12-graph-access-control.md)
grants apply independently per domain.

| Named graph | Owned records | Retention policy |
|---|---|---|
| `urn:x-sparkles:sec:telemetry` | Distilled spans, service-call edges, eBPF process and socket events, `auditd` records, high-signal logs | Rolling window (configurable days) with aggregated topology summaries |
| `urn:x-sparkles:sec:inventory` | Hosts, containers, deployments, running image digests, packages, CycloneDX/SPDX SBOM components | Valid-time intervals ([C27](../C27-valid-time-profiles.md)) updated per deploy |
| `urn:x-sparkles:sec:intel` | OSV, NVD, CISA KEV advisories, GitHub security advisories, CrowdSec IP decisions | Versioned feed snapshots with withdrawal tracking |
| `urn:x-sparkles:sec:alerts` | Standing F13 alert outputs, anomaly scores, attack-path witnesses, triage states | Retained until archived or resolved |

Domain entities cover services, deployments, hosts, processes, network flows, trace
spans, log events, artifacts, SBOM components, vulnerabilities, advisories, threat
decisions and alerts. The TriG fragment below shows how RDF 1.2 quoted-triple
annotations attach source and timing provenance to a runtime socket event linked to an
SBOM component:

```turtle
PREFIX sec: <urn:x-sparkles:security:>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>

GRAPH <urn:x-sparkles:sec:telemetry> {
  << <urn:sec:proc:9f2a> sec:connectedTo <urn:sec:ip:203.0.113.42> >>
      sec:observedAt "2026-12-28T15:00:02Z"^^xsd:dateTime ;
      sec:sourceAgent <urn:sec:agent:tetragon-node-04> ;
      sec:traceId "4bf92f3577b34da6a3ce929d0e0e4736" .
}

GRAPH <urn:x-sparkles:sec:inventory> {
  <urn:sec:deploy:edge-api> a sec:Deployment ;
      sec:runsArtifact <urn:sec:artifact:sha256:81b4...> ;
      sec:containsComponent <urn:sec:purl:pkg:nix/openssl@3.3.2> .
}
```

- **RDF 1.2 quoted triples for provenance:** edge and membership assertions carry
  quoted-triple annotations linking each observation to its agent, timestamp, trace
  identifier and [C25](../C25-evidence-and-assessments.md) source revision. When an
  advisory is withdrawn or a service edge expires, provenance links trace which
  observations supported each derived alert.
- **Cross-source entity resolution:** deployments, container digests, PURLs
  (`pkg:nix/...`, `pkg:cargo/...`, `pkg:oci/...`), CPEs, hostnames and IP addresses
  resolve through [A01](../A01-shared-entity-representation/README.md) identifier
  bindings and C25 reviewable identity records. Automatic `owl:sameAs` merging of
  unverified hostnames or ephemeral IPs is disabled by default to prevent false
  transitive collapse across NAT or reused cluster addresses.
- **SHACL ingress constraints:** optional [C10](../C10-write-time-validation.md) shapes
  validate SBOM and advisory connector batches (requiring valid PURL/CVE identifiers,
  non-negative timestamps and source attribution) without running full-dataset SHACL
  sweeps on hot telemetry micro-batches.

### OTLP receiver, batcher and sampling pipeline

The server exposes optional OTLP ingestion endpoints gated by dedicated configuration
and principal authorization:

```http
POST /v1/traces  (application/x-protobuf | application/json)
POST /v1/logs    (application/x-protobuf | application/json)
POST /v1/metrics (application/x-protobuf | application/json)
```

An optional gRPC listener serves the standard `opentelemetry.proto.collector.*`
services over the same ingestion pipeline and authentication middleware.

- **Classification and sampling:** every incoming batch passes through a deterministic
  in-memory classifier before RDF translation. Security, `auditd` and eBPF events pass
  at 100%. Traces containing any `WARN` or `ERROR` status, security-tagged span, policy
  violation or latency outlier pass at 100% via a bounded in-memory tail-sampling ring
  (configurable span buffer and 10 to 30 s decision window). Normal traces and metric
  topology edges pass at a configurable 1 to 5% head-sampling rate while aggregating
  edge counts and latency histograms per `(src_service, dst_service, window)` pair.
- **Group-committed micro-batching:** accepted records accumulate in a memory-bounded
  staging buffer flushed every 1 to 5 s (or when the quad count reaches a configurable
  ceiling such as 25,000 quads) as one durable [X09](../X09-group-commit-by-default.md)
  commit tagged with a per-collector `Sparkles-Write-Source` ordering key.
- **Tantivy high-signal indexing:** log bodies, command lines, process paths and alert
  summaries written to `urn:x-sparkles:sec:telemetry` and `urn:x-sparkles:sec:alerts`
  index into [F03](../F03-full-text-search/README.md) Tantivy entity documents so
  analysts combine BM25 keyword search with SPARQL graph patterns in one query.
- **Bounded telemetry retention:** a scheduled [C26](../C26-durable-jobs-and-delivery.md)
  compaction job retires telemetry quads older than the configured retention horizon
  while preserving topology summaries, deployments and alert witnesses. Until Wave G
  item `997` delivers native moving-window view retraction, Phase 1 through Phase 3
  retire expired telemetry in bounded scheduled delete batches.

### Standing detection, graph analytics and UI

Detection combines incremental views, ontological inference and graph algorithms over
the same MVCC snapshot.

- **OWL 2 RL/QL and rule evaluation:** ontology axioms map vulnerability classes
  (such as `sec:ActiveExploit` for KEV-listed CVEs or `sec:InternetExposedService` from
  ingress annotations and socket bindings) and transitive component containment
  (`sec:dependsOn`). Rules written in SHACL-AF or Datalog ([F17](../F17-query-time-reasoning.md),
  [F23](../F23-reasoner-core/README.md)) derive candidate exposure links and record
  [F18](../F18-explanations-and-entailment-diffs.md) derivation witnesses.
- **Standing F13 incremental views:** high-priority detections run as asynchronous
  [F13](../F13-incremental-views-and-provenance.md) views that incrementally update on
  each committed telemetry or advisory batch. Examples include a process spawning an
  outbound connection to a CrowdSec-banned IP inside a deployment carrying a KEV
  package, or a privileged `auditd` credential access followed by lateral service calls.
  Alert additions trigger [C21](../C21-outbound-notifications.md) webhooks, email or
  ntfy notifications with deduplication keys.
- **Graph analytics (`sparkles-graph`):** analysts and scheduled jobs invoke
  [F14](../F14-graph-algorithms.md) `SERVICE algo:...` and [F07](../F07-path-search.md)
  `SERVICE path:search` over the correlated graph for shortest and k-shortest attack
  paths from internet-exposed endpoints to sensitive assets, blast-radius reachability
  from a compromised host or package, PageRank centrality over service dependencies,
  weakly connected components (WCC) for isolated lateral-movement clusters, and
  fraud-style structural anomaly scoring (triangle/community breaks and sudden degree
  spikes).
- **Threat Dashboard UI, Tier-2 drill-down and temporal replay:** Phase 4 adds a Threat
  Dashboard route in `ui/` showing active standing alerts, blast-radius subgraphs,
  CVE-to-deployment matrices and high-signal Tantivy log search. Every alert and span
  panel constructs a parameterized deep link (and optional server-proxied query) to the
  configured Tier-2 VictoriaLogs or Quickwit endpoint scoped by `trace_id`, `service`
  and `[start - pad, end + pad]` time window. Using [F06](../F06-snapshots-and-point-in-time.md)
  `?at=` reads and the [U01](../U01-time-slider.md) time slider, responders replay the
  exact topology, SBOM inventory and advisory state that existed during an incident.

## 3. Security, failure modes and rollout

### Access control, privacy and resource bounds

- **Ingestion authentication and least privilege:** OTLP and connector endpoints require
  authenticated collector principals ([C09](../C09-dataset-access-control.md)) granted
  write permission strictly on their target named graph (`urn:x-sparkles:sec:telemetry`,
  `inventory` or `intel`). Collectors hold no read grant on `urn:x-sparkles:sec:alerts`
  or unrelated datasets.
- **Read isolation and redaction:** analyst roles receive graph grants ([C12](../C12-graph-access-control.md))
  and optional [C12b](../C12b-triple-access-control.md) triple protections hiding
  sensitive host command lines or user identifiers. A pre-ingest redaction filter strips
  configured credential patterns (Bearer tokens, AWS keys, private key blocks) before
  quads or Tantivy documents reach disk.
- **Backpressure and bounded memory:** the OTLP staging buffer, tail-sampling ring and
  Tantivy indexer enforce explicit byte caps charged under the server memory limits
  ([C01](../C01-observability-and-budgets.md), [C29](../C29-bounded-view-preparation/README.md)).
  When staging fills or WAL commit lags, the receiver sheds head-sampled normal traces
  first, then returns `503 write-backpressure` with `Retry-After` to upstream OTel
  Collectors while incrementing `sparkles_otlp_dropped_events_total{signal,reason}`.
  Security, audit and eBPF events reserve a dedicated priority lane so normal trace
  bursts cannot starve security telemetry.
- **Tier-2 outbound safety:** optional server-proxied Tier-2 raw log queries obey the
  server outbound allowlist ([C21](../C21-outbound-notifications.md#61-outbound-policy)),
  require TLS verification, inject credentials through secret references and enforce
  strict response-byte and timeout caps.

### Phased rollout and scope commitment

All four phases are post-`0.1.0` Wave G work under
[roadmap item 1825](../../ROADMAP-DETAILS.md#tier-3-big-bets). None of these phases
is required for `v0.1.0-rc.1` or `0.1.0`.

| Component | Target phase | Scope commitment |
|---|---|---|
| Security/telemetry/SBOM RDF ontology (`sec:`) and SHACL shapes | Phase 1 | Post-0.1.0 (Wave G) |
| OTLP HTTP/protobuf and gRPC receiver, classifier, tail/head sampler and 1 to 5 s batcher | Phase 1 | Post-0.1.0 (Wave G) |
| CycloneDX, SPDX, OSV, NVD, KEV, CrowdSec and GitHub connectors + C25 entity resolution | Phase 2 | Post-0.1.0 (Wave G) |
| F13 standing detection views, OWL 2 RL/QL rules and F14 attack-path/blast-radius/anomaly queries | Phase 3 | Post-0.1.0 (Wave G) |
| Threat Dashboard UI, Tier-2 VictoriaLogs/Quickwit drill-down and F06/U01 temporal forensic replay | Phase 4 | Post-0.1.0 (Wave G) |
| Native moving-window view retraction over streaming telemetry | Deferred (item `997`) | Wave G follow-up; Phases 1 to 3 use scheduled batch expiry |

Rollout gates require each phase to ship behind an opt-in server feature flag
(`otlp.enabled = false` by default) so existing datasets pay zero runtime, memory or
binary-startup overhead when disabled. Disabling the flag stops the OTLP
listener and background connectors without affecting stored RDF graphs, providing
immediate rollback.

### Acceptance examples

- **A1 (Sustained batched OTLP throughput without reader stalls):** Sending 5,000 to
  10,000 distilled OTLP events per second across `/v1/traces`, `/v1/logs` and
  `/v1/metrics` in 1 to 5 s group-committed batches on one quiet Intel host sustains
  zero dropped security events while concurrent SPARQL analytical queries hold p99
  latency within the recorded mixed-load baseline.
- **A2 (Deterministic tail and head sampling):** A synthetic stream mixing 100%
  security/eBPF events, `WARN`/`ERROR` traces and 10,000 normal `OK` traces retains
  every security event and every error trace, retains normal traces within the
  configured 1 to 5% band, and preserves aggregated service-topology edge counts.
- **A3 (SBOM and advisory correlation with RDF 1.2 provenance):** Loading a CycloneDX
  1.5 SBOM, an OSV/KEV snapshot and a CrowdSec decision links an affected package to a
  running deployment via quoted-triple provenance; withdrawing the advisory removes the
  active exposure conclusion while preserving the historical commit state.
- **A4 (Standing F13 alert latency and witness explanation):** Committing an eBPF
  outbound socket event from a vulnerable deployment to a CrowdSec-listed IP updates
  the standing F13 alert view within one batch interval (under 5 s), emits a C21
  webhook and produces an F18 derivation witness citing the exact event, SBOM component
  and advisory.
- **A5 (Graph analytics accuracy):** Running `SERVICE path:search` and
  `SERVICE algo:pageRank` / `wcc` on a seeded multi-tier deployment graph returns the
  exact shortest attack paths from ingress to target data store, accurate blast-radius
  counts, and flags a seeded lateral-movement cluster under bounded C29 memory.
- **A6 (Tantivy search and Tier-2 raw log drill-down):** Searching high-signal `ERROR`
  logs via `text:query` returns matching alert-linked spans directly from Sparkles, and
  following the generated Tier-2 drill-down link resolves the complete surrounding info
  and debug logs in a test VictoriaLogs or Quickwit instance by `trace_id`, service and
  time window.
- **A7 (Temporal forensic replay):** After a deployment upgrades a vulnerable package
  and an attacker IP is unbanned, querying the threat graph at the earlier incident
  commit via `?at=` reproduces the exact pre-remediation blast radius and alert set
  identically.
- **A8 (Backpressure, redaction and ACL isolation):** Flooding normal traces past the
  staging buffer limit triggers head-sample shedding and HTTP 503 backpressure with
  `Retry-After` while preserving the security-event priority lane; bearer tokens in log
  attributes are redacted before disk write; and a collector principal receives HTTP 403
  on read queries against `urn:x-sparkles:sec:alerts`.

### Open questions

- **OTLP gRPC dependency footprint:** decide during Phase 1 whether `tonic` plus
  generated OTLP protobuf structs live in a dedicated feature-gated crate or behind an
  optional server feature to keep default compile time and binary size unchanged
  (owner: runtime and HTTP maintainer).
- **Tier-2 query proxy vs. client-side deep links:** decide during Phase 4 whether
  VictoriaLogs and Quickwit drill-down defaults to signed deep-link URLs only or enables
  server-side proxied JSON previews by default under C21 outbound policy (owner: UI and
  security maintainer).
- **Moving-window retraction handoff:** coordinate Phase 3 telemetry retention with
  Wave G item `997` once native moving-window F13 retraction ships, replacing scheduled
  delete jobs without changing the `sec:` ontology (owner: incremental views maintainer).

## Provenance

This design builds on [A01](../A01-shared-entity-representation/SPEC.md),
[C01](../C01-observability-and-budgets.md), [C10](../C10-write-time-validation.md),
[C12](../C12-graph-access-control.md), [C12b](../C12b-triple-access-control.md),
[C21](../C21-outbound-notifications.md), [C25](../C25-evidence-and-assessments.md),
[C26](../C26-durable-jobs-and-delivery.md), [C27](../C27-valid-time-profiles.md),
[C29](../C29-bounded-view-preparation/SPEC.md), [F03](../F03-full-text-search/SPEC.md),
[F06](../F06-snapshots-and-point-in-time.md), [F07](../F07-path-search.md),
[F13](../F13-incremental-views-and-provenance.md), [F14](../F14-graph-algorithms.md),
[F17](../F17-query-time-reasoning.md), [F18](../F18-explanations-and-entailment-diffs.md),
[F23](../F23-reasoner-core/SPEC.md), [U01](../U01-time-slider.md) and
[X09](../X09-group-commit-by-default.md), together with the following existing Sparkles
crates:

| Capability | Existing Sparkles source | Target integration |
|---|---|---|
| Incremental views and live updates | `crates/sparkles-incremental/src/circuit.rs`, `crates/sparkles-incremental/src/pass.rs` | Standing detection views |
| Graph algorithms and traversals | `crates/sparkles-graph/src/pagerank.rs`, `crates/sparkles-graph/src/components.rs`, `crates/sparkles-graph/src/traverse.rs` | Blast radius, attack paths, WCC and anomaly scoring |
| Full-text search and highlighting | `crates/sparkles-text/src/entity.rs`, `crates/sparkles-text/src/bm25f.rs` | High-signal log and alert search |
| Rules and SHACL validation | `crates/sparkles-reasoner/src/shacl_af.rs`, `crates/sparkles-shacl/src/guard.rs` | Exposure inference and SBOM ingress checks |
| HTTP endpoints and streaming | `crates/sparkles-http/src/sparql.rs`, `crates/sparkles-http/src/live.rs` | OTLP receiver and dashboard feeds |

External specifications referenced are OpenTelemetry Protocol (OTLP 1.x HTTP/protobuf and
gRPC), OpenTelemetry Semantic Conventions, CycloneDX 1.5+, SPDX 2.3/3.0, Open Source
Vulnerabilities (OSV) schema, NVD CVE JSON 2.0 API, CISA KEV catalog, CrowdSec LAPI
decisions API, Linux `auditd` record conventions, W3C RDF 1.2 Concepts and W3C PROV-O.
No external implementation code is copied into this design.

## Outcome

This specification is adopted as [C37](README.md) for post-`0.1.0` Wave G (`specified`)
and tracked under [roadmap item 1825](../../ROADMAP-DETAILS.md#tier-3-big-bets). No
OTLP receiver, security ontology resource, connector, standing detection view or threat
dashboard route has been implemented.
