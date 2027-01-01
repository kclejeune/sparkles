# C37 Phase 1 implementation

The `sparkles-otel` crate embeds the [OWL vocabulary](../../../crates/sparkles-otel/src/schema.ttl)
and [connector shapes](../../../crates/sparkles-otel/src/shapes.ttl). The
`ontology::load` iterator parses either Turtle resource. The collector writes only
to `urn:x-sparkles:sec:telemetry`. An administrator loads the schema and shapes
separately.

## Server assembly

The `sparkles-http/otlp` feature enables the receiver independently of the existing
outbound `otel` feature. The receiver defaults to disabled. An embedding server calls
`sparkles_http::otel::routes` inside the Tokio runtime, merges the returned
router with the application router and awaits `Worker::shutdown` after HTTP
draining. No CLI or runtime configuration file option is installed.

Each receiver binds a persistent dataset, a kind-qualified collector identity and
a fixed `Sparkles-Write-Source`. The collector requires an explicit graph grant.
For example, the following grant belongs under the authenticated collector user.

```toml
[[users.grants]]
dataset = "signals"
level = "write"
graphs = ["urn:x-sparkles:sec:telemetry"]
endpoints = ["update"]
```

HTTP accepts protobuf and OTLP JSON at `/v1/traces`, `/v1/logs` and `/v1/metrics`.
Setting `Otlp.grpc` also mounts the three standard unary Export methods on the
same HTTP/2 router. Both paths check the configured identity and graph scope.
The writer checks the branch, replication fence and credential validity before
each update.

## Retention and batching

The default decision window is 15 seconds. An error, a security signal, a
policy violation, an anomaly, a span lasting at least five seconds or a linked
warning or higher severity promotes a trace. Promotion works in either arrival
order within the window. Security indicators include `event.category`,
`event.name`, `agent.type`, scope names and tags such as `auditd` and `ebpf`.
Low-severity linked logs contribute only a reference with service, time and
trace ID. Unlinked bulk logs are discarded.

The default normal sample is 3% by trace ID. Every span with a destination
such as `peer.service` contributes to a service edge before sampling. Each
flush publishes the asserted edge and its RDF 1.2 observation with count and
latency buckets. The noncumulative bucket upper bounds are 1, 10, 100, 1000
and 5000 milliseconds, followed by an overflow bucket.

The default payload limit is 1 MiB. The 128 MiB staging budget reserves 16 MiB
for priority traffic. Admission also reserves server pool capacity for decoding
and mapping. Partial acceptance reports shed normal records. Priority overflow
rejects the whole export for retry. The collector exposes drop and rejection
counters through `Collector::prometheus`.

An export acknowledges in-memory admission. Uncommitted records can be lost on
a crash. A single writer commits every two seconds or at 25,000 quads by default.
An observation stays intact even if it exceeds the configured flush threshold.
Failed writes block admission and retry the same update in order. Shutdown keeps
undecided traces, drains the writer and reports a failed final write.

## Remaining acceptance

The mixed-load throughput and reader latency target in A1 remains unmeasured.
The host application owns listener configuration, metric registration, Tantivy
predicate selection and scheduled expiration of old telemetry. The receiver
does not install a C26 job or enable full-text indexing on the target dataset.
The connectors, detection rules, analytics and dashboard remain later phases.
