---
description: Incremental RDFS, OWL 2 RL, Jena rules and Datalog, query-time RDFS and OWL 2 QL rewriting, demand derivation, and derivation explanations.
---

# Reasoning and validation

Sparkles materializes inferences, rewrites queries with RDFS or OWL 2 QL, or derives facts on demand ([capability matrix](../CAPABILITIES.md#capability-status)).

This page covers incremental RDFS, OWL 2 RL, Jena, and Datalog materialization, RDFS on read, OWL 2 QL, demand derivation, explanations, and entailment diffs. See [OWL 2 ontologies, classification, and ROBOT](owl-classification.md) for the axiom API, functional and Manchester syntax, the EL/Horn-SHIQ/DL classifier, kept reads, DL Query, ROBOT, and openCAESAR/OML; [OWL 2 reasoning architecture and optimizations](optimizations.md) for measured time, memory, and coverage effects; and [SHACL, ShEx, write guards, and schema discovery](validation.md) for SHACL Core/SPARQL/1.2, SHACLC, SHACL-AF and SPIN rules, ShEx 2.2, write guards, gate suites, and drafted shapes.

![Reasoning and validation overview spanning RDFS-on-read, demand/QL, materialization, OWL 2 classification, and SHACL/ShEx](../images/reasoning-overview.svg)

## Reasoning, validation and schema

Sparkles separates stored materialization from query-time demand derivation and rewriting so workloads trade write cost against query latency explicitly.

### Reasoning

#### Materialization and incremental maintenance

- `sparkles-reasoner`, `/$/reason`, and `sparkles infer run` materialize RDFS, OWL 2 RL, and Jena rules over compressed indexes ([spec](../specs/F16-materialization-at-scale.md#outcome), [OWL2Bench](../benchmarks/reasoning/RESULTS.md#owl2bench)). Setting `profile: "auto"` chooses `rdfs-simple`, `rdfs`, or `owl-rl` per snapshot, and refreshes accept `promotionCeiling` ([API.md](../API.md#reasoning-status-and-diagnostics)).
- OWL 2 RL passes 97 of 102 W3C verdicts across 70 cases (1 differs, 4 unchecked) and matches [Nemo](../benchmarks/reasoning/RESULTS.md#owl-2-rl-reference-agreement) triple-for-triple on LUBM(1), OWL2Bench(1), and 66 W3C cases. It uses canonical OWL 2 values (`dt-type2`, `eq`, `diff`), handles arbitrary-length chains and keys, and omits `eq-ref` ([spec](../specs/F23-reasoner-core/SPEC.md#outcome)).
- SCC-condensation and union-find store transitive, hierarchy, and `owl:sameAs` closures in a columnar tier (~52 bytes per fact, O(k) clique memory). Materialization runs in parallel (`--reason-threads`), caps derived triples and memory (50M default), updates incrementally while storing derived facts only, and refreshes via `--auto-reason` or `PUT /$/reason/{ds}/auto`.
- Materialization follows `owl:imports` via Jena location maps with crash-safe provenance journals ([API.md](../API.md#input-graphs-and-imports)), reports staleness in `/$/reason/{ds}` and `Sparkles-Inferences`, and runs 19 inconsistency checks at `/$/reason/{ds}/diagnostics`.

Bodies with 3+ atoms use sampled planning when cheaper ([benchmarks](../benchmarks/reasoning/RESULTS.md#sampled-rule-body-planning)). Non-monotonic rules, blank-node creation, derived lists, multi-graph list edits, input-graph changes, or large deletions trigger full materialization.

#### Query-time reasoning and Datalog rules

- RDFS on read (`/$/rdfs/{ds}`, `serve --rdfs`, and `query --rdfs`) matches Fuseki `--rdfs` and Jena `ja:DatasetRDFS` across 55 fixture queries ([API.md](../API.md#rdfs-on-read)).
- `reasoning=demand` derives RDFS, OWL 2 RL, or Jena backward-rule facts during execution using `Derive` plan nodes ([API.md](../API.md#query-time-reasoning), [spec](../specs/F17-query-time-reasoning.md#outcome)). `reasoning=auto` reads fresh materialization or falls back to demand, `reasoningProfile=auto` also evaluates `owl-ql` (`/$/reason/{ds}/query`; [API.md](../API.md#automatic-choice)), and Fuseki `jr:ruleMode` maps to `auto`, `demand`, or materialized ([spec](../specs/G08-fuseki-configuration.md#rule-modes-and-query-time-reasoning)).
- `owl-ql` rewrites queries with PerfectRef (supporting reflexive properties, `owl:Thing` left-hand inclusions, and datatype existentials) over named graphs, falling back to QL demand past `budget.maxUnion` ([API.md](../API.md#owl-2-ql-rewriting)). `@hybrid jena .` splits nested backward rules ([spec](../specs/F17-query-time-reasoning.md#52-hybrid-rules)).

Select modes via HTTP `reasoning`/`reasoningProfile`, CLI `--reasoning`/`--profile`, MCP, Rust `ReasoningMode`, or the [Query UI selector](../visualization/explore-and-query.md#reasoning-selector). Demand tables charge the query pool and cache across unrelated commits within `--derived-table-cache-mb` (256 MiB default, 64 MiB under `--memory-profile small`, `0` disables).

Rule files support `.decl` Datalog relations, stratified `not`, `head :- body.`, and wildcards ([spec](../specs/C24-json-query-languages.md#62-syntax)). Relations stay internal; negation-free programs maintain incrementally. Relation facts cap at 4× the inferred-triple limit (charged to memory), while query-time `maxDerived` counts both.

```text
.decl chain(x, h, rest, y)
chain(?x, ?h, ?r, ?y) :- (?h owl:propertyChainAxiom ?l), (?l rdf:first ?p), (?l rdf:rest ?r), (?x ?p ?y).
chain(?x, ?h, ?r2, ?z) :- chain(?x, ?h, ?r, ?y), (?r rdf:first ?p), (?r rdf:rest ?r2), (?y ?p ?z).
(?x ?h ?y) :- chain(?x, ?h, rdf:nil, ?y).
```

#### Explanations, entailment diffs, and justifications

- `POST /$/reason/{ds}/explain` (also exposed in the CLI, Rust, MCP, bindings, and Explore) returns derivation trees across materialized, RDFS-on-read, and demand modes, and `mode: "whyNot"` lists blocked rules and missing facts ([API.md](../API.md#explanations), [spec](../specs/F18-explanations-and-entailment-diffs.md#outcome)).
- Entailment diffs compare commits or branches under one rule program including write and merge previews ([API.md](../API.md#entailment-diffs)), and minimal justifications explain inconsistencies and unsatisfiable classes ([API.md](../API.md#minimal-justifications)).
- `ReasonOptions::witnesses` keeps minimal input-quad witnesses in memory (off by default; a bound of 8 adds ~10× RDFS and ~40× OWL 2 RL runtime on LUBM(10); [benchmarks](../benchmarks/reasoning/RESULTS.md#reasoner-witnesses)).

## Configuration and usage

Sparkles documents reasoning APIs and fast paths in [Input graphs](../API.md#input-graphs-and-imports), [RDFS on read](../API.md#rdfs-on-read), [Query-time reasoning](../API.md#query-time-reasoning), [Explanations](../API.md#explanations), [Entailment diffs](../API.md#entailment-diffs), [Reasoning fast paths](../internals/OPTIMIZATIONS.md#reasoning-and-owl-classification-fast-paths), [OWL 2 classification](owl-classification.md), and [Validation](validation.md).

## Known gaps

See also [classification limits](owl-classification.md#known-gaps) and [validation limits](validation.md#known-gaps).

- Datalog and materialization omit existential heads, standalone `?-` queries, generalized-fact proofs, and custom relations beside included OWL rules. Derived facts write to `urn:x-sparkles:inferred`, history-less compaction forces a rebuild, and fallback `peakBytes` may omit an aborted peak.
- The next query rechecks edited QL ontologies, and rewrites past `budget.maxUnion` fall back to demand. [Auto reasoning](../API.md#query-time-reasoning) skips cost comparison, while demand reasoning rejects `DESCRIBE`, lacks views, and invalidates its cache per commit under universal rules. Inferred visibility ignores provenance, Query table cells lack **Why?**, `why_empty` omits unbound targets, and witnesses rebuild on reload and may truncate.

## Roadmap

The [roadmap](../ROADMAP.md) tracks inference, explanation, and classification ([classification spec](../specs/F24-owl-classification/SPEC.md), [protected merges](../specs/C31-checks-and-protected-merges/SPEC.md)).
