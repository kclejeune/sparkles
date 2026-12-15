---
description: How Sparkles reduces the work of OWL 2 RL materialization, QL query rewriting, EL classification and bounded DL reasoning, with measured effects and limits.
---

# OWL 2 reasoning architecture and optimizations

Given `Bicycle ⊑ Vehicle` and `Bicycle(b)`, a reasoner can materialize `Vehicle(b)` ahead of time, rewrite vehicle queries to also scan bicycles, or classify `Bicycle ⊑ Vehicle` from axioms alone.

| Task | Question | Reused artifact |
|---|---|---|
| OWL 2 RL materialization | Which facts follow from rules? | Fresh inferred graph read by later queries |
| OWL 2 QL rewriting | Which stored facts answer this query? | Rewritten query scanning existing indexes |
| EL, Horn, and DL classification | Which classes are subclasses, equivalent, or empty? | Taxonomy and retained deductions across edits |

The [execution time reductions](#execution-time-reductions) rank five measured speedups; [budget-bounded reasoning and edits](#budget-bounded-reasoning-and-edits) cover query plans, incremental updates, and completeness checks. See [system architecture](../ARCHITECTURE.md#derived-data-search-schema-and-inference), [reasoning](README.md), and [classification](owl-classification.md).

## Work selection across engines

Sparkles splits reasoning between `sparkles-reasoner` (RDF rules and query rewriting) and `sparkles-owl` (consequence-based classification) so each workload avoids unnecessary derivation work.

Multiple proofs can derive the same fact (e.g., `Bicycle ⊑ Vehicle` directly or via `Cycle`), so deletions must check alternative proofs. `sparkles-reasoner` computes a rule *closure* (materialization stores derived facts; demand derivation restricts work to the query; QL rewriting folds implications into the query). `sparkles-owl` computes *saturation*: EL and Horn rules add definite consequences immediately, while disjunctions such as `Cycle ⊑ Bicycle ⊔ Tricycle` require case analysis across [classifier tiers](owl-classification.md).

## Execution time reductions

Sparkles achieves its largest reasoning speedups by replacing redundant intermediate derivations with direct reachability, worker-local contexts, reduced automata, parallel preparation, and batched link delivery.

![Time saved in five Sparkles comparisons. RL closure operators saved 92.9%, EL classification changes 90.4%, Horn automata reduction 75.3%, parallel EL processing 56.9% and batched Horn links 46.4%.](../images/owl-reasoning-impact.svg)

Each bar compares two Sparkles builds on one workload and host; percentages measure different stages and are not additive. Linked reports include workloads that slowed down.

### 1. Direct reachability in RL

Overlapping paths through transitive properties such as `partOf` cause semi-naive joins to re-derive the same reachable pair repeatedly. Sparkles condenses mutually reachable nodes into strongly connected components and computes reachability per component once. For `owl:sameAs`, union-find stores equivalence classes in linear space (enumerating ordered pairs remains quadratic).

On [OWL2Bench Q7](../benchmarks/reasoning/RESULTS.md#query-time-closure-operators-on-owl2bench), both plans returned 1,685 rows while peak RSS dropped from 2,323 to 1,226 MiB. For [5-university materialization](../benchmarks/reasoning/RESULTS.md#owl2bench), joins exhausted 14 GiB whereas closure operators derived 52,966,139 triples in under 45 s. LUBM's short paths showed little change.

### 2. Worker-local EL contexts

Sparkles groups deductions for one class or expression into a *context* so a worker applies local chains (`Bicycle ⊑ Cycle ⊑ Vehicle ⊑ Artifact`) before queueing cross-context messages. On ORE 1559 ([EL scaling](../specs/F24-owl-classification/SPEC.md#the-owl-2-el-classifier)), local contexts, fewer axiom copies, and parallel taxonomy construction cut classification from 8,099 to 781 ms and peak RSS from 3,593 to 1,773 MiB.

### 3. Reduced Horn property-chain automata

Finite automata track partial property-chain matches such as `hasParent ∘ hasParent ⊑ hasGrandparent`. Sparkles merges equivalent suffix states and prunes superproperty-covered or unreachable transitions. On [ORE 9654](../benchmarks/el-classification/RESULTS.md#reduced-automata-of-the-horn-rules), conclusions dropped from 45.9M to 9.6M and peak RSS from 1,359 to 665 MiB (ORE 14817 was slightly slower on 1 thread despite fewer conclusions).

### 4. Parallel EL normalization and buffered delivery

Workers normalize separate axiom chunks in parallel, reconcile shared names, and buffer outgoing saturation messages. On ChEBI lite ([8-thread comparison](../specs/F24-owl-classification/SPEC.md#the-owl-2-el-classifier)), saturation fell from 737 to 273 ms while peak RSS rose from 911 to 988 MiB. Normalization falls back to 1 thread if chunks exceed budget.

### 5. Destination-batched Horn links

Combining `m` incoming and `n` outgoing transitive links yields `m × n` pairs initially and `n` per new link. Sparkles groups cross-context link messages by destination with sorted headers so receivers discard duplicates early. On [ORE 8737](../benchmarks/el-classification/RESULTS.md#link-products-in-runs), 4-thread conclusions dropped from 2.12B to 1.26B with identical taxonomies.

## Budget-bounded reasoning and edits

Sparkles bounds query expansion, incremental maintenance, and disjunctive fallback so reasoning stays within fixed memory and latency budgets.

### Factored OWL 2 QL choices

Expanding `A(x) ∧ B(y) ∧ C(z)` across 22 subclasses per type naively produces `22³ = 10,648` union branches. The [QL rewriter](../specs/F17-query-time-reasoning.md#owl-2-ql-rewriting) (PerfectRef) factors independent choices into SPARQL `VALUES` lists inside one branch, fitting the 32-branch limit in [rewrite tests](../../crates/sparkles-reasoner/src/qlrewrite/tests.rs) even with reflexive properties, `owl:Thing` left-hand inclusions, or datatype existentials. Rewrites past `budget.maxUnion` fall back to demand reasoning.

### Incremental RL closure updates

Sparkles retains derived facts, reads explicit facts from storage, updates only affected deductions on supported edits, and checks alternative proofs on deletion. On a [13.1M-triple dataset](../benchmarks/reasoning/RESULTS.md#small-incremental-runs), initial materialization took 20.8 s, editing 1,000 triples took 40.5 ms, and reverting took 44.5 ms.

### Incremental EL context reuse

The classifier tracks inter-context dependencies and clears only affected contexts on supported edits. Across 600 edits and restores in the [EL edit suite](../benchmarks/el-classification/RESULTS.md#incremental-classification-against-elk), every run reused prior work with a median of 1 cleared context (broad hierarchy edits still cost more).

### Horn bounds and module fallback for DL

Weakening disjunctions gives a lower Horn bound. Picking one disjunct gives an upper Horn bound.

For inputs with at least one million axioms, the initial bounds pass raises the default Horn memory allowance from 2 GiB to 4 GiB. This gives large indexes more room during classification. An explicit Horn allowance takes precedence, and the overall memory limit still applies.

Repeated Horn passes can share the normalization and name indexes of simple class inclusions and assertions. Each pass copies the prepared prefix and builds its rules with the remaining axioms. The retained prefix uses at most one eighth of the memory budget, capped at 384 MiB. Runs with a cancellation callback, a deadline or an external memory charge skip the cache.

With an overall budget of at least 4 GiB and no explicit or automatic Horn allowance, the classifier may keep up to 768 MiB of refined lower-bound state. The retained state and other live scratch must fit within one quarter of the budget. This avoids repeating saturation when the remaining checks prove no new facts.

Definition projection keeps the core taxonomy while it checks source and target classes. A common superclass proved for every disjunct in the core also bounds their union in each batch. The classifier checks the requested rows or columns and releases the core taxonomy before assembling the result.

| Bound outcome | Implication | Action |
|---|---|---|
| Lower bound proves relation | Holds in every model | Keep relation |
| Upper bound rules it out | Counterexample exists | Drop candidate |
| Bounds disagree | Undecided | Check preserving axiom *module* |

If module checks exceed limits, Sparkles reports incomplete coverage ([module comparisons](../benchmarks/el-classification/RESULTS.md#split-upper-bounds-and-the-sriqd-module-tableau), [ORE DL sweeps](../benchmarks/el-classification/RESULTS.md#classification-coverage)). Always verify `complete` rather than relying on process exit code.

## Comparisons with other reasoners

Sparkles benchmarks each engine against established reasoners under documented timing boundaries and answer checks.

| Workload | Measured result | Scope |
|---|---|---|
| [Horn with individuals](../benchmarks/el-classification/RESULTS.md#the-horn-rules-with-individuals-against-konclude) | 1-thread geomean: Sparkles 9.61 ms, Konclude 119.5 ms, HermiT 390.6 ms | 44 ORE files completed by all three (Konclude includes hierarchy write; 3 more lacked HermiT) |
| [EL classification](../benchmarks/el-classification/RESULTS.md#against-elk) | 8 threads: GO 77 vs 579 ms; ChEBI lite 393 vs 2,591 ms (ELK) | Excludes parsing; identical taxonomies; [large removals](../benchmarks/el-classification/RESULTS.md#incremental-classification-against-elk) favor ELK |
| [RL materialization](../benchmarks/reasoning/RESULTS.md#against-nemo) | LUBM(100), 1 thread: Sparkles 32.8 s vs Nemo 304.3 s total (202.4 s reasoning) | Identical derived graphs; Sparkles reads loaded store, Nemo reads encoded triples |
| [ROBOT release workflow](../benchmarks/el-classification/RESULTS.md#robot-workflows) | GO `reason`: Sparkles 3.45 s vs ROBOT 14.04 s | Equivalent output ontologies including file I/O |
