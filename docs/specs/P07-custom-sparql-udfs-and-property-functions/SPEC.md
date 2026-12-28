# P07: Custom SPARQL scalar and property functions (UDFs)

> **Status:** specified (0.2.0).
>
> **Roadmap:** [item 1822](../../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation)
> tracks `0.2.0` delivery, extending [P03](../P03-query-extensions.md) and
> [item 25](../../ROADMAP-DETAILS.md#tier-3-big-bets).
>
> **Landing page:** [README.md](README.md) · **User docs:** [SPARQL, protocols, and execution](../../features/sparql-and-execution.md),
> [Libraries and bindings](../../reference/libraries/README.md) · **Related specs:** [P03](../P03-query-extensions.md),
> [C29](../C29-bounded-view-preparation/README.md), [C12](../C12-graph-access-control.md),
> [C12b](../C12b-triple-access-control.md), [G06](../G06-arq-query-extensions.md)

## 1. Purpose, goals and non-goals

Sparkles already executes registered Rust scalar functions, aggregates and property
functions as well as JVM scalar and aggregate callbacks through
[P03](../P03-query-extensions.md), and executes built-in native ARQ property functions
(`known.propertyFunctions`) inside the native engine unless overridden in Jena's
registry. Application workloads that embed Sparkles from Python or Node.js still have no
way to register custom scoring formulas, neural rerankers or domain-specific external
lookups inside SPARQL queries, and JVM callers fall back to Apache Jena ARQ whenever a
query invokes a foreign property function registered in Jena's `PropertyFunctionRegistry`
outside Sparkles' known native catalog (or overriding an initial Jena factory, as checked
in `FallbackDetector.kt`).

This preliminary `0.2.0` design unifies custom scalar functions and ARQ-style property
functions across Rust, Python, Node.js and the JVM under one execution, memory-budget,
cancellation and graph-visibility contract.

### Goals

1. Expose ergonomic, immutable per-dataset and per-query registration hooks for custom
   scalar functions and ARQ-style property functions across Rust, Python (PyO3),
   Node.js/TypeScript (napi-rs) and the JVM (UniFFI/Kotlin).
2. Support real application patterns, including domain scoring expressions, batched
   neural or cross-encoder rerankers over candidate bindings, and bounded external
   lookups returning multi-row solution extensions.
3. Preserve [C29](../C29-bounded-view-preparation/README.md) request-scoped memory
   budgets, cooperative cancellation, deadlines and pre-allocation `Charge` accounting
   across every host language boundary.
4. Preserve [C12](../C12-graph-access-control.md) graph grants,
   [C12b](../C12b-triple-access-control.md) triple protections and `FROM`/`FROM NAMED`
   active-graph scoping inside every property function read view.
5. Keep zero overhead for queries that do not reference registered extensions and
   quantify crossing overhead on quiet Intel hardware before publishing claims.

### Non-goals

- **No untrusted arbitrary native code loading over HTTP.** Sparkles refuses to upload,
  load or invoke shared libraries (`.so`, `.dylib`, `.dll`), Python bytecode, JavaScript
  modules or arbitrary scripts through HTTP APIs, SPARQL query text or dataset settings.
  All callbacks are registered in-process by the trusted embedding host application.
- **No server-side sandboxed scripting runtime in this spec.** Persistent dataset-scoped
  WASM UDFs or server plugin loading remain separate future work tracked under
  [item 468](../../ROADMAP-DETAILS.md#tier-4-worth-doing-not-urgent).
- **No direct write access or raw storage IDs for callbacks.** Registered functions
  never receive a writable `Store` handle, raw vocabulary IDs or unfiltered storage
  indexes, and they cannot start nested writes on the enclosing execution family.
- **No silent override of standard SPARQL or built-in extension IRIs.** Built-in W3C,
  GeoSPARQL, `text:`, `spk:` and `afn:` IRIs remain reserved and cannot be shadowed.

## 2. Rust traits and binding registration hooks

All four hosts build on the immutable `ExtensionRegistry` and execution boundary in
`crates/sparkles-core/src/sparql/extensions.rs` and `crates/sparkles-ffi/src/extensions.rs`.
A registry is immutable after construction, carries a unique process-local identity so
query plans and caches never mix registries, and can be attached as a default on an
embedded dataset handle or overridden per query via `QueryOptions`.

### 2.1 Rust traits

Rust callers implement two primary traits beside the existing `AggregateFactory`:

- **`ScalarFunction` (`Send + Sync`):** evaluates a single argument row (`call`) or a
  bounded column batch (`call_batch`) under a read-only `ScalarContext`, returning one
  `Result<Term, ExprError>` per input row. Volatility defaults to `Volatile`, with
  `Stable` and `Immutable` opt-ins governing optimizer lifting and future plan caching.
- **`PropertyFunction` (`Send + Sync`):** the existing single-input contract in
  `crates/sparkles-core/src/sparql/extensions.rs` implements ARQ-style magic predicates
  matching either a single term or an RDF list in subject and object positions
  (`ArgumentShape::Term` or `ArgumentShape::List(min..=max)`), declaring required bound
  positions and produced variables. `open` receives one input solution (`PropertyInput`)
  and a scoped `PropertyContext` exposing a read-only `PropertyView`, and returns a
  pull-based `PropertyStream` yielding `PropertyRow` extensions for that single input
  solution.
- **`BatchedPropertyFunction` (`Send + Sync`, opt-in multi-input adapter contract):**
  extends `PropertyDescriptor` with an opt-in multi-input execution path (`open_batch`)
  so foreign and scoring/reranking property functions amortize boundary crossings across
  many input solutions instead of invoking one crossing per input row:
  - **Bounded buffering:** the executor buffers up to `max_batch_rows` (default 1,024)
    upstream input solutions per crossing, bounded by the 1 MiB encoded input byte
    ceiling and dynamically shrunk to at most one eighth of remaining C29 query memory
    headroom. Buffered inputs, decoded foreign terms and returned output rows are
    charged before allocation via C29 `Charge` accounting. When `prefix_output = true`,
    a streaming cursor dispatches chunks incrementally so an enclosing `LIMIT` stops
    upstream scans early; when `prefix_output = false`, upstream inputs are collected
    under C29's budget before dispatching chunks. Duplicate input rows are preserved
    and never deduplicated or memoized.
  - **Row correlation:** each input solution in a batch carries a zero-based
    `input_index: usize` slot. Every output row yielded by `PropertyBatchStream` tags
    its originating `input_index` (or returns a per-slot row slice) so the executor
    correlates zero, one or many output extensions back to the exact input solution in
    deterministic input order, preserving multiplicity and unbound variables. An
    out-of-range `input_index`, an undeclared produced position or a binding conflicting
    with an already-bound input variable fails the query with a protocol error.
  - **Per-row error isolation:** each input slot `i` in a batch may independently report
    an `ExprError` (expression error), which discards every provisional output row for
    slot `i` without affecting sibling slots `j != i` in the same batch (matching
    single-input `PropertyFunction` semantics). Any fatal error, panic or protocol
    violation aborts the query and poisons any enclosing write transaction.
  - **Cancellation and deadline polling:** the executor polls cooperative cancellation
    and monotonic query deadlines before buffering each input chunk, before entering the
    batch crossing, after each returned batch page, inside every `PropertyView` scan
    page and before yielding rows downstream. Open `PropertyBatchStream` instances are
    always destroyed inside the guarded `catch_callback` boundary.

Helper adapters in Rust build on `BatchedPropertyFunction` and `PropertyFunction` to
support two common `0.2.0` workloads without boilerplate:

- **Batched scoring and reranking adapter:** implements `BatchedPropertyFunction`,
  collects up to a configured chunk of candidate rows (capped by `max_batch_rows`, the
  1 MiB byte ceiling and one eighth of remaining query memory headroom), invokes the
  scorer once per chunk, and yields correlated `(input_index, entity, score, rank)`
  bindings in deterministic order with per-row error isolation.
- **Bounded lookup adapter:** validates required bound inputs, forwards query deadline
  and cancellation tokens into host-managed HTTP or cache lookups, and caps maximum
  produced rows per input solution so fan-out stays bounded.

### 2.2 Python registration hooks (`sparkles-py`)

`crates/sparkles-py/src/query_options.rs` and `crates/sparkles-py/src/terms.rs` gain an
immutable `ExtensionRegistry` builder (`ExtensionRegistryBuilder`) attachable to
`Dataset` defaults or `QueryOptions(extensions=...)`:

- `register_scalar(iri, fn, arity=..., volatility="volatile", batched=False)`: accepts a
  callable receiving `sparkles` term objects (or a sequence of argument tuples when
  `batched=True`, avoiding per-row GIL acquisition).
- `register_property(iri, fn, subject=..., object=..., required=..., produces=..., batched=False)`:
  accepts a callable over a read-only `PropertyView` exposing `match_triples(...)` and
  `check_cancelled()`. When `batched=False`, the callable runs once per input solution
  under `PropertyFunction`; when `batched=True`, it runs under the multi-input
  `BatchedPropertyFunction` contract, receiving a sequence of indexed input rows and
  returning correlated `(input_index, row)` outputs or per-row expression errors in one
  GIL crossing per chunk.
- **GIL discipline:** the Rust cursor executor releases the GIL during index scans and
  acquires it once per batch crossing (default up to 1,024 rows or 1 MiB, dynamically
  shrunk when remaining C29 query memory headroom is tight). Between batches the engine
  polls cooperative cancellation and Python signal interrupts (`KeyboardInterrupt`).

### 2.3 Node.js and TypeScript registration hooks (`sparkles-node`)

`crates/sparkles-node/src/environment.rs` and `crates/sparkles-node/src/terms.rs` expose
an environment-bound `ExtensionRegistry`:

- `registerScalar(iri, fn, options)` and `registerProperty(iri, fn, options)` accept
  JavaScript or TypeScript functions operating on RDF/JS terms (`NamedNode`, `BlankNode`,
  `Literal`, `Quad`). Passing `batched: true` on `registerProperty` binds the multi-input
  `BatchedPropertyFunction` adapter contract with indexed row correlation and per-row
  error isolation.
- **Thread-safe dispatch:** callbacks always execute on the originating Node.js
  environment through napi-rs thread-safe function queues bounded by in-flight batch
  count and byte limits. A registry created on one `Worker` thread is refused on another.
- **Sync and async boundary:** synchronous batched callbacks run without Promise
  allocation overhead. Opt-in async property functions (for bounded external lookups or
  remote reranker services) honor an `AbortSignal` tied to the Sparkles query deadline
  and cancellation handle; when the query cancels or times out, Rust unblocks immediately
  and discards late Promise settlements without leaking memory.

### 2.4 JVM registration hooks (`sparkles-ffi` and `sparkles-jena`)

`crates/sparkles-ffi/src/extensions.rs` extends `SparklesFunctions` beyond P03's scalar
and aggregate callbacks:

- **Native property functions:** register Kotlin/Java `SparklesPropertyFunction`
  (single-input) or `SparklesBatchedPropertyFunction` (multi-input `BatchedPropertyFunction`
  contract) implementations with declared subject/object shapes and required bound
  variables, called through UniFFI batched pull streams so queries stay inside the
  Sparkles native executor instead of falling back to ARQ.
- **Jena compatibility:** Jena `PropertyFunction` classes marked with a deterministic
  marker interface can dispatch natively; unmarked foreign or overridden Jena property
  functions keep the existing ARQ fallback over `DatasetGraph` as selected by
  `FallbackDetector.kt`.

## 3. ARQ-style property function semantics

A registered property function binds to a fixed predicate IRI in a basic graph pattern,
matching Apache Jena ARQ conventions:

- Subject and object positions may each be a single term/variable or a syntactic RDF
  collection (`(?doc ?query) ex:rerank (?score ?rank)`). List cells are consumed by the
  property function operator and never matched as `rdf:first`/`rdf:rest` store triples.
- The planner places the property function operator inside an opaque attachment barrier
  after ordinary triple patterns that bind its required inputs, and never hoists a
  `Volatile` function across `OPTIONAL`, `UNION`, `MINUS`, `LATERAL` or subqueries.
- RDFS-on-read and OWL 2 QL rewrites treat registered property function IRIs as
  non-derivable calls (preserving P03's rewrite safety rule) and never synthesize
  subproperty branches through them.
- Output rows must agree with already-bound variables in the input solution. Returning a
  conflicting binding for a bound variable or an undeclared variable fails the query
  with a protocol error rather than silently overwriting the input row.
- Returning a `DomainError` / `ExprEvalException` from a scalar call produces a SPARQL
  expression error (`BIND` leaves the variable unbound; `FILTER` rejects the row;
  `COALESCE` and `IF` preserve short-circuit semantics). Returning a fatal error, panic
  or protocol violation aborts the query and poisons any enclosing write transaction so
  partial writes cannot commit.

## 4. Memory budgets, cancellation and visibility isolation

Every custom scalar and property function runs inside the same resource and access
boundaries established by [C29](../C29-bounded-view-preparation/README.md),
[C12](../C12-graph-access-control.md) and [C12b](../C12b-triple-access-control.md).

| Guarantee | Mechanism | Failure behavior |
|---|---|---|
| Query memory budget | Pre-allocation `Charge` accounting on lifted input batches, decoded foreign terms, property-function read buffers and output rows; 1 MiB ceiling per single term or batch; dynamic chunk shrinking to at most one eighth of free query budget. | Aborts query with `memory-budget-exceeded`, releases all foreign handles and prevents commit of an enclosing write transaction. |
| Cancellation and deadlines | Cooperative cancellation token and monotonic deadline checked before and after every batch crossing and every `PropertyView` scan page; propagated to Python interrupts, Node.js `AbortSignal` and JVM interruption flags. | Stops iteration promptly, closes open `PropertyStream` handles inside the guarded destructor boundary and returns `cancelled` or `timeout`. |
| Graph and triple visibility | `PropertyView` reads exclusively through the query's C29-prepared filtered snapshot with C12 graph grants, C12b triple masks and `FROM`/`FROM NAMED` dataset clauses applied. | Hidden graphs and masked triples are invisible and uncounted; attempts to read unfiltered metadata or raw IDs do not exist in the API. |
| Blank-node and family safety | Stored blank-node identities survive round-trips via a query-local charged ledger; minted blank nodes live in a separate namespace and cannot forge stored nodes. Execution-family guards block nested writes or reentrant locks on the same dataset. | Returns a reentrancy or protocol error immediately without deadlocking the transaction worker or writer mutex. |
| Panic and exception containment | Every Rust and foreign callback boundary runs inside `catch_callback` (P03 panic payload containment); foreign exceptions are sanitized without calling arbitrary user `toString`/`__str__` methods. | Maps expression errors to SPARQL evaluation errors and fatal errors to bounded query execution errors. |

## 5. Observability and plan inspection

`EXPLAIN` and `PROFILE` plans report each registered extension operator's kind
(`scalar`, `property`, `aggregate`), IRI, volatility, batch eligibility, crossing count
and elapsed foreign callback time without exposing callback objects, closures or
application secrets. Live query telemetry (`/$/running` and `sparkles query --progress`)
attributes time spent inside a foreign callback to its operator node so slow external
lookups or rerankers are immediately visible during profiling.

## 6. Delivery phases

- **Phase 1: Python and Node.js scalar and property adapters.** Implement
  `ExtensionRegistryBuilder` in `crates/sparkles-py` and `crates/sparkles-node`, batched
  scalar and ARQ-style property function crossings, GIL/worker-thread discipline, C29
  budget charging, cancellation/`AbortSignal` propagation and sanitized error mapping.
- **Phase 2: JVM native property functions and scoring/reranker helpers.** Add
  `SparklesPropertyFunction` UniFFI dispatch in `crates/sparkles-ffi` and `sparkles-jena`,
  direct-IRI aggregate resolution at plan time, and ergonomic Rust/binding helpers for
  batched rerankers and multi-output scoring predicates.
- **Phase 3: Bounded external lookup helpers, telemetry and overhead qualification.**
  Add bounded external-lookup helpers with per-input fan-out caps and deadline forwarding,
  operator-level callback crossing metrics in `EXPLAIN`/live profiling, and quiet Intel
  A10 overhead benchmarks across Rust, Python, Node.js and JVM bindings.

## 7. Acceptance examples

- **A1 (Batched Python reranker):** A Python property function
  `(?q ?cand) ex:rerank (?score ?rank)` registered with `batched=True` (the multi-input
  `BatchedPropertyFunction` contract) under the default 1,024-row / 1 MiB chunk cap,
  compact input terms (totaling under 1 MiB per 1,024-row chunk) and at least 16 MiB of
  free C29 query memory headroom scores 50,000 candidates in at most 50 GIL batch
  crossings (`ceil(50,000 / 1,024) = 49`), preserves exact row correlation, multiplicity
  and `ORDER BY`/`LIMIT` order, and isolates per-row expression errors to their
  originating input rows.
- **A2 (Node.js async lookup cancellation):** A Node.js async property function invoked
  with a 100 ms query timeout receives `AbortSignal` cancellation when an external
  endpoint stalls, aborts the query within the deadline and leaves zero leaked handles
  or memory budget charges.
- **A3 (JVM native property function):** A Kotlin `SparklesPropertyFunction` runs inside
  the native Sparkles executor without triggering ARQ fallback and returns identical
  solutions to the equivalent Jena ARQ property function.
- **A4 (Graph and triple visibility isolation):** Under C12 graph grants and C12b triple
  protections, a property function scanning its `PropertyView` observes zero triples
  from hidden graphs or masked predicates and cannot infer hidden cardinality.
- **A5 (C29 memory budget enforcement):** A scalar or property function returning an
  oversized term (>1 MiB) or accumulating batches past the query memory budget aborts
  cleanly with `memory-budget-exceeded` and rolls back an enclosing write transaction.
- **A6 (SPARQL error and short-circuit semantics):** Expression errors from Python,
  Node.js and JVM callbacks leave `BIND` variables unbound, filter `FILTER` rows without
  aborting the query, and are never invoked on untaken `IF` or `COALESCE` arms.
- **A7 (No HTTP code loading):** Server HTTP routes, settings schemas and SPARQL parsers
  accept no native library paths, scripts or executable callback registrations.
- **A8 (Overhead parity):** Queries without registered extensions show zero regression
  on quiet Intel screens. Under the default 1,024-row / 1 MiB chunk cap with compact
  scalar arguments (totaling under 1 MiB per 1,024-row chunk) and at least 16 MiB of
  free C29 query memory headroom, batched foreign scalar evaluation over 100,000 rows
  runs with at most 100 foreign crossings (`ceil(100,000 / 1,024) = 98`) in Python,
  Node.js and the JVM; larger payloads or tighter query memory headroom deterministically
  shrink chunk sizes and increase crossing counts proportionally without exceeding C29
  limits.

## Provenance

This preliminary `0.2.0` design builds directly on [P03](../P03-query-extensions.md),
[C29](../C29-bounded-view-preparation/SPEC.md), [C12](../C12-graph-access-control.md),
[C12b](../C12b-triple-access-control.md) and the following Sparkles sources:

| Area | Source |
|---|---|
| Core extension registry and guards | `crates/sparkles-core/src/sparql/extensions.rs`, `crates/sparkles-core/src/sparql/arqpf.rs` |
| Bounded preparation and access views | `crates/sparkles-core/src/access/preparation.rs`, `crates/sparkles-core/src/access/authority.rs` |
| Python, Node.js and JVM bindings | `crates/sparkles-py/src/query_options.rs`, `crates/sparkles-py/src/terms.rs`, `crates/sparkles-node/src/environment.rs`, `crates/sparkles-node/src/terms.rs`, `crates/sparkles-ffi/src/extensions.rs`, `jvm/sparkles-jena/src/main/kotlin/io/github/kclejeune/sparkles/jena/engine/FallbackDetector.kt` |

External semantic references are the W3C SPARQL 1.1 Query extension function rules and
Apache Jena's public documentation for ARQ custom functions and property functions. This
design adopts no third-party code and adds no new crate dependencies.

## Outcome

This specification is adopted as [P07](README.md) for `0.2.0` (`specified`) and tracked
under [roadmap item 1822](../../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation).
Core Rust registries, batched scalar and aggregate calls, panic containment and JVM
scalar/aggregate dispatch already shipped under [P03](../P03-query-extensions.md);
Python and Node.js adapters, multi-input batched property functions, JVM native property
functions, direct-IRI custom aggregates, reranker/lookup helpers and quiet Intel A10
qualification are assigned to `1822` for `0.2.0`. Residual Wave G follow-ups under
[item 25](../../ROADMAP-DETAILS.md#tier-3-big-bets) remain separate and cover only pure
Jena functions in prepared plans and batched evaluation inside `ORDER BY` keys, join
conditions, computed targets and registered aggregate arguments.
