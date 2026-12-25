---
description: How Sparkles reduces the work of OWL 2 RL materialization, QL query rewriting, EL classification and bounded DL reasoning, with measured effects and limits.
---

# OWL 2 reasoning architecture and optimizations

Naive rule engines re-derive identical facts across transitive paths, property chains, and disjunctive choices. Sparkles cuts that work across `sparkles-reasoner` (rule closures and QL rewriting) and `sparkles-owl` (consequence-based saturation) while enforcing memory and fallback bounds.

| Task | Question | Reused artifact |
|---|---|---|
| OWL 2 RL materialization | Which facts follow from rules? | Fresh inferred graph read by later queries. |
| OWL 2 QL rewriting | Which stored facts answer this query? | Rewritten query scanning existing indexes. |
| EL, Horn, and DL classification | Which classes are subclasses, equivalent, or empty? | Taxonomy and retained deductions across edits. |

See [architecture](../ARCHITECTURE.md#derived-data-search-schema-and-inference), [reasoning](README.md), and [classification](owl-classification.md).

## Work selection across engines

Because multiple proofs can derive the same fact, deletions must check alternative proofs. The reasoner crate computes a rule closure via materialization, demand derivation, or QL rewriting. The OWL crate computes saturation: EL and Horn rules add definite consequences immediately, while disjunctions require case analysis across [classifier tiers](owl-classification.md).

## Execution time reductions

Five changes replace redundant intermediate derivations with direct reachability, worker-local contexts, reduced automata, parallel preparation, and batched link delivery.

![Time saved in five Sparkles comparisons. RL closure operators saved 92.9%, EL classification changes 90.4%, Horn automata reduction 75.3%, parallel EL processing 56.9% and batched Horn links 46.4%.](../images/owl-reasoning-impact.svg)

Each bar compares two Sparkles builds on one workload and host; percentages are not additive. Linked reports record workloads that slowed down.

### 1. Direct reachability in RL

Overlapping transitive paths such as `partOf` force semi-naive joins to re-derive identical pairs. Sparkles condenses mutually reachable nodes into strongly connected components and computes reachability once per component. Union-find stores `owl:sameAs` classes in linear space (enumerating ordered pairs remains quadratic).

On [OWL2Bench Q7](../benchmarks/reasoning/RESULTS.md#query-time-closure-operators-on-owl2bench), both plans returned 1,685 rows while peak RSS fell from 2,323 to 1,226 MiB. On [5-university materialization](../benchmarks/reasoning/RESULTS.md#owl2bench), joins exhausted 14 GiB while closure operators derived 52,966,139 triples in under 45 s.

### 2. Worker-local EL contexts

Grouping deductions for one class or expression into a context applies local chains before queueing cross-context messages. On ORE 1559 ([EL scaling](../specs/F24-owl-classification/SPEC.md#the-owl-2-el-classifier)), local contexts, fewer copies, and parallel taxonomy construction cut classification from 8,099 to 781 ms and peak RSS from 3,593 to 1,773 MiB.

### 3. Reduced Horn property-chain automata

Finite automata track partial property-chain matches. Merging equivalent suffix states and pruning superproperty-covered or unreachable transitions cut [ORE 9654](../benchmarks/el-classification/RESULTS.md#reduced-automata-of-the-horn-rules) conclusions from 45.9M to 9.6M and peak RSS from 1,359 to 665 MiB (ORE 14817 was slightly slower on 1 thread).

### 4. Parallel EL normalization and buffered delivery

Workers normalize axiom chunks in parallel, reconcile shared names, and buffer outgoing messages. On ChEBI lite ([8-thread comparison](../specs/F24-owl-classification/SPEC.md#the-owl-2-el-classifier)), saturation fell from 737 to 273 ms while peak RSS rose from 911 to 988 MiB. Normalization drops to 1 thread if chunks exceed budget.

### 5. Destination-batched Horn links

Grouping cross-context link messages by destination with sorted headers discards duplicates before forming incoming-by-outgoing pairs. On [ORE 8737](../benchmarks/el-classification/RESULTS.md#link-products-in-runs), 4-thread conclusions dropped from 2.12B to 1.26B with identical taxonomies.

## Budget-bounded reasoning and edits

Query expansion, incremental updates, and disjunctive fallback stay within fixed memory and latency budgets.

- **Factored OWL 2 QL choices:** expanding three types across 22 subclasses each naively yields 10,648 branches. The [QL rewriter](../specs/F17-query-time-reasoning.md#owl-2-ql-rewriting) factors independent choices into `VALUES` lists inside one branch, fitting the 32-branch limit in [rewrite tests](../../crates/sparkles-reasoner/src/qlrewrite/tests.rs). Rewrites past `budget.maxUnion` fall back to demand.
- **Incremental RL updates:** retained closures read explicit facts from storage, updating affected deductions and checking alternative proofs on delete. On a [13.1M-triple dataset](../benchmarks/reasoning/RESULTS.md#small-incremental-runs), initial materialization took 20.8 s, editing 1,000 triples took 40.5 ms, and reverting took 44.5 ms.
- **Incremental EL context reuse:** dependency tracking clears only affected contexts. Across 600 edits and restores in the [EL edit suite](../benchmarks/el-classification/RESULTS.md#incremental-classification-against-elk), every run reused prior work with a median of 1 cleared context.

### Horn bounds and module fallback for DL

Weakening disjunctions yields a lower Horn bound; picking one disjunct yields an upper Horn bound.

```mermaid
flowchart TD
    onto["Disjunctive ontology"] --> lower["Lower Horn bound"]
    onto --> upper["Upper Horn bound"]
    lower --> cmp{"Bounds agree?"}
    upper --> cmp
    cmp -->|"lower proves"| keep["Keep subsumption"]
    cmp -->|"upper refutes"| drop["Drop candidate"]
    cmp -->|"undecided"| mod["Check preserving axiom module"]
    mod --> fit{"Within limits?"}
    fit -->|"yes"| exact["Exact result"]
    fit -->|"no"| inc["Report incomplete"]
```

- **Adaptive Horn allowance:** inputs with at least 1 million axioms raise the default Horn allowance from 2 GiB to 4 GiB unless overridden; the overall memory cap still applies.
- **Shared prefix cache:** repeated Horn passes reuse normalization and name indexes for simple inclusions and assertions (up to one eighth of budget, max 384 MiB). Runs with a cancellation callback, deadline, or external memory charge skip this cache.
- **Refined lower-bound retention:** budgets of at least 4 GiB without an explicit or automatic Horn allowance keep up to 768 MiB of refined lower-bound state; retained state and other live scratch together stay within one quarter of the budget.
- **Definition projection:** keeps the core taxonomy while checking source and target classes; a common superclass proved for every disjunct bounds their union per batch.

Module checks past limits report incomplete coverage ([module comparisons](../benchmarks/el-classification/RESULTS.md#split-upper-bounds-and-the-sriqd-module-tableau), [ORE DL sweeps](../benchmarks/el-classification/RESULTS.md#classification-coverage)). Verify `complete` instead of exit code.

## Comparisons with other reasoners

Each benchmark checks identical outputs under documented timing boundaries.

| Workload | Measured result | Scope |
|---|---|---|
| [Horn with individuals](../benchmarks/el-classification/RESULTS.md#the-horn-rules-with-individuals-against-konclude) | 1-thread geomean: Sparkles 9.61 ms, Konclude 119.5 ms, HermiT 390.6 ms | 44 ORE files completed by all three; Konclude includes hierarchy write. |
| [EL classification](../benchmarks/el-classification/RESULTS.md#against-elk) | 8 threads: GO 77 vs 579 ms; ChEBI lite 393 vs 2,591 ms (ELK) | Excludes parsing; identical taxonomies; large removals favor ELK. |
| [RL materialization](../benchmarks/reasoning/RESULTS.md#against-nemo) | LUBM(100), 1 thread: Sparkles 32.8 s vs Nemo 304.3 s total (202.4 s reasoning) | Identical derived graphs; Sparkles reads loaded store, Nemo reads encoded triples. |
| [ROBOT release workflow](../benchmarks/el-classification/RESULTS.md#robot-workflows) | GO `reason`: Sparkles 3.45 s vs ROBOT 14.04 s | Equivalent output ontologies including file I/O. |

## Status and limits

Optimizations run by default with automatic budget fallback. Known tradeoffs are quadratic ordered-pair enumeration for `owl:sameAs`, 1-thread fallback for oversized EL normalization chunks, slower large removals than ELK, and uncertified modules outside SROIQ(D) tableau bounds.
