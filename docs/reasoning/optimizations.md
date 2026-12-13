---
description: How Sparkles reduces the work of OWL 2 RL materialization, QL query rewriting, EL classification and bounded DL reasoning, with measured effects and limits.
---

# OWL 2 reasoning architecture and optimizations

Suppose the ontology says `Bicycle ⊑ Vehicle` and the data says `Bicycle(b)`.
In first-order logic, applying `∀x (Bicycle(x) → Vehicle(x))` to `b` gives
`Vehicle(b)`. Where should a reasoner do that work?

For a query asking for all vehicles, Sparkles can store the consequence in
advance or expand the query to look for bicycles too. A different task,
*classification*, asks which subclass relationships follow from the axioms.
It can establish `Bicycle ⊑ Vehicle` even in a dataset with no bicycles.

| Task | Question | What Sparkles can reuse |
|---|---|---|
| OWL 2 RL materialization | Which facts follow from the rules? | Later queries can read `Vehicle(b)` from the inferred graph while it is fresh. |
| OWL 2 QL rewriting | Which stored facts would answer this query? | The rewritten query uses existing indexes to find both explicit vehicle types and bicycle types. |
| EL, Horn and bounded DL classification | Which classes are subclasses, equivalent or necessarily empty? | The resulting hierarchy, or *taxonomy*, answers subclass queries. The classifier can retain intermediate deductions across supported edits. |

The first five examples rank [measured time savings](#where-execution-time-falls).
The next four explain [what fits within a fixed budget](#what-fits-within-a-fixed-budget),
including how Sparkles handles edits and checks completeness.

The [system architecture](../ARCHITECTURE.md#derived-data-search-schema-and-inference)
describes how these results relate to stored RDF. The [reasoning guide](README.md)
covers query modes and freshness. The [classifier guide](owl-classification.md)
covers supported axioms, coverage reports and ontology commands.

## How the engine chooses the work

Several proofs can lead to the same conclusion. Consider two more axioms, `Bicycle ⊑ Cycle` and `Cycle ⊑ Vehicle`.
There are now two proofs that `b` is a vehicle. Either proof suffices to
derive the fact. If an edit removes the direct subclass axiom, the second
proof still matters.

The RDF rule engine in `sparkles-reasoner` can apply rules until no new facts
follow. This fixed point is the *closure*. Materialization stores the derived
facts. Demand reasoning starts from a query and restricts the derivation to
relevant facts. QL rewriting moves the implications into the query itself.

The classifier in `sparkles-owl` also computes a fixed point, called
*saturation*. In EL and Horn reasoning, rules can add definite consequences
as soon as their premises hold. Disjunction introduces a different problem.
From `Cycle ⊑ Bicycle ⊔ Tricycle` alone, neither subclass choice follows.
If both alternatives imply `Vehicle`, the classifier can still conclude
`Cycle ⊑ Vehicle`. The [classifier tiers](owl-classification.md) describe
how Sparkles handles increasingly expressive axioms.

## Where execution time falls

The largest measured reductions in these examples come from avoiding intermediate
results. A rule can compute reachability directly, a classifier can keep deductions
local to a worker, and a property chain can use fewer states.

![Time saved in five Sparkles comparisons. RL closure operators saved 92.9%, EL classification changes 90.4%, Horn automata reduction 75.3%, parallel EL processing 56.9% and batched Horn links 46.4%.](../images/owl-reasoning-impact.svg)

Each bar compares two Sparkles builds on one workload and host. The examples
are ordered by the fraction of elapsed time saved. They measure different stages
and some changes build on earlier ones, so the percentages cannot be added.
The linked reports give the other workloads, including cases that got slower.

### 1. Compute reachability directly in RL

Suppose `partOf` is transitive. A bolt belongs to two assemblies, each of
which belongs to the same machine. Both paths imply the same pair
`partOf(bolt, machine)`. In a graph with many overlapping paths, finding
all the ways to reach a destination can cost much more than recording the
destination once.

A standard *semi-naive* evaluator joins newly derived facts with known facts
at each step. Several joins can still produce the same pair. Sparkles groups
mutually reachable nodes into strongly connected components. The graph of
components is acyclic, so the engine can compute reachable destinations for
a whole component together.

Equality has a related shortcut. For `owl:sameAs`, union-find stores one
equivalence class for a group of names. Tracking a group of `n` names takes
linear space, though listing every implied ordered pair can still take
quadratic space.

On [OWL2Bench query 7](../benchmarks/reasoning/RESULTS.md#query-time-closure-operators-on-owl2bench),
both plans returned 1,685 rows. Peak resident memory fell from 2,323 to
1,226 MiB. For [full materialization](../benchmarks/reasoning/RESULTS.md#owl2bench-and-closure-operators)
with five universities, joins exhausted the 14 GiB allowance. The operators
derived 52,966,139 triples in under 45 seconds. LUBM has shorter transitive
paths and showed little change.

### 2. Keep EL deductions close to their premises

Suppose `Bicycle ⊑ Cycle`, `Cycle ⊑ Vehicle` and `Vehicle ⊑ Artifact`.
Once a worker derives `Bicycle ⊑ Vehicle`, it has the premise needed to
derive `Bicycle ⊑ Artifact`. Sending the first conclusion through a shared
queue would make a second worker retrieve information already at hand.

Sparkles groups deductions about one class or expression in a *context*.
A worker applies several rules locally before sending consequences to other
contexts. On ORE 1559, the [EL scaling comparison](../specs/F24-owl-classification/SPEC.md#the-owl-2-el-classifier)
measured this change together with fewer axiom copies and parallel taxonomy
construction. Classification fell from 8,099 to 781 ms and peak resident
memory fell from 3,593 to 1,773 MiB.

### 3. Reduce the automata for Horn property chains

Suppose `hasParent ∘ hasParent ⊑ hasGrandparent` and every grandparent of
`a` is a physician. After following one parent link from `a`, the reasoner
needs to remember that one more parent link will imply `Physician` at the
destination.

A finite automaton records how much of a path has matched. If two states
accept exactly the same remaining paths, a single state suffices for both.
Sparkles also removes transitions covered by a superproperty and transitions
that no link can use. Fewer states mean fewer intermediate facts of the form
“this restriction still has to travel along these paths.”

On [ORE 9654](../benchmarks/el-classification/RESULTS.md#reduced-automata-of-the-horn-rules),
the number of conclusions fell from 45.9 million to 9.6 million. Peak resident
memory fell from 1,359 to 665 MiB. On ORE 14817 fewer conclusions still took
slightly longer on one thread.

### 4. Parallelize EL preparation and delivery

The axioms `A ⊑ B ⊓ C` and the pair `A ⊑ B`, `A ⊑ C` have the same
meaning. Converting varied input forms into a common set of simple rules is
called *normalization*. Workers can prepare separate chunks of axioms in
parallel, then reconcile names shared across chunks.

During saturation, workers also buffer outgoing deductions and deliver
several together. On ChEBI lite, the [eight-thread comparison](../specs/F24-owl-classification/SPEC.md#the-owl-2-el-classifier)
reduced saturation from 737 to 273 ms. The chart includes preparation and
taxonomy construction too. Holding names and messages in memory raised peak
resident memory from 911 to 988 MiB. Normalization runs on one thread if
the chunks would exceed the budget.

### 5. Batch Horn link combinations by destination

For a transitive property `r`, each incoming link `r(x, y)` can combine
with each outgoing link `r(y, z)` to imply `r(x, z)`. With `m` incoming and
`n` outgoing links, there are `m × n` candidate pairs. Once those pairs have
been processed, one new incoming link adds only `n` combinations.

Sparkles applies this idea to links between classifier contexts. It groups
the resulting messages by destination and sorts the group headers. The
receiving worker can discard conclusions it already holds. On [ORE 8737](../benchmarks/el-classification/RESULTS.md#link-products-in-runs)
the four-thread run processed 1.26 billion conclusions instead of 2.12 billion
and produced the same taxonomy.

## What fits within a fixed budget

Some changes affect which questions the engine can answer or how much state it
retains. A smaller query plan, a cheaper edit and a more complete classification
have different measures of success.

### Keep independent QL choices separate

Suppose a query asks for triples of individuals satisfying `A(x) ∧ B(y) ∧ C(z)`.
Each type can match any of 22 named classes after accounting for subclasses.
Writing a separate query branch for every combination takes `22³ = 10,648` branches.
The same condition can be written as three membership tests, one per
variable, each with a list of 22 allowed classes.

The [QL rewriter](../specs/F17-query-time-reasoning.md#owl-2-ql-rewriting)
uses the PerfectRef algorithm to find alternative patterns that imply the
query. When the choices are independent, SPARQL `VALUES` tables hold the
lists inside one branch. This fits the 32-branch limit in the
[rewrite tests](../../crates/sparkles-reasoner/src/qlrewrite/tests.rs).
The database may still find many matching combinations at execution time.

The rewriter can still factor independent choices when the ontology contains
reflexive properties, inclusions with `owl:Thing` on the left or datatype
existentials. If the rewrite exceeds `budget.maxUnion`, the engine falls
back to demand reasoning for that pattern.

### Update an RL closure after an edit

Removing `Bicycle ⊑ Vehicle` leaves the proof through `Cycle` intact.
Deleting every fact that used the removed axiom would lose valid answers.
Recomputing the entire closure would repeat work on unrelated facts.

Sparkles keeps derived facts and reads explicit facts from the store. For
supported edits it updates affected deductions and checks for other proofs
on deletion. On a [13.1-million-triple dataset](../benchmarks/reasoning/RESULTS.md#small-incremental-runs),
initial materialization took 20.8 s. Changing 1,000 triples took 40.5 ms and
undoing the change took 44.5 ms.

### Reuse class deductions across edits

An edit to the definition of `Vehicle` can affect deductions about
`Bicycle` through the subclass chain. A class with no dependency on that
definition can keep its deductions. The classifier tracks these dependencies
between contexts and clears affected contexts for supported edits.

In the [EL edit suite](../benchmarks/el-classification/RESULTS.md#incremental-classification-against-elk-item-793),
all 600 edits and restores reused previous work. The median edit cleared one
context. Edits affecting a large part of the hierarchy can cost much more.

### Reserve exact DL reasoning for unresolved questions

Consider again `Cycle ⊑ Bicycle ⊔ Tricycle`. Requiring every cycle to be
a bicycle gives a stronger theory. Dropping the disjunction gives a weaker
one. A consequence proved in the weaker theory holds in the original.
A consequence absent even from the stronger theory cannot follow from the
original.
If the stronger theory proves it and the weaker one does not, the original
question remains open.

Sparkles constructs Horn approximations that bound the set of consequences.
For a candidate subclass relation, the two bounds give three cases.

| Result | What follows | Next step |
|---|---|---|
| The lower bound proves it. | The relation holds in every model of the original ontology. | Keep the relation. |
| The upper bound rules it out. | A model of the stronger theory is also a counterexample for the original. | Remove the candidate. |
| The bounds disagree. | The approximations leave the relation undecided. | Where possible, check a smaller set of axioms that preserves the answer to this question. |

Such a set of axioms is called a *module*. If the remaining checks exceed a
limit, Sparkles reports incomplete coverage. The [module comparisons](../benchmarks/el-classification/RESULTS.md#split-upper-bounds-and-the-sriqd-module-tableau)
check consistency, the class hierarchy and individual types separately.
Across the measured builds in a [384-input ORE DL sweep](../benchmarks/el-classification/RESULTS.md#horn-bounds-on-the-ore-2015-dl-held-out-and-final-set),
the number of complete results rose from 266 to 345. A successful process
exit alone gives no guarantee of a complete taxonomy.

## Comparisons with other reasoners

These results measure the combined implementation on specific inputs. Each
comparison uses its own timing boundary. The reports link to the inputs,
revisions, thread counts and answer checks.

| Workload | Measured result | Scope |
|---|---|---|
| [Horn classification with individuals](../benchmarks/el-classification/RESULTS.md#the-horn-rules-with-individuals-against-konclude) | One-thread geometric means were 9.61 ms for Sparkles, 119.5 ms for Konclude and 390.6 ms for HermiT. | All three completed these 44 files. Konclude's time includes writing the hierarchy. Three further files lacked a completed HermiT result. |
| [EL classification](../benchmarks/el-classification/RESULTS.md#against-elk) | On eight threads, Gene Ontology took 77 ms with Sparkles and 579 ms with ELK. ChEBI lite took 393 and 2,591 ms. | Both timers exclude parsing. The taxonomies agreed. [Incremental edits](../benchmarks/el-classification/RESULTS.md#incremental-classification-against-elk-item-793) favor ELK on some large removals. |
| [RL materialization](../benchmarks/reasoning/RESULTS.md#against-nemo) | LUBM with 100 universities took 32.8 s with Sparkles on one thread. Nemo took 304.3 s overall and 202.4 s for reasoning. | The derived graphs matched. Sparkles started from a loaded store and wrote the graph. Nemo read encoded triples and wrote its output. |
| [Ontology release workflows](../benchmarks/el-classification/RESULTS.md#robot-workflows) | On Gene Ontology, Sparkles completed `reason` in 3.45 s and ROBOT took 14.04 s. | Both commands wrote equivalent ontologies. The comparison includes reading and writing the files. |
