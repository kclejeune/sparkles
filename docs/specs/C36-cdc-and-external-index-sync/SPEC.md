# C36: Change-data-capture and external index sync connectors

> **Status:** specified (0.2.0).
>
> **Roadmap:** [item 1823](../../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation)
> tracks `0.2.0` delivery, detailing the CDC broker sink and external index connector
> scope referenced under [C21](../C21-outbound-notifications.md#operations-and-streaming-workstream)
> and [item 467](../../ROADMAP-DETAILS.md#tier-4-worth-doing-not-urgent).
>
> **Landing page:** [README.md](README.md) · **User docs:** [Versions and branches](../../features/versions-and-branches.md#diffs-history-queries-and-change-feeds),
> [Monitoring and upgrades](../../deploy/monitoring-and-upgrades.md#notifications-and-watches) · **Related specs:** [CI](../CI-commit-identity.md),
> [F06](../F06-snapshots-and-point-in-time.md), [C21](../C21-outbound-notifications.md),
> [C25](../C25-evidence-and-assessments.md), [C26](../C26-durable-jobs-and-delivery.md),
> [C29](../C29-bounded-view-preparation/README.md), [C12](../C12-graph-access-control.md),
> [C12b](../C12b-triple-access-control.md)

## 1. Purpose, goals and non-goals

Sparkles already exposes HTTP long-poll and Server-Sent Events (SSE) change feeds over
committed RDF deltas ([CI](../CI-commit-identity.md), [F06](../F06-snapshots-and-point-in-time.md))
and signed operator notifications ([C21](../C21-outbound-notifications.md)). Teams
mirroring committed graph updates into event buses (Kafka, NATS) or external search and
vector clusters (Elasticsearch, OpenSearch, Qdrant) currently must build and operate
external polling bridges, manage cursor durability themselves and manually prevent
access-controlled triples from leaking out of band.

This preliminary `0.2.0` design introduces first-class, cursor-checkpointed CDC streams
and pluggable asynchronous sink connectors inside `sparkles-runtime`.

### Goals

1. Deliver committed RDF deltas asynchronously with durable, crash-safe cursor
   checkpoints so restarts resume from the last acknowledged commit without losing
   position or replaying unbounded history.
2. Provide pluggable sink adapters for signed HTTP webhooks, Kafka, NATS JetStream,
   Elasticsearch/OpenSearch and Qdrant under one configuration, retry, secret-reference
   and outbound-policy contract.
3. Keep the write path strictly decoupled: sink latency, broker outages or slow external
   reindexing never delay MVCC commit publication, group commit or concurrent queries.
4. Enforce principal-scoped [C12](../C12-graph-access-control.md) graph grants and
   [C12b](../C12b-triple-access-control.md) triple protections when materializing deltas
   so no external index receives unauthorized facts.
5. Handle lineage changes, branch resets and compacted/expired history explicitly with
   bounded resync workflows rather than silent skips.

### Non-goals

- **No synchronous two-phase commit (2PC) with external systems.** External brokers and
  search indexes never participate in Sparkles' commit decision or WAL fence. Delivery
  is at-least-once with deterministic idempotency keys.
- **No arbitrary user-supplied native sink plugins over HTTP.** Sink types are compiled
  adapters configured through layered settings and secret references, never uploaded
  binaries or scripts.
- **No replacement for Sparkles' native indexes or replication.** Built-in Tantivy
  ([F03](../F03-full-text-search/README.md)), HNSW vector ([F04](../F04-vector-search.md))
  and Sparkles replication ([F10](../F10-replication.md), [F30](../F30-lease-based-automatic-failover/README.md))
  remain the authoritative local query and replica paths.
- **No bidirectional write-back from external indexes.** Connectors mirror committed
  Sparkles state outward; external edits are not imported back into the RDF store.

## 2. Durable CDC streams and checkpoint format

A CDC connector subscribes to one dataset and branch (default `main`) with an optional
graph filter, predicate filter or projection specification. Instead of hooking into the
writer lock, a background connector worker wakes from the existing commit notification
channel and reads committed deltas from `commits.bin` and retained WAL/change-log
records (`crates/sparkles-core/src/history/replay.rs` and `crates/sparkles-http/src/changes.rs`).

### 2.1 Versioned checkpoint state (`cdc-state.json`)

Each dataset with enabled CDC connectors persists connector checkpoints in a versioned
file `<datasetDir>/cdc-state.json` (format 1). Checkpoint replacement writes the complete
serialized state to a sibling temporary file in `<datasetDir>`, calls `fsync` on the
temporary file, atomically renames it over `cdc-state.json`, and then calls `fsync` on
the parent directory `<datasetDir>` so the replaced directory entry survives power loss.
Older or incompatible readers that encounter an unknown `format` version refuse to open
the CDC state cleanly with `incompatible-format` instead of resetting cursors or dropping
deliveries.

Each connector entry records:

- `connectorId`: stable configured connector name.
- `configRevision`: strictly monotonically increasing 64-bit integer revision of the
  connector's effective configuration (covering graph/predicate filters, visibility mode,
  projection selector, sink mapping, `maxQuadsPerBatch` and `maxBytesPerBatch`),
  incremented whenever any of those settings change. Using a strictly monotonic integer
  (never an unordered digest) guarantees total ordering for external versioned sinks.
- `datasetId`, `branch` and `branchLineage`: pinned dataset UUID, branch name and branch
  lineage digest/origin identity so branch resets, clones and restores are distinguished
  even when commit sequence numbers overlap.
- `ackedCommit`: last fully acknowledged commit sequence.
- `inFlightCommit`, `ackedBatchSeq`, `inFlightMaxQuadsPerBatch`,
  `inFlightMaxBytesPerBatch` and `inFlightGrantEpoch`: optional partial-batch progress
  and pinned chunking/authorization parameters when a large commit spans multiple bounded
  sub-batches (`null` once `batch.final` is acknowledged and `ackedCommit` advances).
- `ackedPayloadDigest`: visibility-safe SHA-256 digest of the last acknowledged
  authorized event payload (computed strictly over the connector's post-filter canonical
  payload, or `null` when empty), rather than relying on `annotations.bin` store-wide
  commit digests. Because `StoreOptions::commit_digests` is optional and bulk commits
  carry no commit digest under [CI](../CI-commit-identity.md), commit continuity relies
  on `(datasetId, branch, branchLineage, ackedCommit)` in `commits.bin` and branch
  origin metadata, and unfiltered store digests are never exposed to restricted sinks.
- `state`: `running`, `paused`, `resync-required` or `faulted`.
- `consecutiveFailures`, `lastError`, `lastDeliveredAt` and dead-letter sequence cursor.
- `grantEpoch`: access-policy epoch under which the connector was last authorized.

Checkpoints advance only after the sink acknowledges a whole commit batch or an explicit
bounded sub-batch. Within each commit, authorized quads (or projected subjects) are
ordered canonically (sorted N-Quads UTF-8 bytes for quad deltas, sorted canonical subject
IRI for entity projections) and sliced into deterministic chunks by the pinned
`configRevision`, `maxQuadsPerBatch` and `maxBytesPerBatch`. On crash or restart, the
worker validates `(datasetId, branch, branchLineage, ackedCommit)` against `commits.bin`
and branch lineage metadata:

- If a branch was reset, restored from an incompatible lineage or compacted past
  `ackedCommit` without retained history, the connector enters `resync-required`, emits
  an operator alert through C21 notifications and refuses to skip commits silently until
  an operator triggers a full snapshot resync or explicit cursor reset.
- If `inFlightCommit` is set (`ackedCommit + 1`), mid-commit continuation from
  `ackedBatchSeq + 1` is permitted **only** when `configRevision`,
  `inFlightMaxQuadsPerBatch`, `inFlightMaxBytesPerBatch` and `inFlightGrantEpoch` all
  match the active configuration and effective authorization view verbatim. Under that
  exact match, replay reconstructs the identical deterministic chunk boundaries for
  `inFlightCommit` and resumes from `ackedBatchSeq + 1` (or batch `0` if no sub-batch
  checkpoint survived), re-emitting identical delivery keys and `payloadDigest` values
  for any uncheckpointed batch so downstream deduplication absorbs retries without gaps
  or duplicates.
- If `configRevision`, either batch-size limit (`maxQuadsPerBatch` or `maxBytesPerBatch`)
  or the effective authorization view (`grantEpoch`) changed while `inFlightCommit` was
  partially checkpointed, the worker **refuses** continuation at `ackedBatchSeq + 1` so
  shifted chunk boundaries can never skip quads. For batch-limit or sink-formatting
  changes with an unchanged authorization and filter scope, the worker replays
  `inFlightCommit` cleanly from batch `0` under the incremented `configRevision`; when
  filter, projection or authorization scope changed, the worker pauses or transitions to
  `resync-required`.

### 2.2 Event envelope and idempotency

Every emitted CDC event carries a collision-free deterministic delivery key incorporating
connector identity, configuration revision and lineage:
`"{connectorId}:{configRevision}:{datasetId}:{branch}:{branchLineage}:{commit}:{batchSeq}"`.
Including `connectorId`, `configRevision` and `branchLineage` guarantees that differently
filtered connectors sharing one webhook endpoint, Kafka topic, NATS subject or search
cluster, as well as filter revisions of the same connector, never collide on idempotency
keys or deduplicate away each other's deliveries. Events use a canonical JSON envelope
compatible with CloudEvents and Debezium-style consumers:

```json
{
  "version": 1,
  "id": "search-public:4:3f1c9a2e-7b4d-4c1e-9a55-0c2b8e61d7aa:main:9c1e7a2b:1042:0",
  "connectorId": "search-public",
  "configRevision": 4,
  "dataset": "catalog",
  "datasetId": "3f1c9a2e-7b4d-4c1e-9a55-0c2b8e61d7aa",
  "branch": "main",
  "branchLineage": "9c1e7a2b",
  "commit": 1042,
  "prevCommit": 1041,
  "time": "2026-12-28T06:00:00Z",
  "kind": "update",
  "payloadDigest": "sha256:...",
  "batch": { "seq": 0, "final": true },
  "added": [],
  "removed": []
}
```

`payloadDigest` is computed solely over the authorized, post-filter canonical batch
payload (`added` and `removed` quads sorted in canonical N-Quads order, together with
`datasetId`, `branchLineage`, `commit` and `batch.seq`), so bulk commits (which have no
`annotations.bin` digest in [CI](../CI-commit-identity.md)) and datasets with
`--commit-digests` disabled still carry a deterministic visibility-safe digest without
leaking information about hidden triples.

Large commits (such as bulk loads) are streamed in bounded deterministic chunks
(`maxQuadsPerBatch`, default 1,000; `maxBytesPerBatch`, default 1 MiB) so neither the
worker nor the remote sink allocates unbounded memory. Every chunk carries its
deterministic `id` and `payloadDigest` so downstream consumers deduplicate retries
cleanly across restarts and partial-batch recoveries.

## 3. Pluggable sinks and index projections

All sinks share one Rust `CdcSink` trait, layered settings under the `cdc` settings kind
([C19](../C19-layered-settings.md)), secret references (`{ "secret": NAME }`, never
inline credentials), TLS and [outbound policy](../C21-outbound-notifications.md#61-outbound-policy)
checks, and bounded exponential retry with jitter.

| Sink | Transport and delivery semantics | Idempotency and schema |
|---|---|---|
| `webhook` | HTTP `POST` with C21 Standard Webhooks HMAC-SHA256 headers (`webhook-id`, `webhook-timestamp`, `webhook-signature`). | Uses `webhook-id` equal to the full collision-free event `id`; retries `408`, `429`, `5xx` and transport errors. |
| `kafka` | Asynchronous producer to configured topic with key partitioned by `datasetId`, `branch` or projected subject IRI. | Sets message key and idempotent producer headers (`sparkles-delivery-id` = event `id`, `sparkles-connector`, `sparkles-config-revision`, `sparkles-commit`); commits cursor only on broker ack. |
| `nats` | NATS JetStream publish with `Nats-Msg-Id` header for server-side stream deduplication. | Subject pattern `<prefix>.<dataset>.<branch>`; sets `Nats-Msg-Id` to event `id` and confirms JetStream `PubAck` before checkpointing. |
| `elasticsearch` / `opensearch` | Bulk `_bulk` NDJSON API upserting or deleting projected entity documents from affected subjects. | Scopes documents to a dedicated per-connector index (or connector-prefixed `_id` derived from `(connectorId, datasetId, branchLineage, subject)`); uses monotonic external version combining `configRevision` and `commit` (`version_type=external_gte`) so out-of-order retries never regress state. |
| `qdrant` | Upsert and delete point batches for selected `spk:vector` predicates and projected metadata payloads. | Deterministic UUIDv5 point ID from `(connectorId, datasetId, branchLineage, subject, predicate)` plus `configRevision` and `commit` payload metadata so differently filtered connectors cannot collide and replays are idempotent. |

### Entity projection for search and vector sinks

External search and vector indexes operate on entity documents rather than raw quads.
An `elasticsearch`, `opensearch` or `qdrant` connector declares a bounded subject
projection:

- Selected RDF types or watched predicates determine which subjects changed in a commit.
- For each affected subject, the worker reads the subject's current state at the
  committed snapshot (under the connector's authorized view) to build a complete document
  upsert, or emits a delete when the subject no longer matches the selector.
- Snapshot-pinned materialization guarantees that a subject modified by consecutive
  commits always reflects a consistent committed MVCC state rather than a torn partial
  update.

## 4. MVCC decoupling, ACL isolation and failure handling

### 4.1 Write-path isolation and backpressure

- **Zero commit-path blocking:** writers never wait on CDC serialization, network I/O or
  sink acknowledgements. Group commit latency and throughput stay unchanged whether zero
  or many connectors are attached.
- **Bounded retention interaction:** an optional per-connector retention hold pins
  history only up to a configured byte or age cap (`maxPinnedHistoryBytes`,
  `maxLagCommits`). If a stalled sink crosses that cap, Sparkles releases the hold so
  compaction and disk budgets stay bounded, transitions the connector to
  `resync-required` and raises a C21 notification.
- **Dead-letter and poison handling:** permanent `4xx` rejections (such as malformed
  mapping fields in an external index) move the offending batch metadata to a bounded
  dead-letter log or pause the connector according to `onError: "pause" | "dead-letter"`
  (`pause` by default) so silent data loss never occurs.

### 4.2 ACL isolation and security boundaries

- Every connector declares a dedicated service principal (or explicit read-only graph
  scope) audited at creation time by a server administrator.
- **State-independent vs. state-dependent visibility rules:** raw commit deltas cannot
  detect visibility-only transitions where a commit modifies an `rdf:type` assertion, a
  pattern-matched triple or a C25 evidence support record and thereby makes an unchanged
  triple newly visible or newly hidden. Filtering raw commit quads alone would leave
  newly hidden facts in an external sink or miss newly visible facts. C36 therefore
  enforces the exact admission rules in `crates/sparkles-core/src/store/changes.rs`
  (`Store::check_change_feed_triple_admission` and upper-commit-bounded
  `Store::check_change_feed_evidence_admission`):
  - **Raw-delta mode (default):** admitted only when the connector principal's C12 graph
    grants and C12b triple protections are state-independent (graph grants and
    predicate-only protections) and no C25 support-aware projection visibility applies.
    A connector whose principal has C12b class-based or SPARQL pattern-based protections
    (`!state_independent()`) or support-aware projection visibility is refused with
    `not-permitted` at configuration/open time. Before reading each raw page, the worker
    bounds the upper commit (`head`) and then rechecks evidence admission so enabling
    support-aware projection visibility concurrently pauses/refuses raw-delta delivery
    before any post-enable commit is published.
  - **Authorized-snapshot diff mode (`visibilityMode: "snapshot-diff"`):** optional
    explicit mode for principals subject to state-dependent C12b class/pattern
    protections or C25 support-aware projection visibility. For each commit, the worker
    prepares consecutive authorized snapshots (`commit - 1` and `commit`) and diffs the
    authorized views to emit exact `added` and `removed` quads (and corresponding entity
    document upserts, redactions or deletes) including visibility-only changes where the
    affected triple itself did not appear in the raw commit delta.
- **C29 shared preparation limits:** every authorized-snapshot preparation, both in
  authorized-snapshot diff mode and during entity-projection materialization, executes
  under one [C29](../C29-bounded-view-preparation/SPEC.md) shared `Preparation` budget,
  cancellation token and deadline (`Store::snapshot_at_limited` and
  `GraphAccess::masked_controlled`). Unsupported guard providers or preparation budget
  exhaustion fail closed without falling back to unbounded preparation, pausing the
  connector (or transitioning to `resync-required` if retained history expires before a
  bounded preparation succeeds) and emitting a C21 operator alert rather than delivering
  partial or unfiltered data.
- Triples hidden from the connector's principal are never serialized, hashed into
  `payloadDigest` or sent to any sink.
- When a principal's grants are narrowed or revoked (increasing `grantEpoch`), the
  connector pauses immediately (`state: "paused"`, reason `grants-changed`) until an
  administrator confirms whether existing external index entries require a full resync
  or purge to remove previously mirrored facts.
- All endpoints pass the server outbound policy (`--outbound-allow` /
  `--outbound-allow-private`), enforce TLS verification and forbid inline credentials.

## 5. Administration, CLI and observability

- **HTTP routes (server `admin`):**
  - `GET/PUT/PATCH/DELETE /$/server/settings/cdc` (or per-dataset `/$/cdc/{ds}` routes)
    for layered connector configuration.
  - `GET /$/cdc/{ds}/status` reporting per-connector `state`, `ackedCommit`, lag in
    commits and seconds, throughput, retry counts and last error.
  - `POST /$/cdc/{ds}/{connector}/pause`, `/resume` and `/resync` (full snapshot
    bootstrap running as a cancellable background task).
- **CLI:** `sparkles cdc status`, `sparkles cdc pause`, `sparkles cdc resume`,
  `sparkles cdc resync` and `sparkles cdc test` (single dry-run delivery check).
- **Metrics:** `sparkles_cdc_events_delivered_total{connector,sink,result}`,
  `sparkles_cdc_lag_commits{dataset,connector}`, `sparkles_cdc_lag_seconds{dataset,connector}`,
  `sparkles_cdc_retries_total{connector}`, `sparkles_cdc_dlq_total{connector}` and
  `sparkles_cdc_batch_duration_seconds{sink}`.

## 6. Delivery phases

- **Phase 1: Durable CDC core and signed webhook sink.** Implement `cdc-state.json`
  format 1, cursor validation and history-expiry detection, ACL-filtered delta streaming
  over `commits.bin` and retained change logs, C19 settings/secret plumbing, bounded
  retry/pause/DLQ handling, status API/CLI and the signed webhook sink.
- **Phase 2: Kafka and NATS JetStream broker sinks.** Add optional feature-gated Kafka
  and NATS JetStream adapters with deterministic partitioning keys, idempotent delivery
  headers, broker ack checkpointing, outbound policy enforcement and integration tests.
- **Phase 3: Elasticsearch/OpenSearch and Qdrant external index connectors.** Add
  snapshot-pinned entity document and vector projections, external-versioned bulk
  upserts/deletes, cancellable full-resync bootstrap tasks, drift-check commands and
  write-path non-interference benchmarks.

## 7. Acceptance examples

- **A1 (Crash, partial-batch and restart durability):** A connector delivers commits 1
  through 50 and sub-batches `0..=2` of a multi-batch commit 51 to a webhook sink, the
  server stops abruptly during sub-batch 3 after atomic temp-sync/rename/parent-dir-`fsync`
  checkpoint updates, and on restart delivery resumes deterministically at sub-batch 3 of
  commit 51 with identical `id` and `payloadDigest` headers and zero skipped commits or
  duplicate gaps.
- **A2 (MVCC write-path decoupling):** Stopping or blackholing a Kafka or Elasticsearch
  sink causes zero increase in writer p99 commit latency under sustained group-commit
  load, and resuming the sink drains the backlog in commit order.
- **A3 (ACL graph and triple isolation):** A connector bound to a restricted principal
  mirrors permitted graphs while emitting zero quads or entity fields from forbidden
  graphs or C12b-protected triples. Narrowing the principal's grants pauses the
  connector immediately.
- **A4 (External index idempotency and delete sync):** Replaying commits 10 through 20
  into Elasticsearch/OpenSearch or Qdrant produces identical documents and vectors
  without duplicate entries, and deleting an entity's last matching triple removes the
  external document or vector point.
- **A5 (History expiry and lineage safety):** When history expires past `ackedCommit` or
  a dataset is restored to a different lineage UUID, the connector transitions to
  `resync-required`, refuses silent skipping and recovers cleanly after an operator
  triggers `/resync`.
- **A6 (Unknown format refusal):** Opening a dataset whose `cdc-state.json` carries an
  unknown format version fails cleanly with `incompatible-format` without modifying or
  deleting the file.
- **A7 (Outbound policy and secret hygiene):** A sink targeting a loopback or link-local
  endpoint without an explicit outbound allow rule is refused without network contact,
  and no status response, metric or log line contains secret material.
- **A8 (Full resync bootstrap):** Triggering `/resync` on a 1M-triple dataset streams
  snapshot-consistent entity projections to Elasticsearch/OpenSearch and Qdrant under
  bounded memory while concurrent writes continue, then hands off without gaps to delta
  streaming from the snapshot's commit sequence.
- **A9 (Visibility-only change safety and C29 bounds):** A raw-delta connector bound to
  a principal with C12b class/pattern protections or C25 support-aware projection
  visibility is refused with `not-permitted` (matching `Store::change_feed_admits`), and
  enabling support-aware visibility concurrently pauses raw-delta delivery before any
  post-enable commit is emitted. Under `visibilityMode: "snapshot-diff"`, a commit that
  only adds a protected `rdf:type` or retracts evidence support, making an unchanged
  triple hidden without altering that triple, emits a `removed` delta (and deletes or
  redacts the projected external index document), while restoring visibility emits an
  `added` delta; exhausting the C29 shared preparation budget fails closed without
  leaking unauthorized facts.
- **A10 (Multi-connector idempotency and bulk commits without store digests):** Two
  differently filtered connectors reading the same dataset and branch into one shared
  webhook or Kafka sink emit distinct delivery keys (`connectorId` + `configRevision` +
  `branchLineage`) without colliding, and a bulk-load commit (which has no
  `annotations.bin` commit digest under CI) checkpoints and replays cleanly via
  `(datasetId, branch, branchLineage, commit)` and visibility-safe `payloadDigest`.
- **A11 (Mid-commit restart with changed batch limits or authorization view):** After
  acknowledging batch `0` (1,000 quads) of a 3,000-quad commit under
  `maxQuadsPerBatch=1000`, restarting the connector with `maxQuadsPerBatch=2000`
  increments `configRevision`, refuses continuation at `ackedBatchSeq + 1`, and replays
  the entire commit from batch `0` under the new monotonic `configRevision` with zero
  skipped quads and strictly advancing external versions. Restarting mid-commit after a
  `grantEpoch` change similarly refuses continuation and pauses or enters
  `resync-required`.

## Provenance

This preliminary `0.2.0` design builds on [CI](../CI-commit-identity.md),
[F06](../F06-snapshots-and-point-in-time.md), [C21](../C21-outbound-notifications.md),
[C25](../C25-evidence-and-assessments.md), [C26](../C26-durable-jobs-and-delivery.md),
[C29](../C29-bounded-view-preparation/SPEC.md), [C12](../C12-graph-access-control.md),
[C12b](../C12b-triple-access-control.md) and the following Sparkles sources:

| Area | Source |
|---|---|
| Change feeds, admission and history replay | `crates/sparkles-core/src/store/changes.rs`, `crates/sparkles-http/src/changes.rs`, `crates/sparkles-core/src/history/replay.rs` |
| Outbound signing, HTTP delivery and retries | `crates/sparkles-runtime/src/notify/mod.rs`, `crates/sparkles-runtime/src/notify/sign.rs`, `crates/sparkles-runtime/src/notify/http.rs` |
| Durable jobs and checkpoints | `crates/sparkles-core/src/jobs.rs` |

External protocol references are the Standard Webhooks specification, CloudEvents JSON
format, Apache Kafka idempotent producer protocol documentation, NATS JetStream
deduplication (`Nats-Msg-Id`), Elasticsearch/OpenSearch Bulk API external versioning
and Qdrant REST/gRPC point upsert documentation. No third-party implementation code is
copied into this design.

## Outcome

This specification is adopted as [C36](README.md) for `0.2.0` (`specified`) and tracked
under [roadmap item 1823](../../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation).
No CDC worker, checkpoint file or sink adapter has been implemented.
