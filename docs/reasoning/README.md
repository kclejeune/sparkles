---
description: Incremental RDFS, OWL 2 RL, Jena rules and Datalog, query-time RDFS and OWL 2 QL rewriting, demand derivation, and derivation explanations.
---

# Reasoning and validation

Sparkles derives inferred facts through incremental RDFS, OWL 2 RL, Jena, Datalog, and SHACL or SPIN rules alongside query-time RDFS rewriting, OWL 2 QL rewriting, and demand derivation. It also ships an OWL 2 axiom model and concurrent classifier, SHACL 1.2 and ShEx 2.2 validators with incremental write guards, schema discovery, and openCAESAR/OML support ([capability matrix](../CAPABILITIES.md#capability-status)).

| Guide | Scope |
|---|---|
| This page | Incremental RDFS, OWL 2 RL, Jena, and Datalog materialization, RDFS on read, OWL 2 QL rewriting, demand derivation, explanations, and entailment diffs. |
| [OWL 2 ontologies, classification, and ROBOT](owl-classification.md) | OWL 2 axiom API, functional and Manchester syntax, native EL / Horn-SHIQ / bounded DL classification, kept reads, DL Query, ROBOT commands, and openCAESAR/OML. |
| [OWL 2 reasoning architecture and optimizations](optimizations.md) | How the rule engine, query rewriter and classifier reduce work, with measured effects on time, memory and coverage. |
| [SHACL, ShEx, write guards, and schema discovery](validation.md) | SHACL Core/SPARQL/1.2, SHACLC, SHACL-AF and SPIN rules, ShEx 2.2, incremental write guards, gate suites, and drafted shapes. |

![Reasoning and validation overview spanning RDFS-on-read, demand derivation and OWL 2 QL, incremental materialization, OWL 2 classification, and SHACL 1.2 and ShEx 2.2 validation](../images/reasoning-overview.svg)

## Reasoning, validation and schema

Inferences can be materialized incrementally or derived on demand at query time. OWL 2 classification and shape validation are documented in [OWL 2 classification](owl-classification.md) and [Validation and schema](validation.md).

### Reasoning

#### Materialization and incremental maintenance

| Area | Behavior and scale |
|---|---|
| Profiles and scale | `sparkles-reasoner`, `/$/reason`, and `sparkles infer run` materialize RDFS, OWL 2 RL, and Jena rules from compressed indexes, with `profile: "auto"` routing each snapshot to `rdfs-simple`, `rdfs`, or `owl-rl` ([API.md](../API.md#reasoning-status-and-diagnostics)). On 16 cores, LUBM(1000) RDFS (138M triples) runs in 91 s at 15.2 GiB RSS, and OWL2Bench 5-university OWL 2 RL runs in 44 s at 9.5 GiB RSS ([F16](../specs/F16-materialization-at-scale.md#outcome), [results](../benchmarks/reasoning/RESULTS.md#owl2bench)). |
| OWL 2 RL parity | `owl-rl` covers OWL 2 Profiles §4.3 tables, passes 97 of 102 verdicts across all 70 approved W3C OWL 2 RL cases in both closure and explicit-rule modes (1 known gap, 4 unchecked), and matches Nemo triple for triple across LUBM, OWL2Bench, and checked W3C cases ([reference comparison](../benchmarks/reasoning/README.md#the-owl-2-rl-reference)). `dt-type2`, `dt-eq`, and `dt-diff` run over canonical OWL 2 data values in rules and diagnostics; `eq-ref` stays omitted, and property chains and keys of any length are covered ([F23](../specs/F23-reasoner-core/SPEC.md#outcome)). |
| Closures and storage | Transitive relations, subclass/subproperty hierarchies, and `owl:sameAs` use SCC-condensation and union-find closures stored in a columnar tier (~52 bytes/fact). Default-on Union-Find canonical `owl:sameAs` compression holds equivalence cliques in O(k) memory during fixpoint evaluation. |
| Concurrency and updates | Runs in parallel (`--reason-threads`), enforces derived-triple and memory limits (50M default), updates incrementally while retaining only derived facts, and refreshes automatically via `--auto-reason` or `PUT /$/reason/{ds}/auto` with optional `promotionCeiling` caps. |
| Imports and diagnostics | Follows `owl:imports` via Jena location maps with crash-safe provenance journals ([API.md](../API.md#input-graphs-and-imports)), reports staleness in `/$/reason/{ds}` and `Sparkles-Inferences`, and runs 19 inconsistency checks at `/$/reason/{ds}/diagnostics`. |

Rule bodies of three or more atoms use sampled planning when cheaper than static statistics ([results](../benchmarks/reasoning/RESULTS.md#sampled-rule-body-planning)). Non-monotonic rules, blank-node creation, derived lists, multi-graph list edits, changed input graphs, or large deletions fall back to full materialization.

#### Query-time reasoning and Datalog rules

| Mode or feature | Behavior and selection |
|---|---|
| RDFS on read | Enabled via `/$/rdfs/{ds}`, `serve --rdfs`, or `query --rdfs`, matching Fuseki `--rdfs` and Jena `ja:DatasetRDFS` across 55 fixture queries ([API.md](../API.md#rdfs-on-read)). |
| Demand derivation | `reasoning=demand` derives needed facts at query time for RDFS, OWL 2 RL, or Jena rules (including backward rules) without materializing, emitting `Derive` plan nodes ([API.md](../API.md#query-time-reasoning), [F17](../specs/F17-query-time-reasoning.md#outcome)). |
| Automatic (`auto`) | `reasoning=auto` reads fresh materialization or falls back to demand derivation, and `reasoningProfile=auto` or `profile: "auto"` routes each snapshot across `rdfs-simple`, `rdfs`, `owl-rl`, and `owl-ql` while exposing live `routing` status in `/$/reason/{ds}/query` ([API.md](../API.md#automatic-choice)). Fuseki `jr:ruleMode` maps to `auto`, `demand`, or materialized ([G08](../specs/G08-fuseki-configuration.md#rule-modes-and-query-time-reasoning)). |
| OWL 2 QL rewriting | `owl-ql` rewrites queries with PerfectRef against OWL 2 QL axioms (including reflexive properties, `owl:Thing` left-hand inclusions, and datatype existentials) over named input graphs, falling back to a QL demand program past `budget.maxUnion` ([API.md](../API.md#owl-2-ql-rewriting)). |
| Hybrid rules | `@hybrid jena .` splits nested backward rules for query-time evaluation ([F17 §5.2](../specs/F17-query-time-reasoning.md#52-hybrid-rules)). |

Select modes and profiles via HTTP `reasoning` and `reasoningProfile`, CLI `--reasoning` and `--profile`, MCP, Rust `ReasoningMode`, or the web UI query **Options** menu. Reasoning reserves memory from the server query pool, and demand tables cache across unrelated commits within `--derived-table-cache-mb` (default 256 MiB, 64 MiB under `--memory-profile small`, `0` disables).

![Query page Options menu with Demand RDFS reasoning and a 322-derived-facts badge](../images/query-reasoning.png)

Rule files support declared Datalog relations (`.decl`), stratified `not` negation, `head :- body.` clauses, and wildcards ([C24 §6.2](../specs/C24-json-query-languages.md#62-syntax)). Relations stay internal and work across materialization, demand derivation, and explanations; negation-free programs maintain incrementally. The limit of inferred triples does not count relation facts, which have a bound of four for each triple of the limit and are charged to the run's memory. Query-time reasoning's `maxDerived` counts relation facts with the triples.

```text
.decl chain(x, h, rest, y)
chain(?x, ?h, ?r, ?y) :- (?h owl:propertyChainAxiom ?l), (?l rdf:first ?p), (?l rdf:rest ?r), (?x ?p ?y).
chain(?x, ?h, ?r2, ?z) :- chain(?x, ?h, ?r, ?y), (?r rdf:first ?p), (?r rdf:rest ?r2), (?y ?p ?z).
(?x ?h ?y) :- chain(?x, ?h, rdf:nil, ?y).
```

#### Explanations, entailment diffs, and justifications

| Diagnostic | Behavior and interfaces |
|---|---|
| Why and why-not | `POST /$/reason/{ds}/explain` (plus CLI, Rust, MCP, bindings, and UI Explore) returns derivation trees across materialized, RDFS-on-read, and demand modes ([API.md](../API.md#explanations), [F18](../specs/F18-explanations-and-entailment-diffs.md#outcome)). `mode: "whyNot"` lists blocked rules and missing-fact hypotheses. |
| Entailment diffs and justifications | Compares commits or branches under one rule program (including write and merge previews; [API.md](../API.md#entailment-diffs)) and computes minimal justifications for inconsistencies and unsatisfiable classes ([API.md](../API.md#minimal-justifications)). |
| Opt-in witnesses | `ReasonOptions::witnesses` maintains bounded minimal input-quad witnesses in memory. Witnesses stay off by default because bound 8 adds ~10× runtime for RDFS and ~40× for OWL 2 RL on LUBM(10) ([results](../benchmarks/reasoning/RESULTS.md#reasoner-witnesses)). |

![Resource explorer Why panel explaining Alice's inferred Person type and highlighting premises](../images/explore-why.png)

## Configuration and usage

| Topic | Reference |
|---|---|
| Materialization, imports, RDFS on read, and query-time reasoning | [Input graphs](../API.md#input-graphs-and-imports), [RDFS on read](../API.md#rdfs-on-read), [Query-time reasoning](../API.md#query-time-reasoning) |
| Explanations, diffs, justifications, and fast paths | [Explanations](../API.md#explanations), [Entailment diffs](../API.md#entailment-diffs), [Reasoning fast paths](../internals/OPTIMIZATIONS.md#reasoning-and-owl-classification-fast-paths) |
| OWL 2 classification, SHACL, ShEx, and schema discovery | [OWL 2 classification](owl-classification.md), [Validation and schema](validation.md), [Ontology API](../API.md#ontology) |

## Known gaps

OWL classification and validation limits live in [OWL 2 classification](owl-classification.md#known-gaps) and [Validation and schema](validation.md#known-gaps).

| Area | Current limitation | Roadmap |
|---|---|---|
| Datalog and OWL 2 RL | Existential heads await the restricted chase; standalone `?-` queries belong to item 72. Generalized-fact proofs are absent, and a Datalog program cannot add relations of its own beside an included OWL rule set. `owl-rl` omits `eq-ref` and runs 97/102 W3C OWL 2 RL verdicts. | [Items 72, 839, 1102, 1108, 1109](../ROADMAP-DETAILS.md#contents) |
| Incremental materialization | Derived facts write to `urn:x-sparkles:inferred` without a persistent canonical derived layer. Non-monotonic rules, blank nodes, derived or multi-graph lists, and history-free compactions recompute in full; small-update overhead and deletion-fallback accounting remain open. | [Items 9, 53, 815, 816, 837, 938, 941, 942, 944, 945](../ROADMAP-DETAILS.md#contents) |
| Query-time reasoning and OWL 2 QL | OWL 2 QL rechecks edits on the next query or status read. `auto` ignores cost, demand lacks `DESCRIBE` and incremental views, and universal rules invalidate demand caches on every commit. | [Items 9, 19, 190, 193, 910, 1222, 1740](../ROADMAP-DETAILS.md#contents) |
| Explanations and witnesses | Provenance-based inferred visibility is unbuilt, witness builds have high overhead and rebuild on reload, non-plain lists and certain rules truncate witnesses, query cells lack **Why?**, and `why_empty` omits unbound targets. | [Items 18, 285, 286, 555–557](../ROADMAP-DETAILS.md#contents) |

## Roadmap

Core design specifications include [C02](../specs/C02-schema-discovery.md), [C31](../specs/C31-checks-and-protected-merges/SPEC.md), [F16](../specs/F16-materialization-at-scale.md), [F17](../specs/F17-query-time-reasoning.md), [F18](../specs/F18-explanations-and-entailment-diffs.md), [F21](../specs/F21-ontology-api.md), [F23](../specs/F23-reasoner-core/SPEC.md), [F24](../specs/F24-owl-classification/SPEC.md), [G02](../specs/G02-shex/SPEC.md), [G03](../specs/G03-shaclc.md), and [U12](../specs/U12-ontology-workbench/SPEC.md). Priorities live in the [central roadmap](../ROADMAP.md).
