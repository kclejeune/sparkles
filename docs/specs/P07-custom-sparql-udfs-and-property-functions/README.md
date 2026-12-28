# P07: Custom SPARQL scalar and property functions (UDFs)

> **Status:** specified (0.2.0)

This spec defines the `0.2.0` user-defined function (UDF) and ARQ-style property function
surface across Rust, Python, Node.js and the JVM. It extends the core registry contract
in [P03](../P03-query-extensions.md) to complete cross-language registration for custom
scoring, learned rerankers and bounded external lookups while enforcing
[C29](../C29-bounded-view-preparation/README.md) memory budgets, cooperative
cancellation, deadlines and caller graph-visibility isolation.
[Roadmap item 1822](../../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation)
tracks delivery for `0.2.0` alongside [item 25](../../ROADMAP-DETAILS.md#tier-3-big-bets).

| Phase | Scope | Status |
|---|---|---|
| 1 | Python (PyO3) and Node.js (napi-rs) scalar and ARQ-style property function registration hooks, batched crossings, GIL and worker-thread discipline, and error sanitization | specified |
| 2 | JVM native property function dispatch (`SparklesFunctions` over UniFFI), direct-IRI custom aggregates and unified scoring and reranker helper traits in Rust and bindings | specified |
| 3 | Bounded external-lookup helpers, per-extension telemetry and `EXPLAIN` reporting, and quiet Intel overhead qualification (`P03` A10) across all four hosts | specified |

Registration belongs strictly to embedded library hosts and compile-time Rust code.
Sparkles does not accept untrusted native code, shared libraries or arbitrary scripts
over HTTP.

Read the [design](SPEC.md), its [Rust and binding hooks](SPEC.md#2-rust-traits-and-binding-registration-hooks),
its [resource and isolation guarantees](SPEC.md#4-memory-budgets-cancellation-and-visibility-isolation)
and its [acceptance examples](SPEC.md#7-acceptance-examples). Its
[Provenance](SPEC.md#provenance) records the design sources. Existing SPARQL execution
and embedded binding guides live in
[SPARQL, protocols, and execution](../../features/sparql-and-execution.md) and
[Libraries and bindings](../../reference/libraries/README.md)
([Rust](../../reference/libraries/rust.md), [Python](../../reference/libraries/python.md),
[Node.js](../../reference/libraries/node.md) and [JVM and Apache Jena](../../reference/libraries/jvm.md)).
