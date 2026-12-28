# C36: Change-data-capture and external index sync connectors

> **Status:** specified (0.2.0)

This spec defines durable, cursor-checkpointed change-data-capture (CDC) streams over
committed RDF deltas and pluggable asynchronous sinks for webhooks, Kafka, NATS
JetStream, Elasticsearch/OpenSearch and Qdrant. It builds on Sparkles' commit identity
and change feeds ([CI](../CI-commit-identity.md), [F06](../F06-snapshots-and-point-in-time.md)),
outbound delivery and signing ([C21](../C21-outbound-notifications.md)) and durable job
checkpoints ([C26](../C26-durable-jobs-and-delivery.md)) without coupling external sink
latency to MVCC commits or relaxing caller ACL isolation.
[Roadmap item 1823](../../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation)
tracks delivery for `0.2.0` alongside [item 467](../../ROADMAP-DETAILS.md#tier-4-worth-doing-not-urgent).

| Phase | Scope | Status |
|---|---|---|
| 1 | Durable cursor-checkpointed CDC core (`cdc-state.json` format 1), ACL-filtered delta materializer, backpressure and dead-letter handling, and signed webhook sink | specified |
| 2 | Kafka and NATS JetStream broker sinks with Debezium-style/CloudEvents envelopes, partitioning keys, idempotent delivery keys and operator status metrics | specified |
| 3 | Elasticsearch/OpenSearch and Qdrant external index sync connectors with entity projection templates, full-resync bootstrap and drift verification | specified |

CDC connectors always read committed deltas asynchronously after commit publication.
External sink outages never stall writers, group commit or MVCC readers.

Read the [design](SPEC.md), its [durable cursor and format contract](SPEC.md#2-durable-cdc-streams-and-checkpoint-format),
its [pluggable sinks](SPEC.md#3-pluggable-sinks-and-index-projections) and its
[acceptance examples](SPEC.md#7-acceptance-examples). Its
[Provenance](SPEC.md#provenance) records the design sources. Existing change feeds,
outbound webhook channels and access-control boundaries are documented in
[Versions and branches](../../features/versions-and-branches.md#diffs-history-queries-and-change-feeds),
[Monitoring and upgrades](../../deploy/monitoring-and-upgrades.md#notifications-and-watches)
and [Access control](../../deploy/access-control.md).
