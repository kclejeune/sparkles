# P03: Registered query functions, property functions and aggregates

> **Status:** implemented in part (Rust registries, batched calls and JVM callbacks)
>
> **Phases:** The Rust scalar registry comes first. Property functions and aggregates
> follow it. Foreign-language callbacks come after the Rust execution contract is
> tested. Rust scalar functions by direct or computed IRI, aggregates of any fixed arity
> called with `AGG`, and property functions over the captured view are implemented, and
> so are Java scalar functions and aggregates called in batches. Python and Node
> callbacks and property functions in Java remain open. Existing built-in extension IRIs
> continue to work.
>
> **User docs:** [Registered scalar functions](../USAGE.md#registered-scalar-functions),
> [registered aggregates](../USAGE.md#registered-aggregates),
> [registered property functions](../USAGE.md#registered-property-functions),
> [Java functions](../USAGE.md#java-query-functions).

## 1. Purpose and scope

An embedding application should be able to supply a function addressed by an IRI and
still run the surrounding query in Sparkles. Today the engine dispatches a fixed
catalog of extensions, so a query that uses application functions must run in Jena's
ARQ. Registration must preserve SPARQL errors, dataset access restrictions, snapshot
consistency, budgets and cancellation.

This design adds immutable registries to query options. It does not load code from
query text, install packages, persist executable callbacks in dataset settings or
expose a remote registration endpoint. Registration is a capability of the embedding
application. Registered callbacks are trusted application code and do not run in a
sandbox.

SPARQL defines the syntax of IRI-based extension functions and the rules for
expression errors, and [SPARQL 1.1 Query](https://www.w3.org/TR/sparql11-query/#extensionFunctions)
is the semantic reference. Jena distinguishes scalar functions from property
functions, which can produce bindings, and this design keeps that distinction. See
[Jena scalar functions](https://jena.apache.org/documentation/query/writing_functions.html)
and [Jena property functions](https://jena.apache.org/documentation/query/writing_propfuncs.html).

## 2. Registry ownership and resolution

`ExtensionRegistry` is an immutable, reference-counted value. A builder registers
absolute IRIs with scalar, property-function or aggregate descriptors and refuses
duplicates within each category. Scalar functions and aggregates share expression
syntax, so one IRI cannot be registered in both categories, and this collision check
includes the built-ins. A property function may reuse an expression IRI because its
triple-pattern syntax is distinct. An application callback cannot replace a built-in.
Independent registries can use the same application IRI.

`QueryOptions.extensions` holds an optional registry. Planning captures that registry
for the lifetime of the query and its result iterator. A prepared query keeps its
parsed syntax but no callback registry. Each run receives query options and plans
against the identity of that run's registry. Replacing an application's registry
affects later queries, and queries that are already running keep their original
callbacks. There is no global mutable registry and no process-wide lookup of
application callbacks.

A descriptor holds the IRI, the supported arity, the volatility, a description that
the application defines and an implementation handle. Each registry has an identity
that is unique within the process. Reusing a registry keeps its identity, and building
another creates a new identity even when the IRIs match. Plans and cache entries never
cross registry identities. Unknown function IRIs keep the existing expression-error
behavior. Unknown property-function IRIs remain ordinary RDF predicates.

## 3. Scalar execution contract

The initial public contract uses owned RDF terms rather than internal vocabulary IDs.
A `ScalarFunction: Send + Sync` receives a bounded batch of evaluated argument rows and
a read-only execution context, and it returns one result per input row. Each row's
result is either an RDF term or a SPARQL expression error. A default adapter supports
implementations that provide a scalar `call`, and native or foreign implementations can
override the batched method. The engine checks that the output has one result per row.

Evaluation keeps the existing short-circuit behavior of IF, COALESCE, AND and OR. An
unbound argument or an error in an argument expression follows the normal SPARQL rules
before the callback is invoked. A domain or type error from the callback is an
expression error, so BIND leaves the variable unbound and FILTER applies the existing
error rules. Cancellation, an exhausted budget or an invalid result from the callback
protocol aborts the query instead of filtering out the row. A Rust panic at the
callback boundary becomes a query execution error when unwinding is available.
Recovery from aborts or from faults in a foreign process is not guaranteed.

A fatal callback failure also prevents an enclosing captured write transaction
from committing, even if application code suppresses the query error. Earlier
uncommitted changes are rolled back. Ordinary expression errors do not abort the
transaction, and a new transaction remains usable after a fatal failure.

The context exposes the query timestamp, cancellation checks and budget charging.
Scalar callbacks receive no raw store, writer, catalog or network client, and they must
not open nested queries or writes on the same execution family. An execution-family
token identifies the captured dataset and branch, including aliases and any transaction
owner. Rust and foreign callback dispatch install that token on the thread or
asynchronous context where the callback actually runs. Every supported embedding
operation checks the token before it waits for a writer lock or dispatches a nested
query. A ThreadLocal set only on the caller's thread would not be enough, because a
foreign callback can be dispatched from a native worker. The callback's own external
work remains the application's responsibility.

A call that every row of an input batch reaches receives those rows in chunks of at most
1024. These are calls in a projection, a BIND, a FILTER, a group key or the argument of a
built-in aggregate. A call that only some rows reach, such as one in a later arm of IF or
COALESCE or on the right of AND and OR, keeps receiving single rows, so short-circuit
evaluation does not change. `ScalarFunction::batch_rows` bounds a function's chunks. A
closure answers 1, because it has no batch form, and its expressions can still run on the
worker pool. The engine does not merge equal argument rows, since a volatile function may
answer them differently.

Input batches and decoded output batches have both row and byte ceilings. The byte
ceiling is 1 MiB. An input batch ends before it would exceed the ceiling. The size of an
output batch is known only after the function has run, and a volatile function cannot be
called again for the same rows, so results that exceed the ceiling together end the
query before any of them is interned. A Rust function with large results lowers
`batch_rows`. One argument row whose terms exceed it, or one returned term that exceeds
it, aborts the query in the same way as an exhausted budget. It is not an expression
error that leaves a BIND variable unbound, because the row never reaches the callback
and its answer is unknown. Like other fatal failures, it prevents an enclosing write
transaction from committing.

The engine charges input and output terms and retained property-function buffers
against the query budget before exposing them to another operator. Accumulators charge
their retained memory explicitly. A callback that keeps its own copies outside that
accounting is trusted code, and the engine cannot bound its private heap. Inputs stay
valid only for the documented call or owned-copy lifetime, and cancellation drops
pending batches and streams. Stored blank-node identity survives conversion. Blank
nodes that a callback mints use a query-local namespace, so a callback cannot forge a
stored blank node by returning an arbitrary vocabulary ID or label.

## 4. Volatility and optimizer rules

A descriptor chooses `Immutable`, `Stable` or `Volatile`, and `Volatile` is the
default. Immutable results depend only on the arguments. Stable results may depend on
the captured context of the current query. Volatile results may change between
evaluations. The names follow a distinction that other query engines established, but
the rules below are the Sparkles contract. See
[DataFusion volatility](https://docs.rs/datafusion/latest/datafusion/logical_expr/enum.Volatility.html).

The initial implementation does no constant folding or memoization of custom-function
calls. Every query that invokes a callback bypasses the result cache. Cache support
later needs evidence that the key represents registry identity, the identity of the
captured dataset and view, and volatility correctly. An optimization may not
duplicate, eliminate or move a volatile call across operators if that changes the
evaluations a caller observes. A batch preserves input order, and the chunks of one call
expression run one after another in input order. Calls that receive single rows may run
on the worker pool, and there is no global evaluation order across independent algebra
operators.

An empty registry keeps the current dispatch path. Queries that never reference a
registered extension must not allocate anything for callbacks per row. EXPLAIN records
the extension kind, IRI, volatility and batching eligibility, without serializing
callback objects or application secrets.

## 5. Property functions

A registered fixed predicate IRI is translated into a property-function operator. A
descriptor declares whether the subject and the object take a term or a list, which
positions must be bound, which positions the function may bind, and an optional
conservative cardinality estimate. The planner places the operator only after its
required bindings are available. Registration does not reinterpret a variable
predicate or a property path.

The callback receives input solutions and a view of the active graph. Its output is a
bounded, pull-based stream of solution extensions tied to the input row. The output
must keep existing bound values and the equality of repeated variables, and the engine
rejects an incompatible output instead of overwriting the input. Bag semantics are
preserved. OPTIONAL, UNION, subqueries and graph selection follow the ordinary algebra
rules. The engine charges produced rows and checks cancellation between pulls and
batches, and closing the results closes the callback stream.

The view can scan only the captured snapshot, with the caller's graph and triple
filters and the FROM and FROM NAMED selection applied. It cannot reveal hidden graph
names, unfiltered statistics, raw storage IDs or a writable dataset handle. Reads share
the query budget. The view offers no nested SPARQL executor at first.

## 6. Aggregates

An `AggregateFactory` creates one accumulator per query group, and no accumulator is
shared between groups or query invocations. An accumulator accepts bounded batches of
arguments, reports its retained memory through the budget context and produces one RDF
term or expression error when it is finalized. The behavior on an empty group is
explicit and tested.

The engine applies DISTINCT and the existing argument-error rules before passing
values to the accumulator. Aggregate descriptors state arity and volatility.
Registration does not override standard aggregates or change the scope rules of GROUP
BY and HAVING. Parallel partial aggregation is disabled at first. A future merge
capability needs an explicit associative contract and its own tests.

The parser already supports custom aggregate IRIs for built-in extensions. The
implementation must test application IRIs through parsing, algebra formatting and
execution without hard-coding registered IRIs into the parser. `AGG <iri>(…)` takes any
number of arguments, including none, and planning checks the count against the
descriptor. DISTINCT applies to the whole argument tuple and needs at least one argument.

## 7. Binding callbacks and lifecycle

JVM callbacks use UniFFI foreign interfaces and the existing batched encoding of RDF
terms. Registration holds strong callback references until the last query that uses
the registry closes. Adapter methods translate Jena nodes and expression errors, with
one foreign call per batch. Jena selects native execution only for callbacks that this
contract can represent, and other Java extensions keep falling back to ARQ. Supporting
callbacks does not imply rewriting the JNI transport.

`sparkles-binding-support` holds the part that bindings share. A binding implements
`ForeignScalar` and `ForeignAggregate` over its transport, and the adapters turn them into
registry entries. A scalar crossing carries a chunk of argument rows and returns one
value or expression error per row. An aggregate crossing carries a group's pending rows
and says whether the group ends with them, so a group of at most 1024 rows takes one
crossing. A group whose query fails or closes early is discarded with a separate call.

Python callbacks hold the GIL only while the callback runs. Node callbacks run on their
originating environment through its supported thread-safe dispatch, never directly from
a Rust worker. A Node registry belongs to one environment and cannot be used from a
different Worker. That environment owns the callback references and dispatch queues,
which have explicit limits on batch bytes and on requests in flight, and which apply
backpressure. Closing the environment cancels outstanding requests without waiting for
JavaScript to run and releases the callback references. The first Node adapter supports
only synchronous callback results, and a Promise result fails with a protocol error. A
later async adapter must release Rust waits on cancellation or deadline and discard
late results. Cancellation cannot interrupt JavaScript that blocks its event loop.
Immutable owner sets attached to the asynchronous context carry the execution family
into nested callbacks. Synchronous or reentrant execution that is not supported must
fail promptly rather than wait on its own worker or event loop. A foreign exception
becomes a bounded, sanitized expression error or execution error, following the
distinction in section 3. Sanitization does not call arbitrary stringification on user
objects. Property-function scans use the dedicated captured view and so avoid the
ordinary dataset admission queues. Closing the results disposes callback iterators and
accumulators. These adapters need their own design and tests before their public APIs
are enabled.

## 8. Acceptance examples and validation

* A1: two registries register the same IRI with different implementations. Parallel
  queries each return the right result, and no callback leaks across registries.
* A2: a query keeps its callback after the application's registry is replaced or
  dropped, and closing the result releases the final reference.
* A3: wrong arity, unknown IRI and callback expression errors keep SPARQL behavior in
  FILTER, BIND, OPTIONAL, IF and COALESCE, including short-circuit cases.
* A4: zero arguments, unbound inputs, literals with language tags or datatypes, quoted
  triples, stored blank nodes and query-created blank nodes survive batch conversion.
* A5: a volatile callback is neither cached nor evaluated on an unselected IF arm.
* A6: a property function cannot see a hidden graph or triple, overwrite a bound value
  or escape FROM and FROM NAMED. Output multiplicity is preserved.
* A7: aggregation covers empty groups, DISTINCT, argument errors, HAVING and
  simultaneous groups. Cancellation and memory limits release every accumulator.
* A8: callback output-length violations, cancellation, foreign exceptions,
  environment closure and attempted reentrancy terminate without deadlock.
* A9: existing SPARQL conformance tests pass with no registry and with an unused
  registry.
* A10: quiet benchmarks compare the overhead of having no registry, tiny scalar calls,
  realistic query calls and batched versus scalar foreign dispatch. Public claims use
  measured results, and no transport change is chosen from timings taken on a loaded
  machine.

## 9. Delivery

Phase 1 implements Rust registries, scalar calls, error mapping, cache bypass and
planner safeguards with A1–A5 and A8–A10. Phase 2 adds property functions and
aggregates with the access-filtered context and their tests for lifetimes and budgets.
Phase 3 adds JVM callbacks first, then the Python and Node adapters once their dispatch
contracts are proved. Each phase updates the API docs, extension descriptions and
binding-map coverage.

## Provenance

This record preserves design sources, licensing and adoption decisions at the
stages recorded below. Delivery statements in the record are historical. Current
capabilities and remaining work are described by the spec status and Outcome.

- **Spec:** [P03-query-extensions.md](P03-query-extensions.md), written on
  2026-10-05 independently from Sparkles' query options, expression dispatcher,
  extension catalog and binding lifecycle code; the W3C SPARQL 1.1 Query standard;
  Apache Jena's published scalar/property-function documentation; and DataFusion's
  published volatility documentation. The spec links those primary sources.
- **Implementation:** implemented in part. The Rust scalar, aggregate and property
  function registries are built on Sparkles' own expression dispatcher, aggregate
  evaluation and planner. The JVM callbacks use UniFFI's callback interfaces, which the
  binding already depended on. The implementation adds no dependency.

## Outcome

Computed function IRIs participate in registered scalar dispatch. A plan with a
dynamic target conservatively accounts for registered callbacks. A literal target
selects the registered implementation by IRI.

The Rust scalar slice provides immutable registry builders and identities, arity and
collision checks, owned RDF terms, descriptors that are volatile by default, handling
of callback errors and panics, bounds on argument and output terms, and cancellation
checks and memory charging. Queries that reference callbacks bypass caches and the
optimizer rewrites that would be unsafe for them. Queries that reference no
registration keep their existing plans. Captured writer families propagate to
callbacks on worker threads, and a fatal failure prevents a caller from suppressing
the error and publishing partial transaction changes.

The first slice called the batch interface with single rows. Twenty focused regression
tests and the full core suite pass. They
include short-circuit evaluation, callback counts under ORDER BY, cache isolation,
validation of RDF terms and blank nodes, and bounded cases of transaction deadlock and
rollback.

The Rust aggregate slice adds immutable descriptors and factories, and accumulators
owned by each group. The explicit `AGG <iri>(expr)` syntax
keeps prepared syntax independent of the registrations used at execution. Factory
creation, add, finalization and destruction share the guarded boundaries for panics,
fatal errors, cancellation and budgets. Tests cover DISTINCT, empty groups, domain
errors, retained state and the identity of received blank nodes. The formatter writes
application aggregates with `AGG`, so they survive parsing, formatting and parsing
again without a mutable parser registry. The built-in GeoSPARQL and `afn:` aggregate
IRIs keep the standard `<iri>(…)` call form, which endpoints other than Jena accept in
SERVICE requests. There is no parallel
partial aggregation. Twenty-four focused aggregate regression tests pass alongside the
scalar and existing ARQ suites. The full core and formatter suites pass, and so does
strict lint in the default, minimal and featured configurations.

The Rust property slice adds descriptors for terms and for lists written in the query,
required and produced positions, contexts and read views borrowed from the query, and
owned synchronous pull streams. An opaque attachment barrier in each local BGP runs the
ordinary patterns and the prior input first. It then orders the dependent property
calls without moving them across algebra operators. Every input row remains a separate
invocation, including duplicate rows from OPTIONAL and LATERAL. An input that lacks a
required schema fails before the operator opens. Inside EXISTS, that error occurs when
the dynamically planned pattern is entered, not in a preflight over the whole query. A
required position that is unbound at runtime yields no extensions. An expression error
from open or next discards that invocation's provisional outputs, while a fatal failure
aborts the query and prevents the transaction from committing. Returned streams are
placed under guarded ownership before the cancellation checks that follow the call, and
all destruction runs inside the same guarded boundary.

Reads of the captured SPO index enforce graph, triple and dataset filters, deduplicate
merged graphs, and expose bounded pages and cursors borrowed from the query, without an
executor or storage handle. Raw candidates that are consumed, match and are permitted
count toward work before deduplication. Traversal over excluded candidates checks
cancellation and the deadline without reporting the hidden cardinality. The engine
charges input slots, scan patterns and decoded batches, blank-node ledgers, unique
permission projections, provisional output capacity and retained terms. When a domain
error truncates output, the charged column capacity is reused and the discarded work
stays counted.

Callback conversion is shared and preserves the identity of received blank nodes,
including those inside CDT values in aggregate arguments and in permitted property
reads. A returned label cannot forge a stored identity. The keys of the original label
map are charged once, separately from the vocabulary bytes actually mapped, and
converted terms are checked before admission. A CDT preflight used only for callbacks
bounds bare and quoted nesting and accounts conservatively for the storage that parsing
and relabelling materialize. Its one-MiB term ceiling does not promise that a finite
query memory budget admits the term. Ordinary CDT operations keep their existing path.
A separate correction to checked `Charge` arithmetic prevents overflow in local and
global accounting without partially updating live counts.

Thirty-five property, twenty-four aggregate and twenty scalar regression tests pass (79
focused), alongside 820 full core tests with 11 existing ignored tests and 95
feature-focused tests. Strict all-target lint in the default, minimal and featured
configurations, formatting checks and diff checks pass. The layout for ordinary queries
and for an unused registry is unchanged. No improvement in callback CDT throughput is
claimed. For A9, the W3C SPARQL 1.0 and 1.1 query evaluation tests also run with an
empty registry installed, both eagerly and through cursors, and match the expected
results.

### Batched calls, aggregate arities and Java dispatch

Registered scalar calls are evaluated by column. The executor lifts each call that every
row reaches out of its expression, evaluates the arguments for the batch, calls the
function in chunks of at most 1024 rows and 1 MiB of argument terms, and evaluates the
rest of the expression over the results. A row whose arguments are unbound or in error
never reaches the callback. In a built-in function only a call in the first argument is
lifted, because the function may refuse that argument's value without reading the next.
An expression error affects only its own row, and any other error ends the query. The
engine checks cancellation and the deadline before and after each chunk, and it charges
the lifted columns against the memory budget. A chunk ends early when its arguments hold
an eighth of the memory that is still free, so that a small budget leads to smaller
chunks and leaves room for their results. FILTER conditions joined by AND are lifted in
order, so a later call sees only the rows that earlier conditions kept.

Batching holds the arguments and results of a chunk at once, which takes more memory than
single rows do. Chunks of one call also run in sequence, so a function with a batch form
gives up the worker pool. Closures registered from Rust have no batch form and keep the
earlier behavior.

Registered aggregates take a fixed number of arguments from 0 to 128. The vendored
parser reads `AGG <iri>()` and `AGG <iri>(e1, e2, …)`, and every algebra visitor carries
the new form. A row reaches the accumulator in `add_row` with its arguments in order, or
in `add_rows` with up to 1024 rows of its group. DISTINCT compares argument tuples. An
argument in error makes the group's result unbound, as it does for one argument. The
rows before it still reach the accumulator, and `settle` then lets an accumulator that
defers its work finish it, so that a fatal error in those rows ends the query. The
adapter for foreign aggregates uses `settle` to deliver the batch it holds back and to
release the group, so that a fatal error of a Java accumulator's `close` ends the query.

The JVM binding registers Java scalar functions and aggregates through
`SparklesFunctions`, for a dataset or for one query. A Jena function whose class or factory
implements `SparklesPureFunction` is also called from the Sparkles engine, and every other
Jena function still sends its query to ARQ. A Java exception ends the query with an error
that names the exception's class and leaves out its message, and `ExprEvalException` is
an expression error. ARQ does not know the functions of `SparklesFunctions`, so a query that
needs ARQ and calls one is refused.

A write transaction of the bindings runs on a thread of its own, where the callback
guard is not installed. `TxnWorker` therefore checks the calling thread before it hands
work over, commits or aborts. A refused commit or abort leaves the transaction to roll
back once its worker is free. Without that check, a function that began a write on its
own dataset inside a write transaction would wait for the lock that its query holds. A
JVM query inside a write transaction reads a snapshot of it and can call functions on
the thread that has the transaction, whose writes Java buffers. The binding therefore
refuses a function the transactions that were open before it was called, and the query
fails. It also refuses a function that closes the dataset of its query, before it takes
a lock of its own. Because the query reads a snapshot, its failure does not abort the
transaction, as with any other failed query in the JVM binding.

Tests cover batch boundaries and row order, short-circuit positions, argument and callback
errors, the byte ceiling, small memory budgets, cancellation, blank-node identity,
aggregates with zero, two and three arguments, DISTINCT tuples, and Java functions in
queries, updates and prepared plans. One Java test evaluates a registered function over
100,000 rows and checks that it takes at most 100 crossings. Another compares a marked
Jena function with its ARQ evaluation.

Batched calls use the containment of Rust panics and their payloads that
[Panic payloads during dispatch](#panic-payloads-during-dispatch) describes.

These parts of item 25 remain open:

* the classification of aggregates called by direct IRI without `AGG`
* the Python and Node adapters, and property functions in Java
* batches for calls in ORDER BY keys, join conditions, computed targets, and the
  arguments of registered aggregates, which receive single rows
* pure Jena functions in prepared plans
* the quiet measurements of A10, without which no speedup is claimed

### Roadmap follow-ups (2026-10-12)

**Foreign callbacks, dynamic dispatch, batching, arities and measurements** (item 25,
Tier 3, [ROADMAP](../ROADMAP.md)). This is the plan as written on that date. The
[Outcome](#batched-calls-aggregate-arities-and-java-dispatch) says which parts are built
and where the implementation differs.

* **What already works for Java.** A query that calls a function registered in Jena's
  `FunctionRegistry`, a property function in its `PropertyFunctionRegistry` or a
  custom aggregate runs today: the fallback detector of [P04](P04-jvm-bindings/README.md)
  (§3.5, cases 1 to 3)
  sends the whole query to ARQ over the Sparkles `DatasetGraph`. The new Java work is
  native dispatch, so such a query stays in the Sparkles engine and only the function
  calls cross to the JVM, through the UniFFI foreign interfaces §7 describes. A
  function is dispatched natively when it is registered with Sparkles' registry from
  Kotlin, or when the detector finds a Jena function whose class implements a small
  marker interface declaring it pure and deterministic; any other Jena function keeps
  the fallback, as §7 says.
* **Python and Node callbacks first.** These bindings have no fallback engine, so a
  query with an application function cannot run at all today. §9 orders JVM callbacks
  first; since Java functions already run through ARQ, the Python adapter (§7's GIL
  rules, through PyO3) and the synchronous Node adapter (§7's thread-safe dispatch
  through napi-rs) come before native Java dispatch. Each exposes
  `Registry.scalar(iri, fn, volatile=…)`, `aggregate(iri, factory)` and
  `property(iri, fn)` with the Rust registry's checks, and passes RDF/JS terms in Node
  and the package's term classes in Python. A8 runs against each adapter.
* **Dynamic registered dispatch.** `fn:apply` and `afn:eval` resolve only the built-in
  catalog (`dynamic_call` in `sparql/expr.rs`). With a registry attached, an IRI
  unknown to the catalog is looked up in it at run time. The optimizer and cache rules
  of §4 must then hold for a callback they could not see at planning: a query whose
  plan contains `fn:apply` or `afn:eval` with a non-constant IRI is treated as
  referencing every registered callback, so it bypasses the result cache and the
  unsafe rewrites when the registry holds any volatile callback. A constant IRI is
  resolved at planning like a direct call.
* **Batching across rows.** `call_batch` and `add_batch` in `sparql/extensions.rs`
  accept batches but receive one row per call. A projection or BIND whose expression
  is a registered call (or contains one in a position evaluated for every row, not in
  an `IF` or `COALESCE` arm) evaluates the call column-wise: it gathers the distinct
  argument tuples of an input batch, calls once per chunk under the row and 1 MiB
  byte ceilings, and scatters the results. Short-circuit positions keep single calls,
  so A3 and A5 hold. Aggregates receive each group's rows of a batch in one
  `add_batch`. The gain is largest for foreign callbacks, where one crossing per batch
  replaces one per row.
* **Aggregates with other arities.** `AGG <iri>(expr)` takes one argument. The syntax
  gains `AGG <iri>(e1, e2, …)` and zero arguments, with the arity checked against the
  descriptor at planning, and `SEPARATOR`-style named options stay out. The
  classification of aggregates called by direct IRI (`<iri>(…)` without `AGG`) is
  decided at planning from the attached registry, so a prepared query keeps its form
  and a registry that later gains the IRI does not change an existing plan.
* **Quiet measurements.** A10 asks for overhead numbers taken on a quiet machine: no
  registry, an unused registry, a tiny scalar callback, a realistic one, and batched
  against scalar foreign dispatch, per binding. They are taken with X06's benchmark
  runs on the benchmark machine and published in BENCHMARKS.md before any binding
  claims a cost.

Acceptance: from Python, a registered `ex:double` used in `BIND(ex:double(?x) AS ?y)`
over 100,000 rows returns the right values with at most 100 foreign calls; a Jena
function marked pure runs natively with the same answer as its ARQ fallback; `fn:apply`
with a variable IRI that names a registered function calls it and the query is not
cached.

### Calls added by query rewrites

This section records roadmap item 1198. A query decided whether it calls registered
extensions from its pattern as written, before RDFS on read rewrote it. A schema that declared a registered
property function a subproperty of a queried predicate made the rewrite add the call to
a query that had no callback state. `CallbackGuard::enter` panicked, the property
stream's destructor entered the guard again while unwinding, and the process aborted. A
plain join on the parent predicate was refused with a planning error instead, and the
seed queries of query-time reasoning planned a written call without the callback state
in the same way.

The RDFS rewrite now treats a registered property as a call through which the schema
derives nothing. It leaves a triple pattern that names one as written, with the list
cells of its list-shaped arguments, and joins it after the rewritten patterns of its group so that
it still reads their bindings. It adds none as a subproperty branch, a domain or range
branch or a superproperty pair, gives a variable predicate no type branches when
`rdf:type` is registered, and keeps a path link of one as a stored read. The rewrite
still renames the query's blank nodes to variables whose prefix no SPARQL variable name
can have, so that one blank node keeps one binding across the algebra nodes of a group,
and list extraction reads such a variable as the blank node it replaced. The OWL 2 QL
rewrite consults the property-function registry in the same way so registered property
functions are not expanded as stored subproperty branches. A reasoning seed set that would read through a call falls back to
the pattern's demand with constants. The configuration is still decided on the pattern
as written, which the rewrite no longer extends, so the order of the two steps did not
change. An error replaces the panic in `CallbackGuard::enter`, the planner refuses a
call that its context was not configured for, and the destructors of property streams
and aggregate accumulators drop their value without a guard when none can be entered and
leak the payload of a panic from it, whose own destructor could otherwise unwind.
When an evaluated `EXISTS` or a registered scalar call encounters this refusal, query
execution preserves the original error even if an expression such as `COALESCE`
handles the evaluation error. Patterns containing registered callbacks use per-row
`EXISTS` evaluation. Row-budget checks preserve a recorded unconfigured-call refusal.
`tests/rdfs_extension_calls.rs` covers eager and streamed shapes, an update's `WHERE`
clause, inputs from rewritten patterns, list arguments, a registered `rdf:type` and the
reasoning seeds. Unit tests cover the guard, the planner, eager execution and cursor
execution on unconfigured contexts. The eager query fails and a strict cursor fails
on its first pull without publishing a row. An untaken `IF` arm and ordinary
expression fallback still succeed in both modes.

### Callback context during thread destruction

Callback and writer bookkeeping remains available through thread destruction. The
data keys have no destructor. A separate cleanup sentinel releases idle allocations
and leaves active entries intact until their guards return. Normal callback and
writer scopes keep reusing their vector capacity. Late callbacks still propagate
captured families and sticky failure state, so a caller cannot suppress a rejection
and commit a transaction's earlier changes.

Four subprocess regressions cover an owner registered before its first
`Store::snapshot`, active and nested callback restrictions, a writer retained across
bookkeeping cleanup, and a captured property view that keeps its graph selection.
The first case aborts against the earlier implementation and exits normally after the
repair. Each rejection observation is checked outside the callback dispatcher. Tests
distinguish the family error from an unrelated callback panic. The 83 scalar,
aggregate and property tests pass, as do 100 repetitions of each
of the four destruction cases and strict Clippy on the core crate and all its targets.
This completes only the lifecycle acceptance under item 25.

Acceptance requires late snapshots to work while active and nested callbacks retain
their captured-view restrictions and reject a snapshot from the wrong family.
Destroying the cleanup sentinel must not clear an active writer or silently bypass
the family checks.

### Panic payloads during dispatch

This section records roadmap item 1212. Every call into a registered Rust extension now
handles a panic in the same way. These calls are the scalar batch call, the creation,
add and finalization of an aggregate, the open and next calls of a property function,
and the destruction of accumulators and streams. Dispatch previously dropped the caught
payload, so a payload whose own destructor panicked unwound out of the query instead of
producing an error.

The shared `catch_callback` helper in `sparql/extensions.rs` frees the string messages
that `panic!` produces and leaks any other payload without running its destructor. The
query fails with an execution error that names the kind of callback and never includes
the payload. An application that repeatedly raises custom payloads with `panic_any`
therefore loses the memory of each one, which is the cost of not running a destructor
that could unwind again.

Two cases remain outside the boundary. A destructor that panics while the callback is
already unwinding aborts the process under Rust's own rules, and builds with
`panic = "abort"` contain no panic. The Python and Node.js bindings register no
application callbacks. Those of the JVM binding are called inside the same boundary, and
a Java exception reaches it as an error and not as a panic.

`query_extensions.rs`, `query_aggregates.rs` and `query_properties.rs` raise a payload
whose destructor panics at each of these calls and check the returned error. The
property test covers eager queries, cursors and updates, and checks that the opened
stream is destroyed once and that a failed update leaves no changes.

### Roadmap follow-ups

#### Developer ecosystem and UI workstream

These phases belong to [ROADMAP](../ROADMAP.md) item 468, the developer ecosystem and UI workstream. Each phase gets its own numbered item when it is ready to start.

**Persistent sandboxed server-side UDFs.** Register functions per dataset in a WASM sandbox and deploy them without recompiling. Rust registries are per query, item 25 adds dynamic dispatch and item 69 adds js: functions, which G06 excluded as a sandboxing problem. It depends on items 25 and 69.

**Plugin API.** Load plugins for functions, SERVICE executors, endpoints and index types as WASM components or dylibs. There is no general server plugin interface (`COMPARISON.md`:40,51). It depends on items 25 and 60.
