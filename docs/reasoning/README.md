---
description: Incremental RDFS, OWL 2 RL, Jena rules and Datalog, query-time RDFS and OWL 2 QL rewriting, demand derivation, and derivation explanations.
---

# Reasoning and validation

Sparkles derives implicit facts without mutating asserted graphs. Workloads materialize closures for repeated reads, derive facts on demand at query time, or rewrite queries directly over stored triples. Companion guides cover [OWL 2 classification](owl-classification.md), [SHACL, ShEx, and write guards](validation.md), and [reasoning optimizations](optimizations.md).

## Choosing a reasoning mode

Modes trade write cost, memory, and query latency based on read frequency and update rate.

```mermaid
flowchart TD
    data["Asserted data"] --> mat["Rule closure refresh"]
    mat --> inf["urn:x-sparkles:inferred"]
    inf --> ans["Query answers"]
    data --> rdfs["RDFS on read overlay"]
    data --> demand["Demand derivation"]
    data --> ql["OWL 2 QL rewriting"]
    rdfs --> ans
    demand --> ans
    ql --> ans
```

Materialization pays inference cost at refresh time for fast reads. Query-time modes store no closure and read asserted data directly.

| Mode | When it runs | Fit |
|---|---|---|
| Materialized (RDFS, OWL 2 RL, Jena, Datalog) | At refresh or post-commit. | Read-heavy workloads over cached closures. |
| RDFS on read | Query time over a schema graph or file. | Fuseki-compatible RDFS overlays without write cost. |
| Query-time demand | Execution time for needed patterns only. | Ad-hoc queries, restricted views, backward rules, heavy writes. |
| OWL 2 QL rewriting | Query time via union rewrites. | Existential queries over asserted data. |

To inspect OWL classification and SHACL validation without CLI setup, start `sparkles serve` and open [http://localhost:3030/ui/datasets?demo=bio-demo](http://localhost:3030/ui/datasets?demo=bio-demo) (source builds need the optional UI build).

## Reasoning from the command line

The unified CLI handles materialization, classification, OWL 2 QL conformance checks, reasoned queries, status, diagnostics, explanations, entailment diffs, and cleanup against a local store or server ([CLI reference](../reference/cli.md), [HTTP API](../reference/http-api.md)).

```sh
sparkles reason run --loc db --profile rl
sparkles reason classify schema.ofn --profile el --format json
sparkles reason query --loc db --profile owl-ql 'ASK { ?x a <urn:Person> }'
```

Without an explicit profile, materialization inspects snapshots and picks simple RDFS, RDFS, or OWL 2 RL; `promotionCeiling` caps upward promotion. Explicit profiles add SHACL-AF and custom Jena or Datalog rules. Classification defaults to the tiered OWL classifier, and QL checks conformance without storing inferences.

## Reasoning, validation and schema

### Reasoning

Rule inference lives in `sparkles-reasoner` and keeps derived triples separate from asserted facts.

#### Materialization and incremental maintenance

Materialization computes parallel closures over compressed indexes, defaulting to a 50 million derived-triple limit ([status API](../API.md#reasoning-status-and-diagnostics), [OWL 2 RL/QL benchmarks](../benchmarks/owl-rl-ql.md)).

```sh
curl -X POST http://localhost:3030/$/reason/ds \
  -H 'Content-Type: application/json' \
  -d '{"profile":"owl-rl"}'

sparkles infer run --loc db --profile owl-rl --check
```

Derived triples reside in `urn:x-sparkles:inferred`. Status responses and `Sparkles-Inferences` report freshness, `owl:imports` follow Jena location maps with crash-safe journals ([imports API](../API.md#input-graphs-and-imports)), and diagnostics run 19 inconsistency checks. See [optimizations](optimizations.md) for equality, closure, and rule-planning internals.

```mermaid
stateDiagram-v2
    [*] --> Fresh: Closure built
    Fresh --> Check: Commit lands
    Check --> Fresh: Unrelated graph
    Check --> Stale: Watched graph changed
    Stale --> Debounce: Auto-reasoning on
    Debounce --> Yielding: Snapshot pinned
    Yielding --> Stale: Conflict (up to 3)
    Yielding --> Locked: 3 conflicts or max delay
    Yielding --> Update: Snapshot stable
    Locked --> Update: Writer tx held
    Update --> Incremental: Monotonic and small delta
    Update --> Full: Non-monotonic, list, blank node, input graph, or large delete
    Incremental --> Fresh: Replace inferred state
    Full --> Fresh: Replace inferred state
```

The auto-refresh worker reconciles the catalog at startup and every minute. After three conflicts or sustained writes through the maximum delay, it shares the writer transaction across evaluation and replacement, reporting `writerHoldNanos`. Authority and configuration are rechecked before each import fetch, inside the import publish transaction, after writer wait, and before source open.

On graph storage, edits to a watched named graph mark the closure stale even if reversed later; unverifiable history also reports stale. Directed cycles take a bounded-batch unique-successor path; other inputs use the general component algorithm.

#### Separate storage for derived triples

Layered storage (`--storage layer` or `"storage":"layer"`) keeps the same virtual graph name backed by a separate canonical-equality index.

```sh
sparkles infer run --loc db --profile owl-rl --storage layer
```

Clear existing inferences before switching modes; writes to the active virtual graph fail with `derived-graph`. Layers bind to one snapshot, so writes, compactions, or restores mark them stale. Auto-reasoning falls back to demand when no readable layer exists, and clones and backups omit layers.

- **Expansion and equality:** class members expand on read, so the logical graph can exceed stored facts. Standard OWL RL omits reflexive equality unless `Profile::owl_rl_reflexive()` is selected.
- **Restricted reads:** callers with restrictions exclude the layer unless the evidence contract verifies proofs under `reviewedOnly`. Demand reasoning evaluates from visible premises instead.
- **Exclusions:** SHACL-AF, generated default geometries, and signed inference deltas require graph storage. Vector and text indexes cover asserted triples only; spatial queries over a layer scan visible triples.

#### DL-safe SWRL rules

OWL 2 RL loads `swrl:Imp` RDF rules from selected input graphs and resolved imports (caller-visible only at query time). Rules join the OWL RL fixpoint alongside inverse, transitive, and chain properties, including cycles via inferred equalities.

- **Binding and built-ins:** individual variables bind IRIs and named blank-node aliases; `owl:Thing(?x)` matches asserted or derived named individuals. Data variables match by OWL value (ill-typed literals refused), and `swrlb:` built-ins put the result argument first.
- **Limits and refresh:** rules require a nonempty assertion head, bound equality components, at most 256 head atoms, 256 body clauses, and 128 call arguments. Unsafe or unsupported constructs are refused. RDF rules force full rebuilds (incremental-only reports a blocker), and query sessions bypass shared derived tables while charging the run budget.

#### Query-time reasoning and Datalog rules

Query-time modes run per request without storing closures across HTTP, CLI, MCP, Rust, Fuseki `jr:ruleMode`, and the [Query UI selector](../visualization/explore-and-query.md#reasoning-selector). Disabling reasoning turns off both the inferred overlay and RDFS on read; omitting it follows the dataset mode, including on historical reads. The [server lock](../API.md#automatic-choice) freezes stored mode and profile while permitting per-query overrides.

Python, Java, and Node.js read and update query policy via `query_setting()` and `set_query_setting()` (camelCase in Java and Node.js). Without a configured mode, Python and Jena opt in to materialized facts, while Node.js and HTTP include recorded materialization by default.

- **RDFS on read:** Fuseki-compatible expansion over an uploaded schema or named graph ([API](../API.md#rdfs-on-read)). Repeated paths, `DESCRIBE`, and Graph Store reads include derived triples and check schema-graph read access and export licences. `rdfs=false` disables it.
- **Demand derivation:** derives RDFS, OWL 2 RL, or backward Jena facts needed by each pattern under caller restrictions ([API](../API.md#query-time-reasoning)). Auto mode reads fresh materializations and otherwise falls back to demand. Derived tables cache across unrelated commits (256 MiB default, 64 MiB small profile, `0` disables); positive stable-seed programs advance incrementally across inserts and deletes.
- **OWL 2 QL rewriting:** rewrites named-graph basic graph patterns into asserted unions covering reflexive properties, `owl:Thing` left-hand inclusions, and datatype existentials, falling back to demand past `budget.maxUnion` ([API](../API.md#owl-2-ql-rewriting)). Auto selection includes QL alongside simple RDFS, RDFS, and RL.
- **Ontology policies and imports:** materialization accepts Jena ontology policy RDF via file or `ontPolicy`, with [import controls](../API.md#input-graphs-and-imports) skipping imports and bounding traversal.

```sh
curl -G http://localhost:3030/ds/sparql \
  --data-urlencode 'query=PREFIX ex: <https://example.org/> SELECT ?x { ?x a ex:Person }' \
  --data-urlencode 'reasoning=demand' \
  --data-urlencode 'reasoningProfile=owl-rl'

sparkles query --loc db --reasoning demand --profile owl-ql \
  'PREFIX ex: <https://example.org/> ASK { ex:ann ex:teaches ?c }'
```

![Query editor options popover running Demand reasoning with the RDFS profile and reporting 322 derived facts](../images/query-reasoning.png)

A `@hybrid jena .` header keeps nested backward rules at query time. Rule files also support `.decl` Datalog relations, stratified negation, `head :- body.`, and wildcards. Negation-free programs maintain incrementally; internal relation facts cap at four times the inferred-triple limit during materialization (query-time `maxDerived` counts both).

```text
.decl chain(x, h, rest, y)
chain(?x, ?h, ?r, ?y) :- (?h owl:propertyChainAxiom ?l), (?l rdf:first ?p), (?l rdf:rest ?r), (?x ?p ?y).
chain(?x, ?h, ?r2, ?z) :- chain(?x, ?h, ?r, ?y), (?r rdf:first ?p), (?r rdf:rest ?r2), (?y ?p ?z).
(?x ?h ?y) :- chain(?x, ?h, rdf:nil, ?y).
```

#### Explanations, entailment diffs, and justifications

Explanations return derivation trees across materialized, RDFS-on-read, and demand modes ([API](../API.md#explanations)). `whyNot` lists blocked rules and missing premises; `why_demand` omits witnesses for `owl-ql`.

```sh
curl -X POST http://localhost:3030/$/reason/ds/explain \
  -H 'Content-Type: application/json' \
  -d '{"triple":{"s":{"type":"uri","value":"https://example.org/alice"},"p":{"type":"uri","value":"http://www.w3.org/1999/02/22-rdf-syntax-ns#type"},"o":{"type":"uri","value":"https://example.org/Employee"}},"mode":"why","maxTrees":3}'

sparkles infer --loc db --why 'ex:alice a ex:Employee'
```

![Explore graph highlighting inferred edges with a derivation tree tracing Alice Ng from ex:Manager through ex:Employee to ex:Person](../images/explore-why.png)

Entailment diffs compare commits or branches under one program, including write and merge previews in the [consequence drawer](../USAGE.md#review-the-consequences-of-a-write) ([API](../API.md#entailment-diffs)). A fresh materialization of the first state lets a comparison evaluate the rules over the changes alone. Minimal justifications explain inconsistencies and unsatisfiable classes ([API](../API.md#minimal-justifications)).

`ReasonOptions::witnesses` retains minimal input-quad witnesses at added runtime cost ([benchmarks](../benchmarks/reasoning/RESULTS.md#reasoner-witnesses)). Memory accounting includes spare slots and hash buckets; growth fits both allocations, and budgeted incremental runs reserve a working copy for rollback. Under the Rust `reviewedOnly` evidence contract, each inferred fact needs a complete proof over visible live accepted leaves (missing/truncated proofs or hidden SWRL rules hide dependent facts).

## Memory limits

An explicit parent bounds a run across workers. Standalone runs default to 70% of visible RAM (512 MiB fallback when unknown), overridden in bytes by `SPARKLES_REASONER_MAX_MEMORY` (`0` disables; [environment](../ENVIRONMENT.md)).

## Status and limits

| Area | Status | Current boundaries |
|---|---|---|
| Rule reasoning | Core complete | RDFS, OWL 2 RL, Jena, Datalog, layers, maintained demand, and QL rewriting. |
| Explanations | Partial | Trees, `whyNot`, diffs, and `reviewedOnly`; `why_empty` omits unbound targets. |

- **Datalog and compaction:** omits existential heads, standalone `?-` queries, generalized-fact proofs, and custom relations beside included OWL rules. History-less compaction forces a rebuild.
- **Query-time and provenance:** auto skips cost comparison, and demand invalidates per commit outside positive stable-seed programs. Witnesses rebuild on reload and may truncate under budget.
- **OWL 2 RL roster:** the [conformance suite](../DEVELOPMENT.md#conformance-suites) expects 97 of 102 verdicts per mode; four conclusions lack checkable axioms and one reflexive-property inference differs.
