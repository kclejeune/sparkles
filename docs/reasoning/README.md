---
description: Incremental RDFS, OWL 2 RL, Jena rules and Datalog, query-time RDFS and OWL 2 QL rewriting, demand derivation, and derivation explanations.
---

# Reasoning and validation

Sparkles can materialize inferred facts, rewrite queries using RDFS or OWL 2 QL,
or derive facts as a query runs. See the [capability matrix](../CAPABILITIES.md#capability-status)
to compare reasoning and validation options.

| Guide | Scope |
|---|---|
| This page | Incremental RDFS, OWL 2 RL, Jena, and Datalog materialization, RDFS on read, OWL 2 QL rewriting, demand derivation, explanations, and entailment diffs. |
| [OWL 2 ontologies, classification, and ROBOT](owl-classification.md) | OWL 2 axiom API, functional and Manchester syntax, native EL / Horn-SHIQ / bounded DL classification, kept reads, DL Query, ROBOT commands, and openCAESAR/OML. |
| [OWL 2 reasoning architecture and optimizations](optimizations.md) | How the rule engine, query rewriter and classifier reduce work, with measured effects on time, memory and coverage. |
| [SHACL, ShEx, write guards, and schema discovery](validation.md) | SHACL Core/SPARQL/1.2, SHACLC, SHACL-AF and SPIN rules, ShEx 2.2, incremental write guards, gate suites, and drafted shapes. |

The diagram below maps how query-time modes, incremental materialization, OWL 2 classification and validation operate over stored quads.

![Reasoning and validation overview spanning RDFS-on-read, demand derivation and OWL 2 QL, incremental materialization, OWL 2 classification, and SHACL 1.2 and ShEx 2.2 validation](../images/reasoning-overview.svg)

## Reasoning, validation and schema

Materialization stores derived facts for later queries. Demand derivation computes the facts a query needs as it runs.

### Reasoning

#### Materialization and incremental maintenance

| Area | Behavior and scale |
|---|---|
| Automatic materialization | [Automatic selection](../API.md#reasoning-status-and-diagnostics) with `profile: "auto"` chooses `rdfs-simple`, `rdfs` or `owl-rl` for the snapshot. Scheduled refreshes can set a `promotionCeiling`. |
| Profiles | `sparkles-reasoner`, `/$/reason` and `sparkles infer run` materialize RDFS, OWL 2 RL and Jena rules from compressed indexes. See [materialization at scale](../specs/F16-materialization-at-scale.md#outcome) and [OWL2Bench results](../benchmarks/reasoning/RESULTS.md#owl2bench). |
| OWL 2 RL coverage | In both closure and explicit-rule modes, `owl-rl` passes 97 of 102 verdicts across 70 approved W3C cases. One verdict differs and four are unchecked. |
| OWL 2 RL comparison | Sparkles matched the [aligned Nemo rule set](../benchmarks/reasoning/RESULTS.md#owl-2-rl-reference-agreement) triple for triple on LUBM(1), OWL2Bench(1) and 66 W3C cases. |
| OWL 2 RL rules | [Rule evaluation](../specs/F23-reasoner-core/SPEC.md#outcome) uses canonical OWL 2 values for `dt-type2`, `dt-eq` and `dt-diff`. It handles property chains and keys of any length but omits `eq-ref`. |
| Closures and storage | Transitive relations, subclass/subproperty hierarchies, and `owl:sameAs` use SCC-condensation and union-find closures stored in a columnar tier (~52 bytes/fact). Default-on Union-Find canonical `owl:sameAs` compression holds equivalence cliques in O(k) memory during fixpoint evaluation. |
| Concurrency and updates | Runs in parallel (`--reason-threads`), enforces derived-triple and memory limits (50M default), updates incrementally while retaining only derived facts, and refreshes automatically via `--auto-reason` or `PUT /$/reason/{ds}/auto` with optional `promotionCeiling` caps. |
| Imports and diagnostics | Follows `owl:imports` via Jena location maps with crash-safe provenance journals ([API.md](../API.md#input-graphs-and-imports)), reports staleness in `/$/reason/{ds}` and `Sparkles-Inferences`, and runs 19 inconsistency checks at `/$/reason/{ds}/diagnostics`. |

Rule bodies of three or more atoms use sampled planning when cheaper than static statistics ([results](../benchmarks/reasoning/RESULTS.md#sampled-rule-body-planning)). Non-monotonic rules, blank-node creation, derived lists, multi-graph list edits, changed input graphs, or large deletions fall back to full materialization.

#### Query-time reasoning and Datalog rules

| Mode or feature | Behavior and selection |
|---|---|
| RDFS on read | Enabled via `/$/rdfs/{ds}`, `serve --rdfs`, or `query --rdfs`, matching Fuseki `--rdfs` and Jena `ja:DatasetRDFS` across 55 fixture queries ([API.md](../API.md#rdfs-on-read)). |
| Demand derivation | `reasoning=demand` derives needed facts at query time for RDFS, OWL 2 RL, or Jena rules (including backward rules) without materializing, emitting `Derive` plan nodes ([API.md](../API.md#query-time-reasoning), [demand derivation](../specs/F17-query-time-reasoning.md#outcome)). |
| Automatic profile | [Query profile routing](../API.md#automatic-choice) with `reasoningProfile=auto` also considers `owl-ql`. Check the current `routing` decision at `/$/reason/{ds}/query`. |
| Automatic (`auto`) | `reasoning=auto` reads fresh materialization or falls back to demand derivation. Fuseki `jr:ruleMode` maps to `auto`, `demand`, or materialized ([Fuseki rule modes](../specs/G08-fuseki-configuration.md#rule-modes-and-query-time-reasoning)). |
| OWL 2 QL rewriting | `owl-ql` rewrites queries with PerfectRef against OWL 2 QL axioms (including reflexive properties, `owl:Thing` left-hand inclusions, and datatype existentials) over named input graphs, falling back to a QL demand program past `budget.maxUnion` ([API.md](../API.md#owl-2-ql-rewriting)). |
| Hybrid rules | `@hybrid jena .` splits nested backward rules for query-time evaluation ([hybrid rules](../specs/F17-query-time-reasoning.md#52-hybrid-rules)). |

Select modes and profiles via HTTP `reasoning` and `reasoningProfile`, CLI `--reasoning` and `--profile`, MCP, Rust `ReasoningMode`, or the [reasoning selector in Query](../visualization/explore-and-query.md#check-what-reasoning-contributes). Reasoning reserves memory from the server query pool, and demand tables cache across unrelated commits within `--derived-table-cache-mb` (default 256 MiB, 64 MiB under `--memory-profile small`, `0` disables).

Rule files support declared Datalog relations (`.decl`), stratified `not` negation, `head :- body.` clauses, and wildcards ([Datalog syntax](../specs/C24-json-query-languages.md#62-syntax)). Relations stay internal and work across materialization, demand derivation, and explanations; negation-free programs maintain incrementally. The limit of inferred triples does not count relation facts, which have a bound of four for each triple of the limit and are charged to the run's memory. Query-time reasoning's `maxDerived` counts relation facts with the triples.

The following Datalog program uses an internal `chain` relation to evaluate `owl:propertyChainAxiom` lists recursively.

```text
.decl chain(x, h, rest, y)
chain(?x, ?h, ?r, ?y) :- (?h owl:propertyChainAxiom ?l), (?l rdf:first ?p), (?l rdf:rest ?r), (?x ?p ?y).
chain(?x, ?h, ?r2, ?z) :- chain(?x, ?h, ?r, ?y), (?r rdf:first ?p), (?r rdf:rest ?r2), (?y ?p ?z).
(?x ?h ?y) :- chain(?x, ?h, rdf:nil, ?y).
```

#### Explanations, entailment diffs, and justifications

| Diagnostic | Behavior and interfaces |
|---|---|
| Why and why-not | `POST /$/reason/{ds}/explain` (plus CLI, Rust, MCP, bindings, and UI Explore) returns derivation trees across materialized, RDFS-on-read, and demand modes ([API.md](../API.md#explanations), [explanation semantics](../specs/F18-explanations-and-entailment-diffs.md#outcome)). `mode: "whyNot"` lists blocked rules and missing-fact hypotheses. |
| Entailment diffs and justifications | Compares commits or branches under one rule program (including write and merge previews; [API.md](../API.md#entailment-diffs)) and computes minimal justifications for inconsistencies and unsatisfiable classes ([API.md](../API.md#minimal-justifications)). |
| Opt-in witnesses | `ReasonOptions::witnesses` maintains bounded minimal input-quad witnesses in memory. Witnesses stay off by default because bound 8 adds ~10× runtime for RDFS and ~40× for OWL 2 RL on LUBM(10) ([results](../benchmarks/reasoning/RESULTS.md#reasoner-witnesses)). |

## Configuration and usage

| Topic | Reference |
|---|---|
| Materialization, imports, RDFS on read, and query-time reasoning | [Input graphs](../API.md#input-graphs-and-imports), [RDFS on read](../API.md#rdfs-on-read), [Query-time reasoning](../API.md#query-time-reasoning) |
| Explanations, diffs, justifications, and fast paths | [Explanations](../API.md#explanations), [Entailment diffs](../API.md#entailment-diffs), [Reasoning fast paths](../internals/OPTIMIZATIONS.md#reasoning-and-owl-classification-fast-paths) |
| OWL 2 classification, SHACL, ShEx, and schema discovery | [OWL 2 classification](owl-classification.md), [Validation and schema](validation.md), [Ontology API](../API.md#ontology) |

## Known gaps

OWL classification and validation limits live in [OWL 2 classification](owl-classification.md#known-gaps) and [Validation and schema](validation.md#known-gaps).

| Area | Current limitation |
|---|---|
| Datalog | Rule heads cannot introduce existential variables. Standalone `?-` queries and proofs for generalized facts are unsupported. A program cannot add its own relations alongside an included OWL rule set. |
| Incremental materialization | Derived facts go to `urn:x-sparkles:inferred`. Compaction without history forces full recomputation. After fallback, `peakBytes` can omit a higher peak reached during the abandoned incremental update. |
| OWL 2 QL | The next query rechecks an edited ontology. Rewriting falls back to demand reasoning when expansion exceeds `budget.maxUnion`. |
| Demand derivation | [Automatic reasoning](../API.md#query-time-reasoning) checks compatibility and access without comparing execution costs. Demand mode rejects `DESCRIBE` and lacks incremental views. With universal rules, each commit invalidates the demand cache. |
| Explanations | Inferred visibility does not follow provenance. Query cells lack **Why?** and `why_empty` omits unbound targets. Witnesses rebuild on reload and may truncate for non-plain lists and some rules. |

## Roadmap

The [roadmap](../ROADMAP.md) covers inference, explanation and classification.
See the designs for [ontology classification](../specs/F24-owl-classification/SPEC.md)
and [protected merges](../specs/C31-checks-and-protected-merges/SPEC.md) for their guarantees.
