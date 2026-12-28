---
description: Internals of Sparkles rule reasoning, OWL 2 EL/Horn/DL classification, OWL 2 QL rewriting, layered equality storage, auto-refresh scheduling, and SHACL/ShEx validation.
---

# Reasoning and validation engine

Sparkles splits inference and closed-world validation across four specialized crates:
`sparkles-reasoner` (parallel semi-naive rule evaluation, demand derivation, RDFS on read,
and OWL 2 QL rewriting), `sparkles-owl` (consequence-based OWL 2 EL, Horn-SHIQ, and bounded
DL classification), and `sparkles-shacl` / `sparkles-shex` (compiled shape evaluators and
write-time guards). Asserted graphs are never mutated; derived facts live in a separate
virtual graph or compute on demand. For everyday CLI workflows, see
[Reasoning and rules](../../features/reasoning-and-rules.md) and
[OWL 2 classification](../../features/owl-classification.md).

## Core execution-time reductions

Five algorithmic optimizations replace redundant derivations across transitive closures,
property chains, and disjunctive ontologies with condensed reachability, worker-local
contexts, reduced automata, parallel preparation, and batched link delivery.

![Time saved in five Sparkles comparisons. RL closure operators saved 92.9%, EL classification changes 90.4%, Horn automata reduction 75.3%, parallel EL processing 56.9% and batched Horn links 46.4%.](../../images/owl-reasoning-impact.svg)

Each bar compares two Sparkles builds on the same host and workload (percentages are not
additive; see linked benchmark reports for full regressions and limits):

- **Direct reachability and `owl:sameAs` union-find in RL:** overlapping transitive paths
  such as `partOf` cause naive semi-naive joins to re-derive identical pairs. Sparkles
  condenses mutually reachable nodes into strongly connected components (using a
  bounded-batch unique-successor fast path for directed cycles) and computes reachability
  once per component. Union-find stores `owl:sameAs` equivalence classes in linear space,
  and constant-predicate `owl:sameAs` patterns route directly through the equivalence
  table (`equiv.rs`). On OWL2Bench Q7, peak RSS dropped from 2,323 MiB to 1,226 MiB with
  identical 1,685-row answers; on 5-university materialization, closure operators derived
  52,966,139 triples in under 45 s where joins exhausted 14 GiB.
- **Worker-local EL contexts:** grouping deductions for one class or expression into a
  context lets workers saturate local chains before queueing cross-context messages. On
  ORE 1559, local contexts and parallel taxonomy construction cut classification from
  8,099 ms to 781 ms and peak RSS from 3,593 MiB to 1,773 MiB.
- **Reduced Horn property-chain automata:** finite automata track partial property-chain
  matches. Merging equivalent suffix states and pruning superproperty-covered or
  unreachable transitions cut ORE 9654 conclusions from 45.9M to 9.6M and peak RSS from
  1,359 MiB to 665 MiB (ORE 14817 was slightly slower on 1 thread).
- **Parallel EL normalization and buffered delivery:** workers normalize axiom chunks in
  parallel, reconcile shared names, and buffer outgoing messages. On ChEBI lite (8
  threads), saturation dropped from 737 ms to 273 ms while peak RSS rose from 911 MiB to
  988 MiB. Oversized chunks fall back to single-threaded normalization within budget.
- **Destination-batched Horn links:** grouping cross-context link messages by destination
  with sorted headers deduplicates links before forming incoming-by-outgoing pairs. On
  ORE 8737 (4 threads), conclusions fell from 2.12B to 1.26B with identical taxonomies.

## Rule evaluation, incremental maintenance, and Datalog

`sparkles-reasoner` evaluates RDFS, `rdfs-simple`, OWL 2 RL (including 19 inconsistency
checks), Jena forward/hybrid rules, Datalog programs (`.decl` relations, stratified
negation, wildcards), SHACL-AF rules, and DL-safe `swrl:Imp` RDF rules via parallel
semi-naive evaluation with sampled rule-body join planning.

- **Budgets and memory accounting:** materialization defaults to a 50 million derived-triple
  cap; internal Datalog relations cap at 4x the inferred-triple limit during
  materialization (query-time `maxDerived` counts both). Standalone runs cap memory at 70%
  of visible RAM (512 MiB fallback), overridden in bytes by `SPARKLES_REASONER_MAX_MEMORY`
  (`0` disables). Accounting includes spare slots and hash buckets; budgeted incremental
  runs reserve a working copy for rollback.
- **Incremental RL maintenance:** retained monotonic closures read explicit facts from
  storage, updating affected deductions on insert and verifying alternative proofs on
  delete. On a 13.1M-triple dataset, initial materialization took 20.8 s, editing 1,000
  triples took 40.5 ms, and reverting took 44.5 ms. Non-monotonic rules, RDF list edits,
  blank-node edits, input-graph changes, large deletes, RDF SWRL rules, and history-less
  compactions fall back to full recomputation.
- **DL-safe SWRL limits:** RDF rules join the OWL RL fixpoint alongside inverse,
  transitive, and property-chain axioms, including cycles through inferred equalities.
  Rules require nonempty assertion heads, bound equality components, and at most 256 head
  atoms, 256 body clauses, and 128 call arguments. Query-time SWRL bypasses the shared
  derived-table cache and conservatively hides SWRL-derived facts whenever any rule triple
  is hidden from the caller.

### Layered derived storage

By default, materialization writes derived triples into `urn:x-sparkles:inferred`. Layered
storage (`--storage layer` or `"storage": "layer"`) presents the same virtual graph backed
by a separate canonical-equality index. Equivalence classes expand at read time so logical
entailments need not materialize quadratic `owl:sameAs` pairs (standard OWL RL omits
reflexive equality unless `Profile::owl_rl_reflexive()` is selected).

Layers bind to one snapshot generation, so writes, compactions, or restores mark them
stale; clones and backups omit layers. Writes targeting the active virtual graph fail with
`derived-graph`. Callers with graph or triple restrictions exclude the layer unless the
`reviewedOnly` evidence contract verifies complete proofs over visible accepted leaves;
otherwise demand reasoning evaluates from visible premises directly.

### Automatic refresh worker scheduling

```mermaid
stateDiagram-v2
    [*] --> Fresh: Closure built
    Fresh --> Check: Commit lands
    Check --> Fresh: Unrelated graph
    Check --> Stale: Watched graph changed
    Stale --> Debounce: Auto-reasoning active
    Debounce --> Yielding: Snapshot pinned
    Yielding --> Stale: Snapshot conflict (up to 3)
    Yielding --> Locked: 3 conflicts or max delay
    Yielding --> Update: Snapshot stable
    Locked --> Update: Writer transaction held
    Update --> Incremental: Monotonic and small delta
    Update --> Full: Non-monotonic, list, blank node, input graph, or large delete
    Incremental --> Fresh: Replace inferred state
    Full --> Fresh: Replace inferred state
```

The background auto-refresh worker listens for commits on every open dataset and reconciles
the catalog at startup and every minute. Pending refreshes wait until the debounce interval
or maximum delay expires. A yielding refresh selects the automatic profile and checks
explicit OWL RL inputs on a pinned snapshot, restarting if the head commit moves. After
three snapshot conflicts or sustained writes past the maximum delay, the worker acquires
the writer lock across rule evaluation and inferred-graph replacement, recording hold
duration in `writerHoldNanos`. When `owl:imports` are fetched, authority and configuration
are rechecked before each fetch, inside the publish transaction, after waiting for the
writer, and before opening the source.

## Query-time reasoning, QL rewriting, and proofs

- **RDFS on read:** expands query patterns, property paths, `DESCRIBE`, and Graph Store
  reads over an uploaded schema or named graph at query time without materializing a
  closure, checking schema-graph read access and export licenses.
- **Demand derivation and derived-table cache (`tables.rs`):** computes only facts needed
  by the active query's patterns under caller access views. Auto mode reads fresh
  materializations and falls back to demand when stale or restricted. A process-wide
  derived-table cache (`--derived-table-cache-mb`, default 256 MiB, `small`: 64 MiB)
  reuses derived relation tables across subgoals and unrelated commits; positive
  stable-seed programs advance incrementally across inserts and deletes.
- **Factored OWL 2 QL rewriting (`qlrewrite/`):** rewrites named-graph basic graph patterns
  into asserted unions covering reflexive properties, `owl:Thing` left-hand inclusions, and
  datatype existentials. Independent choices factor into `VALUES` lists inside one branch
  (turning a 3 x 22-subclass naive expansion of 10,648 branches into a single branch inside
  the 32-branch budget). Rewrites exceeding `budget.maxUnion` fall back to demand.
- **Proof trees, witnesses, and entailment diffs:** `explain` builds derivation trees
  across materialized, RDFS-on-read, and demand modes (`whyNot` lists blocked rules and
  missing premises). `ReasonOptions::witnesses` retains minimal input-quad witnesses for
  proof checking and `reviewedOnly` evidence contracts. Entailment diffs reuse a fresh
  first-state materialization to evaluate rules over commit deltas alone.

## Tiered OWL 2 EL, Horn, and DL classification

`sparkles-owl` classifies ontologies using consequence-based saturation for OWL 2 EL and
Horn-SHIQ, coupled with bounded Horn approximation and SROIQ(D) module tableau checks for
disjunctive OWL 2 DL ontologies.

```mermaid
flowchart TD
    onto["Disjunctive ontology"] --> lower["Lower Horn bound"]
    onto --> upper["Upper Horn bound"]
    lower --> cmp{"Bounds agree?"}
    upper --> cmp
    cmp -->|"lower proves"| keep["Keep subsumption"]
    cmp -->|"upper refutes"| drop["Drop candidate"]
    cmp -->|"undecided"| mod["Check preserving axiom module"]
    mod --> fit{"Within SROIQ(D) limits?"}
    fit -->|"yes"| exact["Exact result"]
    fit -->|"no"| inc["Report incomplete"]
```

- **Bounds and module fallback:** weakening disjunctions yields a lower Horn bound while
  selecting one disjunct yields an upper Horn bound. Only undecided candidate pairs invoke
  a preserving axiom module check. Inputs with at least 1 million axioms raise the default
  Horn allowance from 2 GiB to 4 GiB inside the overall memory cap. Repeated Horn passes
  share a prefix cache of normalized simple inclusions and assertions (up to one-eighth of
  budget, max 384 MiB, skipped under cancellation, deadlines, or external memory charging).
  Budgets of at least 4 GiB retain up to 768 MiB of refined lower-bound state (combined
  scratch capped at one-quarter of budget). Definition projection bounds unions per batch,
  unit-clause shortcuts bypass full bucket traversal (`dl_clause.rs`), and normalization
  prunes vacuous bottom-filler restrictions (`dl_norm.rs`).
- **Incremental EL context reuse:** dependency tracking invalidates only affected class
  contexts. Across 600 edits and restores in the EL edit benchmark, every edit reused prior
  work with a median of 1 cleared context. Rooted edits and changes to keys, data
  properties, datatypes, anonymous individuals, or role ranges force full reclassification.
- **Measured peer baselines:** on 44 ORE Horn-with-individuals ontologies (1 thread geomean),
  Sparkles measured 9.61 ms versus Konclude 119.5 ms and HermiT 390.6 ms. On 8-thread EL
  classification, Sparkles classified GO in 77 ms versus ELK 579 ms and ChEBI lite in
  393 ms versus ELK 2,591 ms (large removals remain faster in ELK). On LUBM(100) 1-thread
  RL materialization, Sparkles took 32.8 s versus Nemo 304.3 s total (202.4 s reasoning).
  On GO ROBOT `reason`, Sparkles took 3.45 s versus ROBOT 14.04 s. Full host and workload
  methodology lives in [OWL 2 EL](../../benchmarks/owl-el.md),
  [OWL 2 DL](../../benchmarks/owl-dl.md), and [OWL 2 RL and QL](../../benchmarks/owl-rl-ql.md).

## SHACL and ShEx validation compilation

`sparkles-shacl` and `sparkles-shex` compile shapes once per guard configuration or
validation request and evaluate them directly over storage snapshots inside the commit
boundary:

- **Incremental write guards:** SHACL and ShEx guards inspect only candidate post-state
  nodes affected by the pending write delta when graph connectivity permits, supporting
  `reject` and `warn` modes, violation baselines, and combined SHACL plus ShEx guards.
  Disconnected SHACL-SPARQL constraints fall back to full shape evaluation.
- **Cached typing and OWL guard compilation:** standalone ShEx guards with copied schemas
  persist cached node typing across clean shutdowns. OWL-to-SHACL guard compilation
  translates domains, cardinalities, functional properties, and disjointness into
  closed-world SHACL shapes (`POST /$/ontology/{ds}/guards`).

Sources: [`sparkles-reasoner`](../../../crates/sparkles-reasoner/src/lib.rs),
[`sparkles-owl`](../../../crates/sparkles-owl/src/lib.rs),
[`sparkles-shacl`](../../../crates/sparkles-shacl/src/lib.rs),
[`sparkles-shex`](../../../crates/sparkles-shex/src/lib.rs), and
[`crates/sparkles/src/write_guard.rs`](../../../crates/sparkles/src/write_guard.rs).
