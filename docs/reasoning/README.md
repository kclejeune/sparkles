---
description: Incremental RDFS, OWL 2 RL, Jena rules and Datalog, query-time RDFS and OWL 2 QL rewriting, demand derivation, and derivation explanations.
---

# Reasoning and validation

Sparkles derives facts through materialized rule closures, Fuseki-compatible RDFS on read, query-time demand derivation, and OWL 2 QL query rewriting ([capability matrix](../CAPABILITIES.md#capability-status)). Rule-based reasoning, explanations, and entailment diffs are documented here. Companion guides cover [OWL 2 classification and ROBOT](owl-classification.md), [SHACL, ShEx, write guards, and schema discovery](validation.md), and [reasoning architecture and optimizations](optimizations.md).

![Reasoning and validation overview spanning RDFS-on-read, demand/QL, materialization, OWL 2 classification, and SHACL/ShEx](../images/reasoning-overview.svg)

## Choosing a reasoning mode

Stored materialization, query-time derivation, and query rewriting trade write cost, memory, and query latency against each other. When does each mode execute relative to writes and queries?

```mermaid
flowchart TD
    data["Asserted data"] --> mat["Rule closure refresh<br/>(rdfs, owl-rl, Jena, Datalog)"]
    mat --> inf["urn:x-sparkles:inferred"]
    inf --> ans["Query answers"]
    data --> rdfs["RDFS on read<br/>(schema overlay)"]
    data --> demand["Demand derivation<br/>(pattern-scoped rules)"]
    data --> ql["OWL 2 QL rewriting<br/>(union over asserted data)"]
    rdfs --> ans
    demand --> ans
    ql --> ans
```

Materialization pays inference cost during writes for fast repeated reads, while the three query-time modes skip stored closures and read asserted data directly.

| Mode | When inference runs | Best fit |
|---|---|---|
| Materialized (`rdfs`, `owl-rl`, Jena, Datalog) | At refresh or after commits. | Read-heavy workloads over cached rule closures. |
| RDFS on read | At query time against a schema graph or Turtle file. | Fuseki-compatible RDFS overlays without write cost. |
| Query-time demand | During execution for needed patterns only. | Ad-hoc queries, restricted views, backward rules, write-heavy stores. |
| OWL 2 QL rewriting | At query time, by rewriting basic graph patterns. | Ontology-based data access with existential queries. |

## Reasoning from the command line

Sparkles provides a unified reasoning command for materialization, OWL classification, OWL 2 QL conformance checks, reasoned queries, status inspection, diagnostics, explanations, entailment diffs, and cleanup against the same database or server.

```sh
sparkles reason run --loc db --profile rl
sparkles reason classify schema.ofn --profile el --format json
sparkles reason query --loc db --profile owl-ql 'ASK { ?x a <urn:Person> }'
```

- **Automatic profile selection:** running materialization without an explicit profile inspects the input graphs and picks `rdfs-simple`, `rdfs`, or `owl-rl`. Explicit profiles also accept `shacl-af` and custom Jena or Datalog rule files.
- **Classification and QL checks:** choosing the EL or DL profile classifies an ontology from a file, store, or server. The `classify` subcommand defaults to the tiered classifier, and `dl-query` evaluates a class expression. Choosing QL checks OWL 2 QL conformance without storing inferences, because QL rewriting runs during queries.
- **Query mode selection:** reasoned queries select a profile automatically by default. Specifying a profile or rule file switches to demand reasoning unless the mode is overridden. Materialized mode reads stored inferences, and local RDFS-on-read keeps stored inferences while using the default graph as the schema unless another schema source is supplied.

The [CLI reference](../reference/cli.md) lists all flags, targeting rules, and exit codes.

## Reasoning, validation and schema

Sparkles applies rule-based inference at write time or query time while keeping derived triples logically separate from asserted facts.

### Reasoning

#### Materialization and incremental maintenance

Materialization computes RDFS, OWL 2 RL, Jena forward rules, and Datalog closures over compressed indexes ([HTTP API](../reference/http-api.md), [OWL 2 RL and QL benchmarks](../benchmarks/owl-rl-ql.md)). Automatic profile selection inspects the input graphs per snapshot and picks simple RDFS, RDFS, or OWL 2 RL, while `promotionCeiling` caps upward promotion on later refreshes ([reasoning status API](../API.md#reasoning-status-and-diagnostics)).

```sh
curl -X POST http://localhost:3030/$/reason/ds \
  -H 'Content-Type: application/json' \
  -d '{"profile":"owl-rl"}'

sparkles infer run --loc db --profile owl-rl --check
```

Derived triples are stored separately in `urn:x-sparkles:inferred`. Materialization runs in parallel and enforces memory and derived-triple limits, defaulting to 50 million derived triples. Later commits update the closure incrementally when the rule program is monotonic and the commit delta stays within bounds, or refresh automatically when auto-reasoning is enabled. Non-monotonic rules, blank-node creation, derived RDF lists, multi-graph list edits, input-graph changes, or large deletions trigger a full recomputation.

The automatic refresh worker listens for commits on each open dataset and reconciles the catalog at startup and every minute. Pending runs wait until the debounce interval or maximum delay expires. A yielding run selects the automatic profile and checks explicit OWL RL inputs on a pinned snapshot, invalidating that work if the snapshot changes.

After three conflicts or sustained writes through the maximum delay, the worker selects inputs under the writer, sharing the writer transaction between rule evaluation and graph replacement. The task records its writer transaction time in nanoseconds in `writerHoldNanos`. Authority and configuration are rechecked before each import fetch, inside the transaction that publishes that import, after waiting for the writer, and before opening the source.

With graph storage, status checks and automatic reasoning inspect every commit between materialization and the requested snapshot. A change to a watched named graph marks the materialization stale even if a later commit reverses it, while changes to unrelated graphs leave it fresh. If intervening history cannot be verified, the store treats the materialization as stale.

Materialization follows `owl:imports` through Jena location maps with crash-safe provenance journals ([import controls API](../API.md#input-graphs-and-imports)). Status responses and the `Sparkles-Inferences` header report freshness, and diagnostics run 19 inconsistency checks. See [reasoning architecture and optimizations](optimizations.md) for index structures, equality handling, and sampled rule-body planning.

#### Separate storage for derived triples

Graph storage writes derived triples into the database by default. Layered storage keeps the same virtual graph name while reading a separate index with canonical equality classes.

```sh
sparkles infer run --loc db --profile owl-rl --storage layer
```

The HTTP API selects the same mode with `"storage":"layer"`. Status reports the active storage mode, and reruns preserve it. Clear existing inferences before switching storage modes. Writes to the active virtual graph fail with `derived-graph`.

A layer belongs to one snapshot. A later write, compaction, or restore can leave it unavailable, causing status to report stale inferences until a refresh. Automatic reasoning evaluates on demand when the selected snapshot lacks a readable layer, even with stale reads enabled. Clones and backups omit the layer, while a pinned reader keeps its image. Restricted reads exclude the layer except when the evidence read contract verifies each inference under `reviewedOnly`, and demand reasoning can evaluate from the caller's visible premises.

Class members expand on read, so the logical graph can exceed the facts held during evaluation. A bound query selects members before expanding other positions. Standard OWL RL rules omit reflexive equality unless another rule or assertion supplies it; `Profile::owl_rl_reflexive()` adds reflexive equality for RDF resources. A warm incremental cache maintains explicit links across class splits and merges. Programs that derive equality may require expanded proofs.

SHACL-AF, generated default geometries, and signed inference deltas require graph storage. The indexes for explicit `spk:vectorSearch` and full-text search cover only asserted triples in the base and delta. Spatial queries on a layered snapshot scan visible triples instead of using the spatial index.

#### DL-safe SWRL rules

The OWL 2 RL profile reads RDF rules typed as `swrl:Imp` from selected input graphs and resolved imports, and automatic profile selection recognizes the same rule type. Query-time execution reads only rules visible to the caller. These rules join the OWL RL fixpoint alongside inverse properties, transitive properties, and property chains. An equality inferred by a rule can join two ends of a property chain so another rule detects a cycle.

- **Variable and literal binding:** individual variables bind to IRIs, including named aliases of blank nodes. The atom `owl:Thing(?x)` matches named individuals with an asserted or derived `rdf:type owl:Thing` triple. Data properties bind literals, and repeated data variables or literal constants match by OWL value, including equal integer and decimal values. Equality tests on ill-typed literals are refused even when both arguments share the same spelling.
- **Built-ins and ranges:** built-in calls reuse the DL classifier's comparisons, arithmetic, and string operations. Functions such as `swrlb:add` place the result argument first. Queries for a computed result match its exact RDF term, and data ranges test concrete values.
- **Accepted fragment and limits:** the forward program accepts named classes and datatypes, object and data properties, inverse object properties, same and different individuals, and supported `swrlb` calls. Each rule requires a nonempty assertion head and a binding for every equality component. Unsafe rules, unsupported expressions, undecidable built-ins, and rules exceeding 256 head atoms, 256 body clauses (including guards), or 128 arguments per call are refused. The DL classifier handles open-world consistency and reports its own completeness.
- **Refresh and memory behavior:** a refresh rebuilds the closure whenever the program depends on RDF rules, and an incremental-only refresh reports a rule blocker. Query sessions compile these rules against the current snapshot and bypass shared derived tables. Rule parsing, compilation, and evaluation charge the run's memory budget.

#### Query-time reasoning and Datalog rules

Disabling reasoning per request turns off both the inferred-graph overlay and RDFS on read, so a union default graph contains only the other visible named graphs. Omitting the parameter follows the dataset's current mode, including for historical queries. The [server lock](../API.md#automatic-choice) protects the stored mode and profile while allowing individual queries to override the mode.

The reasoning handle in Python, Java, and Node.js reads and replaces the query policy with `query_setting()` and `set_query_setting()` (or camelCase in Java and Node.js). Passing `None` or `null` clears the policy. Without a configured mode, Python and Jena opt in to materialized inferences while Node.js and HTTP include a recorded materialization by default.

Query-time modes evaluate rules or rewrite queries without storing a materialized closure. Modes are selectable through HTTP, CLI, MCP, Rust `ReasoningMode`, Fuseki `jr:ruleMode`, or the [Query UI selector](../visualization/explore-and-query.md#reasoning-selector).

- **Ontology policies and import controls:** materialization accepts Jena ontology policy RDF from a file or inline `ontPolicy`. [Import controls](../API.md#input-graphs-and-imports) skip individual imports and bound traversal. The dataset panel loads both settings from the last run and accepts edits before materialization.
- **RDFS on read:** Fuseki-compatible RDFS expansion runs over an uploaded schema or named graph ([RDFS on read API](../API.md#rdfs-on-read)). Repeated paths, `DESCRIBE`, and Graph Store reads include derived triples. Graph Store checks read access on a schema graph and includes it in the export licence check. Per-request `rdfs=false` disables the overlay.
- **Demand derivation:** demand mode derives only the RDFS, OWL 2 RL, or Jena backward-rule facts each query pattern needs, honoring caller graph and triple restrictions ([query-time reasoning API](../API.md#query-time-reasoning)). Auto mode reads a fresh materialization when available and falls back to demand otherwise. Derived tables charge the query memory pool and cache across unrelated commits within a configurable limit (256 MiB default, 64 MiB on the small memory profile, `0` disables).
- **OWL 2 QL rewriting:** QL rewriting turns basic graph patterns over named graphs into unions over asserted facts, supporting reflexive properties, `owl:Thing` left-hand inclusions, and datatype existentials, falling back to QL demand past `budget.maxUnion` ([OWL 2 QL API](../API.md#owl-2-ql-rewriting)). Automatic profile selection evaluates OWL 2 QL alongside simple RDFS, RDFS, and OWL 2 RL ([automatic choice API](../API.md#automatic-choice)).

For positive rules with stable demand seeds, the next query advances a cached table through intervening inserts and deletes. Intermediate facts and proof records share the cache limit. Masked requests derive from the caller's visible inputs. Eviction, changed rules, changed seeds, or a memory refusal during restoration can require a fresh derivation. The Rust `why_demand` function withholds witnesses for `owl-ql` because compiled rules omit the supporting ontology statements.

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

![Query editor options popover running Demand reasoning with the RDFS profile and reporting 322 derived facts](../images/query-reasoning.png)

A rule file that starts with `@hybrid jena .` keeps nested backward rules for query time. Without it, they are materialized. Rule files also support `.decl` Datalog relations, stratified negation, `head :- body.` clauses, and wildcards.

Declared relations remain internal, negation-free programs maintain incrementally, and relation facts cap at four times the inferred-triple limit during materialization (while query-time `maxDerived` counts triples and relation facts together).

```text
.decl chain(x, h, rest, y)
chain(?x, ?h, ?r, ?y) :- (?h owl:propertyChainAxiom ?l), (?l rdf:first ?p), (?l rdf:rest ?r), (?x ?p ?y).
chain(?x, ?h, ?r2, ?z) :- chain(?x, ?h, ?r, ?y), (?r rdf:first ?p), (?r rdf:rest ?r2), (?y ?p ?z).
(?x ?h ?y) :- chain(?x, ?h, rdf:nil, ?y).
```

#### Explanations, entailment diffs, and justifications

Explanations return derivation trees across materialized, RDFS-on-read, and demand modes ([explanations API](../API.md#explanations)). Requesting `whyNot` mode lists blocked rules and missing premises for a non-entailed triple. The CLI example assumes `ex:` is a declared dataset prefix for `<https://example.org/>`, or accepts full IRIs.

```sh
curl -X POST http://localhost:3030/$/reason/ds/explain \
  -H 'Content-Type: application/json' \
  -d '{"triple":{"s":{"type":"uri","value":"https://example.org/alice"},"p":{"type":"uri","value":"http://www.w3.org/1999/02/22-rdf-syntax-ns#type"},"o":{"type":"uri","value":"https://example.org/Employee"}},"mode":"why","maxTrees":3}'

sparkles infer --loc db --why 'ex:alice a ex:Employee'
```

![Explore graph highlighting inferred edges with a derivation tree tracing Alice Ng from ex:Manager through ex:Employee to ex:Person](../images/explore-why.png)

Entailment diffs compare commits or branches under one rule program, including write and merge previews ([entailment diffs API](../API.md#entailment-diffs)). The UI shows the diff of a pending write beside its facts and shape results in the [consequence drawer](../USAGE.md#review-the-consequences-of-a-write). Minimal justifications explain inconsistencies and unsatisfiable classes ([minimal justifications API](../API.md#minimal-justifications)). Enabling `ReasonOptions::witnesses` retains minimal input-quad witnesses in memory at added runtime cost ([reasoning benchmarks](../benchmarks/reasoning/RESULTS.md#reasoner-witnesses)).

The Rust evidence read contract applies `reviewedOnly` to both graph and layer storage. Each inferred fact requires a complete proof whose asserted leaves are visible, live accepted projections. A named review policy selects its output graph; otherwise all visible review outputs qualify. An alternative proof can keep a fact visible after another loses support. Missing or truncated provenance and an unactivated evidence profile hide inferred facts. A hidden SWRL rule disables flattened witnesses and excludes proofs that use data-sourced rules.

Witness memory counts spare node and support slots and physical hash buckets retained after deletion. Growth must fit both allocations during a move, so a tight `max_memory` limit can refuse a run even when the final table alone would fit. A budgeted incremental run requesting witnesses also reserves a working copy of the previous closure so a refusal can restore its proofs.

## Closure and memory limits

For a directed cycle, the reasoner follows each node's unique successor and verifies that the first return to the start visits every node, then emits missing pairs in bounded batches. Other inputs use the general component algorithm. Both paths reserve scratch memory and check cancellation.

An explicit memory parent bounds a reasoning run across its workers. Standalone runs without a parent or explicit ceiling default to 70% of visible memory capacity, falling back to a 512 MiB estimate when capacity is unknown. The `SPARKLES_REASONER_MAX_MEMORY` environment variable sets a standalone limit in bytes; zero disables the automatic limit.

## Configuration and usage

- **Interfaces:** [HTTP API reference](../reference/http-api.md), [CLI reference](../reference/cli.md), and [environment variables](../ENVIRONMENT.md).
- **Reasoning contracts:** [input graphs and imports](../API.md#input-graphs-and-imports), [RDFS on read](../API.md#rdfs-on-read), [query-time reasoning](../API.md#query-time-reasoning), [explanations](../API.md#explanations), and [entailment diffs](../API.md#entailment-diffs).
- **Related guides:** [reasoning optimizations](optimizations.md), [OWL 2 classification](owl-classification.md), and [validation](validation.md).
