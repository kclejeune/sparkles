# F23: Reasoner core

> **Status:** implemented in part. The quick-fixes phase is built, and the
> [Outcome](#outcome) records it.
>
> **Roadmap:** [item 456](../../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation) holds this work. Each candidate phase below gets
> its own numbered roadmap item when it is ready to start, and the items already numbered
> are named in their phase. The [implementation plan](PLAN.md) orders the remaining
> phases, fixes the representation and maintenance decisions and gives each phase its
> files, gates and routine and judgment portions.

The design covers specialized closure operators, complete OWL 2 RL rules, cost-based rule planning, a columnar derived tier, compact provenance, a native n-ary Datalog core, rule frontends and one incremental-maintenance core shared with views.

## Problem and goal

The reasoner evaluates transitive, symmetric and equivalence relations through
generic non-linear rules, so OWL2Bench under OWL RL fails at 5 universities with 213
million `prp-trp` candidates at 2. The OWL 2 RL rule file lacks `prp-key`, `cls-maxqc4`,
the cardinality-zero rules, the datatype rules and property chains longer than three.
Rule join order is greedy with independence estimates. Derived facts cost about 135 bytes
each in a row table with 32-bit row ids, and the reasoner has one ternary relation. Its
backward and forward maintenance and the incremental core of
[F13](../F13-incremental-views-and-provenance.md) are separate frameworks, each with
fallbacks to a full run.

The goal is a reasoner core that completes OWL 2 RL, scales its closures and derived
facts, and shares one maintenance core with views.

## Scope

Three quick fixes come first and need no structural change. These are the closure
operators, item 485, the missing OWL 2 RL rules, item 486, and cost-based rule-body
planning, item 487. The core then moves to a columnar derived tier with merge-join rule
evaluation and derivation records as its compact provenance, and the shared
incremental-maintenance core follows them, after item 547's LUBM measurements. The rule
frontends and the native n-ary Datalog core come after the tier, as the
[plan](PLAN.md#phases) orders them. RDFS on read becomes one rule profile only at
measured parity with the current rewrite.

The phases of [F16](../F16-materialization-at-scale.md#outcome) and
[F17](../F17-query-time-reasoning.md#outcome) that stay with those specs are listed in
their Roadmap follow-ups. OWL classification is a separate engine in
[F24](../F24-owl-classification/README.md), which works on the axiom model of
[F21](../F21-ontology-api.md) rather than on this rule core.

## Candidate phases

### Quick fixes

**Specialized closure operators for transitive, symmetric and equivalence relations.** Detect transitive properties, subClassOf, subPropertyOf, sameAs and equivalence and evaluate them through SCC condensation with a linear or reachability closure and union-find for equivalence. prp-trp, scm-sco and eq-trans are generic non-linear rules. OWL2Bench under OWL RL fails at 5 universities with 213M prp-trp candidates at 2. It depends on item 9. Roadmap item 485 holds this phase.

**Missing OWL 2 RL rules.** Add prp-key (hasKey), cls-maxqc4, cardinality-zero rules, the dt-* datatype rules and property chains of any length. The rule file has none of prp-key, cls-maxqc4 or dt-* and only prp-spo2-2 and prp-spo2-3 for chains. Full OWL 2 RL is a conformance claim. Roadmap item 486 holds this phase.

**Cost-based rule-body planning that shares the SPARQL estimator.** Reuse characteristic sets and probes in rule planning, run DP for bodies of up to about six atoms, and replan when delta ratios shift. Rule join order is greedy with independence estimates (`engine.rs`:458-575). Roadmap item 487 holds this phase.

### Core

**Columnar sorted derived tier with merge-join rule evaluation.** Replace the reasoner's row table and hash lists with immutable sorted per-predicate column runs plus a small mutable delta, and evaluate rule steps with merge or galloping joins. Derived facts cost about 135 bytes each and use u32 row ids, which caps the tier at about 4.29B rows. RDFox reaches about 40 to 60 bytes per fact. The [plan](PLAN.md#the-derived-tier-is-columnar-and-sorted) fixes its layout and proposes that item 9 Phase 2's derived layer be written from the tier's sorted runs, which the maintainer decides. Roadmap item 835 holds this phase.

**Compact provenance with derivation records and bounded witnesses.** Store one derivation record per derived fact, the rule and the body facts of the instance that first derived it, in columnar form, enabling deletion that checks only broken records, Why answers and reviewed-only visibility without re-derivation. Explanations are re-derived on demand. F13 §4.3 rules out counts for recursive maintenance because a fact in a cycle can support itself, and the [plan](PLAN.md#provenance-is-a-derivation-record-per-fact-with-counts-only-where-measured) keeps counts out of the design unless a measurement on non-recursive strata shows them faster than the record check. It depends on items 18, 285, 415 and 416, and roadmap item 836 holds this phase.

**Compiled or specialized rule kernels.** Generate native kernels for the fixed RDFS and OWL RL profiles, or JIT rule plans, to remove interpretive Step dispatch. Rules run through the interpreted Eval walk. Typical gains are 2 to 5 times per rule. It depends on item 9.

**Native n-ary Datalog core with existential rules and aggregates in recursion.** Make a general Datalog IR with n-ary IDB predicates, a restricted chase with MFA or joint-acyclicity checks, stratified negation and monotonic aggregates in recursion, with Jena rules as one frontend. Aggregates arrive in phases, with stratified aggregates first and monotone aggregates in recursion second, both after the columnar derived tier (*columnar sorted derived tier with merge-join rule evaluation*). The reasoner has one ternary relation (`demand.rs`:6). C24 §6.4 to §6.5 already plans n-ary relations encoded through makeSkolem tuple nodes and weakly acyclic existentials, so the remaining gap is a native n-ary representation, the restricted chase and recursive aggregates. The tier's runs are fixed-width tuples, so an n-ary relation is an order over more columns, and item 72's surface syntax is one frontend of the IR rather than a prerequisite. Roadmap item 839 holds this phase.

**SHACL-AF rules, SPIN translation, N3 rules and SWRL import.** Run `sh:TripleRule` and `sh:SPARQLRule` with `sh:order` and `sh:condition` as materialization with incremental maintenance, translate SPIN to SHACL-AF, and translate N3 and the DL-safe SWRL subset into the rule IR. SHACL-AF rules run natively. SWRL is limited to DL-safe rules, and SWRL, SPIN and N3 are translated to the rule engine rather than evaluated by their own engines. SHACL-AF and SPIN are absent from code and docs. TopBraid users depend on SHACL rules and Jena supports them. SWRL is common in bio ontology projects. SHACL-AF, SPIN and N3 need only the triple relation and follow the tier, and the SWRL import depends on item 71. Roadmap item 838 holds the SHACL-AF and SPIN phase.

### Convergence

**RDFS as one rule profile with the shared explainer.** Express Jena's RDFS as an rdfs-jena rule profile specialized against the closed schema, lower it to the UNION rewrite only when faster, and replace the hand-written RDFS-on-read explainer with the shared Search. RDFS is implemented three times plus a 598-line hand-written explainer. Item 53 deepens the duplication, and no gated benchmark exists for RDFS on read. It depends on items 53 and 190.

**Explanation routing after the RDFS merge.** Route explanations through one source chain once RDFS on read uses the shared explainer, and stop doubling table keys for explanation sessions. The routing chain tries materialized, then demand, then RDFS on read. It depends on items 18, 285 and 286.

**Entailment analysis in memory.** Diagnose over the derived tier plus the base in memory instead of copying inputs to a private store and materializing again. `analysis.rs` calls its own path the full-closure fallback. Wait for item 18 Phase 3 or F22 evidence that the cost matters. It depends on items 18 and 340.

**One incremental-maintenance core for rules and views.** Make the reasoner's rule engine over the derived tier a `Program` of item 417's fixed-point operator, which is a record-based backward/forward maintainer rather than a timestamped circuit, maintain the closure operators' relations inside it, emit the tier's change as a Z-set that views read, and share one Footprint type, so rules that read lists, and stratified noValue once the full run's negation semantics are decided, are maintained instead of falling back to a full run. The reasoner's backward/forward maintenance and the incr core are separate frameworks with recompute fallbacks on both sides, and footprints are computed four times. F13 §4.3 plans the reasoner plug-in. It depends on items 415, 417 and 547 and on the derivation records, and item 221 builds on its Z-set output. The [plan](PLAN.md#one-maintenance-core-is-the-record-based-backwardforward-maintainer) gives the design and the correctness argument, and roadmap item 837 holds this phase.

## Dependencies

* The gates of items 469 to 473, in particular the demand and RDFS-on-read benchmark of
  item 472, exist before the quick fixes land.
* The plan proposes writing item 9's derived layer from the columnar tier, and item 9's
  representatives supply the canonical equality that the equality rules read.
* Item 417's fixed-point operator and item 547's LUBM measurements come before the shared
  maintenance core, which also needs item 415 and the derivation records. Item 221 reads
  the core's Z-set output, and item 418's aggregates are maintained by the views side.
* Item 72 defines the Datalog surface syntax that the n-ary core evaluates, and item 71
  supplies the axiom model that the SWRL import reads.
* Item 190's forge measurements come before the RDFS profile merge.

## Acceptance gates

* `bench:lubm`, `bench:reasoner`, the incremental differential tests and the demand gate
  of item 472 show no regression beyond 5% on forge.
* OWL2Bench under OWL RL completes at 5 universities and above once the closure operators
  land.
* The OWL 2 RL rule set covers every rule of the W3C OWL 2 Profiles §4.3 tables, each with
  a test.
* The derived tier keeps its memory per fact below the current 135 bytes, and its measured
  figure is recorded beside the RDFox reference of about 40 to 60 bytes.
* The shared maintenance core gives the same closure as a full run after every change in
  the differential tests, including deletions, blank-node rules and aggregates.

## Non-goals

* OWL 2 EL and DL classification, which [F24](../F24-owl-classification/README.md)
  holds.
* Evaluating SWRL, SPIN or N3 with their own engines. They are translated into the rule
  engine.

## Design constraints

Aggregates in the Datalog core arrive in two phases, stratified aggregates first
and monotone aggregates in recursion second, and both follow the columnar derived tier.
SHACL-AF rules run natively. SWRL is limited to its DL-safe subset, and SWRL, SPIN and N3
are translated to the rule engine.

## Provenance

This design derives from Sparkles' existing specs and code. Its phases also draw on the published papers, standards and public documentation of these sources: Differential Dataflow (McSherry et al. CIDR 2013), DBSP (Budiu et al. VLDB 2023), DDlog, RDFox transitive closure handling, Souffle eqrel, GraphDB sameAs optimization, Nuutila TC, VLog (Urbani et al. AAAI 2016), Nemo (Ivliev et al. KR 2022), Souffle B-tree and brie, Nemo, VLog, RDFox Datalog extensions, Souffle, RDFox dynamic planning, Souffle profile-guided scheduling, Green, Karvounarakis and Tannen PODS 2007, ProvSQL, RDFox counting, TopBraid SHACL-AF, EYE reasoner, W3C SWRL submission, Souffle (Jordan et al. CAV 2016) and Carac. The [plan](PLAN.md) also draws on the
backward/forward algorithm of Motik, Nenov, Piro and Horrocks (AAAI 2015), on Nemo's
public program conventions through item 791, and on the W3C SHACL Advanced Features note.
The evaluation order of the SHACL rules follows the behaviour of TopQuadrant's TopBraid
SHACL API (`RuleEngine`, `TripleRule`, `SPARQLRule` and the `shaclinfer` tool), whose source
is under the Apache License 2.0, and its rule tests are vendored with that licence under
`crates/sparkles-reasoner/tests/shacl-af/topbraid`. The SPIN translation follows the SPIN
W3C Member Submission. No code from another project is copied.

## Outcome

The [F16 derived layer](../F16-materialization-at-scale.md#outcome) consumes
the live rows of the columnar tier and the engine's equality classes. It
indexes each canonical fact once per permutation. Demand sessions can build
the same index in private IDs over their permitted inputs. For independent
individual equality, the shared maintenance core tracks proofs in the input
spellings and the layer applies the current partition to those proofs.
Deletion of the last supporting link can therefore split a component without
rederiving the rule closure. Programs that generate equality through joins
retain the core's existing maintenance limits. A cold cache can require a full
run. The W3C RL harness also checks the layer against the same verdict list.

Item 1732 tracks offline certificate export and independent verification over
rule-named derivations. Item 836 retains ownership of core derivation records.

The quick-fixes phase is built. Roadmap items 485 and 486 shipped. The planner of item 487
was measured and not adopted, and item 939 orders rule bodies from sampled bindings
instead. The reasoner also records witnesses for F18 under item 416.
The columnar derived tier, the first phase of the core, is built under item 835. The
shared maintenance core of Phase 4 is built in exact mode under item 837, including the
second half of item 521 for incremental closure operators, while derivation records remain
for item 836 and stratified maintenance for `noValue` and negated atoms waits on item 839's
strata. The SHACL-AF and SPIN frontend of Phase 5 is built under item 838, with SPIN's RDF
syntax and template calls built under item 959 and incremental maintenance under item
958. The rule IR of the n-ary core is built under item 839, with its evaluation by
strata, maintenance, explanations, witnesses, demand and the rule frontend, and its
restricted chase and planner over relations remain. Demand binds the later columns of
relations under item 1102, so a chain queried from its object derives 7 facts instead of
481, against 1 for a rule per length. Phase 2, closure operators in demand
programs, is built as the first half of item 521, and item 521 closed when the demand
equality stage closed `owl:sameAs` with union-find. Item 518, literal value equality in
OWL 2 RL, is built as described under
[literal value equality](#literal-value-equality), and item 1742 extends it to the
`negative-property-assertion`, `same-different` and `all-different` diagnostics, which
now compare literals by data value as that section describes. The maintained derivation contract in
`crates/sparkles-reasoner/src/contract.rs` establishes the shared state identity, delta
input, typed fallback, budget reporting and exact parity verification surface over the
reasoner and fixed-point maintenance engines. The other core and convergence phases remain
under [item 456](../../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation).

### Memory of a full materialization

The peak resident set of `sparkles infer --full` on OWL2Bench is reached in the commit and
not in the rules. On OWL2Bench(5) the reasoner's budget peaks at 63 MB, since the compact
components keep the large closures out of the tier. The commit then rebuilds the index of
the whole dataset through the bulk builder, which held the 53 million rows in one sort of
32 bytes per row. Four changes under item 845 lower that peak.

* Rows with a named graph sort in 16 bytes, as default-graph rows already did, when the
  vocabulary has at most 2^28 terms and the values fit. The inferred graph is a named
  graph, so no materialization had used the short rows before.
* A graph replaced from sorted runs is rebuilt with sorts of at most about 8 million rows,
  and with half of that in each buffer that regroups a permutation. The batches that a sort
  reads have the same bound. Both take more rows when smaller runs would need a second
  merge pass. Other bulk loads keep the share of their memory plan. The files of the index
  are the same for every sort size.
* `sparkles infer` and `sparkles reason run` return freed memory to the system at once
  instead of after a second, so a phase does not run on top of the memory of the one before
  it. The next phase faults its pages in again. `MIMALLOC_PURGE_DELAY` sets another delay.
* The copy of the old rows and the inferred rows checks for cancellation and free disk
  space once in 32 steps. It had checked at every step of a key's decoding, each time with
  two system calls, which took most of the time of a materialization.

The [measurements](../../benchmarks/reasoning/RESULTS.md#memory-of-the-commit) are from a
shared host. Nemo still uses less memory on OWL2Bench(1).

### Columnar derived tier

`crates/sparkles-reasoner/src/tier` holds the derived facts. A fact gets a dense `u32`
id in the order of its first derivation, as the rows were numbered before, and its
subject, object and the index of its predicate live in one row of 24 bytes by id, of
which 4 are padding free for a later column. A tier whose first batch is large and whose
terms all fit 32 bits keeps rows of 12 bytes instead and turns to wide rows for good when a
fact does not fit. By this numbering the facts of one merge are an interval
of ids and the semi-naive ranges of the engine keep their meaning, and a hit in the
triple index checks its fact with one cache line. Each
predicate is a relation with its ids in ascending order and
two orders of its ids, by subject then id and by object then id. An order is a list of
immutable sorted runs, and a run keeps a fence key every eight entries, so a probe with a
bound subject or object searches the fence keys, which are few, and then the keys of at
most eight facts. The ascending ids are segments. A batch of 1,024 or more consecutive ids
of one predicate, such as the output of a closure operator, is an interval of 8 bytes, and
a consecutive batch of the same predicate extends it. Other ids are lists of 4 bytes each.
A merge whose facts all have one predicate reads their ids from that interval and does not
group them. A merge sorts its ids into each order as `(key, id)` entries of 16
bytes, or of 8 bytes when the rows are packed, since the 32 bits of a packed term order as
the term does. It sorts by least significant digit over the digits in which the keys differ when the
batch is large and the pool has at most three threads, and by a parallel comparison sort
otherwise, and builds the run from the sorted entries. It appends one run per order and
compacts the older runs first, from the newest back while the next older run is at most
twice their size and further back until eight runs remain, and a relation with a quarter
of its facts dead is rebuilt without them. The engine sets a compaction floor at the start of each iteration's delta,
so a run the iteration reads is never merged with older ones, and a batch added between
runs lowers the floor to its first id. Orders over the whole tier by subject and by
object serve atoms with a variable predicate and are built on demand. A probe with a
bound predicate alone reads the segments of the predicate's ids, and a count of a
predicate's facts over an id range is a binary search over the segments and in the lists
the range cuts. The triple index by hash stays, since the merge deduplicates its candidates through it and
`position` finds a fact by its triple in one lookup. The explicit flags of a maintained
closure are a bitmap of the tier beside the dead bitmap. `graph.rs` is a front over the
tier with the same interface, and the candidates of a probe are pieces of runs or id
ranges rather than a list of rows, filtered by the id range where a run is met in part.

The plan weighed two layouts. The first keeps each order as columns of subject, object
and id, 20 bytes per fact per order, with a position table of 8 bytes from id to place,
48 bytes in all. The second, which is built, keeps the fact by id once, 24 bytes in a row
that was three columns of 20 bytes until item 866, the predicate's id list, 4 bytes, and
each order as ids with fence keys, 5 bytes, 38 bytes in all, and pays an indirection for
each key it compares. The second was chosen because the memory gate of the phase is a
halving of the peak heap per derived fact and the candidate buffers, the term table and
the operators' workspace take a share of that peak the tier does not control, so the
smaller tier gives the gate room, and because the fence keys keep the indirect
comparisons of a probe to about three dependent reads. Packed rows and id intervals lower
the second layout to 22 bytes per fact for a predicate whose facts come in long batches,
and to 26 bytes for one whose ids are scattered. The first layout with terms of 32 bits
would take 32 bytes with the same position table, or 28 with a table of one order's
places alone, so its case is speed and not memory. Measuring the first layout
against it is roadmap item 862, and a merge that deduplicates against the sorted orders
without the triple index is item 863.

The base tier takes one id, 0, whatever its size, since an access reads all of it or none.
The derived ids start at 1 and may fill the rest of the 32 bits, so the size of the input
does not reduce them and no size of input is refused for its row numbers. Every path that
adds derived facts refuses a fact past the last id before it adds or prepares anything. The planner's
estimates and the bound of a deletion's visits read the base tier's size from the tier
rather than from the id range. A closure operator numbers the nodes and distinct edges of
one relation in 32 bits, and a relation past that is refused. Both refusals are capacity
errors and not memory errors, so a run does not answer them by deriving again without
derivation records.

The candidates of every probe are visited by ascending id, as the row lists gave them:
the id list of a predicate ascends, a probe with a bound subject or object finds ids
sorted by id within a run and the runs' id intervals ascend, and an id range ascends. The
facts an iteration derives therefore get the ids the previous tier gave them, and a
derived list link keeps its earliest value.

On wally, a 20-thread development host with 32 GiB, `sparkles infer --full` under
`owl-rl` on OWL2Bench with 5 universities derived 52,966,139 facts in six iterations with
both builds. The tier held them in 2,137 MB at the end, 40 bytes per derived fact with
the triple index and the cache of base facts, against about 135 bytes before, and RDFox
reports 40 to 60. The peak of the run did not fall with it. The budget's peak was
10.5 GB, 199 bytes per derived fact, and the peak resident set was 8.7 to 9.5 GiB against
9.0 to 10.0 GiB for the build before. The peak lies in the first iteration, where the
closure operators derive 52.4 million facts in one step: the step held 1.6 GB before the
merge of its outputs and the merge's buffers and probes of the base tier took the run to
its peak, so the tier is not where the memory of OWL2Bench(5) goes, which answers item
522's question. Roadmap item 865, below, bounds that step. On the quiet host the tier
build took 89 and 84 s at one thread against 77 and 70 s, and 41.0 and 42.0 s at 20
threads against 41.1 and 36.9 s. Its one-thread cost lies in the second iteration's
evaluation, 31.2 s against 24.4 s, and in the operators' step of the first, 18.2 s
against 13.2 s, which sorts the step's 52 million facts into the orders.

The closure operators merge their pairs into the tier in batches of four million (item
865). A batch enters the columns and the triple index as soon as it is full, so the next
batch is deduplicated against it, and a predicate's new facts are sorted into its orders
once when its closure is done, as one merge of the whole closure sorted them, so each
order still gets one run per closure and every fact keeps the id one merge would have
given it. The sink holds the graph while a predicate's closure runs, so no probe can read
the facts before they are indexed, and the probe roots assert that in debug builds. An
operator decides before it emits a pair whether it gives its rules back, an equivalence
by checking the literals of every class first and a guarded operator with a `notEqual`
filter by building each predicate's graph once for the check and once for the closure,
so a fallback has merged nothing, as it had when the step held every pair. The
columns double when a merge does not fit them, since a closure now arrives in many
merges. On OWL2Bench(5) the budget's peak fell from 10.5 GB to 4.2 GB, 80 bytes per
derived fact against 199, under the gate of half. The peak is now the sort of the
step's 52.4 million facts into the two orders at the end of the closure, 1.3 GB of keyed
entries and the two runs over the tier's 2.5 GB, and the intermediate peaks are the
doublings of the columns while a batch is merged. The tier ends at 2,467 MB, 47 bytes per
fact, since the columns hold the capacity of their last doubling. The peak resident set
of the whole `infer` command did not fall, 9.6 to 10.9 GiB against 9.4 to 10.0 GiB for
the build before, because the command commits the 53 million derived triples to the
store after reasoning, and a profile of the command finds that commit, which sorts the
quads on every thread, in most of its samples in both builds.

The tier was slower at one thread on OWL2Bench(5) when the batches landed: 88.6 and
84.5 s against 70.3 and 67.1 s, and 41.3 and 38.4 s against 38.3 and 34.3 s at 20 threads,
on a quiet wally. The per-rule times placed the cost in the second iteration's `prp-symp`,
14.8 s against 8.5 s, which rederives the facts of a symmetric closure and checks each
through the triple index, in the sort of a merge's ids into the orders, 5.9 s against
1.9 s for the hash lists it replaces in the first iteration's fill, and in the third
iteration's compaction, 1.3 s. Item 866 took these up. The fact is now one row of 24 bytes
in place of three columns, the sort keys `(key, id)` entries of 16 bytes and builds the
run from them in one pass, and a large batch sorts by least significant digit on one to
three threads. With these, on the same host in two interleaved rounds against the build
before the tier, the first iteration's merge takes 14.8 s against 15.5 s at one thread,
so the fill is faster than the hash lists were, the whole run takes 81.3 and 77.7 s
against 74.9 and 69.1 s at one thread and 39.0 and 37.6 s against 40.7 and 37.3 s at 20
threads, LUBM(100) takes 25.7 and 25.2 s against 24.8 and 24.7 s at one thread and 14.7
and 14.6 s against 14.3 and 14.1 s at 20 threads, and its insertion and deletion of every
hundredth triple at 20 threads take 2.2 and 3.0 s against 2.1 and 2.9 s. The budget's
peak is 71.5 bytes per derived fact with the comparison sort and 87.3 with the digit
sort's second buffer, under the gate of half of 199.

The remaining cost at one thread was in `prp-symp`, which scans the first iteration's
derived facts, looks up the symmetric declaration of each fact's predicate in the base,
checks that the object is not a literal and looks up the head in the triple index. On
atlas, an Intel Core i5-13500 like the benchmark host, with the run pinned to one core,
the rule took 16.0 s against 9.95 s in the build before the tier. Both builds made the
same lookups and spent the same instructions, branch misses and cache misses at every
level on them, within a few percent. Counters sampled over the rule gave 741 cycles per
candidate against 427, with 1.1 cache misses in flight on average against 1.8. A
candidate's work, about 480 micro-operations, filled the core's reorder window, so the
index misses of one candidate no longer overlapped those of the next.

A scan now probes its candidates' heads in groups when the rest of the plan only checks
them. In forward chaining, when an atom's scan binds the last variables of the rule's one
triple head and every later step is an atom or a builtin whose variables are all bound,
the scan matches 16 candidates, forms their heads and probes the triple index for all of
them in a row. It then runs each candidate through the rest of the plan in order, and the
emit takes the group's answer when the head it forms is the one the group probed, so the
16 probes' misses overlap. A scan goes back to one candidate at a time when a group's
instances used fewer than half of its probes, as in `prp-key-1`, whose later steps reject
most candidates, or when the group probed fewer heads than a quarter of its candidates,
as in `rdf1`, whose heads repeat. The grouped path is built to give the facts, ids,
counters and stopping points of the one-at-a-time path. A test compares the derived facts
in order, their liveness, the iterations and the errors of both paths over random OWL 2
RL and RDFS programs, with and without an inferred-fact limit. `prp-symp` takes 7.0 s
with it at one thread.

Two further changes keep the tier's probes and plans level with the build before it. A
run's probe searches a coarse fence of every 64th fence key before the fence keys. Each
order counts the distinct keys its facts have had, dead ones included, as the hash lists
before it did. A merge counts the keys of its run that no older run holds, and a
compaction that drops dead facts keeps the keys it leaves without a fact, so the planner
reads the same counts however the facts fall into runs. The sum of the runs' counts,
which the tier read at first, had made `prp-key-1` choose a plan that scanned 44.5
million rows in the third iteration, and an estimate from sketches of the runs changed a
join order, and so a derived list link, with the split of a relation into runs. A scan
with one candidate is not grouped, since it has no probe to overlap, and roadmap item 937
carries the fallback across the short scans of one rule. Index entries with 32 hash bits,
and huge pages for the index tables, measured no faster and are recorded in
[PERFORMANCE-EXPERIMENTS.md](../../PERFORMANCE-EXPERIMENTS.md#reasoning).

On atlas, in four interleaved rounds against the build before the tier, OWL2Bench(5)
takes 100.8 to 105.4 s against 102.2 to 107.4 s at one thread and 50.2 to 52.7 s against
50.8 to 54.2 s at 20 threads, where the tier took 114.7 to 116.0 s at one thread before
the grouped probes. LUBM(100) takes 37.5 to 38.0 s against 37.3 to 37.8 s at one thread
and 16.1 to 16.7 s against 16.5 to 17.1 s at 20 threads. Its insertion of every hundredth
triple takes 2.43 to 2.46 s against 2.35 to 2.41 s and its deletion 3.30 to 3.34 s
against 3.23 to 3.27 s at 20 threads, 2% slower in every round, and roadmap item 938
investigates that cost with the one-thread run, 0.5% slower in every round. The [run
record](../../benchmarks/reasoning/runs/2026-11-13-item-866-atlas/env.txt) holds the
commands, host and builds. Both builds derive the same 52,966,139 and 10,907,379 facts.
The budget's peak stays at 4.6 GB, 87 bytes per derived fact, and the tier at 2,746 MB.
`prp-key-1` still takes 1.9 s against 0.9 s in the second iteration, which reads its
scan's keys through the fact rows, and the layout of item 862 compares keys in place. A
compaction policy that left an older run alone when it was under an eighth of the runs
behind it saved the third iteration's 1.25 s and was not kept, since the distinct-key
counts of that build summed over runs and the retained run changed a join order, and so
derived ids, in the reviewer's reproduction.

### Rule IR

`crates/sparkles-reasoner/src/ir.rs` holds the program form of the n-ary core. A program
is a set of rules over the triple relation and over declared relations, each with a name
and an arity, whose bodies hold positive and negated atoms and builtins and whose heads may
hold existential variables. The Jena frontend gives the IR of each compiled Jena rule as it
is, so a Jena rule has no relation, negated atom or existential. A check of the program
refuses an atom of the wrong arity, a variable that a head, a negated atom or a builtin
needs and that the body never binds, and builtins whose inputs no order of the body binds.

The strata follow the dependencies that demand's check for a negation on a cycle reads,
with declared relations and negated atoms added. Every head of a rule depends on every read
of the rule, list structure included. A rule with an existential or a `makeTemp` call is
one part with all its heads, since its heads share the nodes it makes, and any other rule
is evaluated in one part per head, each in its own stratum. A program that uses a
relation, a negated atom or an existential must stratify, its `noValue`s included, while a
program of Jena rules alone keeps Jena's reading of `noValue` and its strata are only
reported. The negative list builtins `listNotContains`, `listLength` and `listForAll` read
lists that a longer list can change, and the strata list the rules whose lists a head of
the program may give, which for `owl-rl` holds `cls-int1`. On the rule sets of the demand
tests that read `noValue` or lists and on 500 random programs the strata find a negation on a cycle exactly when
demand's check does, apart from rules that make nodes for several heads, whose heads the
strata keep together.

A program with an existential must be weakly acyclic, after Fagin, Kolaitis, Miller and
Popa. The positions of the triple relation are the subject and object of each constant
predicate, with the facts of a head with a variable predicate flowing to every constant
predicate, and list builtins and head actions read and give the positions of `rdf:first`
and `rdf:rest`. A builtin output other than a list member counts as a new value. The
analyses charge their graphs to the run's budget before they build them, from bounds of
the program's size, and walk their components without recursion. The maintainer chose
C24 §6.2's syntax subset in `parser.rs`, a Datalog-first restricted chase per stratum, the
storage of relations of arity three and more behind tail handles, and stratified `noValue`
in programs that use the IR. Nulls are fresh blank nodes, a program in which a builtin
input can carry a null is refused, and canonical null identities are roadmap item 1005.

`crates/sparkles-reasoner/src/ir/lower.rs` lowers a program to the engine's rules. A
relation fact is a row of the derived tier over the relation's key, a reserved id that no
input can name, so relation facts share the tier's id space, semi-naive ranges, hash
index, budget and limit of inferred facts, and the graph hides them from every atom and
`noValue` with a variable predicate. The columns after the first of a fact of arity three
or more are a tail, interned with the run's local terms, which a lowered body atom reads
through a builtin and a lowered head interns through another. A negated atom is a builtin
that is true when no fact before the iteration's end matches. `engine::run_program` runs
a program of Jena rules alone as before, one with relations and no negation in one
stratum, and one with a negation by strata, each to its fixpoint before the next, with the
limits of inferred facts and iterations counted across the strata and a warning for each
Jena rule whose `noValue` is read by strata. Rules that read lists are replayed when list
cells arrive, so a list cell can be an instance's only new premise. No frontend produces
relations yet, so only the reasoner's tests reach this path and the ones below. On about 800 random programs
that stratify, over relations of arities zero to five, triple atoms, recursion and negated
atoms with wildcards, the runs equal a naive stratified evaluator, and the decoded facts of
a recursive program over tails are the same at 1, 4 and 16 threads. Full runs of the
built-in profiles take as long as before, with the same facts and memory, and a join that
binds only a tail column of a 5-ary relation takes 30 times as long as over tuple triples,
since it scans the relation until roadmap item 1004 orders the tail columns. The
[reasoning results](../../benchmarks/reasoning/RESULTS.md) give the numbers.

A program with relations and no negation is maintained incrementally by the fixed-point
operator, with its lowered rules, and one with a negated atom runs in full on every update.
Relation facts are never written, so an update of a closure read back from the dataset
first rebuilds them. `ir/rebuild.rs` gives a program's relation part, its rules with
relation heads and only those heads, stratified again, and runs it over the closure once
the removed facts are candidates. Every rebuilt fact that depends on a removed fact is then
a consequence of it, so the deletion stays exact, and the insertion evaluates from the
first rebuilt row, so the triples that a relation fact supports through an inserted fact
are derived. The rebuilt facts count against the update's limit of inferred facts, and the
limit of iterations bounds the rebuild and the insertion each. A relation part that makes
terms, through `makeTemp`, `makeSkolem` or a blank node in a head, a tuple head's columns
included, falls back to a full run, since a rebuild makes other blank nodes. A search
over the facts there are looks a tail up and never interns one, and when local terms
move to store ids, the tails that hold them are interned again with the moved columns, so
the relation rows move with their terms. The same rebuild over the input graphs, the
inferred graph and the generalized facts gives explanations their relation facts, so an
explanation does not depend on a kept closure. A relation fact is a node of its own in a
tree, with the relation's name and the fact's columns, as F18 §3.2 describes. Witnesses
pass through relation facts as through derived triples and count only triples, and a
negated atom makes a rule's supports unknown, as `noValue` does. On 300 random
programs over relations of arities zero to five, histories of six insertions and
deletions each give a full run's closure at every step, kept in memory and read back.

Query-time demand reads a lowered program as it reads Jena rules, with a relation atom as a
triple atom over its key. A key never unifies with a predicate that is not a constant, so a
rule whose head has a variable predicate never answers a demand on a relation, and an atom
with a variable predicate never asks for one. A negated atom is staged below its rule as
`noValue` is, and a lower stage completes the negated relation or triple pattern with its
constants bound, apart from the constants of a tail, which narrow nothing. Magic rules leave
out the builtin that interns a head's tail, and a program with relations or negated atoms
reads a list again when its cells arrive, in every stage, as its full run does. A demand
binds the later columns of a relation of arity three or more as well as its first. The
values of the tail's bound variables go in the magic fact after the first column's value.
A magic fact holds two values, so a demand with the first column bound keeps one tail
column and a demand without it keeps two, which asks for more facts than needed and never
fewer. The first two constant columns of a tail split the key as a class splits a type key.
A head with another constant in such a column gives no adorned copy, and a head with a
variable there is specialized to the constant. A lookup on a bound tail column still scans
the relation until roadmap item 1004 orders the tail columns. More adornments make larger
demand programs. Over the 392 random programs below, with a demand on each relation and
on the triple predicate from either end, the largest program grows from 54 to 103 rules
and all of them together from 10,782 to 13,920. On about 390 random programs over
relations of arities zero to five with negated atoms, sessions for random patterns give
facts of the full run and every fact of the full run that the pattern matches, and the demand
programs of the built-in profiles are unchanged rule for rule. Demand explanations show
relation nodes as explanations of a closure do. Why-not answers never offer a relation fact
as a missing fact, since none can be asserted. They unfold a missing relation fact from its
whole tuple once the instance binds its columns, and name a negated relation that blocks an
instance as the rule wrote it, with no fact.

The rule frontend reads C24 §6.2's subset in rule texts. `parser.rs` gives `.decl`,
relation atoms, `not` and `head :- body.` clauses their own clause kinds, and
`engine/frontend.rs` compiles a text that uses them into one program, its included rule
sets and vocabularies with it. Its Jena rules compile exactly as the Jena compiler
compiles them, with the same warnings and skips, and its rules keep their names, lines
and variable names for explanations. Materialization, incremental maintenance, witnesses,
explanations, query-time sessions and why-not answers take the program whenever the text
uses relations or `not`, and every other text takes the paths it took before, so the
demand programs and closures of the built-in profiles do not change. A program's
sessions keep demand tables in the cache under the digest of the rule text, and a negated
triple makes the changes to its pattern relevant to their reuse. A program with an
existential head is refused until the chase exists. A program with relations or negated
atoms of its own that includes an OWL rule set is refused until roadmap item 1109 shows
that its strata agree with the order the OWL rules run in. The OWL 2 RL rule set itself
runs on the program path in Jena's order of list reads, as the OWL 2 RL rules section
describes.

The cost probe of Phase 4 decided the column order while a demand bound only the first
column. Over 40 disjoint paths of six properties, a demand on the chain's triple derived 7
facts with its subject bound and 481 with its object bound when the relation is
`chain(x, list, i, y)`, 481 for both when the list comes first, and 1 for both with one
rule of that length. With the later columns bound, either order derives 7 facts for either
end, which are the chain's six relation facts and its triple. The demand program for the
object end has 13 rules over 7 keys, against 8 rules over 2 keys with the first column
alone. Rule programs still write the subject first. `owl-rl` reads its property chains
and keys through relations of this order, as the OWL 2 RL rules section describes.

### SHACL rules and SPIN

Item 838 added the `shacl-af` profile in `crates/sparkles-reasoner/src/shacl_af.rs`, over
the rule parser and evaluator of `crates/sparkles-shacl/src/rules.rs` and the SPIN
translation of `crates/sparkles-shacl/src/spin.rs`. Rules are grouped by the shape's and
the rule's `sh:order`, and each group runs in rounds until a round adds nothing, or once
with `mode=one-pass`. A round evaluates every rule over an overlay of the run's snapshot
that holds the facts derived before it, so targets, conditions, node expressions and
SPARQL queries read derived facts as they read the input. A triple rule evaluates its node
expressions per focus node with the SHACL evaluator, and a SPARQL rule runs its CONSTRUCT
per focus node with `$this` pre-bound, as TopBraid's engine does. The terms the rules
compute are interned in the run's write transaction, so the overlay names them with store
ids, and a template blank node is one new node per rule, label and solution, which gives
such a rule a fixed point. A group past `max-rounds`, 100 by default, fails the run and
names its order, as decision 3 asks.

The plan compiled triple rules to engine rules with a `shConforms` builtin. Item 838 kept
one evaluator for both rule kinds instead, because a condition that reads facts the rule's
atoms do not match needs the rule evaluated again whenever those facts change, which the
semi-naive engine does not do for builtins, and because the computed terms of node
expressions and SPARQL functions need store ids that the engine's local terms do not
give the SHACL validator or the query engine. The general SPARQL bodies run in full
materializations now, since only their maintenance needs the recompute stratum of Phase 4.
Item 958 maintains the rules whose result at a focus node, and whether the node is one,
depend only on the triples whose subject or object is that node, the shapes and the
class hierarchy. That fragment is the triple rules whose node expressions are constants,
the focus node, the values of one-step paths and their combinations and shape filters,
and the SPARQL rules whose `WHERE` clause is a basic graph pattern anchored at `$this`
with filters and bindings that read nothing else, under targets and conditions of the
same kind. A full run with a cache keeps the inferences of each rule at each focus node
by group, charged to its budget as each group ends and to the cache's retained budget
with the parsed shapes after the commit. A maintained run evaluates each local group at
the nodes whose edges changed, counting the rules and nodes that infer each triple, and a
group that reads what it infers deletes what removed triples may support and derives it
again (DRed) within the request's deletion visit and memory bounds. The run checks only
the triples whose presence changed against the input graphs, and keeps the count of
inferred triples from their transitions.

For a rule that reads beyond the focus node, maintenance recomputes its order group
over the new input and the outputs of earlier orders. This covers multi-step paths,
property functions, SPIN and other SPARQL bodies. The same evaluation handles a group
that infers class hierarchy facts it reads or whose recursive conditions can cease to
hold. Each round reads the preceding round's facts. The group retains the union of
outputs across rounds, including a fact that makes its own absence test false.
Replay sees edits to the input graphs even when an earlier order already supplies
the triple in the union. Replay costs a second set of outputs and a temporary
overlay charged to the run.

The plan checks compiled SPARQL in translated rules, conditions and expressions.
A dataset clause, a variable graph, the union graph, a named graph outside the
inputs, a volatile or unknown function or `se:cacheLs` blocks replay. The last lists
the `SERVICE` results cached when it runs, and no change to the input graphs
announces a change to them. These programs require full evaluation. The independent comparison copies the graphs read by embedded
queries into its isolated store and preserves blank node identity across them.
It keeps the original selection for the default graph.

A change to a separate shapes graph is detected from the two snapshot deltas. Program
edits, moves between input graphs and new references to generated blank nodes rebuild
the orders and compare their ownership with the previous outputs. The comparison
includes blank nodes inside triple terms. Changes to the class hierarchy invalidate
the orders that use it. SPIN translation runs again when types, subclass edges
or resources reached from rule objects change. These resources include named
template calls and their arguments. The retained representation supports up to
64 order groups.

Under `IncrementalOnly` the checks run before the
kept state changes, and a strict run maintains a copy that shares the parsed shapes and
is admitted to its budget before it is made, so that a refusal, a failure or an abort
before the commit leaves the kept state for the next run. The deletion walk admits its
scratch against its bound and the run's budget before it grows, a refusal of the memory
that prepares the write takes the request's fallback policy, and the report keeps the
deletion's work across a fallback. The SHACL-AF 2017 node expressions map
onto the SHACL 1.2 expression tree, with a new `SparqlCall` node for `sh:SPARQLFunction`
calls over the combinations of their arguments. TopBraid's seven rule tests pass and are
vendored with their licence. SPIN rules require an outer `CONSTRUCT` query and run from
`sp:text`, from SPIN RDF syntax (outer `sp:Construct` with `sp:Select` subqueries, graph
patterns, property paths, expressions, built-ins, aggregates and solution modifiers), and
from SPIN template calls (`spin:Template`, `spin:ConstructTemplate`, `spin:body` and
`spl:Argument` with defaults, optional arguments, value-type checks and `rdfs:subClassOf`
inheritance), which item 959 added. `spin::serialize_query` also serializes `sp:Select`,
`sp:Ask`, `sp:Describe`, `VALUES`, `MINUS` and `SERVICE`, while translated SPIN rules pass
through SHACL-SPARQL validation that refuses `VALUES`, `MINUS` and `SERVICE`. Translation
enforces shared work, depth, list-length and output-size bounds across graph reads,
template discovery, inheritance and AST serialization, preserves `sp:text` fallback for
dual-form rules whose structural form uses an unsupported construct, and refuses
blank-node template argument values because templates expand to SPARQL query text rather
than runtime pre-bound blank-node identities. The Fuseki converter maps `ja:reasonerURL sh:Rules`, a
Sparkles convention, with `sh:shapesGraph` and `tosh:maxIterations`.

The example `shacl_af_bench` of the reasoner measures the evaluator. It makes N rectangles,
a third of them squares, and runs a triple rule that computes each area through a
`sh:SPARQLFunction`, a SPARQL rule whose condition finds the squares and, in a later
order, a triple rule that reads the squares' areas. Each order takes two rounds. On
stanley, a 16-thread Intel Core Ultra X7 358H laptop, with a release build of commit
6af0a6cf and one run per size, 1,000 rectangles took 42 ms, 5,000 took 218 ms and
20,000 took 897 ms, which is 10.4 to 11.2 µs per rectangle and round, linear in the
focus nodes. The work is the per-focus-node evaluation on one thread, with a query for
each function call and each SPARQL rule. That cost per focus node and round is the figure
the compiled semi-naive form of item 958 has to beat, since it evaluates only the facts
that are new in a round.

### Closure operators

`crates/sparkles-reasoner/src/closure.rs` evaluates transitive rules, their guarded form
`prp-trp`, and a symmetric rule paired with a transitive one, such as `eq-sym` with
`eq-trans`, as closure operators. After each iteration's merge an operator condenses the
relation with Tarjan's algorithm, computes each component's reachable set once in
reverse topological order, and releases a set once every component that reads it is
done. An equivalence closes its classes with union-find. With few new edges the operator
reads only the nodes that reach them, through the indexes. The rules stay in the
program, so explanations and incremental maintenance, which evaluate them as joins,
still name them.

The result equals the join evaluation. `tests/closure.rs` compares both on 300 random
ontologies under three profiles, on late edges, on literals with equal values in
filtered relations, on cliques and chains, and on programs whose result depends on the
order of derivation. The operators give their rules back to the join evaluator when a
filtered relation meets literals with equal values. A program with a rule that is not
monotonic, or one that reads lists and builds them in a rule head, evaluates every rule
as a join, and a run whose rules read lists and derive list facts through a property
starts again without operators. The operators stop at the candidate limit as they emit,
charge their buffers to the memory budget before they grow, and poll cancellation.

On forge with 20 threads at `58f5d9a9`, `examples/lubm.rs` materialized OWL2Bench with 2 universities
under OWL 2 RL in 1.43 s at a peak heap of 414 MiB, against 49.4 to 57.3 s and
1,362 MiB with the rules evaluated as joins, and with 1 university in 340 to 372 ms
against 4.7 to 5.0 s. Both runs derived the same facts. LUBM(100) took the same time
both ways, 2.6 to 2.7 s for OWL 2 RL and 1.3 s for RDFS, because its transitive relations
are small. With `sparkles infer`, OWL2Bench with 5 universities now completes in 44 s at 9.5 GiB
of RSS, where the joins ran out of 14 GiB after 13 minutes, and with 2 universities it
takes 5.0 to 5.3 s against 53 s. OWL2Bench with 10 universities exceeded the 14 GiB run limit with or without the
operators, and with them a 28 GiB limit on a development host. Where that memory goes
has not been profiled, and roadmap item 522 covers it.
[The reasoning results](../../benchmarks/reasoning/RESULTS.md#owl2bench) give every run.

Query-time reasoning uses the operators too (Phase 2). In a demand session's staged runs,
`Closures::detect` takes a stage's magic predicates and finds the adorned copies of
transitive rules, of `prp-trp` specialized to one predicate, whose guard becomes a constant
atom checked each step, and of `prp-trp` under keys whose predicate a magic fact holds or
leaves free. A copy whose magic atom binds the subject has, at its fixpoint, the pairs from
each value its magic facts hold to every value that value reaches, because each such pair
follows from a shorter one from the same value and one edge. The operator walks forward
from those values through the indexes and emits that fixpoint. A copy that binds the object
walks backward over reversed edges, and one that binds neither closes the relation once its
magic fact holds. The operator keeps a mark per predicate for its edges and one for its
magic facts, so a later step or a later demand of the session walks from every value only
when the relation gained edges, and otherwise from the new values alone. The run also records
the rows of the pairs that transitive operators merged, which change what no value reaches
and so call for no walk, and the row before which a copy that binds neither end closed the
whole relation. Until an edge that is not such a pair follows that row, no transitive
operator over the predicate walks it, except that a closure filtered by `notEqual` lacks
the pairs from a value to itself, so an operator without the filter still walks it. A later run of the session scans a closed
relation once more, which roadmap item 1226 covers. Each operator emits
exactly its copy's fixpoint, so the session derives the facts the joins derive, and
`src/query_closure_tests.rs` checks that with the derived-table cache off on every kind of
copy, on sessions of several demands and on random property graphs. The source rules are
checked for the order of derivation once, since a stage's copies can have list heads that
the source rules lack. A guarded operator whose guard admits `rdf:first` or `rdf:rest`
gives its rule back. A run that derives list cells its rules read kills its own rows and
runs again without operators, and the session's later runs use joins. Explanation sessions,
the compact strategy and lowered programs that read lists again keep the joins. The operators emit the pairs of every
value the copy's magic rules ask for, as the joins do, and not only the pairs of the query's
own values, which roadmap item 1222 covers.

On forge, the benchmark host, at `365cffcf` against `5f3f69c2`, the OWL2Bench(1) queries
q2, q7, q12 and q19 under `owl-rl` demand on the unmaterialized store took 8.3 to 8.5 s
against 113 to 117 s, the medians of three alternating rounds, at 1.2 GiB of peak RSS
against 2.3 GiB, and returned the same rows.
[The reasoning results](../../benchmarks/reasoning/RESULTS.md#query-time-closure-operators-on-owl2bench)
give the record. An earlier approximate run on stanley, a laptop with other work beside it, at
`c97471c3` against `5f3f69c2`, is in
[its own directory](../../benchmarks/reasoning/runs/2026-11-20-item-521-stanley/env.txt).

The equality stage of a demand program evaluates `owl:sameAs` with the free adornment,
where the adorned copy of `eq-trans` binds neither end. An adorned copy of a symmetric
rule whose magic atom also binds neither end, under the same magic fact, now joins that
copy's operator, which closes the relation as an equivalence with union-find as the
operators of a materialization do. Each class closes in one pass, symmetric pairs
included, where `eq-sym` was a join that the transitive walks waited on, and the
operator records the relation as closed, since its classes are cliques, so that the
stage's transitive copies under other adornments skip it until another edge arrives.
`src/query_closure_tests.rs` checks chains, cycles, merged classes and random graphs
against the joins and a materialization, and that a chain of 401 values closes in at
most two steps of the operator.

A demand session sorts each chunk of derived facts it exports in predicate, object and
subject order, the order in which joins mostly derive them, because a query that reads a cached table
inserts its facts into the query's overlay and the operators' own order made that slower.
A session decides at its first run whether its rules admit operators, so a session whose
tables all come from the cache does not check, and `Closures::detect` passes over adorned
copies whose body does not read the head's predicate twice before taking them apart. On
forge at `5ef06e3f` against `5f3f69c2`, the reasoning latency gate found no metric slower
in every round, with the same answer fingerprints. [The reasoning
results](../../benchmarks/reasoning/RESULTS.md#query-time-closure-operators-on-owl2bench)
describe that run.

### Bounded incremental deletion

Roadmap item 798 bounds the maintenance after a deletion by the cost of a full run,
until item 521 gives the incremental core closure operators. `incremental::Bound` counts
the rule instances that the deletion's backward searches and its consequence steps
match, and compares the charges of the run with their total when the deletion started.
Past four instances for each fact of the closure, at least 2^20, or past as many bytes
as the closure's own heap, at least 64 MiB, the update stops with a fallback and the run
materializes in full, which gives the same closure. The searches compare once every
1,024 instances and the consequence evaluations count their instances as they match
them, so the bound is a heuristic on sampled charges.

In a clique of a symmetric and transitive property every fact follows through every
member. Before the bound, deleting 24 of the 1,200 edges of a clique of 600 people
visited 184 million rule instances for 24 checked facts and held 5 GB of charges, where
the full run peaks at 79 MB. The deletion now stops after about 360,000 instances and
falls back, at an update peak of 101 MB. The consequences of deleted facts now keep
each head once, since a rule whose head does not depend on the deleted atom has one
head for millions of instances, and a builtin that binds many values, such as
`listMember`, ends its loop when the bound, a memory refusal or a cancellation stops its
evaluation.

On OWL2Bench(1), deleting 1% of the data triples, 18 of them edges of the
`hasSameHomeTownWith` clique of about 1,100 people, grew to 14.1 GiB before the
out-of-memory killer ended it. With the bound the deletion falls back on memory and the
run finishes in 1.4 to 3.4 s at 808 to 866 MiB of RSS on a development laptop, with a
closure equal to Nemo's, where a full run takes 1.7 to 4.0 s and 556 to 641 MiB
([deletion record](../../benchmarks/reasoning/runs/2026-11-09-item-798-delete-stanley/commands.txt)).

Items 815 and 816 closed deletion-bounded witness preparation and fallback `peakBytes`
reporting (see [Stratified maintenance core, derivation records and reasoner fixes](#stratified-maintenance-core-derivation-records-and-reasoner-fixes)).

### Shared maintenance core

Item 837 unifies incremental rule maintenance with the view engine's fixed-point operator
and footprint representation in exact mode. `crates/sparkles-core/src/incr/fixpoint.rs`
adds batched `consequences` and `prove` methods with per-fact defaults, program-owned fact
storage through `FactStore` so the reasoner keeps its columnar derived tier in place of a
hash map while path closures keep their own store, and signed Z-set change emission.
`crates/sparkles-reasoner/src/incremental.rs` implements `TierProgram` and `TierStore`
over `FixedPoint::advance`, and `lib.rs::update_closure` drives incremental updates
through it and returns the tier's signed delta in `inferred_change` for incremental views.

The incremental core maintains transitive and equivalence closure relations through
operators inside `TierProgram`, completing the incremental half of item 521. During
deletion, `closure::DeletionOps` proves operator-owned predicates directly over confirmed
explicit edges rather than running the quadratic transitive and equivalence rules as
backward joins, while pairs supported by derived edges from other rules are handled
through `Search`, `dirty_preds`, `engine::run_from_with_dirty` and `revive_overdeleted`
during saturation. Undirected equivalences and symmetric transitive properties check
reachability by union-find components, while directed transitive properties check
reachability by Tarjan SCC condensation with bounded SCC reachability and pruned search.
When a guard triple such as `owl:TransitiveProperty` is deleted and unprovable, the
operator deletes all derived pairs for that predicate without scanning rule instances,
and when a clique loses edges, deleting 24 edges of a 600-member clique stays incremental
instead of falling back to a full run. Forward saturation then resets dirty closure
predicates and runs the closure operators through `engine::run_from_with_dirty`, reviving
any facts that remain derivable.

`crates/sparkles-core/src/incr/footprint.rs` is the single footprint representation across
views and reasoning. `Footprint` and `Resolved` support graph patterns, wildcards and
triple patterns with constant-time predicate lookup, replacing `InferredFootprint` in
`crates/sparkles-core/src/incr/inference.rs` and `circuit.rs` as well as the separate
watched-graph and schema-read tracking in `inputs.rs`, `demand.rs`, `query.rs` and
`reuse.rs`.

Two full-run fallbacks are narrowed or removed. Ordinary edits to explicit RDF lists no
longer trigger a full re-materialization because `incremental.rs` tracks the heads of
lists whose `rdf:first` or `rdf:rest` cells changed, evaluates list-reading rules against
the old and new explicit lists, and feeds the difference through `FixedPoint::advance`.
Derived list cells, list triples moved across input graphs, and branching list cells whose
competing objects change across multiple input graphs without a recoverable prior order
still trigger a full run. The fixed 5% `LARGE_DELETION` ratio in `lib.rs` is replaced by a
pre-deletion visit estimate from F16 §7.3 that compares the estimated backward rule
instances of the removed triples against `Bound::max_visits_for`, while the runtime visit
and memory bounds of item 798 continue to guard skewed closures during execution.

Derivation records over `FixedPoint` remain for item 836, which builds on this exact-mode
program. Incremental maintenance by strata for `noValue` and negated atoms remains open
under item 837 until item 839's strata are wired into stratified maintenance.

### OWL 2 RL rules

`rules/owl-rl.rules` gained `prp-key`, `cls-maxqc4`,
`scm-cls`'s `owl:equivalentClass` and `owl:Nothing` conclusions, `scm-op`, `scm-dp`, the
annotation-property axioms of `prp-ap` and the `dt-type1` axioms for the RL datatypes.
`tests/owl_rl_rules.rs` lists every rule of OWL 2 Profiles Tables 4 to 9 and checks each
one through an entailment, or, for a rule whose conclusion is `false`, through the
inconsistency check that reports it. `eq-ref`, `dt-type2`, `dt-eq` and `dt-diff` stay out of the
materialization, since each would derive a fact for every term or every pair of
literals, and roadmap item 518 decides the last three from literal values, as
[literal value equality](#literal-value-equality) describes. The compact query session
admits 128 distinct terms, because the new axioms' constants passed the previous 64.
Query-time reasoning under OWL 2 RL is no slower for the larger demand programs. Four OWL2Bench
queries over 1 university, each in its own process, took 77 to 87 s against 230 to 240 s
before, and returned the same number of result lines. Entailment analysis evaluates the
whole rule set in each oracle run, so a justification with about 3,000 checks became
about 28% slower, a tradeoff that roadmap item 523 follows up. A work split
tries up to four atom steps for one that gives enough items, which keeps `prp-key`'s
first step from running on one thread.

Property chains and keys of any length read their lists through relations (item 517).
A chain of two properties and a key of one or two properties are each one join, as a rule
per length is, so the planner starts from the most selective property and the run stores
nothing beyond their conclusions. For a longer chain, `chainCell` holds every cell of its
list, `prp-spo2-tail` joins the last three properties of a list in one rule, and
`chain(x, cell, y)` holds when the properties from that cell to the end of the list lead
from `x` to `y`. `prp-spo2-step` prepends one property and `prp-spo2` concludes `(x p y)`
from the chain of the list's first cell. For a longer key, `keyCell` holds every cell of
its list, `prp-key-first` joins the first two properties, `keyAgree(x, y, cell)` holds when
two distinct instances of the key's class share a value of every property from the first
cell to `cell`, and `prp-key` concludes `owl:sameAs` at the last cell. A cell is a column of
a fact, so a list that shares its tail with another shares its facts, a cyclic list ends,
and `rules/owl-rl.gaps` is empty. The relations cost memory only for the lengths that the
rules per length did not cover. A chain of three properties stores its conclusions once
more as `chain` facts. A chain of four or more stores the paths of its last three
properties and of each longer suffix, which its first property does not narrow, so a rare
first property over dense later ones stores the dense paths. A key of three or more
properties stores the pairs of instances that agree on its first two. On generated data
of 2,000 to 8,000 disjoint paths with a rare first property, on one thread of a
development host, a run with a chain of four properties peaked at 1.6 to 4.9 MB, growing
with the paths, while runs with chains of two and three stayed at 0.6 MB at every size. A
key of two properties whose first value every instance shares stayed linear, as the rule
per length did. A rule set whose program features are exactly those of the OWL 2 RL rules runs on the
program path with its Jena rules, which `parser::owl_program` checks, so `@include <owl-rl>`
beside Jena rules is accepted and a rule set that adds relations of its own beside it is
still refused. That program keeps Jena's list order (`Program::ordered`), so a derived list
fact restarts the run as it does for the Jena rule sets instead of being read again.

The closure operators and `owl:sameAs` compression stay on beside the relations. An
operator refuses only a rule that negates a relation, since a relation fact's key is never
a predicate that an operator closes and its tail builtins read stored rows. Compression
admits the builtins that read and write a tail. When a merge demotes an id, the terms
table interns a new tail for every tail whose columns hold it, with each column replaced
by its representative, and the graph moves the rows of the old tails to the new ones, so
every column of a relation fact is canonical. A compressed closure expanded into a graph
rebuilds its relation facts from the relation part of the program. Rows whose predicate
is a relation key do not count as derived triples. The differential test
`owl_rl_chains_keys` derives the same closure with joins alone, with the operators, and
with the operators and compression over chains of 2 to 7 properties, shared and cyclic
lists, a property named twice, keys of 1 to 4 properties and merges that a chain derives
late.

Query-time reasoning specializes these rules to the schema. The relations that only the
schema gives, the greatest set whose every rule reads only schema predicates, meta-class
types, RDF lists, relations of the set and the builtins a schema join evaluates, count as
schema predicates of `demand::Vocab`. These are `chainCell`, `keyCell` and the datatype
tables below. The schema pass derives them and the completeness proof covers them. The
abstract model that refines the proof reads their rows, follows a tail to its columns and
a head's columns to their interned tail, and matches no relation row to an atom with a
variable predicate, as evaluation does. A schema join then binds a cell through them, so `prp-spo2-step` becomes one rule per cell with
its property constant, and a commit of facts that no chain or key names keeps the tables
of the commit before it. The schema table a session caches keeps the relation rows of
those relations, with the tails they hold, which the session that reads the table
interns again.

A query session compiles the OWL 2 RL program in two parts. The reasoner splits the text
once, when it is made, into its Jena rules and the few rules that name a relation. A session
compiles the Jena rules as the profile path compiles any Jena text, and only the rules with
relations through the frontend, which enters them into a program, stratifies, lowers and
flattens it. It then merges the two lists in the text's order. The program has no negation
and keeps Jena's order of list reads, so the merged rules are the ones the whole program
lowers to, which a unit test checks rule by rule, and the cache keys do not change. A rule
text whose relations are not exactly the OWL set compiles as one program. Each compile
also resolves an IRI it has looked up once from a map, since the OWL text names `rdf:type`
and the XSD datatypes many times, and the reasoner checks the text's includes and its OWL
shape once instead of in every session.

Without the split, every session took each Jena rule through the frontend too, and a
cached `owl-rl` LUBM query cost a fixed 2 to 3 million instructions more than before the
relations. With it, the `cached_probe` count on wally (one university, the release build,
200 queries less none, three rounds) is 3.83 million instructions for q14 and 5.26
million for q1, against 4.87 and 6.67 million at 9a1f72e9f, the commit before the
relations. Without the table cache the counts are 20.94 and 22.58 million, against 21.11
and 23.07 million. The map of IRIs gives most of the gain below the old cost, since the
profile path pays for the same lookups. Two other designs were tried and not kept. One
unfolded the datatype tables into one Jena rule per subtype or pair of ranges, so that a
session of a store without chains or keys could skip the program, but the 39 unfolded
rules pushed the demand programs of the random ontology tests past the limit of 50,000
rules. The other left the tables out when the store's vocabulary holds no XSD type they
name, which is not sound, since the datatype axioms of the rules name every XSD type and
rules over statements about the built-in vocabulary can move such a term into the object
of `rdfs:range`.

Roadmap item 520 runs the approved OWL 2 RL cases of the W3C OWL 2 test cases in
`tests/w3c_owl2_rl.rs`. The suite is the OWL Working Group's approved export, `all.rdf`,
which `scripts/fetch-test-suites.sh` downloads from w3.org at a pinned SHA-256 under the
W3C Test Suite Licence, so the repository vendors no copy. Of its 355 approved cases, 70
list the RL profile, and their test types give 56 consistency, 14 inconsistency, 28
positive entailment and 4 negative entailment verdicts. Every verdict runs with the
default closure operators and `owl:sameAs` compression and again with both turned off,
as F16 §12 asks, and 97 of the 102 pass in both modes. The test pins the number of
verdicts of each kind, so a verdict that the manifest stops selecting fails it.

A consistency verdict reads the inconsistency findings of the diagnostics after
materialization. A check of inconsistency severity that fails, times out or stops
before it finds anything makes the verdict an error, which the known list cannot absorb. An entailment verdict names each class expression of the conclusion
with a fresh IRI, adds the expression's triples to the premise and asks for the remaining
triples, with the ontology header, declarations and, under the Direct Semantics alone,
annotations left out. The rules derive no `owl:differentFrom`, `owl:AllDifferent`,
complement membership or negative property assertion, so the test entails each one when
the premise with the opposite assertion is inconsistent. It checks a transitive,
symmetric, functional or inverse-functional property on fresh individuals, which is how
`chain2trans1` shows that `p o p` below `p` makes `p` transitive. When those individuals
make the premise inconsistent, as for a property whose domain is `owl:Nothing`, the
property is empty and has the characteristic. An inconsistent premise entails every
conclusion.

The suite found one defect. `functional-literal-conflict` compared numbers with the
numeric equality of SPARQL `!=`, so the case "Plus and Minus Zero are Distinct" was not
reported, and a functional property with the single value `NaN` was reported as two
different values. The check now compares numbers by the identity of their values in the
OWL 2 datatype map, in which `+0` and `-0` are different floats and the values of
`owl:real`, `xsd:float` and `xsd:double` are disjoint.

The five other verdicts are listed with their reasons, and one of them fails. `New-Feature-ReflexiveProperty-001`
uses a reflexive property, which OWL 2 Profiles §4.2 excludes from OWL 2 RL, so the case's
RL label is an error of the suite.

`WebOnt-I5.8-006`, `-008` and `-009` conclude a range from the subsumption of two XSD
datatypes or the intersection of two value spaces, which no OWL 2 RL/RDF rule relates
(item 1740). `rules/owl-rl.rules` holds two tables of the RL datatypes as axioms.
`dtSub(d, e)` holds when the value space of `d` is contained in that of `e`: the integer
types by their bounds, every integer type below `xsd:decimal`, the string types by their
value spaces and `xsd:dateTimeStamp` below `xsd:dateTime`. The string types form one chain,
`xsd:string ⊃ normalizedString ⊃ token ⊃ NMTOKEN ⊃ Name ⊃ NCName ⊃ language`, since every
name start character is a name character and a language tag starts with a letter and holds
only letters, digits and hyphens, so `dtSub` holds every pair of the chain. `rdf:PlainLiteral` and `rdfs:Literal` are left out, since every literal is
in them and each range a property gains makes `prp-rng` type every literal value of the
property again. `dtMeet(d, e, f)` holds for two integer types that overlap without either containing the
other, with `f` each least integer type that contains their intersection. `dt-rng-sub`
and `dt-rng-meet` then conclude the ranges these entail. A test derives both tables from
the integer bounds and checks them against the rules. A range that the tables extended initially typed each literal value of its property
once per datatype it named, so a property with a range of `xsd:byte` typed each value
six times where it typed it once; item 1756 closed this by pinning `prp-rng`
datatype-range literal typing.

The conclusions of the other four state no axiom to check, and the test counts them as
unchecked rather than as passes. `WebOnt-I5.5-005` and `WebOnt-I5.26-010` conclude a
class expression that occurs in no axiom. The Direct Semantics entails it trivially, and
under the RDF-Based Semantics only the comprehension principles of OWL 2 Full entail
that it exists, which OWL 2 RL does not have. `WebOnt-I4.6-005-Direct` and
`WebOnt-equivalentClass-008-Direct` conclude only declarations and annotations, which
the Direct Semantics ignores in an entailed ontology.

### Literal value equality

Roadmap item 518 decides `dt-type2`, `dt-eq` and `dt-diff` from the data values of
literals where the rules for keys, inverse functional properties and `owl:hasValue`,
`isDType` and the six diagnostics below read them, so that no fact is stated for
every literal or every pair of literals. `crates/sparkles-reasoner/src/datavalue.rs` maps a literal to
the canonical literal of its value under the OWL 2 datatype map, so that two literals
have the same value exactly when their canonical literals are one term. A number of
`owl:real` maps to an `xsd:integer` when it is integral and to an `xsd:decimal`
otherwise, read exactly at any size. Strings, `rdf:PlainLiteral` and the types derived
from `xsd:string` map to the simple or language-tagged literal with a lowercase tag. A
date-time with a timezone maps to the same instant in UTC, and booleans, `xsd:double`,
`xsd:float`, `xsd:hexBinary`, `xsd:base64Binary` and `xsd:anyURI` keep their datatype in a
canonical lexical form. The value spaces of `owl:real`, `xsd:double` and `xsd:float` are
pairwise disjoint, so `1` and `"1.0E0"^^xsd:double` are different values, and
floating-point values compare by identity, so `-0` and `0` differ and `NaN` equals
itself. Literals outside the map, `rdf:XMLLiteral` and ill-typed literals have no value,
and no conclusion is drawn from them. A lexical form is read as it is, with the lexical
spaces of `sparkles_owl::datatypes::lexical` that the OWL 2 DL check applies, so a number
with surrounding whitespace or an `xsd:base64Binary` form whose padding drops nonzero bits
is ill-typed. An `xsd:anyURI` value is its string with every character, so a nonbreaking
space differs from a space. A language tag, of a language-tagged literal or of an
explicitly typed `rdf:PlainLiteral`, must be a well-formed BCP 47 tag, and `en-a` is not
one. Date-times are read with the exact parser of `sparkles_owl::datatypes`, so a
fraction of a second keeps every digit past the eighteen that `oxsdatatypes` holds, and
`literal-not-in-datatype` reads them with the same parser, so it never reports a
date-time that the reasoner reads. A date-time whose year, or the year of the same
instant in UTC, has more than fifteen digits has no value here and is undecided for
`isDType` and the datatype check, so a canonical date-time is always one that the parser
reads back.

The `canonicalValue(?l, ?c)` builtin binds `?c` to the canonical literal of `?l`'s value
when that is another term, reading the term from the dictionary. Inline integers,
doubles and booleans are canonical by construction and cost one tag test. The builtin
decodes the literal under the run's memory budget and admits the scratch of its
canonicalization, at most four times the lexical form, before allocating it, so a large
stored literal is refused within `max_memory`. An `xsd:double` or `xsd:float` admits
twice the bound on formatting a double besides, since a subnormal such as `5e-324`
formats to more than 325 bytes and the lookup of the canonical literal's inline id
formats it again while the literal is live. `isDType` reads membership from the literal
in place and allocates no canonical copy. A bound `?c`, such as one that a demand's
magic fact binds, matches the canonical term alone and not another term that SPARQL
compares equal to it, so a demand for `"1"^^xsd:double` derives nothing from
`"01"^^xsd:int`, as a materialization does. Four rules of
`rules/owl-rl.rules` apply `dt-eq` followed by `eq-rep-o` to the literal values that
keys, inverse functional properties and `owl:hasValue` compare. `dt-eq-key` and
`dt-eq-ifp` state each literal value of a key property or an inverse functional property
in canonical form too, `dt-eq-hv1` states a literal `owl:hasValue` in canonical form, and
`dt-eq-hv2` does so for the values of a property that a literal `owl:hasValue`
restricts. `prp-key`, `prp-ifp` and `cls-hv2` then join values where they joined terms,
in a materialization, under incremental maintenance and at query time alike, and the
copies are facts that OWL 2 RL entails. The rules read only the facts of those
properties, so a program whose ontology has no key, no inverse functional property and
no literal `owl:hasValue` evaluates nothing more, and a literal without a value or
already in canonical form adds no fact. The heads of these rules have a variable
predicate, so a why-not answer would unify them with any missing triple. It rules out
such a rule as soon as its head binds the `canonicalValue` output to an IRI or a blank
node, which no literal value gives, before it walks the rule's body, so the literal
values of the property do not exhaust the search's limit on matches.

`isDType` reads `dt-type2` from the value, so `"2000-01-01T00:00:00Z"^^xsd:dateTime`
belongs to `xsd:dateTimeStamp` and `"1"^^xsd:float` does not belong to `xsd:double`.
The diagnostics read `dt-diff`. `functional-literal-conflict` reports two literal values
of a functional property whose values differ, now for every datatype of the map rather
than the pairs that SPARQL can compare. `max-cardinality-literal-conflict` reports two
such values for an instance of `owl:maxCardinality 1` or of `owl:maxQualifiedCardinality 1`
on `owl:Thing` (`cls-maxc2` and `cls-maxqc4`), and `same-as-literal-conflict` reports a
term that is `owl:sameAs` two literals with different values. Each check's query finds
the pairs of distinct literal terms and the checker keeps the pairs whose values the map
decides are different, so two forms of one value give no finding. The checker reads the
candidate pairs in pages in a total order of the query's variables, as it reads the
candidates of `literal-not-in-datatype`, and stops at the limit on findings, so pairs of
one value never fill the limit and hide a conflict. The pages also stop after 262,144
candidate rows, a cap separate from the limit on findings, and the check is then reported
`truncated`. One subject with 1,000 lexical forms of one integer gives 499,500 pairs of
equal values, which can reach the cap before a conflict of a later subject, so a truncated
report with no findings does not establish that the data are consistent.
`same-as-literal-conflict` starts from the literal objects of `owl:sameAs` statements and
walks `owl:sameAs` in either direction to the terms of their classes, so it reports every
term of a class with two values, whichever terms its statements start from, and a class
without literals costs no walk. `max-cardinality-literal-conflict` reports `cls-maxqc4`
for the qualified restriction and `cls-maxc2` for the other, and matches the
restriction's cardinality predicate rather than binding it, so a finding counts as
asserted only when the asserted data state the rule it names.

Roadmap item 1742 brings `dt-eq` to the three checks that joined literals by term.
`negative-property-assertion` reports a value of the source individual's property that is
the same value as a literal `owl:targetValue`, so a negative assertion that denies
`:a :p 1` is violated by `:a :p "01"^^xsd:int` (`prp-npa2`). `same-different` reports two
individuals declared different whose `owl:sameAs` classes hold two forms of one value,
and a literal declared different is its own class's value (`eq-diff1`). `all-different`
reports two members of an `owl:AllDifferent` axiom, at two positions of one of its lists
where the first reaches the second through `rdf:rest`, whose classes hold two forms of
one value, and a member that is a literal is its own class's value (`eq-diff2` and
`eq-diff3`). Two lists of one axiom never pair their members. Each query keeps its branch that matches by term and
adds one that finds pairs of distinct literal terms, which the checker keeps only when
the datatype map decides they are one value. The literal branches start from the literal
objects of `owl:sameAs` statements, from a literal target or from the literal members of
a list, on both sides of a pair, so a graph whose classes, lists and targets hold no
literal costs no walk beyond the term branch, and the pairs of `all-different` grow with the members that have
literals rather than with the list. One step through a value is enough: two classes of
one value are one class under `dt-eq`, and a class with two values is already reported
by `same-as-literal-conflict`. The candidates are read in pages in a total order whose
rows of one finding are adjacent, as for the three literal checks, so candidates of
different values never fill the limit on findings. `same-different` and `all-different`
find a pair of individuals in either order, so their orders begin with the unordered
pair, compared by a string that identifies each term, and read the rows that match by
term before those that match by value. A finding lists the two values in
`values`, or for `negative-property-assertion` the stated form in `value`, when it joins
by value. A finding is asserted when one of its first eight rows holds over the asserted
data alone. A row that matched by term is checked with its value variables bound to one
term, which the literal branch refuses, so a literal of another value that the asserted
data hold cannot make an inferred term match look asserted. The comparison of two
literals admits the scratch of their canonical literals to the report's memory before it
allocates them, for these checks and the three literal checks alike, and a row that
matched by term decodes no value. A validation gate holds its retained report to its own
byte limit and charges this scratch to the gate's memory limit and pool, and a refused
charge fails the gate with a budget error. The checker tests the deadline before it
compares each candidate and before it reports a check complete, so a deadline that
passes while the last page is compared leaves the check timed out rather than without
findings.

`tests/integration/owl_rl_literal_values.rs` checks keys, inverse functional
properties, `owl:hasValue`, literal types and the six checks across numbers, strings,
language tags, date-times and binary values, and `src/query_closure_tests.rs` checks that
query-time reasoning derives what a materialization derives for them.

### Cost-based planning

A planner that probed constant terms in the indexes, estimated subject stars from the
characteristic sets, ordered bodies of up to six atoms by dynamic programming and
replanned on factor-of-two changes was built in `58f5d9a9` and reverted in `17a67b5b`.
It derived the same facts, was slower on OWL2Bench with 1 university and no faster
elsewhere, and raised LUBM(100)'s peak heap by 50 MiB.
[PERFORMANCE-EXPERIMENTS.md](../../PERFORMANCE-EXPERIMENTS.md#reasoning) records the
measurement.

That planner kept the greedy estimate of every atom that holds a variable, and the greedy
order is wrong by orders of magnitude where the rule itself binds the predicate or the
class that an atom asks for. The greedy estimate of an atom whose predicate is a variable
bound earlier in the body is a quarter of an average predicate's rows, and its estimate of
`(?y rdf:type ?c)` with `?c` bound is the size of an average class. In `prp-key` the
ontology binds the keyed class and the key property, and the greedy order joined the
members of the class with themselves before it read a key value.

A probe that evaluates every atom order of each plan on one thread measured what the
greedy orders cost. It is the `plan-probe` feature of `sparkles-reasoner`, which
`SPARKLES_PLAN_PROBE=1` turns on in `examples/lubm.rs`. On a development laptop with one
pinned thread, at `e66d8b70`, it found the following.

| Workload | Rule evaluation in the greedy orders | In the fastest orders | Where the difference is |
|---|---|---|---|
| OWL2Bench(1), `owl-rl` | 494 ms | 158 ms | `prp-key` falls from 334 ms to 0.4 ms. |
| OWL2Bench(5), `owl-rl` | 30.7 s | 9.2 s at most | `prp-key` takes 21.6 s. Its longest plan outran the probe's budget. |
| LUBM(10) and LUBM(100), `owl-rl` | 0.89 s and 11.12 s | The probe found the same times. | The probe found no faster order. |
| LUBM(10), user rules with bodies of four to six atoms | 286 ms | 228 ms | Two rules gain, and their candidate counts fall far less than their times. |
| LUBM(100), the same rules | 4.14 s | 4.03 s | The probe did not try every order of the longest body. |

Item 939 orders rule bodies from sampled bindings (`engine/sampled.rs`). The planner keeps
a sample of up to 16 bindings of the steps placed so far, read from the facts the plan
reads. It takes an atom's estimate as the mean number of candidates the atom has under
those bindings, counted in the derived tier's orders and in the store's index, places the
atom with the fewest and extends the sample by that atom's facts. Its order replaces the
greedy order only when the sample puts its cost at half the greedy order's or less, and
only when it needs no order over the whole tier that the greedy order does not need.
Three gates keep the cost of planning low. A body of fewer than three atoms keeps the
greedy order. A body whose predicates are all constants is sampled only when the
statistics put its plan at two million candidates or more. A walk of the greedy order with
four bindings comes first, and a greedy order that it puts under 50,000 candidates is
kept without a search. `ReasonOptions::sampled_planning` is on by default, and `false`
keeps the greedy order of every body.

A run derives the same facts with either planner. The order of a body changes the work of
an evaluation and the order in which facts are derived, so fact ids can differ between
the planners. Two cases keep the greedy order because another order could change more
than that. A builtin checks a variable that is already bound by value, so that the
integer 3 passes for the decimal 3.0, where an atom matches the term itself. A rule in
which a builtin binds a variable that an atom also holds, or that another builtin also
binds, therefore keeps the greedy order. Every rule keeps it while the derived tier holds
a dead fact, which a deletion leaves when it removes a derived fact, since an order
counts a dead fact among its candidates until a compaction of its run drops it. Roadmap
item 944 covers both. Query-time reasoning and
the maintenance of witnesses plan greedily as before.

The sample is drawn at fixed places, so one snapshot plans the same way each time. In the
derived tier the places are evenly spaced candidates in id order, which do not depend on
how the facts fall into runs. In the store they are the starts of blocks along a scan.
The same quads in other blocks, after another sequence of loads or a compaction, can give
another sample and another order, which changes the time of a run and never its facts.

Planning is bounded. A read of the store ends with one block of the index at the latest,
whatever share of the rows belongs to graphs that the run does not read. Within that
block it has an allowance of 4,096 rows, counted in the pieces the scan delivers, which
are blocks, segments and rows of the snapshot's delta. The read stops before the piece
that follows the one that passed the allowance, so it can enter more rows than the
allowance by the size of one piece. A scan that merges the delta decodes a piece before
it delivers it, and it consumes deleted rows without delivering them, so it can decode
more than it delivers. A plan makes at most 2,048 probes, and each is charged 1 KiB to the run's
memory budget until the plan is made. A plan that needs more, that fails to read the
store or whose costs overflow keeps the greedy order. The planner's scans count in a
run's `base_scans`, so that count differs between the planners.

On atlas, with one binary at `a63916c0` and interleaved runs of the two planners, the
rules of OWL2Bench(5) take 29.9 s against 51.6 to 51.8 s at one thread and 9.5 to 9.7 s
against 12.5 to 12.8 s at 20 threads. Its whole materialization takes 80.6 to 80.8 s
against 102.5 to 102.8 s and 42.5 to 42.7 s against 45.5 to 49.2 s. The rules of
OWL2Bench(1) take 662 to 696 ms against 976 to 988 ms at one thread. No plan of LUBM
changes, and the rules of LUBM(100) take 14.51 to 14.55 s against 14.50 to 14.55 s at one
thread. On LUBM the planner changed no plan, by its count of changed plans, so the
difference there is taken to be the cost of planning. It shows on LUBM(10) at one thread,
where six of seven sampled runs took 930 to 936 ms and one 970 ms against 926 to 933 ms.
The median of the seven paired differences is 4 ms, 0.4%, and roadmap item 945 covers
that cost. The highest peak heap of the sampled runs of a workload is within 3.1 MiB of
that of the greedy runs under OWL 2 RL. With the long-body rules on LUBM(100) it is
15.3 MiB higher at one thread, 805.9 against 790.6 MiB, and 13.5 MiB higher at 20
threads. Every pair of `infer` runs derived the same facts by their digests, and every
pair of materializations inferred the same number. The
[results](../../benchmarks/reasoning/RESULTS.md#sampled-rule-body-planning) hold the
table. These are benchmark-worker measurements of `a63916c0`, and neither the later
commits of the item nor the benchmark host have repeated them.

The DL Horn rules of `sparkles-owl` are a calculus of their own and do not use this
planner. Bodies of constant predicates whose orders differ by less than a factor of two
in candidates keep the greedy order, and roadmap item 940 covers the time the probe
found there.

### Witnesses

Item 416 gives the reasoner bounded witnesses per fact with F13's provenance algebra,
off by default ([F18](../F18-explanations-and-entailment-diffs.md#reasoner-witnesses-item-416)).
They are computed after the closure, from the rule instances that the backward plans of
incremental maintenance find, and the engine's evaluation does not change. The closure
operators keep no provenance of their own. Their facts take witnesses from the instances
of the rules they evaluate, found as joins over the closure they built, so the result
does not depend on how the closure was computed. The compact provenance of the core phase
can later store these witnesses in columnar form, under roadmap item 556. With
witnesses off, LUBM and OWL2Bench materializations derived the same facts with the same
peak heap as the build before them. Their medians on a Namespace host ranged from 0.3%
faster to 7% slower and their means were within 3%, although the path without witnesses
only checks an option. Roadmap item 554 checks the difference on an Intel host.
The [reasoning results](../../benchmarks/reasoning/RESULTS.md#reasoner-witnesses) give
the measurements.

### Maintained derivation contract

`crates/sparkles-reasoner/src/contract.rs` defines the unified maintained derivation
contract shared across incremental rule materialization, record-based fixed-point
programs, SHACL-AF rules, demand tables and pinned full-recomputation analyses. A
derivation state is identified by `DerivationEpoch` (dataset, branch, commit, generation,
delta vocabulary and default-graph union policy), `ProgramIdentity` and F13's shared
`Footprint`, so sibling branches, generation switches, program changes and watched-graph
edits are detected explicitly and freshness separates `Current`, `Stale` and `Unknown`
states without advancing across history gaps or generation boundaries. `MaintenanceMode`
selects incremental maintenance with bounded full-recomputation fallback, pinned full
recomputation for [F22](../F22-analysis-lifecycle.md) Phase 1, or strict incremental-only
execution that refuses fallback with `FallbackRefused` while preserving prior cache
witnesses, relation rebuild markers and record state across aborts and error paths. Every
fallback carries a typed `FallbackReason` with a stable code and preserves the existing
`ReasonReport::fallback` text, while `BudgetReport` records peak memory, deletion-only
visit and scratch-memory bounds, checked facts, scans and stage timings across
incremental updates, post-advance write failures and fallbacks. `ParityConfig` provides an
atomic pre-commit parity-verification hook that reads the staged inferred graph
independently from the transaction (including buffered bulk inserts), compares it against
an independent bounded full recomputation under one shared memory budget (preserving input
blank-node identity, placing freshly generated reference blank nodes in a disjoint
namespace and comparing them up to depth- and step-bounded graph isomorphism) and
validates strict non-duplicate signed Z-set transitions both pre-commit (including
buffered bulk quads) and against the published snapshot returned atomically by
`WriteTxn::commit_with_snapshot`, withholding the offending Z-set with an explicit
unavailability reason if post-publication ID validation fails so a durable commit is never
reported as an atomic refusal.
`ReasonerMaintainer` wires this contract directly into exact-mode
`FixedPoint<TierProgram>` materialization and SHACL-AF (enforcing total iteration ceilings
in both maintenance and parity passes) without changing existing public APIs, translating
Z-set IDs across generation-rebuilding bulk commits or reporting unavailability
explicitly, and `RuleProgramMaintainer` provides a staged, rollback-safe adapter over
record-based `FixedPoint<RuleProgram>` with live derived-only output, shared pass memory
admission and net derived delta reporting across rebuilds. OWL classification in
[F24](../F24-owl-classification/README.md) remains decoupled from this rule core through
the [F21](../F21-ontology-api.md) axiom model.

### Pre-Wave D hardening and closure updates

Deletion dispatch and proof search now poll work and admit wide proof-binding capacity
before growth (`b94f79d84`, `85b2cc44c`), while selective property-value postings prune
multivalued OWL 2 RL key candidates while retaining dense fallback and identifiable
exclusions (`3fb65ca3c`, `d06c75658`). Graph-scoped reasoning changes probe explicit
deletion paths on demand (`0e6b722cd`), and reasoning diagnostics reuse authorized
hypothesis overlays with batched assertion probes (`80ff2302b`, `8806f64f4`).

Item 1753 tested whether recognizing a single cycle before allocating component
scratch reduced closure latency. In [30 paired runs on quiet forge](../../benchmarks/reasoning/RESULTS.md#directed-closure),
`019b66b63` took 1.0261 times as long as `12113680c` on 1,024 vertices.
All answers matched. Commit `200107e5d` restored the general component search.
A follow-up quiet-`forge` comparison of `0a5ce3938` against `d359588bd` ran 30
alternating AB and BA pairs after two warm-ups with 10,000 bootstrap resamples
and zero answer mismatches. At 128 vertices, medians were 3.755 vs 3.708 ms on
`cycle` (B/A 0.9939, 95% CI 0.9167–1.0310), 3.768 vs 3.792 ms on `chord`
(0.9887, 0.9464–1.0552), 2.388 vs 2.220 ms on `chain` (0.9319, 0.9121–0.9460)
and 2.508 vs 2.445 ms on `mixed` (0.9729, 0.9613–0.9990). At 1,024 vertices,
medians were 95.429 vs 96.637 ms on `cycle` (1.0209, 0.9988–1.0380), 95.309 vs
97.004 ms on `chord` (1.0143, 0.9954–1.0317), 49.809 vs 45.449 ms on `chain`
(0.9188, 0.9001–0.9336) and 52.431 vs 51.231 ms on `mixed` (0.9816,
0.9587–1.0098). Every `cycle` and `chord` 95% interval spans `1.0`, which
counts as noise under the Intel rule, while `d359588bd` is 6.8% to 8.1% faster
on `chain` and 2.7% faster on `mixed` at 128 vertices. The unverified 9.3%
slowdown did not reproduce on quiet `forge`, closing item 1753.

### DL-safe SWRL in the OWL RL program

Item 971 reads the asserted rule subgraph through F21's typed axiom model
and translates each rule into the forward engine's triple patterns and
built-ins. Materialization and demand evaluation share this translation.
The tests in `crates/sparkles-reasoner/tests/integration/swrl.rs` exercise late equality
across an inverse property chain, positive-length cycles, named aliases of
blank nodes and literal value joins in both modes. The implementation in
`16f7dee53` through `55cfccef0` also preserves computed RDF terms and bounds
rule evaluation. Step 4 measures incremental rounds and joins under item 603.
The automatic router probes for `swrl:Imp` in resolved graphs before choosing
an RDFS profile or a QL rewrite. A change to an input rule requires a fresh
program, so query sessions bypass shared tables and maintenance falls back
to a full run. The [reasoning guide](../../reasoning/README.md#dl-safe-swrl-rules)
describes the supported atoms, concrete data bindings and work limits.

### Stratified maintenance core, derivation records and reasoner fixes

Wave D6 (`db0bc06db`: `15e56811a`, `53c64d42e`, `cae7e1e75`, `113c0781c`, `fe1ba7d04`,
`62612df78`, `5ed7a1486`) closed items 974, 922, 815, 816 and 1756 and delivered the
core implementations of items 836 and 837:

- **Compact columnar derivation records (item 836 core).** `crates/sparkles-reasoner/src/tier/records.rs`
  retains grounded rule instances during evaluation, binary joins and closure paths at
  six bytes per allocated row plus eight bytes per live binding, charging spare column
  capacity and transient merge buffers to the run. Deletion skips intact proofs, repairs
  broken records from grounded alternatives, falls back to exact search when recorded
  premises still depend on derived support, validates premises before seeding witnesses
  or returning cached explanations, and retries derivation without records on the same
  ledger if capture exhausts local memory before writing. External quiet Intel timing
  and the non-recursive-strata counts experiment remain open under item 836.
- **Stratified maintenance and visit-estimate dispatch (item 837 core).**
  `crates/sparkles-reasoner/src/engine/stratified.rs` refreshes affected strata in order
  across negative rule dependencies, enabling stratified `noValue` for maintained
  profiles while preserving forward firing as the default. Pre-deletion dispatch uses
  the visit estimate by default while keeping the explicit ratio override. External
  quiet Intel incremental timing and Nemo LUBM(1)/OWL2Bench(1) parity checks remain
  open under item 837.
- **Correctness, bounds and accounting fixes (items 974, 922, 815, 816, 1756).**
  `crates/sparkles-reasoner/diagnostics/all-disjoint-classes.rq` constrains disjoint
  class joins against wide `owl:AllDisjointClasses` lists (974); `makeSkolem` programs
  are isolated from cached equality stage tables (922); witness preparation charges
  temporary keys and wide bodies within the deletion bound (815); fallback runs preserve
  the higher abandoned update peak in `peakBytes` (816); and a datatype-range regression
  pins the `prp-rng` literal typing guard (1756). Item 1211 landed in `ccf486be6`,
  restricting RDFS initial bindings to original query variables.
