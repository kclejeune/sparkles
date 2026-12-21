---
description: Incremental RDFS, OWL 2 RL, Jena rules and Datalog, query-time RDFS and OWL 2 QL rewriting, demand derivation, and derivation explanations.
---

# Reasoning and validation

Sparkles derives facts through materialized rule closures, Fuseki-compatible RDFS on read, query-time demand derivation, and OWL 2 QL query rewriting ([capability matrix](../CAPABILITIES.md#capability-status)). This guide covers rule-based reasoning, explanations, and entailment diffs, while companion guides cover [OWL 2 classification and ROBOT](owl-classification.md), [SHACL, ShEx, write guards, and schema discovery](validation.md), and [reasoning architecture and optimizations](optimizations.md).

![Reasoning and validation overview spanning RDFS-on-read, demand/QL, materialization, OWL 2 classification, and SHACL/ShEx](../images/reasoning-overview.svg)

## Closure and memory limits

For a directed cycle, the reasoner follows the unique successor of each node
and checks that the first return to the start visits every node. It then
emits missing pairs in bounded batches. Other inputs use the general component
algorithm. Both paths reserve scratch memory and check cancellation.

An explicit memory parent bounds a reasoning run across its workers. Standalone
runs without a parent or an explicit ceiling default to 70% of visible memory
capacity. Unknown capacity uses a 512 MiB estimate. The environment variable
`SPARKLES_REASONER_MAX_MEMORY` sets a standalone limit in bytes. Zero disables
that automatic limit.

## Reasoning from the command line

`sparkles reason run --loc db` selects a materialization profile automatically.
An explicit `--profile` selects `rdfs-simple`, `rdfs`, `owl-rl` or `shacl-af`.
`--rules FILE` supplies Jena or Datalog rules. The local commands `status`,
`diagnostics`, `explain`, `diff` and `clear` use the same database as `infer`.

With `--profile el` or `--profile dl`, `run` classifies an ontology from a file,
a database or a server. `classify` defaults to the tiered classifier and
`dl-query` evaluates a class expression. `run --profile ql` checks OWL 2 QL
conformance without writing inferences. QL rewriting runs during SPARQL queries.

```sh
sparkles reason run --loc db --profile rl
sparkles reason classify schema.ofn --profile el --format json
sparkles reason query --loc db --profile owl-ql 'ASK { ?x a <urn:Person> }'
```

`reason query` selects a profile automatically by default. An explicit profile
or rule file selects demand reasoning unless `--reasoning` sets the mode.
`--reasoning materialized` reads stored inferences. For local RDFS on read,
`--reasoning rdfs` keeps stored inferences and uses the default graph as
schema unless `--rdfs` or `--rdfs-graph` supplies one.

## Choosing a reasoning mode

Sparkles separates stored materialization from query-time derivation and rewriting so each workload chooses its own balance of write cost, memory, and query latency.

| Mode | When inference runs | Best fit |
|---|---|---|
| **Materialized (`rdfs`, `owl-rl`, Jena, Datalog)** | At refresh time or after commits via `--auto-reason`, maintained incrementally in `urn:x-sparkles:inferred`. | Read-heavy workloads that need fast cached queries over RDFS, OWL 2 RL, Jena, or Datalog closures. |
| **RDFS on read (`/$/rdfs/{ds}`, `--rdfs`)** | At query time against a configured schema graph or uploaded Turtle file with zero write cost. | Fuseki-compatible RDFS deployments migrating from `--rdfs` or `ja:DatasetRDFS`. |
| **Query-time demand (`reasoning=demand`)** | On the fly during query execution for only the facts a query's patterns need. | Ad-hoc queries, caller-restricted views, Jena backward rules, or write-heavy datasets without stored closures. |
| **OWL 2 QL rewriting (`owl-ql`)** | Rewrites SPARQL basic graph patterns into unions over asserted data with no derived facts stored. | Ontology-based data access over OWL 2 QL schemas where existential queries stream directly from asserted graphs. |

## Reasoning, validation and schema

### Reasoning

#### Materialization and incremental maintenance

`sparkles-reasoner`, `POST /$/reason/{ds}`, and `sparkles infer run` materialize RDFS, OWL 2 RL, Jena forward rules, and Datalog closures over compressed indexes ([HTTP API](../reference/http-api.md), [OWL 2 RL and QL benchmarks](../benchmarks/owl-rl-ql.md)). Setting `profile: "auto"` inspects the input graphs and selects `rdfs-simple`, `rdfs`, or `owl-rl` per snapshot, while `promotionCeiling` caps upward promotion on subsequent refreshes ([API.md](../API.md#reasoning-status-and-diagnostics)).

```sh
curl -X POST http://localhost:3030/$/reason/ds \
  -H 'Content-Type: application/json' \
  -d '{"profile":"owl-rl"}'

sparkles infer run --loc db --profile owl-rl --check
```

Materialization stores only derived triples in `urn:x-sparkles:inferred`, runs in parallel under `--reason-threads`, and enforces derived-triple and memory limits (50 million derived triples by default). Subsequent commits update the closure incrementally when the rule program is monotonic and the commit delta stays within bounds, or refresh automatically under `--auto-reason` and `PUT /$/reason/{ds}/auto`. Non-monotonic rules, blank-node creation, derived RDF lists, multi-graph list edits, input-graph changes, or large deletions trigger a full recomputation.

The automatic refresh worker listens for commits on each open dataset and
reconciles the catalog at startup and every minute. It revisits pending runs
until the debounce interval or maximum delay expires. A yielding run selects
the automatic profile and checks explicit OWL RL inputs on a pinned snapshot.
A changed snapshot invalidates that work. After three conflicts or sustained
writes through the maximum delay, the worker selects inputs under the writer.
Rule evaluation and graph replacement share the writer transaction. The task
reports its own transaction’s writer time in nanoseconds in `writerHoldNanos`.
The worker rechecks authority and configuration before each import fetch
and again inside the transaction that publishes that import. Refreshes
repeat the check after waiting for the writer and before opening the source.

With graph storage, status and `reasoning=auto` check every commit between materialization and the requested snapshot. A change to a watched named graph makes the materialization stale even if a later commit reverses it. Changes to unrelated graphs leave it fresh. If the store cannot verify the intervening history, it treats the materialization as stale.

Materialization follows `owl:imports` through Jena location maps with crash-safe provenance journals ([API.md](../API.md#input-graphs-and-imports)). Dataset status at `GET /$/reason/{ds}` and the `Sparkles-Inferences` response header report freshness, and `GET /$/reason/{ds}/diagnostics` runs 19 inconsistency checks. See [reasoning architecture and optimizations](optimizations.md) for index structures, equality handling, and sampled rule-body planning.

#### Separate storage for derived triples

The default `storage=graph` stores derived triples in the database. With
`storage=layer`, the same graph name reads a separate index. The following
run uses canonical equality classes.

```sh
sparkles infer run --loc db --profile owl-rl --storage layer --equality representatives
```

The HTTP request accepts `"storage":"layer"` and
`"equality":"representatives"`. The alternative `"equality":"rules"`
evaluates explicit replacement rules. The status reports the selected
modes. Reruns preserve them. Clear the previous inferences before switching
storage. Writes to the active virtual graph fail with `derived-graph`.

The layer belongs to one snapshot. A later write, compaction or restore
can leave it unavailable. Status then reports stale inferences until a
refresh. Automatic reasoning evaluates on demand when the selected
snapshot lacks a readable layer, even with stale reads enabled. Clones
and backups omit the layer. A pinned reader keeps its image. Restricted
reads exclude the image except when the evidence read contract verifies
each inference under `reviewedOnly`. Demand reasoning can also use the
caller's visible premises.

Class members expand on reads, so the logical graph can exceed the number
of facts the engine held during evaluation. A bound query selects members
before expanding the other positions. The ordinary OWL RL rules omit
reflexive equality unless another rule or assertion supplies it.
`Profile::owl_rl_reflexive()` adds reflexive equality for RDF resources.
A warm incremental cache can maintain explicit links across class splits
and merges. Programs that derive equality may require expanded proofs.
SHACL-AF, generated default geometries and signed
inference deltas require graph storage.
The indexes for explicit `spk:vectorSearch` and full-text search cover
only asserted triples in the base and delta. Spatial queries on a layered
snapshot scan visible triples instead of using the spatial index.

#### DL-safe SWRL rules

The `owl-rl` profile reads RDF rules typed as `swrl:Imp` from the selected input
graphs and their resolved imports. Automatic profile selection recognizes the
same rule type. A query reads only rules visible to its caller. The rules join
the OWL RL program, so a rule can derive an OML forward relation from a named
relation instance's source and target and another rule can use that relation.
Inverse properties, transitive properties and property chains participate in
the same fixpoint. For example, an equality inferred by a rule can join two
ends of a property chain and let another rule detect a cycle.

Individual variables bind to IRIs, including a named alias of a blank node.
The atom `owl:Thing(?x)` matches named individuals with an asserted or derived
`rdf:type owl:Thing` triple. Data properties bind literals. Repeated data
variables and literal constants match by OWL value, including equal integer
and decimal values. The run refuses an equality test on an ill-typed literal
even when both arguments have the same spelling.

Built-ins use the DL classifier's comparisons, arithmetic and string operations.
A function such as `swrlb:add` takes its result first. Queries for a computed
result match its exact RDF term. A data range tests a concrete value.

The forward program accepts named classes and datatypes, object and data
properties, inverse object properties, same and different individuals, and
supported `swrlb` calls. It requires a nonempty assertion head and a binding
for each equality component. It refuses unsafe rules, unsupported expressions,
undecidable built-ins and rules beyond its limits of 256 head atoms, 256 body
clauses including guards and 128 arguments per call. The DL classifier handles
open-world consistency and reports its own completeness.

A refresh rebuilds the closure when the program depends on RDF rules. An
incremental-only refresh reports a rule blocker. Query sessions compile these
rules against the current snapshot and bypass shared derived tables. Rule
parsing, compilation and evaluation count against the run's memory budget.

#### Query-time reasoning and Datalog rules

HTTP `reasoning=false` and Node `includeInferred: false` disable both the inferred graph overlay and RDFS on read. A union default graph then includes only the other visible named graphs. Omission follows the dataset's current mode, including for historical queries. The [server lock](../API.md#automatic-choice) protects the stored mode and profile while allowing individual queries to override the mode.

The reasoning handle reads and replaces the policy with `query_setting()` and `set_query_setting()` in Python and `querySetting()` and `setQuerySetting()` in Java and Node. Passing `None` or `null` clears the policy. Without a configured mode, Python and Jena opt in to materialized inferences while Node and HTTP include a recorded materialization by default.

Query-time modes evaluate rules or rewrite queries without maintaining a materialized closure. Select modes through HTTP `reasoning` and `reasoningProfile`, CLI `--reasoning` and `--profile`, MCP, Rust `ReasoningMode`, Fuseki `jr:ruleMode`, or the [Query UI selector](../visualization/explore-and-query.md#reasoning-selector).

- Materialization accepts Jena ontology policy RDF through `sparkles infer --ont-policy FILE` or the inline `ontPolicy` field. [Import controls](../API.md#input-graphs-and-imports) skip individual imports and bound traversal. The dataset panel loads both settings from the last run and accepts edits before materialization.
- `PUT /$/rdfs/{ds}`, `serve --rdfs`, and `query --rdfs` provide Fuseki-compatible RDFS on read over an uploaded schema or named graph ([API.md](../API.md#rdfs-on-read)). Repeated paths, DESCRIBE and Graph Store reads include derived triples. Graph Store requires read access to a schema graph and includes it in the export licence check. The request parameter `rdfs=false` disables this expansion.
- `reasoning=demand` derives only the RDFS, OWL 2 RL, or Jena backward-rule facts each query pattern needs, respecting caller graph and triple restrictions ([API.md](../API.md#query-time-reasoning)). `reasoning=auto` reads a fresh materialization when available and falls back to demand otherwise. Derived tables charge the query memory pool and cache across unrelated commits within `--derived-table-cache-mb` (256 MiB default, 64 MiB under `--memory-profile small`, `0` disables).
- `reasoningProfile=owl-ql` rewrites basic graph patterns over named graphs into unions over asserted facts, supporting reflexive properties, `owl:Thing` left-hand inclusions, and datatype existentials, and falling back to QL demand past `budget.maxUnion` ([API.md](../API.md#owl-2-ql-rewriting)). `reasoningProfile=auto` evaluates `owl-ql` alongside `rdfs-simple`, `rdfs`, and `owl-rl` ([API.md](../API.md#automatic-choice)).

For positive rules with stable demand seeds, the next query can advance a cached
table through intervening inserts and deletes. Intermediate facts and proof records
share the cache limit. A masked request derives from the caller's visible inputs.
Eviction, changed rules, changed seeds or a memory refusal during restoration
can require a fresh derivation. The Rust `why_demand` function withholds witnesses
for `owl-ql` because the compiled rules omit the supporting ontology statements.

```sh
curl -G http://localhost:3030/ds/sparql \
  --data-urlencode 'query=PREFIX ex: <https://example.org/> SELECT ?x { ?x a ex:Person }' \
  --data-urlencode 'reasoning=demand' \
  --data-urlencode 'reasoningProfile=owl-rl'

curl -G http://localhost:3030/ds/sparql \
  --data-urlencode 'query=PREFIX ex: <https://example.org/> ASK { ex:ann ex:teaches ?c }' \
  --data-urlencode 'reasoning=demand' \
  --data-urlencode 'reasoningProfile=owl-ql'

sparkles query --loc db --reasoning demand --profile owl-rl \
  'PREFIX ex: <https://example.org/> SELECT ?x { ?x a ex:Person }'
```

Rule files support `@hybrid jena .` for nested backward rules alongside `.decl` Datalog relations, stratified `not`, `head :- body.` clauses, and wildcards. Declared relations remain internal, negation-free programs maintain incrementally, and relation facts cap at four times the inferred-triple limit during materialization (while query-time `maxDerived` counts triples and relation facts together).

```text
.decl chain(x, h, rest, y)
chain(?x, ?h, ?r, ?y) :- (?h owl:propertyChainAxiom ?l), (?l rdf:first ?p), (?l rdf:rest ?r), (?x ?p ?y).
chain(?x, ?h, ?r2, ?z) :- chain(?x, ?h, ?r, ?y), (?r rdf:first ?p), (?r rdf:rest ?r2), (?y ?p ?z).
(?x ?h ?y) :- chain(?x, ?h, rdf:nil, ?y).
```

#### Explanations, entailment diffs, and justifications

`POST /$/reason/{ds}/explain` and `sparkles infer --why` return derivation trees across materialized, RDFS-on-read, and demand modes, and `mode: "whyNot"` lists blocked rules and missing premises for a non-entailed triple ([API.md](../API.md#explanations)). The CLI example below assumes `ex:` is a declared dataset prefix for `<https://example.org/>` (or accepts full IRIs).

```sh
curl -X POST http://localhost:3030/$/reason/ds/explain \
  -H 'Content-Type: application/json' \
  -d '{"triple":{"s":{"type":"uri","value":"https://example.org/alice"},"p":{"type":"uri","value":"http://www.w3.org/1999/02/22-rdf-syntax-ns#type"},"o":{"type":"uri","value":"https://example.org/Employee"}},"mode":"why","maxTrees":3}'

sparkles infer --loc db --why 'ex:alice a ex:Employee'
```

Entailment diffs (`GET /$/reason/{ds}/diff`) compare commits or branches under one rule program, including write and merge previews ([API.md](../API.md#entailment-diffs)). Minimal justifications (`POST /$/reason/{ds}/justify`) explain inconsistencies and unsatisfiable classes ([API.md](../API.md#minimal-justifications)). Enabling `ReasonOptions::witnesses` retains minimal input-quad witnesses in memory at additional runtime cost ([reasoning benchmarks](../benchmarks/reasoning/RESULTS.md#reasoner-witnesses)).

The Rust evidence read contract applies `reviewedOnly` to both graph and layer
storage. Each inferred fact needs a complete proof whose asserted leaves
are visible, live accepted projections. A named review policy selects its
output graph. Otherwise all visible review outputs qualify. An alternative
proof can keep a fact visible after another loses support. Missing or
truncated provenance and an unactivated evidence profile hide inferred facts.
A hidden SWRL rule disables flattened witnesses and excludes proofs that use
data-sourced rules.

Witness memory counts spare node and support slots and the physical hash
buckets retained after deletion. Growth must fit both allocations during
a move. A tight `max_memory` limit can therefore refuse a run even when
the final table alone would fit. A budgeted incremental run that requests
witnesses also reserves a working copy of the previous closure so that a
refusal can restore its proofs.

## Configuration and usage

Detailed route schemas, CLI flags, and tuning knobs live in [HTTP API](../reference/http-api.md), [CLI reference](../reference/cli.md), [Input graphs](../API.md#input-graphs-and-imports), [RDFS on read](../API.md#rdfs-on-read), [Query-time reasoning](../API.md#query-time-reasoning), [Explanations](../API.md#explanations), [Entailment diffs](../API.md#entailment-diffs), [Reasoning optimizations](optimizations.md), [OWL 2 classification](owl-classification.md), and [Validation](validation.md).
