# F24: OWL classification

> **Status:** EL complete under item 580. Native Horn and bounded disjunctive classification, supported incremental edits, and persisted results are available.
>
> **Roadmap:** [item 457](../../ROADMAP.md) holds this work. Each candidate phase below gets
> its own numbered roadmap item when it is ready to start, and the items already numbered
> are named in their phase.
>
> **User docs:** [OWL 2 ontologies](../../reasoning/owl-classification.md#owl-2-ontologies) and
> [API: Ontology](../../API.md#ontology).

The design covers EL and native DL classification over the F21 axiom model,
with inferred-axiom export and plans for an external bridge, full justifications
and repair suggestions.

## Problem and goal

SNOMED CT, GO, ChEBI and most OBO ontologies are in OWL 2 EL, and OWL 2 RL is
incomplete for classification. Ontology editors rely on the inferred class hierarchy,
unsatisfiable classes and justifications. The classifier provides the first two,
and general axiom justifications remain planned.

The goal is classification and its explanations over the axiom model of
[F21](../F21-ontology-api.md).

## Scope

A consequence-based concurrent EL++ classifier writes the inferred hierarchy and the
unsatisfiable classes, and it is incremental on axiom changes. A bridge runs an external DL
reasoner on an exported ontology and writes its results back with provenance. Export of
inferred axioms, justifications and repairs work on the classifier's results.

This engine stays separate from the rule core of [F23](../F23-reasoner-core/README.md).
Both read the same axiom model, so the classifier never depends on the rule
representation.

## Candidate phases

**OWL 2 EL classifier (item 580, delivered).** Add a consequence-based concurrent EL++ classifier over the F21 axiom model that writes the inferred hierarchy and unsatisfiable classes, incremental on axiom changes. SNOMED CT, GO, ChEBI and most OBO ontologies are EL, and OWL 2 RL is incomplete for classification. Protégé users rely on the inferred hierarchy, unsatisfiability and DL Query. It depends on item 71.

**External OWL DL reasoner bridge.** Run HermiT, Openllet or Konclude as a sandboxed child process or through the P04 JVM binding on an exported ontology, and write back inferred axioms and unsatisfiable classes with provenance. It gives DL classification and consistency without building a tableau reasoner, as Protégé's reasoner plug-ins do. It depends on items 71 and 339.

**Inferred-axiom export and redundancy removal (items 634, 635 and 637, delivered).** Export inferred subclass and equivalence axioms only, annotated as inferred, and remove redundant asserted subclass axioms. Every OBO release uses these ROBOT reason options.

**Existential superclasses (item 636, delivered).** Assert the direct inferred superclasses of the form `ObjectSomeValuesFrom(p C)` for chosen properties, as `robot materialize` does, so that a release can carry the part-of and has-role parents that its classification derives.

**Justifications for any entailed axiom.** Compute minimal and laconic justifications for entailed axioms, not only for findings and unsatisfiable classes, rendered in Manchester syntax. Sparkles' explanations are strong but limited to facts and RL findings. It depends on item 18.

**Hitting-set repair suggestions.** Compute minimal axiom sets whose removal repairs all justifications of an unwanted entailment, ranked by impact. Support-fact removal preview exists for one support at a time. It depends on item 18.

## Dependencies

* Item 71 supplies the F21 axiom model, its mappings and profile checks.
* Item 339 supplies the durable jobs that run an external reasoner.
* Item 18 supplies the explanation machinery that justifications extend.

## Acceptance gates

* The classifier's hierarchy and unsatisfiable classes match a reference EL reasoner on
  SNOMED CT, GO and the ORE test ontologies, which the reasoning suite of item 452 runs.
* An incremental reclassification gives the same result as a full one.
* The external bridge runs in a sandboxed child process with a time and memory budget,
  and a failed run writes nothing.

## Non-goals

* A native reasoner for OWL 2 DL in the phases above. Roadmap item 603 adds native DL
  classification on top of the EL classifier, which covers Horn ontologies and ALCHI
  without individuals, and the rest of OWL 2 DL goes through the external bridge until its
  later phases.

## Design constraints

Classification works on the F21 axiom model, so the separation from F23 holds in
both directions.

## Provenance

This design derives from Sparkles' existing specs and code. Its phases also draw on the published papers, standards and public documentation of these sources: ELK (Kazakov, Kroetzsch and Simancik JAR 2014), Snorocket, ROBOT reason, OWL API, HermiT, Openllet, Konclude, Protégé reasoner plugins, ROBOT, Protégé Explanation Workbench, OWL API BlackBox, Protégé debugger plugins, OWL repair and PAGOdA (Zhou, Cuenca Grau, Nenov, Kaminski and Horrocks, JAIR 2015), whose paper gives the lower and upper bounds. The survey of OML models also reads the OML v2 specification and the Apache-2.0 source and documentation of openCAESAR's `owl-adapter` and `owl-tools`. No code from another project is copied.

## Outcome

Item 1706 completes bounded native classification on all five development inputs. The [model projection and universal propagation rules](#item-1706-model-projection-and-universal-propagation) cover the four Horn projections and the finite-union certificate.

The [item 603 Phase 8 sweep](../../benchmarks/el-classification/RESULTS.md#ore-2015-dl-held-out-and-final-set-item-603-phase-8)
recorded all 197 held-out and 187 final ORE 2015 DL inputs. Konclude agreed with
all 249 complete results, 126 held-out and 123 final. HermiT agreed with all 236
complete results for which it returned a taxonomy, with seven timeouts and six
errors on the other 13. There were no soundness mismatches in the complete
comparisons. All 300 EL taxonomies and their compared statuses matched Batch
87. The 132 partial results, one Sparkles timeout and two final invalid-IRI
parse rejects delimit coverage. Full coverage of accepted inputs, a global DL
proof and qualified Intel timings remain separate requirements under item 603.

[Horn bounds after a fallback](#horn-bounds-after-a-fallback) settle 55 of the 384
held-out and final ORE 2015 DL inputs. On `forge` at four threads with a 180-second limit,
the build of `d47b5392f` with the bounds classifies 322 inputs completely against 266 at
`dc71e3d44`, 61 stay partial and one times out, and no input that was complete lost its
answer. The bounds settle 55 of the 56 inputs gained, 21 of them with rows from the
module step and two as inconsistent, and `ore_ont_1853` completes in Tier D itself since
its clause store stopped charging insertion scans. The first build of the bounds, on
`3985bc189`, settled 54 of them, and `ore_ont_15167` followed when its module's run of
Tier D fit the same bound without that charge. The taxonomies and realizations of the 54
are byte-identical between the two builds and at one and four threads under both
expansion strategies, and the nine that the earlier classifier completes with an
unbounded counting bound have the same taxonomy and realization there.

Konclude 0.7.0-1138 on `atlas`, with one worker, agrees with the 55 inputs and with
`ore_ont_1853`. The strict comparison with its reduced hierarchy finds the same classes,
the same nodes and the same direct edges on every input, 327,439 classes over the 55, and
both reasoners find `ore_ont_12174` and `ore_ont_5753` inconsistent and the others
consistent. The named types of the individuals are equal on 54 of the 55 inputs, over
124,284 individuals. On `ore_ont_10929` Konclude writes only `owl:Thing` for 1,817
individuals that have an asserted class, so Sparkles answers 3,633 more types and none
fewer: 1,817 are asserted, and 1,816 are `CoreFrameElement`, which follows from an
asserted `FrameElement` and an asserted `FE_coreType` to a member of the enumeration that
defines the class. The [run record](../../benchmarks/el-classification/runs/2026-12-09-horn-bounds-konclude-atlas/record.json)
holds each comparison. The comparison with HermiT stays open under item 1745, and the
published Phase 8 sweep keeps its figures until it runs again with both references.

A seeded test compares the bounds with the run that has no bound on Tier D. It
classifies 300 generated ALCHOIQ ontologies under two budgets that make Tier D fall back,
one where the bounds read the whole ontology and one where a module's run settles the
open classes. Every complete answer has the reference's consistency, taxonomy and
realization, which covers 403 answers that the bounds certify, 21 of them through a
module and 66 of an inconsistent ontology.

The [guarded upper bounds](#guarded-upper-bounds) settle 13 more of the 384 inputs. On
`forge` at four threads with a 180-second limit, 335 inputs classify completely against
322 at `464ea5551` in the same session, 48 stay partial and one times out. No complete
input lost its answer, and the 322 keep their taxonomy and realization bytes. Twelve of
the 13 use a guarded bound. Six hold an enumeration whose members differ or a union that
named individuals split, `ore_ont_15226`, `ore_ont_2632`, `ore_ont_3282`,
`ore_ont_7409`, `ore_ont_8294` and `ore_ont_7339`, and `ore_ont_9783` had types that the
plain bounds left apart. `ore_ont_10908` and `ore_ont_11016` also take one class each
from a module that an enumeration's inclusion no longer enters. `ore_ont_8460` and
`ore_ont_10874` need the round that guards the existential restrictions, and
`ore_ont_2504` and `ore_ont_10874` the hints of an enumerated data range. `ore_ont_6999`
needs no guarded bound, and completes with the pick of a data at-most restriction and a
module's rows. The 13 give the same taxonomy and realization at one and four threads
under both expansion strategies. Konclude 0.7.0-1138 on `atlas` agrees with all 13, on
its reduced hierarchy and on the named types of the individuals, and the comparison with
HermiT stays open under item 1745. The 36 inputs whose bounds still decline take 182 s in total against
159 s. The seeded test now classifies each of its 300 ontologies under a third setting
that splits a union and an enumeration across individuals, and it certifies 208, 245
and 177 answers under the three settings, 132 of them with a guarded bound. A run of
4,000 seeds certified 8,342 answers, 1,603 with a guarded bound, each equal to the
reference.

Of the 48 partial inputs, 8 have no consistent bound of either kind, 8 leave the types
of an individual apart, 9 have a module whose run of Tier D passes a bound, 5 hold a top
or bottom object property or an individual beside open classes, 2 have a Horn lower
bound that leaves axioms out, 2 have a bound whose Horn run gives no answer, 4 pass the
budget of the Horn rules themselves, 6 never run Tier D, one is inconsistent with axioms
left out, and 3 stop on the memory the bounds may hold or before the bounds, among them
`ore_ont_7729`, whose guarded bound passes the 1 GiB ceiling.

The [lemmas of the lower bound](#horn-bounds-after-a-fallback), the
[assigned picks](#assigned-picks) and the wider reading of the
[module step](#open-classes-and-the-answer) settle 10 more of the 384 inputs. On `forge`
at four threads with a 180-second limit, 345 inputs classify completely against 335 at
`18225ae6e`, 38 stay partial and one times out. No complete input lost its answer, and
the 335 keep their taxonomy and realization bytes. `ore_ont_13219` has an inconsistent
fallback beside a consistent Horn lower bound, and a run of Tier D on the axioms that the
fallback took settles it. `ore_ont_10080`, `ore_ont_13299` and `ore_ont_2738` hold an
inclusion of a property in the top object property, which the module step now passes,
and `ore_ont_2738` takes the rows of 2,708 classes from its module. `ore_ont_13704`,
`ore_ont_12342`, `ore_ont_2860`, `ore_ont_6934`, `ore_ont_3077` and `ore_ont_699` need
the round that assigns picks. In `ore_ont_13704` the pick of one union makes a second
union apply, in `ore_ont_2860` and `ore_ont_6934` a restriction under a universal
restriction makes a successor that a functional property merges with a named one, in
`ore_ont_12342` an individual without a name is of a class that exempts it, and in
`ore_ont_3077` and `ore_ont_699` a told disjointness rules out most disjuncts of a
six-way union in the domain of a property, where the lemmas give the lower bound the
class above the rest and the bounds take the rest in turn. The 10 give the same taxonomy
and realization at one and four threads under both expansion strategies. Konclude
0.7.0-1138 on `atlas` agrees with each of them and with the 13 inputs of the guarded
bounds, on 301,499 classes and on the 263,102 named types of 34,595 individuals, and both
reasoners find `ore_ont_13219` inconsistent. The
[run record](../../benchmarks/el-classification/runs/2026-12-09-assigned-bounds-konclude-atlas/record.json)
holds each comparison. The 26 inputs whose bounds still decline take 192 s in total
against 157 s, which item 1745 carries. The seeded test classifies each of its 300
ontologies under five settings, two of them over the shapes that this change reads, and
certifies 239, 252, 246, 221 and 190 answers, 48, 35, 151, 131 and 100 of them with a
guarded bound, each equal to the reference. A run of 3,000 seeds certified 11,300
answers, 4,330 with a guarded bound, each equal to the reference.

Of the 38 partial inputs, 5 have a module of the open classes that names an individual,
11 have a module whose run of Tier D passes a bound, 3 leave the types of an individual
apart, 2 have no consistent bound of any kind, 2 have a Horn lower bound that leaves
axioms out, 2 have a bound whose Horn run gives no answer, 4 pass the budget of the Horn
rules themselves, 6 never run Tier D, and 3 stop on the memory the bounds may hold or
before the bounds.

On the first build, of the 63 partial inputs, 33 had no consistent upper bound, 3 left
the types of an individual apart, 10 had a module whose run of Tier D passed a bound, 2
held a top or bottom object property beside open classes, 2 had a Horn lower bound that
left axioms out, 4 passed the budget of the Horn rules themselves, 5 never ran Tier D and
one was inconsistent with axioms left out. The other three, `ore_ont_4669`,
`ore_ont_7646` and `ore_ont_15695`, stopped before the bounds or in their first runs,
where the memory the bounds may hold is the likely cause and was not confirmed.
`ore_ont_16632` still times out in the Horn rules on 17,415 data property assertions
under 74 data cardinality restrictions. The 49 inputs whose bounds decline take 198 s in
total against 150 s at `dc71e3d44` on that shared host, which item 1745 also owns.

Item 1430 consolidates the default OWL 2 DL classifier. The input selects the EL,
Horn and disjunctive rules, including counting, rooted classification and datatype-checker
attempts. Tier D uses the entailment order for number restrictions where its encoding
allows it, deterministic scheduling for its bounded counting and rooted attempts, and
filtered marker returns. The internal bounded retries preserve exclusions and partial
answers. Eligible unrooted Tier D runs can still reuse contexts across edits.
`Limits::el_only` selects ELK parity, and the caller can still choose the expansion
strategy and resource limits. Item 663's named-domain top-property projection stays
active on the default path when no disjunctive rewrite runs. Switch names in the
recorded comparisons below refer to the earlier classifier.

Item 823 made rooted classification the default. Lemmas L14 through L18 below
cover decreasing ground-body replacement, predecessor diagonals, exact local
equality clashes and recovery of Eq and Factor on retained stage clauses.
L18 reduces fragment existence for fixed edges and congruence to finite
compatibility.
L19 through L22 give a mixed return on rooted witness edges, a counterexample
to requiring every stage producer to dominate all its residues, and additional
Eq and Factor cases. Requiring stage producers for every ground predicate can also contradict an
outside clause at a represented witness. Forced identification can reverse the active maximum of a
head between holders. A query grounded at a name can also have no equality
premise in its store. Item 1220 remains open for a compatible choice of stage,
outside sources and the remaining ordered pivots. The differential runs below use the
comparison controls from item 823.

Item 1495 persists kept classifications across restarts under
`<store-root>/kept-classification/` using version 1 of the binary `SPKCLSF` format
registered in `crates/sparkles-core/src/formats.rs` as `KEPT_CLASSIFICATION`. Each of item 590's independently
retained `(assertions, el_only)` slots has its own file. The files are
`terminology-default.bin`, `terminology-el-only.bin`, `assertions-default.bin` and
`assertions-el-only.bin`. Writes stream through a SHA-256
hasher into a sibling temporary file, sync the file, atomically rename it into place and
sync the directory. Temporary growth shares the dataset's quota and free-space reserve
with RDF writes. The rename requires the classified commit and generation to still be
the published head. An unavailable writer pin or an unrecognized format version leaves
the previous sidecar in place.

On restart, `Ontologies::ensure_kept_loaded` reloads the slot lazily under a per-slot
serialization lock without holding the cache mutex across disk I/O, verifying the 52-byte
envelope and format version before checking payload length or SHA-256 so unknown newer
versions fail cleanly with `Error::Unsupported` without modifying the file. Every
persisted snapshot is pinned to dataset family UUID, bound store or branch UUID,
generation name, commit sequence, quad count, delta vocabulary length floor and the
normalized `InputKey` and producer options. A request for a different scope compares
the scope prefix in bounded scratch and leaves the file available for a matching request.
Reloads pre-admit allocations through the caller's limits or the dataset `QueryPool`,
enforce the 1 GiB retention cap and poll cancellation and deadlines during streaming
decode and OWL axiom conversion. The loader validates the taxonomy's nodes, sorted edges,
lookup table and agreement with the stored consistency result. Corrupt or truncated
files degrade to a cache miss without modifying disk, while a commit-mismatched file in
the same generation reloads so reads report `Mismatch` with `staleCommit` at head and
`Available` at the pinned commit. Named-class `dl_query` calls reuse the reloaded kept
taxonomy directly without re-saturating, and the server's automatic classification loop
checks eligible succeeded runs and calls `kept_covers_durable` at startup. A matching
checkpoint and available kept result can suppress redundant classification under
the [startup contract](../../API.md#automatic-classification).
In-memory datasets never write to disk, and branch or dataset deletion removes the
persisted files with the store directory.

On `atlas` (13th Gen Intel Core i5-13500, 8 threads, 5 rounds, `crates/` tree `1900f74c`,
binary SHA-256 `8a124ed0...`), reloading a persisted kept classification took 15.71 ms
against 789.50 ms cold `classify` (215.74 ms pure classifier stages, 50.3x and 13.7x) on
the Gene Ontology, 78.99 ms against 2,862.81 ms cold `classify` (625.61 ms stages, 36.2x
and 7.9x) on ChEBI lite, and 110.62 ms against 4,526.21 ms cold `classify` (1,030.27 ms
stages, 40.9x and 9.3x) on a deterministic 370,001-class SNOMED-scale OWL 2 EL ontology,
with exact taxonomy, fingerprint and axiom-count parity in every round. SNOMED CT itself
is not available to the project. See the
[kept-classification reload measurements](../../benchmarks/el-classification/RESULTS.md#kept-classification-reload).

On Boat worker `bx_azx7qhs7`, four-thread release `el_classify` runs built from commit
`65d0e0e2` (tree `4ea2de5d`, Rust 1.99.1 and Boxington) across all 206 readable
unsealed ORE 2015 DL development files (`ore_ont_9881` fails to parse in both arms; 120 files
name individuals, nominals, keys or value restrictions) show five files becoming complete
under the default (`ore_ont_10321`, `ore_ont_10362`, `ore_ont_15803`, `ore_ont_5857` and
`ore_ont_9904`), zero files losing completeness, and two files (`ore_ont_3250` and
`ore_ont_10006`) taking more axioms soundly without completing. Across the 96
HermiT 1.4.5.519-completed development files with individuals or changed answers, all 49
complete Sparkles runs match HermiT exactly (65 of 96 match exactly overall including 16 of
47 partial runs), and all 96 produce zero unsound extra subsumptions, zero extra
unsatisfiable classes and zero false inconsistencies (raw summary in
`.artifacts/lanes/wc-823-rooted-default/ore-dev-hermit-summary.json`). `ore_ont_15803` times
out in HermiT at 120 s on Boat, completes all 398,583 classes, and matches the current
`--no-rooted` taxonomy byte for byte; separately, the earlier factored-key benchmark record in
[EL classification results](../../benchmarks/el-classification/RESULTS.md#factored-object-keys-in-rooted-classification)
confirmed semantic HermiT-exact taxonomy equality (named subsumption, equivalence, bottom
classes and consistency) on earlier builds. Across 3,040 fresh generated fixtures (250 per family across 12 families plus
40 hand cases, seed `8232026`, raw report in
`.artifacts/lanes/wc-823-rooted-default/gen3000-report.json`), all 2,554 complete Sparkles
runs match HermiT 1.4.5.519 exactly (2,891 of 3,019 exact overall including 337 of 465
partial runs), and all 3,019 HermiT-completed cases produce zero unsound extra subsumptions,
zero extra unsatisfiable classes and zero false inconsistencies, alongside all `shoi`,
nominal, `dl_nom`, `dl_root`, `dl603`, `dl712`, `dl897`, `dl1324`, `dl_repair_bounds` and
`horn_ranges` test suites. All 361 EL runs (298 `ore-el` files, 59 EL-tier development files,
`go.ofn` and `chebi_lite.ofn` at one and four threads) produce byte-for-byte identical
taxonomies. On quiet Intel host `atlas` (13th Gen Intel Core i5-13500, pinned to physical
P-cores, one release `el_classify` binary built on `wally` from commit `fdf32b0b` and
`crates` tree `177b8307` with `rustc 1.99.1`, `mbx 1.29.1`, `clang 21.1.8` and
`MBX_LEARNED_INCREMENTAL=false`, SHA-256 `89c2f0f74ecdf4e0`, raw record
`.artifacts/lanes/wc-823-rooted-default/intel-el-atlas-r3.json`, superseding the earlier
`17588657` measurement in `intel-el-atlas-r2.json`), six same-binary interleaved `A,B,B,A`
rounds per cell with the allocation-free, cooperatively polled pre-planner EL and
rewrite-trigger scan place seven of ten benchmark cells within the Intel noise floor
(`go.ofn` 0.9977x at 1t and 1.0004x at 4t, `chebi_lite.ofn` 1.0002x at 1t and 0.9980x at 4t,
`ore_ont_15059.owl` 1.0002x, `ore_ont_3836.owl` 1.0053x and `ore_ont_868.owl` 1.0011x, both
paired and round-level 95% intervals covering `1.0`). Three single-thread `ore-el` cells
measure small costs of `+0.67%` to `+0.72%`: `ore_ont_1559.owl` at `1.0070x` (`926.80` to
`931.26 ms`, `+4.46 ms`, paired 95% interval `1.0040` to `1.0142`), `ore_ont_3524.owl` at
`1.0067x` (`535.41` to `538.95 ms`, `+3.54 ms`, paired 95% interval `1.0048` to `1.0120`) and
`ore_ont_13482.owl` at `1.0072x` (`909.40` to `916.77 ms`, `+7.37 ms`, paired 95% interval
`1.0045` to `1.0099`), all tracked under item 1690 alongside quiet Intel confirmation of the
ORE 2015 DL development corpus. Four-thread development screens also record slowdowns on
files whose rooted attempt fails and falls back, including `ore_ont_16462` (623 ms to 10.1 s),
`ore_ont_1673` (1.05 s to 8.96 s), `ore_ont_10754` (21.1 ms to 805 ms, peak estimate
15.4 MiB to 690.5 MiB) and `ore_ont_15288` (74.0 ms to 1.26 s), which item 1691 tracks.

Item 1283 builds the journal's Nom rule for the at-most restrictions of a rooted run with
counting, as [the Nom rule](#the-nom-rule) describes, and lifts the refusal of a nominal,
an inverse property and an at-most restriction or a functional property that meet in such a
run. Both minimum and exact cardinalities in negative positions translate through at-most
restrictions in a rooted run, so Nom handles them too. Without counting the refusal stays.
With counting off every fixture of items 603,
712, 897 and 1324 and the `horn_ranges` cases gives the answer it gave before. The census
of item 1272 found 41 fixtures that the refusal left out, and with counting the rooted run
now takes 32 of them on one and four threads under both strategies. Every answer is sound
against HermiT. Seventeen are taken whole within the bounds with HermiT's taxonomy, among
them `nominal-bounded-count`, `nominal-predecessor-cases` and `sroiq-014`, whose
inconsistency the run finds. Six leave out other axioms and give HermiT's subsumptions
between the classes they answer. Nine exceeded the rooted or counting bound
before the item 1284 reductions. The other nine give the same consistency as before and miss
as many of HermiT's subsumptions. Seven have self restrictions, whose counting item 1450 follows, and `mixed-002` and
`mixed-007` have data properties beside counting. `sroiq-034` now leaves out an axiom and reports its consistency
as unknown, where the run that declined found it consistent.

On the ORE 2015 DL development and final sets, the census found 12 and 7 files whose
rooted run with counting the refusal declined. On four threads with a deadline of 300 s,
all 19 rooted runs started and exceeded the rooted or counting bound in this
pre-1284 comparison. The retry without counting left out as many axioms as before on
16 of them. On `ore_ont_3250` it leaves out 15 axioms in place of 19, and on `ore_ont_10006`
and `ore_ont_1938` it leaves out the two functional properties in place of 12 axioms and
answers every class. With the data axioms and the axioms with anonymous individuals
dropped, the census found 43 files in each set that the refusal declined. Of those 86,
`ore_ont_178` and `ore_ont_7517` finish within their bounds, whole and complete, where the
default run left out 2 and 7 axioms; 84 pass a bound, and `ore_ont_13912` is then taken
whole and complete without counting.

Item 1325 checks the written arity of functional-style class unions and intersections
independently of operand deduplication. A construct with fewer than two written operands
is invalid. When the set has one distinct operand, the reader returns that
expression. The resulting ontology classifies as its simplified form. Item 1476 follows
data ranges and the OWL/XML and RDF readers.

Item 1326 keeps simple irreflexive roles in the rooted index. The index marks each declared
role, its inverse and their subroles. Tier D interns the inverse of every named object
property before it closes the role hierarchy under inverses, so the subroles of an inverse
are marked too. It admits one flag per role when an irreflexivity axiom is taken. When self
restrictions or reflexive roles activate the diagonal rules of item 1285, those rules check
irreflexivity instead and the rooted index keeps no flags. The two rooted derive paths
remove a loop from a clause head in place and discard a clause with a loop in its body
before ordering or storage. The rules poll the
run's bounds while building the role table, matching equality premises and simplifying
clauses.

The ordinary equality rules can close loops on constants and on their successor terms.
For `x ≈ u` and `R(x, u)` or `R(u, x)`, the rooted rules keep the bodies and other
disjuncts of both premises and drop the contradicted role atom. The rule applies in either
arrival order and derives the two premises' residual clause directly.

Ten `dl603` fixtures have an irreflexive property and mention individuals in axioms.
Classification takes the property in each fixture and gives HermiT's taxonomy on nine
with either tested schedule. The two missing subsumptions for `mixed-038` also occur in
the preceding classifier. Item 1475 follows the excluded disjoint union that entails
them.

The OWL 2 EL classifier is delivered as roadmap item 580 and covers OWL 2 EL, apart
from the literals and the chains that item 663 follows, since item 587. Item 603 extends
it to Horn ontologies without individuals, as [the Horn rules](#the-horn-rules)
describe, and to ALCHI ontologies without individuals that need case analysis, as
[the disjunctive rules](#the-disjunctive-rules) describe. The export of inferred axioms and the removal of redundant ones are delivered
as the ROBOT-compatible commands of items 634, 635 and 637, and the existential
superclasses as `materialize`, item 636. The other phases remain under [item 457](../../ROADMAP.md).

Item 1405 adds [cases over the universal property](#item-1405-cases-over-the-universal-property)
to small rooted runs. The cases simplify axioms before normalization and share the
original run's work bound with constant merging and the named equality split.

Item 1521 looks up the partners of a blocked rooted equality instead of scanning
for them, as [equality partners from the blocked shapes](#equality-partners-from-the-blocked-shapes-item-1521)
describes.

Items 1606 and 950 measure [the cost of the completing counting run](#counting-cost-on-ore_ont_6485)
and the step driver on the development file `ore_ont_6485`.

Item 1284 delivers three rooted redundancy reductions in [the rooted work bound on development files](#the-rooted-work-bound-on-development-files). It elides self- and partner-subsumed `Disj` and `Conj` conclusions, indexes pure top-universals in `DlIx` instead of storing per-constant ground universal units and skips held-head and body-head tautologies before conclusion admission. Unrooted runs and ordinary Horn coverage stay unchanged, tested taxonomies remain exact against HermiT, and item 603 Phase 8 records the held-out and final comparisons above. Items 1705, 1410 and 1666 track the residual development bottlenecks.
Item 1410 records the [shared root atom experiment](#the-shared-root-atom-experiment).
The equality cut preserves the conclusions of the implemented calculus and polls
for stops while scanning redundant partners. It remains opt-in while routing
and work-bound failures leave development taxonomies incomplete.
Item 1525 keeps each context's
[conditional contradictions under a body literal](#item-1525-anchored-conditional-contradictions),
so that the search for a clause that subsumes a new one reads fewer of them.

Item 1522 adds `SPARKLES_ROOTED_FACTORED_KEYS=1` for the factored reduction of
object keys in a rooted run. For each key, a fresh class `N` marks the canonical
representatives of the original named signature through `{i} ⊑ N`. For each named
subject `b` and property `r_j`, `{b} ⊓ C ⊑ ∀r_j.V_jb` marks its values when
`b` belongs to the key class `C`. The inclusion
`N ⊓ C ⊓ ⋂_j ∃r_j.(N ⊓ V_jb) ⊑ {b}` identifies named instances that share a
named value on each property. Each property can have its own witness. Only the
original named signature supplies the markers. The generated hub and elements
denoted solely by anonymous individuals supply none.

An original model extends by taking `N` to contain exactly the original named
denotations and taking each `V_jb` to contain the forced values, or to be empty
when `b` falls outside `C`. A model of the new inclusions satisfies the original
key because its shared named values belong to both `N` and the corresponding
`V_jb`. The proof allows aliases. For at least two names, the factored reduction
generates `n(m + 2)` inclusions per key over `n` names and `m` properties, subject
to the memory and axiom limits. Each generated inclusion retains the source
key's provenance.

Item 1522 kept pair enumeration as the default. The factored run agrees with HermiT on
the completed generated cases, including sparse keys newly admitted at 64
names. It derives more conclusions even where the reduction in the input
makes classification faster. On the paired two-property case with nine names,
it reaches the rooted work bound while the pair encoding finishes. The
[comparison](../../benchmarks/el-classification/RESULTS.md#factored-object-keys-in-rooted-classification)
records the approximate crossover and controls.

Item 1545 chooses the encoding per key and gives the factored encoding item 1227's
subject bound. When one named enumeration bounds the key class to `s` canonical
subjects, the factored key still marks all `n` original named individuals with
`{i} ⊑ N`, because shared values range over the whole signature. Only the `s`
subjects get the value marks `{b} ⊓ C ⊑ ∀r_j.V_jb` and the identifying inclusions.
This gives `n + s(m + 1)` inclusions for at least two subjects and none for fewer.
The extension of an original model does not use the bound. The converse direction
uses it to name the second of two named instances of `C` that share their values, as
one of the subjects. The key therefore records the bound's axiom exactly as the pair
encoding does, and a report that leaves the bound out or uses it in part marks the key
as partially used. Two named instances can denote one subject through aliases, as in
item 1227's proof.

The candidate bounds are the enumerations that item 1227's bound discovery finds. A
subclass axiom offers the first enumeration of named individuals that the conjunctions of
its superclass reach, as a bound of its subclass. An equivalence offers the first
operand that has such an enumeration, as a bound of each of its operands. The key's own
class expression offers its first enumeration in the same way. A later enumeration in
the same conjunction or equivalence therefore never competes, even when it names fewer
subjects. A key whose class has several candidates takes the one with the fewest
canonical subjects. Equal counts go to the smaller sorted subject list, then to an
enumeration in the key's own class expression, and then to the structurally smaller
bounding axiom. Every candidate is sound. Its count sets the size of the reduction, its
subjects decide which generated inclusions name them, and its axiom is the recorded
provenance. Item 1227 took the first bound in axiom order, so the choice and its count
no longer depend on the order of the axioms. The counting pass and the emission make the
same selection, and the key records the selected bound's axiom.

The selection first counts the canonical subjects of each candidate, with one
candidate's tree admitted at a time and one count per candidate held. It then collects
the subject lists of only the candidates with the fewest subjects. Every list held at
once therefore has the same length, so the memory that the selection asks the budget to
admit does not depend on the order of the candidates. A candidate too large to count
within the budget still declines the plan, even when a smaller candidate exists. The
rest of the plan's admission depends on what it already holds, which can change with the
order of the axioms. The structural comparisons of tied keys and tied bounding axioms
poll for stops within each comparison.

The plan counts every key under both encodings before it emits any key. Every key takes
the pair encoding while the pair encodings of all keys fit the axiom limit. Every
ontology that the pair default rewrote with at most one matching bound per key
therefore gets the same reduction and keeps its answer. Otherwise the plan moves keys to
the factored encoding in order of the inclusions each move saves, largest first, until
the total fits. Equal savings go to the structurally smaller key axiom, so reordering
the axioms does not change which keys are factored. The count alone declines the plan
only when no such choice fits the axiom limit, and the counting pass stops at the first
key whose cheapest allowed count takes the running total past the limit. The memory
budget can still refuse the count table, the move order or the rewritten axioms. A
uniform choice keeps only the two totals. A mixed choice keeps a count table, a move
order and the order's merge buffer, which are admitted against the memory budget. The
loops that fill them and the comparisons of the merge sort poll for stops.
`SPARKLES_ROOTED_FACTORED_KEYS=1` forces the factored encoding and
`SPARKLES_ROOTED_FACTORED_KEYS=0` forces the pair encoding.

On 95 generated ontologies with keys and one and four workers, the choice gives
HermiT's exact taxonomy on 124 runs against 110 for the pair default. It finishes every
run the pair default finishes with the same derived conclusions. It adds the sparse keys
with 64 and 96 names that the pair limit refuses, and three ontologies in which a key
bounded to three or four subjects keeps pairs beside a factored key over 64 or 96 names. No incomplete run in any arm holds a
subsumption that HermiT does not derive. The 50 `shoi`, nine `dl1061` and 12 ORE
development controls keep their outcomes and derived conclusions. When the pair
encodings pass the limit and the factored attempt reaches the work bound, as for the
paired key with 64 names, the run spends that attempt before the same default answer.
On the generated cases this adds 0.2 to 1.3 s and up to 130 MiB of peak memory, and
item 1626 follows it. A sparse key whose pair encoding fits
keeps it even where factoring is faster, which item 1625 follows. The
[comparison](../../benchmarks/el-classification/RESULTS.md#object-key-encoding-per-key)
records the families and controls.

**Item 1523** filters ordinary-edge universal holders.

The disjunctive classifier records one bit per indexed expression during the
existing pass over universal consequences. An ordinary successor edge excludes
holders with no consequences before copying and sorting the processed holder
keys. The pass covers explicit universals, automaton transitions and
propagations from negative existentials. The rule still expands the retained
holders in ascending expression order and visits each matching consequence and
each live clause in its original order. Expressions outside the bit table keep
the ordinary lookup. Each index charges the bit table at eight bytes per group
of up to 64 expressions. The [development census](../../benchmarks/el-classification/RESULTS.md#universal-holder-lookup-on-ore-2015-dl-development-files)
records the remaining keys and the cost of a selective reverse index.

Item 719 adds partial-classification controls and display to the Ontology Workbench. Both the explicit inferred-tree run and the class frame accept a partial-answer toggle, a microsecond-precision bounded deadline in seconds sent as the `timeout` query parameter (blank omits the override and uses the server default) and the `cautious` or `eager` expansion strategy on `POST /$/ontology/{ds}/classify`. When a partial answer returns, the Workbench displays the partial status with its tier, open-class count and any excluded-axiom or unmapped-triple gaps, marks classes in the `incomplete` set as open in the inferred class tree (including accessible row names) and marks the selected class from `entity.incomplete` or `frame.incomplete` in the class frame, while rendering `unknown` consistency distinctly from `consistent` and `inconsistent` verdicts. Partial tree responses keep only their first page with a single-page partial truncation notice distinct from the 50,000-node browser cap, and open-class list sample caps are reported on both partial and finished incomplete runs. Both the explicit tree and the class frame reject unrequested partial answers, and the class frame also rejects any partial projection that advertises shared retention.

Integer, decimal and rational literals use exact arbitrary-precision canonical values,
including values beyond 128 bits. Construction and copied storage obey the classifier's
resource controls, and large values share immutable storage until their last owner
releases it. XML namespace conformance is checked without canonicalizing XML values.
On the default classification path, two-link OWL 2 EL property chains ending in
`owl:topObjectProperty` now derive their named-domain consequences when the ontology
stays within OWL 2 EL without datatype-checker components, under a 4,096-row bound, the
classifier's memory budget and shared-world teardown refund ordering under pooled paid
admission. Explicit EL-only mode (`Limits::el_only`, `ClassifyRequest::el_only` and
`--reasoner ELK`) and rooted runs are unchanged, and the chain axioms remain reported as
used in part. General composition through the top object property, ill-typed literal
semantics and datatypes outside the supported map remain in item 663, and
[XML literal values](#xml-literal-values-item-663) are compared by their canonical forms.
Item 692 runs the Horn
rules on ontologies with individuals, functional data properties and top properties, as
[The Horn rules with individuals](#the-horn-rules-with-individuals) describes. Item 885
timed the 47 files of item 692's comparison against Konclude 0.7.0-1138 on `atlas` on one
and four threads at commit a599af6a. The classifier gave HermiT's taxonomy on the 44 files
with a HermiT reference and Konclude's on the other three, and it was faster than Konclude
on every file in every round, at 0.087 of Konclude's classification time in geometric mean
on one thread and 0.084 on four, as the
[measurements](../../benchmarks/el-classification/RESULTS.md#the-horn-rules-with-individuals-against-konclude)
record.

Item 694 exposes EL-only (ELK) classification across the Rust API, HTTP routes, CLI and
Python, Node.js and JVM bindings and keys the dataset's kept classification cache by
`el_only`. `POST /$/ontology/{ds}/classify`,
`GET /$/ontology/{ds}/classification`, `POST /$/ontology/{ds}/dl-query` and
`sparkles::handles::ontology::wire::call` accept `elOnly`, `sparkles ontology classify`
(both standalone and chained) accepts `--el-only`, Python's `Dataset.ontology.classify`,
`kept_classification` and `dl_query` accept `el_only`, Node.js's `dataset.ontology.classify`,
`keptClassification` and `dlQuery` accept `elOnly`, and JVM's `ClassifyQuery`,
`KeptClassificationQuery` and `DlQuery` expose `elOnly`. DL queries with `elOnly` run the
EL classifier in EL-only mode against the dataset's EL-only kept saturation, report
`reasoning.elOnly`, and refuse `reasoning=rl` or query expressions outside OWL 2 EL.
`KeptCache` stores default (`el_only = false`) and EL-only (`el_only = true`) entries in
separate slots so neither mode clobbers or mis-serves the other across classifications,
incremental updates, kept reads and DL queries, while evicting the other slot if combined
retained bytes exceed the one-gigabyte retention cap.

Item 586 exposes ontology classification over MCP as `ontology_classify`. The tool accepts
the ontology read selectors (`graph`, `imports`, `mode`), `assertions`, `elOnly`, `about`,
`nodes`, `limit`, `offset`, `threads`, `partial`, `strict`, `expansion`, `projection` and
`lang`, resolves `owl:imports` through the dataset import map and vocabulary resources, and
returns the classification JSON of `POST /$/ontology/{ds}/classify` under the caller's graph
visibility, memory budget, deadline, cancellation and result byte cap. When MCP updates are
enabled, `ontology_classify` also accepts `target`, `message`, `dryRun`, `changes` and
`ifHead` to preview or commit the inferred taxonomy to a named graph and returns the new head
commit sequence in `written.commit`. It reserves compact write-receipt headroom before
committing, and if the full response exceeds `--mcp-max-bytes` or hits post-commit admission
or deadline limits, it falls back to a compact `truncated: true` receipt so a completed commit
never reports a budget or timeout error. It enforces read-only server, `--allow-update`,
dataset write and `Update` endpoint grants, and registers calls with a non-empty `target` as
writes for MCP admission and OAuth scope checks. Without `--allow-update`, the tool schema
omits the write arguments and marks the tool read-only. `ontology_classify` belongs to the
`admin` MCP tool profile only.

Item 867 enables at-least restrictions above one beside individuals in the Horn rules,
using Kazakov's Lemma 2 unfolding into fresh, pairwise disjoint subclasses of the filler
up to `MAX_AT_LEAST`. For Horn ontologies with individuals, nominals, at-most-one
restrictions, keys, top properties and OWL 2 EL data axioms, the unfolding preserves
satisfiability and all named-class subsumptions, including named-class unsatisfiability,
by a direct-power argument over `I^κ` in which every tuple whose coordinates all satisfy
`≥n r.C` in `I` has at least `2^κ` distinct successors to colour with the fresh classes.
When a non-Horn finite data range enters through the datatype checker, the Horn saturation
stays sound because the checker emits only valid Horn implications and reports unresolved
data covers as used in part. All 50 `horn-sroiq` fixtures in the `dl603` suite now
classify whole alongside the 50 `horn-shiq` fixtures with exact HermiT 1.4.5.519 taxonomy
parity, together with new hand fixtures covering satisfiable and unsatisfiable
restrictions, nominals, functionality, at-most restrictions, inverses, subproperties,
keys, self restrictions, anonymous individuals, EL datatypes, `DifferentIndividuals`,
asymmetric roles, non-Horn data covers and incremental updates.

Item 972 is the second phase of [the datatype checker](#the-datatype-checker). A data
property whose component has a universal restriction, a cardinality, an enumeration of
several values, a facet, a union, a complement, a datatype outside OWL 2 EL or a
`DisjointDataProperties` axiom has its restrictions, ranges, assertions and functional
axioms taken as the checker's atoms, and the Horn tier decides them in each context by
the theory rule, as [the EL and Horn tiers](#the-datatype-checker) paragraph describes.
An ontology whose data stays within OWL 2 EL builds no atoms and runs the EL lattice as
before. A value outside an `xsd:int` range, two values of a functional `xsd:double`
property and a string in an `xsd:boolean` range now make an ontology inconsistent, as
they do under HermiT. Three other answers change. In a run with a checker component, a
`DatatypeDefinition` outside OWL 2 EL that the checker converts and a
`DisjointDataProperties` axiom over checker properties are used and no longer reported as
left out. A cover found in a context that the run finds unsatisfiable, or in a world whose
class has no instance, is not reported. `Stats::tier` reads `Disjunctive` for a run whose
only axioms outside the Horn rules are data unions, enumerations of several values,
complements on the left or higher data cardinalities, which the Horn tier now decides. A
cover over the values of a property that gives different classes and a key over a checker
property are reported as used in part, while a universal or maximum data restriction on
the left is reported as left out. Item 768's data attempt takes the covers in unrooted
Tier D runs without counting, and item 1388 takes the universals and maxima on the left
there. Item 1385 takes keys over checker properties and the data atoms of rooted runs,
and item 1386 takes the data atoms into runs that count.
On 26 of the wiring tests' ontologies HermiT 1.4.5
gives 37 of the 38 answers that the tests pin, and it derives the subsumption whose cover
a world reports as used in part. The other answer is a
`NegativeDataPropertyAssertion` of `"3"^^xsd:integer` beside the assertion of
`"3"^^xsd:int`, which HermiT finds consistent, while it finds the same negation written as
a class assertion of a complement inconsistent, as the shared numeric value space of
OWL 2 requires. Across the 222 non-held-out census files whose default run previously left
out data axioms, phase 2 keeps every file on the same tier, leaves more axioms out on none
and takes 43,014 more axioms across 195 files. Twenty of those files now leave no axiom
out and report nothing as used in part, one file reports a cover over three axioms as used
in part, and nine files move from consistent to inconsistent, all nine confirmed
inconsistent by HermiT 1.4.5. On the thirteen Kepler16b OML probes, the functional
`xsd:double` probe and the `xsd:boolean` range probe move from consistent to inconsistent
as in HermiT, so the classifier now agrees with HermiT on eleven of the thirteen probes
and misses only the SWRL rule and enumeration probes. Item 1303 records that one object
axiom needing case analysis sends an otherwise eligible ontology whose data properties
occur only outside OWL 2 EL to Tier D. Tier D leaves those data axioms out.

Item 1529 polls the classifier's stop check during the datatype solver's search.
The search shares a 1,024-visit interval across nodes, constraint pairs, individual
constraints and their counts, including comparisons within a single membership scan.
Cancellation and deadline expiry end the search with a stopped outcome and release its
temporary reservations.

Item 768 delivers phase 3 of [the datatype checker](#the-datatype-checker) for unrooted
runs without counting. A run whose Tier D gate fails only for its data properties, or
whose Tier D would leave axioms out for their data restrictions, builds as before and then
starts again with every data component on the checker, when Tier D would take every axiom
outside OWL 2 EL that the Horn rules take. The new pass reads the data restrictions,
domains, ranges and functional data properties as checker atoms. Before the index is
built, it adds for each component the valid clauses `⊓S ⊑ ⊔Q` that no other emitted
clause subsumes, where `S` ranges over every atom of the component and `Q` over the atoms
that occur in negative positions. A clause with at most one disjunct becomes an inclusion,
and Tier D's saturation needs no theory rule. The enumeration visits `S` by size and then
`Q` by size, and it stops at 65,536 visited sets and checks per component, so a component
with sixteen or more atoms declines before its first check. The original pass
declined as a whole and rebuilt as before data attempts when the EL
normalization uses an axiom in part, when Tier D leaves out any axiom outside OWL 2 EL,
when an enumeration passes its cap or a checker bound, or when it meets a value space the
checker does not count. A deadline, cancellation or memory stop during the enumeration
stops the run as it would stop any other Tier D run. A data attempt keeps no contexts for
the next run, so the next edit classifies from nothing. After a declined attempt, an edit
that removes no axiom and adds only axioms inside OWL 2 EL and neutral to the tier runs as
the pass without the attempt and keeps its contexts, and any other edit asks the probe
again, since a removed axiom may be the cause of the decline. Item 1387 follows that cost
together with the probe pass. `Limits::tierd_data`, which `SPARKLES_TIERD_DATA=0` turns
off, compares the two paths.
Universal, maximum and exact data restrictions on the left, `DisjointDataProperties`,
datatype definitions outside OWL 2 EL and data assertions declined the attempt. Item 1388
takes all of them but the data assertions in unrooted attempts. Item 1385 takes data atoms
and keys over data properties in rooted runs, and item 1386 takes the data atoms into runs
that count. Item 1599 admits converted datatype definitions, disjoint data properties and
universal, maximum and exact data restrictions in negative positions in rooted attempts,
as [the rooted run](#the-datatype-checker) of the checker describes.

Item 1595 keeps small components eager. A component that exceeds the 65,536
enumeration cap supplies clauses during saturation. Large singleton components
with functionality or an explicit maximum of one can take this path before
enumeration. The checker considers the positive atoms offered at one subject and
all negative tests of the component. Hyper resolves a conflict or cover against
the actual premises and retains their conditions and other head literals.
A new occurrence of an atom can therefore derive a different conclusion even
when the checker has already answered for that set of atoms. A rooted run can
also discharge a singleton denial against an unconditional assertion on a named
individual. Both premises together establish a contradiction in every model.
ORE 6446 takes all 15 outside-EL axioms in rooted counting saturation at the
stock work limit. At one and four threads its inconsistency and named taxonomy
agree with HermiT. Two consistent above-cap fixtures independently exercise the
general and scalar rules. The [classification report](../../benchmarks/el-classification/RESULTS.md#datatype-components-above-the-eager-cap)
records the inputs and comparison.

Among the twelve development files of the ORE 2015 DL sample that the item's design
selected, two that already ran in Tier D become complete there. An uncommitted
development build that preceded the commit of the attempt and its later changes to the
preparation and the publication of the clauses gave these times on a Boat worker with
four threads.
ore_ont_11401 left no axiom out where it left 15 out in about 0.9 ms, and classified in
about 4.1 ms. On the same worker ore_ont_7525 left none out where it left 12 out in about
1.0 ms, and classified in about 3.2 ms. Both times matched those of the files without
their data axioms, since their only data is three functional data properties each. The
times of the current path come with item 768's acceptance measurements. Both
taxonomies equal those of the data-free copies at one and four threads. The other ten
files keep their tier and their count of axioms left out. ore_ont_3260 and ore_ont_6855
are Horn and already complete. Six files, ore_ont_1445, ore_ont_3231, ore_ont_7584,
ore_ont_7639, ore_ont_13306 and ore_ont_15273, have functional or inverse functional
object properties or maximum cardinalities, which Tier D without counting leaves out, so
the Horn rules keep them. ore_ont_9904 and ore_ont_10321 have individuals, which only the
rooted run takes. The thirteen Kepler16b OML probes are rooted
and stay with the Horn tier, as the Kepler results below describe.

Item 1385 takes the datatype checker's clauses into uncounted rooted runs. Positive and
negative data assertions restrict their named or anonymous subjects through singleton
inclusions. The clauses apply on each subject after rooted equalities bring its facts
together. A component whose positive lower bounds require single values uses a bounded
clause generator. It propagates values through data subproperties, derives the existential
tests those values satisfy, and checks the values against range, upper bound, disjointness
and functionality constraints. Other components use the enumeration of item 768.
The rooted attempt takes mixed object and data keys in the singleton fragment described
under [the datatype checker](#the-datatype-checker). The key rewrite uses a fresh object
property to connect named subjects and preserves the original object domain.

The rooted attempt takes a datatype definition outside OWL 2 EL when the checker has
data property components, reads that exact definition for a non-reserved name, and
converts the range. Conversion resolves the name to the same value set as the inlined
range. Each checker atom tests the values of one property on one subject, so the same
component clauses apply when the rooted rules bring its facts together. The definition
itself adds no object clause, ground fact or term. A competing definition outside
OWL 2 EL that mismatches the active range is left out, and a superseded definition in
the EL part is reported as used in part. Both cause the whole data attempt to decline.
Reserved names, cycles and failed conversions also prevent the attempt from taking the
definition. The probe can ask for the attempt when the definition is the only candidate
that needs the checker.

Definition preparation checks the deadline and cancellation while scanning the source,
sizing and copying the ranges, and comparing nested operands during set insertion.
The last non-reserved definition for a name wins in source order. The probe and Tier D
normalization compare the active right-hand side structurally and check for a stop
between chunks of long literals and IRIs. The probe holds its scratch grant until it
drops the temporary component and definition tables. A memory refusal declines that
probe, and an observed deadline or cancellation stops the run.

On the ORE 2015 DL development files, ore_ont_9904 classifies completely and matches
HermiT's consistency and taxonomy. Without counting, ore_ont_10321 retains its object
functionality in the Horn tier and also matches HermiT's answers, and item 1386 classifies
it completely with counting. On
the thirteen Kepler16b probes, which also need object counting and irreflexivity, the
fallback agrees with HermiT on the theory it takes for eleven probes. It proves nine
inconsistent. For the two consistent probes and the enumeration and SWRL probes, the
whole-ontology consistency result is unknown. Items 1551 and 971 follow the enumeration
and SWRL probes, which HermiT finds inconsistent.

Item 1388 takes the data constructs that declined item 768's attempt. In a data attempt
the normalization takes a universal, maximum or exact data restriction over one property
in a negative position through its dual, which keeps every body atom of the at-least
kind. `∀d.R ⊑ A` becomes `⊤ ⊑ A ⊔ ∃d.¬R`, `≤n d.R ⊑ A` becomes `⊤ ⊑ A ⊔ ≥(n+1) d.R`, and
`=n d.R ⊑ A` becomes `≥n d.R ⊑ A ⊔ ≥(n+1) d.R`, whose body is empty when n is zero. A
`DisjointDataProperties` axiom over checker properties gives its pairs to the local
problem, and a `DatatypeDefinition` outside OWL 2 EL is taken when the checker converts
its range, as the Horn tier takes both. The normalization admits a disjointness's pairs
before it reserves them, against the caller's memory limit and through the build's budget
with its floor and the pool's grant, both alone and as they join the pairs of earlier
axioms. While a list of pairs grows, the old list, the new one and the incoming pairs are
charged in full, since all three are live at once. The lists the normalization keeps stay
held in the build's budget until it ends, so a later admission, such as a range
conversion's, sees them, and a check brings the build's baseline up to the interner and the
axioms, so growth that a conversion already transferred into it is counted once. The Horn
normalization admits its pairs the same way. Either axiom asks for the attempt when no data restriction does, a
disjointness when none of its properties is the top or bottom data property and a
definition when the components that the attempt finds from every axiom are not empty
and read that definition. The successor of a cardinality is a 64-bit
count, so the largest cardinality, 4,294,967,295, is taken on the left. Data assertions still decline the attempt, since
they hold individuals, and a data restriction over several properties is outside the
checker's atoms. The clause enumeration no longer visits every set of a component's
atoms. Its elements are the atoms that may occur in a clause's head and the negations of
its body atoms, which are of the at-most kind, without a head beside the negation of an
equal atom. A clause is a minimal unsatisfiable set of elements. Two elements are linked
when one is an at-least atom over a property p, the other an at-most atom over a property
at or above p, and their ranges may meet, when both are at-least atoms below one
functional property, or when both are at-least atoms below the two properties of a
disjoint pair. Every minimal unsatisfiable set is connected under these links and holds
an at-least atom. Given a model of each part of a split into two unlinked halves, merge
the halves' minimal realizations, in which every value witnesses an at-least atom and
carries the closure upward of the properties it witnesses. No value of one half meets an
at-most atom, a functional property or a disjoint pair of the other, so the merge
satisfies the whole set, and a set of at-most atoms alone is satisfied by an element
without values. The enumeration grows connected sets level by level from each at-least
element and keeps a set only from its canonical parent, the set without its last element
whose removal leaves a connected set with an at-least element. It extends a set only
when the set is satisfiable and holds no emitted clause, so its work follows the clauses
and their satisfiable neighbours rather than the subsets of the component. The cap of
65,536 now counts the generated sets and the checks. A component declines before its first
check when it has more heads than the cap or when the square of its element count passes
64 times the cap, and it declines later when a check meets a checker bound or a value
space that the checker does not count. The graph of links numbers only the properties of
the elements and those above them, and it reads the disjoint pairs from lists of
partners, so a component of 32,768 properties with one atom holds about 1.5 MiB of
tables, where a table over every pair of properties would hold 128 MiB. The scan of the
emitted clauses for one inside a set, the scan of the disjoint partners and the scan of
the words of two rows of properties count each entry, partner or word toward one interval
of 64 units between reads of the stop.
Forty atoms that share no link take one check each under a cap of 200, where the
exhaustive enumeration declined at once, and the same atoms under a functional property
give their 780 conflicting pairs. A test checks on
4,000 random components with up to four properties, functional and disjoint properties
and finite ranges that the clauses equal those of the exhaustive enumeration, which the
tests keep as a reference. HermiT 1.4.5 gives the answers that the new tests pin for
every construct the attempt now takes, on nine fixtures with universals, maxima and exact
cardinalities on the left, an exact zero, disjoint data properties, a datatype definition,
two universals, a wide functional component, a wide cover, a maximum under a functional
property and a nested universal.

Item 1387 changes the probe and the reuse of data attempts. A probe that asks for an
attempt now ends its pass before the Horn normalization and the index, which the restart
would discard, so a run that takes the attempt builds one index. The probe's scan of the
Horn share marks a data restriction over several properties as one that the attempt
declines, so the probe refuses such a run without asking for the attempt. An exact data
restriction in a negative position no longer marks it. An attempt keeps its contexts for
the next run. An edit whose axioms are all neutral to the tier names no data property,
datatype or literal, so it leaves the checker components, their atoms and their clauses as
they were, and the next run starts with the attempt and keeps the contexts. That run
checks the Horn share again, since an added axiom may be one that Tier D leaves out and
the Horn rules take, and it falls back to the probe when the contexts cannot be kept. Any
other edit starts from nothing, as before. A decline caused by the clauses of a component,
such as its cap, a checker bound or a value space the checker does not count, rests on the
data axioms alone, so an edit neutral to the tier runs the pass without the attempt again
whether it adds or removes axioms, and an edit inside OWL 2 EL keeps that pass's contexts.
The kept pass keeps the cause of its decline, so each later edit of this kind does the
same.
Other declines keep the earlier rule. The
interner of a kept run can hold what an earlier Horn normalization interned, such as its
data nodes, which can only add reasons for the probe to refuse. A probe that refuses over
such an interner for what the interner holds therefore starts the run again from nothing,
unless the axioms alone refuse the attempt, as a functional object property, a reflexive
property, the lack of an axiom with case analysis or the Horn share does. A run whose EL
part itself holds what the probe refuses, such as a self restriction, a nominal or a top
property, therefore starts again on every edit where it kept the Horn rules' contexts
before, and item 1597 follows that cost.
On the twenty development files of the ORE 2015 DL sample, the nineteen that the reader
parses give the same taxonomy, tier, consistency, completeness and count of axioms left
out before and after both items. ore_ont_11401 and ore_ont_7525 take the attempt, and a
test checks that such a run builds one index where it built two. On a Boat worker with
four threads, in six interleaved rounds of thirty runs each of dca00f03 against this
change, the median classification time of ore_ont_11401 fell from about 8.2 to 8.0 ms and
that of ore_ont_7525 from about 5.7 to 5.5 ms, lower in five of the six rounds, so the
comparison counts as noise. The four `dl603` data fixtures whose default run is now a
data attempt leave nothing out and give HermiT's taxonomy.

Item 1386 takes the data attempt into runs that count. The probe, the rooted attempt and
the rewriting of data keys no longer require a run without counting. A run that counts
does not ask the filter that keeps uncounted runs on the Horn rules for functional and
inverse functional object properties and maxima, since its Tier D takes them, and its
original attempt declined as a whole when Tier D left any axiom out. When data attempts
are active, counting detection also checks object cardinality restrictions in positive
position inside `DataPropertyDomain` axioms. A data atom holds of one element, so the
valid clauses of each component apply wherever the rules bring an element's facts
together, including the successor that two equal successors become and a constant that an
anonymous successor meets. The registered body atoms already included the qualifiers of
at-most restrictions and at-most clauses, and a rooted run, whose positive atoms the
bounded generator of item 1385 reads, makes no at-most clauses. The unrooted run that
starts again without counting after a counting run passes its bound takes the data policy
of a run without counting, as it takes that run's attempt policy. A rooted rerun without
counting keeps the rooted Horn-share check tracked by item 1327, so its data attempt
normalizes without counting and declines when Tier D leaves a counting axiom out,
producing the same answer and coverage as an uncounted rooted run. An edit after a
declined attempt keeps the pass without the attempt only when the declined pass matched
the new run's effective counting and rooted permissions.

Item 1303 adds a narrow exception for a data attempt on the original ontology.
The attempt can omit a standalone inclusion from an ordinary named class to a
data existential on one ordinary named data property with an `xsd:string`
restriction containing one `xsd:pattern` facet with an untagged string value.
Tier D normalizes the remaining candidates, and the original ontology still
supplies the public signature, exclusion diagnostics and coverage. The omitted
axiom stays in the exclusion report. A derived contradiction remains conclusive,
and a consistent answer for the accepted axioms uses full-input coverage to
decide whether the original consistency is known. Other refusals during Tier D
normalization still cause the whole data attempt to decline.

With counting, the six ORE 2015 DL development files that item 768 named, ore_ont_1445,
ore_ont_3231, ore_ont_7584, ore_ont_7639, ore_ont_13306 and ore_ont_15273, classify
completely and give HermiT 1.4.5's taxonomies. Before the item they left 1, 5, 3, 2, 3
and 63 axioms out, and ore_ont_13306 and ore_ont_15273 missed 15 and 5 of HermiT's
subsumptions. With counting and the rooted option, ore_ont_10321 and ore_ont_9904
classify completely and match HermiT. Across the 206 parsable development files on four
threads in the four-mode sweep, coverage changes from partial to complete on nine files
with counting and on eleven files with counting and the rooted option, those nine plus
ore_ont_10321 and ore_ont_9904. Beside the six named files, ore_ont_11401, ore_ont_12536
and ore_ont_7525 become complete and match HermiT, where ore_ont_11401 and ore_ont_12536
missed 9 and 13 subsumptions. In each counted mode, four of the newly complete files
change their taxonomy by recovering missing subsumptions while 202 of 206 taxonomies
remain byte-equal to the baseline. The HermiT 1.4.5 comparison covers those 20 newly
complete cells across the two counted modes, and none of those checked cells holds a
subsumption that HermiT lacks. All remaining cells, including both uncounted modes,
were verified byte-equal to the baseline in taxonomy and coverage and were not measured
against HermiT. ore_ont_9881 does not parse in either version.

The complete answers cost more. On one thread on a Boat worker, ore_ont_1445 takes about
50 ms against 2.1 ms before, ore_ont_3231 about 110 ms against 2.0 ms, ore_ont_7584 about
87 ms against 1.7 ms, ore_ont_12536 about 163 ms against 32 ms and ore_ont_15273 about
34 ms against 4.0 ms, while the other newly complete files stay under 5 ms. ore_ont_9904
with counting and the rooted option takes about 25 ms, matching its uncounted rooted run
of 25.68 ms. Two files pay for an attempt that does not finish. The counting attempts of
ore_ont_8273 and ore_ont_15993 pass the bound on the conclusions of a counting run at one
thread and at four, and the runs then answer as before, in about 539 ms against 14 ms and
199 ms against 0.7 ms. Items 1665 and 1666 follow these costs, and setting
`Limits::tierd_data` to `false` turns the attempt off. On the Kepler16b closure and its
thirteen probes, the rooted attempt with counting now starts and declines, because the
closure's inverse properties beside its functional and inverse functional properties need
the Nom rule of item 1283. Every probe keeps its answer, and the declined attempt adds a
pass of about 1 to 3 ms. See the
[classification results](../../benchmarks/el-classification/RESULTS.md#data-attempts-in-counting-classification).

Item 1256 changes the invalidation of a run kept by the EL rules. It recomputed what
every kept context takes from the index and read every subsumer of every context with
hash sets, which on `ore_ont_13482` on `wally` took about 105 ms of a 433 ms index stage
to clear 3 to 39 of its 659,580 contexts. Kept contexts now keep their propagations,
renumber their disjointness sets only when the run's sets differ from the last run's,
and the two remaining reads of every context use bit sets. The invalidation admits its
bit sets and the normalized premises of the changed axioms before it starts, and its lists
of parts, of the walk and of the cleared contexts before each grows. It also admits the
larger disjointness maps that kept contexts need when they number their sets again,
before any context changes, and an unsatisfiable context keeps no map. On `wally` with four
threads, in alternating runs of 7885a660 against 3afa8c52 that each passed the check against
a fresh run, the kept index stage of `ore_ont_13482` fell from 423.5 to 347.6 ms and its edit
from 485.9 to 408.1 ms, 0.68 of a run that starts again, and the edit of `ore_ont_9499` fell
from 146.6 to 138.6 ms. Item 590 then waited for item 1254, since on `ore_ont_13482`
the index build and the checks before it were 0.47 of a run
that starts again, while item 664 shipped ahead of item 1254 over the index-comparison path.

Item 1254 normalizes only the edit in a run kept by the EL rules. Such a run normalized
every axiom after each edit, which on the 52,668 axioms of a synthetic EL ontology with
20,000 classes was most of a 15.6 ms index stage on a Boat worker with one thread. The
classifier now keeps the normalized axioms of the last run. It counts the axioms that give
each inclusion, holds the disjointness sets and declared classes in the order the runs gave
them, and keeps the role, data, key and individual parts as the last normalization gave
them, since an edit of class axioms does not change them. For each class it also counts the
held axioms that name the class, since a class is in the signature when some axiom names it,
even an axiom that normalizes to nothing such as `EquivalentClasses(:A :A)`. A kept run
whose edit holds only class axioms and declarations inside OWL 2 EL, with no individual, key,
data property, datatype or role change, normalizes the edit, takes the removed axioms'
normalization out of the counts, adds the added axioms', and gives the index build the
normalized axioms and the met classes and individuals that a normalization of every axiom
gives, with the inclusions in another order. The index comparison of item 664 and the
saturation read the inclusions as sets, and the disjointness sets keep their order, so the
kept contexts number them as before. Any other edit, a run with a datatype checker component,
a reduction or a list shortened by interchangeable class assertions normalizes every axiom
as before, as does a patch that finds the kept state without an axiom that the edit removes.
An edit that adds and removes more than an eighth of the run's axioms, and more than 64,
also normalizes every axiom, since the patch normalizes the edit on one thread while a run
over every axiom uses the run's threads. The patch takes the removed disjointness sets and
declared classes out of the kept lists in one pass over each list.

A kept EL run with an edit that normalizes every axiom of a pure OWL 2 EL ontology keeps
its normalized axioms at its end, after the tracked EL dependencies, when the memory budget and
the pool's grant cover the state and the scratch that builds it. The scratch is admitted
before it is allocated, and a run that they do not cover keeps none and answers as before.
The state counts in `Stats::memory` and in the floor of the next run's build. A patched
state that the end of a run cannot cover is dropped. Before it keeps the state, the run
checks that the classes the counts name are exactly those its normalization met, and keeps
none when they differ. It also keeps none over a list that holds an axiom twice, since an
edit removes such an axiom once and the counts would hold it twice. A `Classifier` holds
each axiom once and skips that check. A run without an edit keeps nothing, so a
classification that is never edited holds no extra state and reports the same memory as a
fresh one. Once an edit has kept the state, later runs hold it beside the kept contexts. A
kept run whose memory cap or pool grant covers the run without the state but not with it
starts again as a fresh run, as a kept run does when its contexts do not fit, and answers
as that fresh run does. Item 1365 sheds the state in that case instead. With partial
answers allowed, a memory stop of a patched run also starts again as a fresh run rather
than answering in part, and a run that answers in part or drops its tracked EL dependencies
keeps no state, since the next run starts again. Only kept runs keep the state, so every
run that holds it has that fresh run to fall back to. A patched run also leaves out the
scratch of a normalization of every axiom. On the `integer-decimal` precision fixture that
scratch is most of the 4.59 MB peak of a run over every axiom, and a patched edit of the
first version of the patch peaked at 8,465 bytes with the pool granting what it reported, so a pool that refuses a fresh run can
admit a patched edit.

The patch admits the normalization of the edit, a bound of what it allocates and the
growth of the kept state on the build's budget before it allocates them. Before each axiom
of the edit it also admits a bound of what that axiom adds to the edit's normalization and
of the operand vectors it collects on the way, so that one wide axiom is refused before it
allocates. The members of a list normalize one after another, so the bound counts the
operand vectors along one path into the axiom's expressions, and the inclusions it adds come
from the axiom's kind and the length of its top-level list. An axiom that may fail its
normalization, such as one nested past the depth limit, then interns its signature, and its
bound also counts the classes of that signature, which it borrows without copying their
IRIs. The collection compacts itself as it fills, so it keeps about one reference for each
distinct class, and the bound counts one for each time the axiom names a class. A kept run also normalizes the premises of its changed axioms with logical content,
which its invalidation reads, before it builds the index, and an annotation reserves nothing.
They normalize under the build's budget with the same bound before each axiom, stay
reserved on it through the build, and count in the invalidation's own scratch after it. The interner's growth for the edit's new names and
expressions is counted after each axiom, as in a normalization of every axiom, and item 1365
bounds it first. The checks that decide whether a run keeps its contexts and whether an edit
patches build a temporary signature of each changed axiom before the budget is installed,
which item 1365 also bounds. A kept run that its budget refuses starts again as a fresh run, whose
normalization of every axiom counts each axiom's operand vectors only after it collects
them, and item 1365 admits them first. The growth stays
counted until the run stores the state, since the build's floor counts the state at its
size before the edit. Retention and the patch count the classes that each axiom names with
one stamp per class, whose size the estimate and the patch's bound hold before the walk
starts. The normalized axioms that a
run keeps count in the assembly of the tracked EL dependencies, which sheds them before the
dependencies. The table of inclusion counts tracks the size of its live table, so removals
that leave tombstones do not lower its bytes. A caller other than a `Classifier`, whose list
may repeat an axiom, has its list checked for a repeat before every patch, admitted as
scratch, and a list with a repeat normalizes every axiom and keeps nothing. The server's
ontology handle is such a caller. A list that defines one datatype twice with different
ranges neither patches nor keeps the state, since the later definition wins and a list that
swaps the two changes what the data restrictions stand for without an edit that names a
datatype. The loops over the state and over a wide axiom's classes poll for cancellation
and the deadline every 4,096 entries, and the walk over an axiom's classes returns at the
poll that stops it. The copies of disjointness sets copy each set 4,096 classes at a time
with a poll before each step. The check for repeats hashes and compares one axiom between
two polls, as a normalization normalizes one axiom between two polls.

A structural oracle in the unit tests compares the patched state after every edit with a
normalization of every held axiom over the same interner. The two give the same multisets of
inclusions, disjointness sets, classes and role parts, the same met classes and
individuals, and indexes whose tables agree and whose `Index::changed` reports no expression
in either direction. The sequences cover additions, removals and returns, an inclusion that
two axioms give, a class whose only axiom normalizes to nothing or to an inclusion in
`owl:Thing`, disjointness and declaration edits, and a parallel normalization on two
threads, and class edits beside nominals, keys on object and data properties, equal and
different individuals, and data assertions. Other tests check
that edits the patch does not cover normalize every axiom, that an edit at the size bound
patches and one axiom more does not, that a list with a repeated axiom keeps nothing, that a
budget that refuses the state leaves the run as it was, that a cap at the peak of a run
without the state gives the fresh run's answer with and without partial answers, and that
`Stats::memory` counts the state. Further tests cover a repeat that appears after the state
is kept, swapped datatype definitions under `el_only`, removals that leave tombstones, the
admitted bound of a wide edit, a poll inside a wide axiom, and a parallel normalization
whose kept state comes from more than one chunk. A counting allocator checks that one wide
axiom is refused by a cap and by a refusing pool before its normalization allocates, that
the bound of each axiom covers its normalization, and that the patch's bound covers the
minimum capacity of a list that grows from empty or from one entry. A taxonomy that is
refused once sheds the kept state with the tracked EL dependencies. A counting allocator checks that the
budget's peak covers the heap a patch allocates on top of the state and the interner it
starts from, while a table of inclusions grows. Sweeps of memory caps and of
cancellations with partial answers allowed check that a patched run's memory stop inside
its saturation starts again as a fresh run and that a partial answer keeps no state, and
another test checks that a run that drops its tracked EL dependencies keeps none. Two tests that calibrate memory caps
on the peaks of EL Phase 2 run with the state turned off, since its bytes raise the later
stages' peaks. So does the test of the Phase 3 join over a worlds table with tombstones,
whose calibration run drops its tracked EL dependencies and so keeps no state.

On that ontology on a Boat worker, in three rounds of alternating runs of the base and the
change that each passed the check against a fresh classifier, a kept edit fell from 25.4 to
17.5 ms with one thread and from 18.6 to 12.4 ms with four, 0.63 to 0.70 of the earlier time
in every round. The kept index stage fell from 15.6 to 6.4 ms with one thread and from 12.2
to 5.5 ms with four. The state adds 1,075,489 bytes to the kept memory, 2.6% with one thread
and 2.4% with four, and with four threads the kept peak fell from 71.8 to 69.7 MB, since the
patch makes no parallel normalization's chunks. Holding more memory for a faster edit is the
tradeoff this item takes. The first edit after a run without kept axioms counts the classes of
every axiom, which took it from 33.1 to 42.6 ms over 24 runs, and the second edit, at 20.6
against 31.8 ms, recovers that cost. A fresh classifier run beside the kept one measured 1.05
to 1.06 of the earlier time with one thread and between 0.92 and 1.04 with four. Boat
timings are approximate, and item 1365 checks that effect on `atlas`. The [benchmark report](../../benchmarks/el-classification/RESULTS.md#incremental-el-normalization-item-1254)
records that run, whose tip binary came from a working state before the item's first
commit. A second run on the same worker at commit `f6afc3bb`, which holds the later fixes,
measured the kept edit at 0.60 to 0.82 of the base's time with one thread and 0.65 to
0.71 with four, and a state of 1,075,505 bytes, while the worker ran slower overall. In that
run a fresh classifier run took 0.97 to 1.23 of the base's time with one thread and more
than the base's time in every round with four, from 1.004 to 1.29.

Item 1365 patches the index of such a run in place. A run that may keep its normalized
axioms now builds its index with occurrence counts beside the tables. For each expression
they count its negative and its positive occurrences, by the inclusions, disjointness sets,
keys and role ranges that name it at the top and by the expressions above it that occur
in the same polarity, and they count the told pairs that come from elsewhere than an
inclusion. The next kept run hands the last index to its build instead of dropping it,
and an edit that the normalized axioms patch moves the counts. An expression whose count
passes between zero and one registers or drops what a build gives it, which is its
conjunctions and negative existential restrictions as a negative expression, and its
successor and, over an empty role, the bottom class as a positive one. The inclusions
that appear or vanish among the held axioms change the told subsumers. A head whose list
changes writes the new list in place when it fits and at the end of the array otherwise,
and a later patch lays an array out again once more than half of it is out of use. The
disjointness table is grouped again when the edit changes a set, since every set after a
removed one takes a lower number. An index without counts, an edit that adds a role or a
data value, an index with rules of the Horn tier, Tier D, the datatype checker, the top
chain or a universal role, and a changed expression other than a class, an intersection
or an existential restriction with a filler that is not an individual build the index
as before. The counts add 8 bytes for each interned expression to the kept state, and the
last index stays live through the next build instead of being dropped before it. Runs that cannot keep their normalized
axioms build no counts, and a run that sheds the normalized axioms sheds the counts.

The oracle of item 1254 also compares the index of each patched run with a build over the
same axioms and interner. The two have the same heads, the same lists of told subsumers,
conjunctions and existential restrictions, the same disjointness sets for each member, the
same other tables, counts and logical size, and the build interns nothing new. The
sequences cover an inclusion that two axioms give, an expression in both polarities,
ranged and empty roles, a disjointness set removed from the middle, an edit that adds a
role, compaction, and a seeded randomized sequence of class edits at one and two threads.
Further sequences run over bases with a data restriction, with self restrictions and with a
reflexive role that has a range, and a randomized sequence runs over a base large enough to
normalize in chunks at two and four threads. A cancellation at a poll inside the patch stops
the run without counting it as a patch, and a memory budget that refuses the patch's first
admission makes the kept run start again as a fresh run with the same answer. The edits
after either are checked against the build.

The patch admits what it allocates on the build's budget before it allocates it, and the
admitted bytes are released when the patch ends, after which the run counts the index as it
counts a built one. A list that grows admits its next buffer first, and an array laid out
again is admitted at its new size while the old one is still live. The patch polls by its
work, which counts each entry of a head's list that it reads, so a head with a long list
polls while it is copied. A head's new list is a merge of its sorted list with its sorted
changes, and the disjointness table is grouped again with polls over the heads and the
members. The patch's interning of the conjunction of a filler and a role's range is still
counted after it, as the interner's other growth during an edit is.
A list that does not fit lays its array out again in the order of the heads with room for
an eighth of the live entries, since the arrays of a build have no spare room and the first
spilled list would otherwise double the whole array. On the 52,668-axiom synthetic
ontology on Boat worker `bx_z8s55a5v`, in three rounds of alternating runs of `e45808db`
and `cb52c6e0`, which has the admission and polling above, every run passed the check
against a fresh classifier. The kept index stage fell from 6.6 to 5.4 ms with one thread
and from 5.8 to 3.7 ms with four, and the kept edit fell from 18.1 to 16.6 ms and from 12.9
to 10.8 ms, at 0.83 to 0.96 of the base's time per round with one thread and 0.81 to 0.85
with four. The counts and the room in the arrays add 258,099 bytes, 0.60% of the kept
memory with one thread. A fresh classifier run took 0.90 to 1.05 of the base's time, within
the worker's spread. These timings are approximate Boat timings. The kept index stage still
passes over every axiom to check the profile and to look for datatype checker components,
and edits that named individuals, keys
or data still built the whole index at that revision. Item 1365 tracks the remaining
fallbacks and measured costs after the delivered assertion reuse.

Both passes now depend on each axiom alone, so a kept run carries their answers forward
(item 1365). A run that completes and keeps its contexts records whether its axioms held
none outside OWL 2 EL and whether none may give the datatype checker a component. The
next run that keeps those contexts, takes no rewriting, and has an edit that adds no such
axiom leaves out that pass over every axiom. Removed axioms cannot add either kind. A run
takes both records when it starts and sets them again only when it completes and keeps
its contexts, so a run after a failed one checks every axiom again. A list that leaves
out class assertions that another stands for may take in one that the edit does not
name, so such a list neither records nor uses them.
EL-only runs never look for checker components. Without `el_only`, the rooted planner's
scan already decides the profile before the run, so only the checker pass is left out.
Test builds assert that a skipped pass would have found nothing.
`kept_runs_inside_el_leave_out_the_profile_check` and
`kept_runs_without_checker_data_leave_out_the_checker_check` check which runs leave a
pass out and compare each run with a fresh classification. These passes took 1.6 and 0.9
ms of a 7.7 ms kept index stage on the synthetic ontology, and their effect has not been
timed again.

A kept run over a base with individuals, keys or data tracks its contexts by comparing the
last index with the new one. When its edit holds only class axioms that the normalized
axioms patch, and its index has no top role and no rules that the patch does not cover,
the run now patches the index as well. The patch gives the expressions of the last index
whose successor, told subsumers, conjunctions, negative existential restrictions or
disjointness sets it changed, and the run marks those for the invalidation instead of
comparing two indexes. Such an edit changes no individual, key, universal restriction or
checker component, so the rest of the comparison's summary of the last index stays empty.
The run admits the list, the marks and the invalidation's scratch on its memory budget
before it allocates them. A build that does not patch, because the edit interns a role or
an expression that the patch does not cover, hands the last index back as it was, and the
run compares the two indexes as before. A patch that misses after it has changed the index
leaves neither, and the run starts again as a fresh run.

Tests check that the list holds every expression that a comparison of a copy of the index
before the patch with the index after it finds, and only those when the edit changes no
disjointness set. They run fixed sequences beside class and property assertions, equal and
different individuals, a nominal, an object key and a data key at one and four threads,
and a randomized sequence of class edits beside random assertions and keys at one and four
threads, each checked against a fresh run and a counted build. A stop after the patch, a
miss inside it and an edit that the patch does not cover are checked too. A sweep of memory
caps and of a refusing pool below the kept run's peak finds caps that the build's budget
refuses inside the patch, after which the run answers as a fresh run does.

Item 1365 then extends the patch to edits of assertions about named individuals. These are
class and object property assertions, `SameIndividual`, `DifferentIndividuals`, negative
object property assertions, declarations of individuals and class axioms with nominals.
The kept state counts how often the held axioms other than declarations name each named
individual, where it held one flag for each individual, so the state takes 4 bytes for each
individual in place of 1, which is the memory this path trades for speed. The individuals
of assertions are removed from the state by count. The index patch reads the individuals
that the normalization meets after the edit, sets the index's individuals from them, and
gives those it no longer meets, which the run passes to the invalidation with the changed
expressions. That read polls and admits what it allocates as the rest of the patch does.
An assertion over a role with a range, and an `ObjectHasValue` class assertion over one,
gives an existential restriction the individual as its successor and tells the individual
the range, which the counts do not follow, so the build hands the last index back and the
run compares the two indexes. So does an edit that names an individual over an index with
negative self restrictions when the first individual comes or the last one goes. A base
whose met individuals differ from those its axioms name keeps its state for class edits and
normalizes every axiom for an edit that names an individual. Edits that name anonymous
individuals, keys, data properties, datatypes or top and bottom properties normalize every
axiom and compare as before.

A run over an ontology whose lone class assertions of anonymous individuals stand for one
another reads a list without the redundant ones (item 1281), and such a run kept nothing to
patch. It now keeps its normalized axioms and patches them and its index for the edits
above, since those name no anonymous individual and so leave the same assertions out. The
state records whether its run read such a list, and a run patches it only when its own list
leaves assertions out in the same way, which a run whose scan the budget refuses does not.

Tests run fixed and seeded randomized sequences of assertion edits beside the base with
keys and data at one and four threads, the first individual coming and the last one going,
the handbacks over a ranged role and beside negative self restrictions, and edits beside
lone anonymous assertions, including edits of those assertions, which normalize every
axiom. Each kept run is compared with a fresh run on its taxonomy, its consistency and
the satisfiability and instances of every class, and with the oracle's normalization and
counted build. A stop at a poll and a refused admission inside the read of the met
individuals start again with a fresh run's answer, and the bound of what the state
allocates covers an edit of 900 assertions over 900 new individuals. On the synthetic
ontology with 5,000 individuals, one class assertion each and 3,000 property assertions
over a role without a range added, on Boat worker `bx_z8s55a5v` in three rounds of
alternating runs of `e45808db` and `c351c8ed` with edits of assertions, every run passed
the check against a fresh classifier. The kept edit fell from 50.5 to 22.5 ms with one
thread and from 56.5 to 20.3 ms with four, at 0.38 to 0.53 and 0.31 to 0.44 of the base's
time per round, and the kept index stage fell from 33.2 to 13.9 ms and from 31.2 to 12.7
ms. The kept memory grew by 364,620 bytes, 0.78% with one thread. A fresh classifier run
beside the kept one took 1.03 to 1.30 of the base's time with one thread and 0.82 to 1.13
with four. On the same worker in the same session the class-axiom edits of the ontology
without assertions measured 0.67 to 0.89 of the base's time with one thread and 0.87 to
0.98 with four, and a fresh run 0.72 to 0.96 and 0.98 to 1.09. These are approximate Boat
timings, and the check on `atlas` of a fresh run beside a kept classifier stays with item
1365.

### Kept classification with assertions (item 590)

Datasets now retain unrestricted assertion-inclusive classifications alongside
terminology-only runs by expanding `KeptCache` to four independent slots indexed by
`(assertions, el_only)` under the shared 1 GiB retention cap. When installing a newly
classified slot pushes total retained bytes across all slots above the cap, other slots
evict in least-recently-used order so no combination over-retains or starves active reads.
An assertion-inclusive slot stores a memory-admitted multiplicity map (`KeptAssertions`)
counting logical streamed assertion quads alongside the commit, generation, resolved graph
IDs, `Inner` snapshot, `rdf:type` ID and unmapped assertion triples. On a subsequent
commit, `Ontologies::prepare_assertions` first calls `Store::changed_ids_metered` to
compute the exact assertion delta from the commit log, mapping removed quads with the
previous ontology and added quads with the new ontology, and falls back to a full
assertion scan whenever graph scopes, generations, `terminological`/`mains`/`class_nodes`
tables, ontology or reification nodes or the typing mode change, when a typing change
cannot be remapped in place as the next paragraph describes, when unmapped assertion
triples change, or when the log diff exceeds its row budget. `Ontologies::open_at` also checks the
commit log against the previous cached terminology and reuses the `Arc<SharedOntology>`
and `Arc<Inner>` in O(Δ) when every changed quad lies outside `read_store`'s terminology
and reification selection. `CacheEntry::run_over_assertions` constructs a deduplicated
axiom list and sets `Saturation::set_distinct_axioms(true)` around saturation calls so
item 1365's in-place EL normalization and index patching skip the O(N) duplicate scan.
Every memory allocation in preparation and staging is pre-admitted on the request grant
before mutating the slot, so admission refusal, cancellation or deadline expiration before
mutation preserves the prior kept entry and publication, and `KeptAssertions` bytes count
against the slot's retention cap while remaining excluded from `Saturation`'s reused
credit. EL DL-query instance retrieval reuses the `(true, el_only)` kept slot,
`GET /$/ontology/{ds}/classification` and the Rust, Python, Node.js and JVM kept
classification reads accept an `assertions` boolean selector. It defaults to false.
Select true to read the result of classification with the default options.
Durable and automatic `classify` jobs accept `assertions` in their payload and record it
in their checkpoint.

A declaration edit that changes the kinds of some IRIs while the filtering tables stay
equal patches the kept assertions in place (roadmap item R4 B3-2). The diff compares the
kept typing with the new one and lists each retyped IRI with the triple positions where
its kinds can change what an unchanged triple maps to. These are the object of an
`rdf:type` triple when the IRI gains or loses the class kind, the predicate of any
triple, and in lenient mode the subject when the IRI gains or loses every entity kind,
since lenient mode reads untyped properties of a class, datatype or property as
annotations. The remap then reads the stored triples at those positions, skips the
triples the log added, maps each remaining triple under both typings and adds the
difference of their logical axioms to the patch. Declaring a class without instances,
punning an individual as a class and undoing either edit all patch in place, and so does
a declaration committed together with assertions of the new class.

The full scan remains necessary when the two typings differ in mode or in more than
1,024 IRIs, when the remap would read more rows than the diff's own row budget, when a
triple's mapping moves into or out of the unmapped assertion triples, whose count and
order a patch cannot keep, and when a quad does not decode. The row budget counts every
row the remap visits, including rows of graphs outside the request, so a retyped IRI used
widely in another graph takes the full scan before the remap reads those rows. Strict
mode therefore takes the full scan when a declaration types the class or property of
assertions it had left unmapped, and an annotation-property declaration that changes
which triples are terminology takes it through the table comparison.

The remap's working memory is bounded scratch charged on the request grant before it is
allocated. The scratch holds the list of retyped IRIs and its deduplication set, the IRI
probes, the quads added by the log, the buffer of quads that the remap reads, and one
decoded triple and its two mappings at a time. It is released before the patch is
applied, and only the patch's own keys stay charged. The buffer holds at most the row
budget's quads, and a refusal to grow it or to charge the IRI list releases the scratch
and takes the streaming full scan, which a tight cap may still fit. The remap's scans
poll cancellation and the deadline before each index block, at each row of the delta
merge, including rows hidden by deletions, and every 4,096 rows read. The remap polls
once more after its scans and the request polls again before the kept slot is mutated, so a cancellation at any point
of the preparation preserves the prior kept entry and publication.

In approximate development measurements on Boat worker `bx_z8s55a5v` using the release
`kept_assertions_bench` example (`crates` tree `d0ce0022`, Rust 1.99.1, Boxington 1.29.1;
see the [EL classification benchmark report](../../benchmarks/el-classification/RESULTS.md#kept-classification-with-assertions))
against the 60,668-axiom synthetic EL+ABox ontology (`bench_abox.ofn`, SHA-256
`f2a5f4566b580f0cffdcd8efc66883074ae8ef2f53dbc27fec2e35c621dcae2b`, 52,668 TBox axioms,
5,000 `ClassAssertion`, 3,000 `ObjectPropertyAssertion`, 112,665 triples loaded into a
persistent `Dataset`, 11 rounds with 33 of 33 consistency, completeness, exclusion,
taxonomy-axiom and DL-query instance parity checks passing per configuration), kept
2-assertion edits and interleaved DL-query instance retrievals measured:

| Mode | Threads | Kept add (ms) | Fresh add (ms) | Kept del after DL query (ms) | Fresh del (ms) | DL instances kept / fresh (ms) | Kept / fresh classifier estimate (MiB) |
|---|---|---|---|---|---|---|---|
| Default | 1 | 37.33 (`idx=19.22`, `sat=0.19`, `tax=3.67`) | 355.87 (9.53×) | 106.13 | 326.41 (3.08×) | 138.18 / 368.77 (2.67×) | 26.49 / 22.41 |
| Default | 4 | 24.43 (`idx=14.32`, `sat=0.26`, `tax=3.42`) | 331.49 (13.57×) | 85.04 | 324.01 (3.81×) | 98.16 / 362.23 (3.69×) | 29.82 / 23.64 |
| EL-only | 1 | 36.81 (`idx=15.57`, `sat=0.17`, `tax=3.91`) | 356.87 (9.69×) | 103.60 | 322.01 (3.11×) | 119.31 / 338.71 (2.84×) | 26.49 / 22.41 |

The classifier estimate column reports the final insertion round's
`classification.stats.memory` in MiB (bytes divided by 1,048,576). On one thread, the
kept classifier estimate is 4.08 MiB (+18.2%) above the fresh classifier estimate for
the retained normalization and index-patch state, and the maximum kept-insertion
`classification.stats.peak_memory` across the 11 rounds is 27.96 MiB on one thread and
56.18 MiB on four threads. These figures cover classifier statistics only and exclude the
facade's separate `KeptAssertions` map, slot and publication auxiliary bytes,
whole-request peak, and process resident memory; total kept-slot footprint was not
separately recorded in this run. These are approximate Boat development measurements on
`bx_z8s55a5v`, and confirmation on the benchmark host remains queued.

Item 1277 charges the modules' pass of [completeness for the whole
ontology](#completeness-for-the-whole-ontology) to the classifier's memory budget and the
pool's grant, as the saturation is charged. The pass held its index, its extractions and
its lists outside both, about 107 MiB on ChEBI lite with the EL-only rules. It now admits
each growth of that state through the run that classified, before it allocates, and a
vector that moves to a larger buffer counts both buffers while it moves. The state raises
the run's admitted peak, `Stats::peak_memory`, by the pass's own peak, which
`Stats::coverage_memory` reports, and leaves the held estimate as it was. The pool is
therefore charged the peak, and the answer keeps only its list of incomplete classes. A
refusal fails a run with `Error::Memory`. A partial run answers as a pass that its
deadline stopped would, once the state is freed, and it does so too when the pass fits
but its list cannot be merged beside the full list of classes. A growth of that list
also counts the list's old buffer while a reserve moves it. The index now polls the
deadline and the cancellation every 4,096 axioms while it counts the axioms and while it
indexes them, and the marking of the left-out axioms and the terminology's gates poll at
the same rate, as the extractions do. The pass also polls once when it starts, so an
armed stop ends it before it admits any scratch, whatever the size of the input. The lists of each entity's axioms and the classes by depth are
ordered with unstable sorts on keys that tie nowhere, which give the order the stable
sorts gave without their buffers.

The walk of one axiom, which collects its signature, its needed sets and its triggers and
checks its literals, is admitted before it allocates. Its bound comes from the axiom's
heap and its count of entity references, found without allocating, and covers the scratch
of the base64 and XML literal checks. The XML bound charges each `<` and each `=` of the
literal for the most that an element or an attribute can hold, so a literal dense in
attributes is admitted at several times what its check holds, and a tight budget can
refuse a pass over such literals that it admitted before the item. The index checks each axiom's literals once and
keeps the verdict, so the locality rules of the extractions allocate nothing for them.
When the pass returns, the meter counts the list it answers and nothing else. On the
400-class test ontology the pass held 392 KB at its peak, against 435 KB before the item,
and the estimate was within 1.5 KB of the counting allocator's peak on four test
ontologies of 50 to 20,000 classes, exact on two of them. The estimate covers the
allocator's peak on all 640 cases of item 603 with the first or the last logical axiom
left out, by at most about 11 KB. The figures on ChEBI and GO are not measured again.

Item 664 extends incremental OWL 2 EL classification to edits involving individuals,
nominals, assertions, keys, context merges, universal roles and conditional worlds. Plain
EL terminologies without individuals continue to take the bitset invalidation path of
item 1256, adding only an edit-signature check and an inactive modification-bit guard on
the shared saturation path. Strictly EL runs that enter Phase 2 record an acyclic
`real_parent` forest for `real` reachability, pre-broadcast grounded supports for derived
global universal facts, per-merge causal context and real-reachability dependencies for
`HasKey` merges and per-world context, expression, key, named-individual and
datatype-checker dependencies for cached conditional worlds. Incremental invalidation
compares the old and new indexes, propagates through backward existential edges, nominal
members, real-context nominal merges, the `real_parent` forest and `HasKey` dependencies,
re-seeds kept contexts that retain an alternative real predecessor and reuses unaffected
cached conditional worlds while replaying sticky datatype-checker rows. A kept run
restarts cleanly when a previously broadcast global universal fact loses all grounded
supports, drops optional tracking to a fresh next run when a tight memory budget or
shared pool refuses the dependency tables, and uses `Interner::met_individuals` to filter
removed individuals out of live nominals and `Saturation::describe`. Targeted and
randomized differential tests in `crates/sparkles-owl/tests/el_incremental_individuals.rs`,
`tests/classify.rs` and `tests/incremental_sweep.rs` verify exact taxonomy, consistency
and `describe` parity against fresh full runs and confirm that unaffected contexts and
conditional worlds are not recomputed.

Item 804 delivers the sixth phase's rooted run as the option `Limits::rooted`, off by
default, as [nominals in the disjunctive rules](#nominals-in-the-disjunctive-rules) and
[item 804's departures](#item-804s-departures-from-the-journals-rules) describe. With it,
ontologies with individuals and nominals take the case analysis through a root context,
with four recorded departures from the journal's rules, a work bound past which the run
gives its default answer, and 45 of the 50 `shoi` fixtures exact against HermiT. The five
fixtures that passed the bound were item 822, and the default is item 823.

Item 1524 selects rooted head maxima in linear time for atoms over `x` alone, atom
heads with a successor term, and function-free ground atom heads under the shared
ground order. Atom comparisons cancel their common truth term. The remaining
predicate order puts successor atoms above all other atoms, ties named classes over
`x`, and compares ground atoms by canonical predicate and arguments. Selection
retains every maximal literal in head order. Heads with an equality or a disequality
and other mixed heads use the pairwise order. The [development comparison](../../benchmarks/el-classification/RESULTS.md#rooted-maximal-literal-selection)
checks taxonomy, status and work counts on rooted fixtures.

Item 805 delivers keys over object properties and the universal object property in rooted
runs, as [nominals in the disjunctive rules](#nominals-in-the-disjunctive-rules) describes.
A key becomes class axioms that mark the values of each named individual with a universal
restriction, in place of the fresh property per individual that the section first
designed, which took most generated ontologies with keys past the work bound. The
universal property becomes a symmetric transitive property with a hub individual. The
fresh names carry a reserved prefix, an ontology that uses the prefix is not rewritten,
and no fresh name reaches a taxonomy, a partial answer, a description or the report of
the axioms left out. On 392 generated ontologies with four individuals and keys or the
universal property, checked against HermiT 1.4.5 on one and on four threads with the same
answers, no run reports a subsumption HermiT does not. 274 take the disjunctive rules and
finish within the bound, and all agree with HermiT but one, a gap of the rooted run that
the ontology shows without keys or the universal property too and item 823 records. 109
pass the bound and give their default answer, and 9 take the default paths. ore_ont_14924 states the universal property only in a dropped tautology, so its
run is rooted now. It passes the bound and gives the default answer, which is HermiT's,
in 0.3 to 1 s against 16 ms without the option on a shared laptop. ore_ont_15803 does the
same in 1.7 s against 0.7 s on four threads, with the same taxonomy as before item 805.
Item 1061 followed that cost, and [its section](#item-1061-shared-ground-reasoning-across-contexts)
records what the contexts now share and the bound that scales with the named classes.

Item 1265 closes a crash of the keys that the rewriting declines. When an ontology's only
individuals were in axioms outside OWL 2 EL, the disjunctive rules took the run, the
normalization made it rooted, and a key left in the EL part marked the contexts real in
rules that do not take those marks, so the run panicked. A run of Tier D is now rooted only
when the EL part has no keys, as the check for individuals in the EL part already required,
and such a run answers as a run without the option. Each reason the rewriting declines a
key, its bound, data, the bottom property, a construct without a reduction and the reserved
prefix, has a regression test. The rooted taxonomies and statistics of 198 fixture and
generated ontologies, 62 of them with keys, are unchanged. A rooted run that completed
before gives the same answers, except that some such runs now take axioms they used to
leave out. In one case a retained key and an individual only in a key outside OWL 2 EL
gave a rooted run with an empty root, which left out a minimum cardinality. The run is no
longer rooted, takes the cardinality and derives the subsumption that the run without the
option derives, which a regression test checks.

Item 1304 keeps the disjointness of members that the rewriting merges. Two members such
as `∃top.A` and `≥1 top.A`, or `owl:Thing` and `≥0 top.X`, have one image, and the set of
images held one member, which the normaliser drops, so a rooted run lost the disjointness
and could answer a class satisfiable or an inconsistent ontology consistent while it
reported itself complete. The members are equivalent, so their disjointness makes the
image empty. The rewriting now adds `D ⊑ ⊥` for each image `D` of more than one member,
keeps the disjointness of the distinct images when two or more remain, and keeps the union
of a `DisjointUnion` over the set of images. Intersections, unions and equivalences keep
the set of images, since a repeated member does not change their meaning. A rewritten
axiom can equal an axiom that the ontology states unchanged or the rewriting of another
axiom, so the report of the axioms left out now names every original axiom that a left-out
rewritten axiom stands for, and names each original once for each kind of gap.

Item 1314 preserves repeated operands in disjointness and inequality axioms at parsing and
model construction. `DisjointClasses`, `DisjointUnion`, `DisjointObjectProperties`,
`DisjointDataProperties` and `DifferentIndividuals` now store their operands in a sorted
`Multiset<T>` instead of a `BTreeSet<T>`, so structural equality, ordering, hashing and
serialized output remain order-independent while duplicate occurrences are kept across the
functional-style, RDF and JSON codecs, Manchester's four binary disjointness and inequality
forms and public constructors. Manchester continues to render `None` for `DisjointUnion`
and n-ary forms longer than two and carries no axiom annotation round-trip. Equivalences,
unions, intersections, `SameIndividual` and `HasKey` keep `BTreeSet` deduplication.
Classification forces repeated class operands empty in `DisjointClasses` and
`DisjointUnion`, marks repeated properties empty in `DisjointObjectProperties` and
`DisjointDataProperties`, and derives inconsistency for repeated individuals in
`DifferentIndividuals` with rooted rules off and on, subject to each tier's existing role
and datatype restrictions such as top and bottom data properties in the datatype checker
and counting for `DisjointObjectProperties` in Tier D. `dl::clauses`, Horn normalization,
Tier D normalization and `dl_reduce` reduce repeated class operands to emptiness
constraints beside surviving distinct members so Horn ontologies do not escalate to Tier D,
property disjointness emits each self-pair once over distinct roles under the run's memory
and cancellation limits, retained-axiom estimates include repeated operand storage, and
round-tripping, annotations and original-axiom diagnostics preserve the original operands.
Item 1313 keeps eligible item-805 rewritten results when the rewriting turns every non-Horn
axiom into Horn or OWL 2 EL axioms, such as a one-image `DisjointUnion` or two complemented
disjointness members that merge to one image. Previously `Saturation::run` required Tier D to
have taken the rewritten ontology and discarded the lower-tier answer, reporting the original
axiom outside the supported fragment. The run now keeps the rewritten result whenever the
rewritten ontology has no remaining disjunctive axioms and leaves out no axiom generated by
the rewriting, restores any unchanged exclusions, computes the original axioms' outside-EL
counts, chain range checks and tier from the original ontology, and keeps every internal
fresh class and the hub individual out of the taxonomy, descriptions and reports. When Tier D
does not take the rewritten ontology, runs that remain disjunctive or leave out a rewritten
axiom, such as under a non-regular role hierarchy, a `DisjointUnion` over a
non-simple self role or an at-least restriction above the Horn bound of 64, still start again on
the original axioms. Direct parser regressions in `tests/dl_nominals.rs` cover each kept,
chain-range statistics and rejected case without injecting unrelated disjunctions.

Item 822 adds a fifth departure, [the constant of a restriction into a
singleton](#item-822s-departure-the-constant-of-a-restriction-into-a-singleton), and item
1070 makes the context of `owl:Thing` a query context. With both, 48 of the 50 `shoi`
fixtures are exact against HermiT in every configuration, and shoi-005, 027 and 032 finish
with 21,485, 12,666 and 30,789 derived conclusions where they passed the bound before.
The 45 fixtures that finished before derive about half as many conclusions as before at
the median, with one, shoi-033, rising from 404 to 528. shoi-022 and 042 still pass the
bound for other causes, which the departure's section attributes. Item 822 is complete
for its scope, and shoi-022 joins the duplication of ground reasoning that item 1061
follows, while item 1075 follows the disjunctive equalities of shoi-042. Of the 393 generated
ontologies of item 805 that run, 339 now finish within the bound on one and on four threads
with the same answers, where 274 did before, 44 pass it where 109 did, and 10 take the
default paths. All agree with
HermiT but g2-150, whose answer holds one subsumption that HermiT 1.4.5 does not report,
since HermiT does not apply a key over the universal property. HermiT derives that subsumption once the key's property is a named one with the
same values. The gap of `owl:Thing` that item 805 found is closed.

Item 1086 closes the taxonomy and class-description gap when a run places a class in the
top node without also recording every class above it as a subsumer of `owl:Thing`.
Taxonomy construction now closes the set of top-equivalent classes upward transitively
over satisfiable subsumers, covering multi-hop chains, equivalence classes in any IRI
order and paths through hidden internal classes from item 805's rewriting without leaking
internal names, breaking parent and child links or altering inconsistent ontologies.
`Saturation::describe` applies the same upward closure so direct descriptions agree with
the taxonomy.

Item 1220 first turned off the selection of ground body literals in rooted runs and
narrowed the restriction on ground inferences in Join, since each could make a run that
reported itself complete miss an entailed subsumption or an unsatisfiable class. A Join
whose premise on the side of the head has no ground literal in its body is exempt from the
restriction, whatever its residual head. Generated ontologies found both losses, and with
the two changes no generated or fixture run that finished within the bound, reported itself
complete and left no axiom out differed from HermiT, apart from g2-150, whose difference
is HermiT's. That result is differential evidence. Item 1220 tracks the proof obligations
that remain after item 823 made the rooted rules the default. In that comparison, shoi-005 and shoi-027 then passed the bound and gave their default answer, so 46 of the
50 `shoi` fixtures were exact against HermiT, and 14 more of the 393 generated ontologies
with keys or the universal property passed the bound.

Item 1220's repair then turned the selection back on. Hyper over `x` takes selected
clauses as partners of an atom over `x`, and Pred from a successor over a successor term
`f_e(u)` of a constant takes them as partners of an atom over `f_e(u)`, so two selected
clauses of one context meet in both inferences. The Join exemption stays. Generated
ontologies built around both losses, with bodies of two to four literals, delayed and
disjunctive support, residues on edges, successor-term hypotheses, missing premises and
renamed twins, find the losses in many runs with the selection and without the repair and,
without counting, in none with the repair, apart from g2-150. With counting, one generated
ontology loses subsumptions with the repair, with the selection off and with both
restrictions off, so that loss is not the selection's, and it is item 1229. Every fixture and generated run that the
run without the selection finishes within the bound still finishes, with counting on and
off. The repair is adopted on that measured gate, and its completeness is not proved, so
item 1220 stays open for the proof. Against the run before item 1220, 48 of the 50 `shoi`
fixtures are exact again, and two runs pass the bound that finished before, s2-g2-011 on
one thread and on four and a version of shoi-022 with its individuals merged on four
threads, which are items 1227 and 1228. The comparison builds used
`SPARKLES_ROOTED_SELECT_GROUND=0`, `SPARKLES_ROOTED_SEL_PARTNERS_X=0` and
`SPARKLES_ROOTED_JOIN_EXEMPT=0` to turn each part off for measurement. After item 1250,
the original uncut selection-off control also used `SPARKLES_ROOTED_GROUND_BODY_CUT=0`.

#### Recovered bounds after repaired selection

Item 1227 specializes the object-key reduction when the key's class is contained in
an explicit enumeration of named individuals. The key expression can contain the
enumeration as a positive intersection conjunct. A subclass or equivalence axiom
can also give the bound for a structurally matching key expression. The reduction
takes one entire enumeration. Two enumerations with disjoint spellings can describe
the same individuals through equality. Intersecting their IRI lists could remove
eligible pairs.

In any model of the bound, two distinct eligible key subjects are denoted by two
members of the enumeration. These denotations have the subjects' class membership
and the same role edges. The rule pair that names them detects every shared named
value and concludes their equality. The generated rules retain the key class
membership test for each subject, and the shared-value test still ranges over the
entire original named signature. Consequently every model of the rewritten axioms
satisfies the key. A model of the original axioms extends to the fresh predicates
as in item 805's reduction, with predicates needed only for the selected subject
pairs. This argument also covers names identified by other axioms or by earlier
rooted merging. A bound containing an anonymous individual gives no restriction
unless a separate named enumeration supplies one.

For `s` canonical subjects, `n` canonical named values and `m` properties, the
reduction emits `m·max(s−1,0) + choose(s,2)·(m·n+1)` key rules. The planner
bounds this count before emission and admits the bound index and its temporary
subject list before allocation. The axiom that supplies the bound keeps its own
origin. Reports mark the key as partially used if that axiom was left out or used
in part. A changed input gets a fresh reduction.

The same reduction maps `ObjectHasValue(owl:topObjectProperty i)` to `owl:Thing`.
The universal role relates every domain element to the denotation of `i`, so the
two expressions have the same extension even when nested or used in a key. The
original signature still supplies the named individuals. This expression requires
no universal-role hub. A separate use that needs the hub supplies the hub's origin.

Item 1228 omits a would-be root conclusion when a live clause of the root already
subsumes the fact a hypothetical successor promotes. A promotion carries the
normalized empty-body clause with a nonempty head whose literals contain neither
`x` nor `y`. The root can compare the borrowed clause against its store before it
constructs the conclusion. The usual insertion would reject that clause against
the same live premise. The root processes live queued premises normally, including
one that arrives before or after a promotion. Retirement leaves a stronger
clause available or removes the witness from this check. The check runs on promotions
from successors. Root deliveries to other contexts still upgrade root-unit
provenance. The scan and admitted head copy
poll the run, and a refused check leaves the context interrupted. Each conclusion
that reaches derivation still charges the original work unit.

At `a599af6a`, eager runs of s2-g2-011 needed 789,533 conclusions with the
repaired selection and 786,388 with the selection off. The four-thread repaired
arm emitted 1,273 more conjunctions, 1,001 more universals over `x` and 488 more
Join conclusions. Both arms exceeded 524,288.
The key has four named value candidates and two roles. Its explicit bound
reduces the subject pairs from six to one. With both reductions, s2-g2-011
finishes on one and four eager threads after 43,228 conclusions with the repaired
selection and 42,114 with it off. The four-thread premerged shoi-022 trace had 36,317 root
promotion conclusions, of which 35,803 repeated a root clause. Turning off
the repaired partners with the selection still on removed 337 conjunction
conclusions and six other Hyper conclusions. With the promotion check, the
eager runs finish after 512,956 conclusions on one and
four threads against 549,214 before the check. All six bounded runs agree with
HermiT. The [work census](../../benchmarks/el-classification/RESULTS.md#recovered-bounds-after-repaired-selection)
describes the controls.

Item 1229 records a loss of runs that count and of rooted runs. Pred takes each clause
that a successor sends with the restrictions that reach the successor when it arrives, and
drops the clause when the successor sends it again over a later link. A unit existential
restriction that the context derived later took no Pred with the clauses its successor
had already sent. Under the eager strategy two restrictions can share a successor, and the
second restriction's edge can come after the successor's clauses did, when the context
replayed Pred only with the literal that made the edge, so a clause whose body lacks that
literal missed the new restriction in the same way. With counting Pred's conclusion can
name the restriction's own successor term in a role atom, and in a rooted run in an
equality with a constant, so such a run could report itself complete and miss an entailed
subsumption. Without counting or the root, a conclusion names the successor term only
through premises whose own arrival replays Pred, and runs that force the replay on in that
case change no taxonomy. A run that counts or is rooted now replays every clause that the
successor already sent with the late restriction, for a new unit, for a unit whose earlier
edge went to another successor, and for a new edge, whose replay of the literal that made
it is then left out for that successor as already included. The [arrival-order argument](#when-pred-replays-a-restriction) covers the
received clauses for both forms of successor edge. On generated and
fixture ontologies built around the loss and on the selection's sets, on one and four
threads with both strategies, every run that answers in full, with nothing left out
and no fallback, agrees with HermiT wherever HermiT gives a taxonomy, and the cautious and
eager runs that both answer in full give the same taxonomy.
On the runs that answer in full with and without it, and where the run without it agrees
with HermiT, the replay adds 0.29% to the derived
conclusions of rooted runs that count, 0.47% to rooted runs without counting and 0.90% to
runs that count without the root, because it charges its products before the redundancy check. Three
generated ontologies that finished close to the bound now exceed it and give the answer
without counting or without the rooted rules, with the same taxonomy as before at a raised
bound. [Item 1232](#item-1232-repeated-replay-and-ground-counting-products) brings one
of them back within the bound, and the other two need more than the bound with no late
replay. `SPARKLES_COUNTING_LATE_UNIT=1` gives the earlier containment, in
which a rooted run classifies again without counting or without the rooted rules when such
a restriction or edge arrives, and `=0` turns both off, for measurement.

A closure check now tests the replay's lemma, that after a saturation that finished, Pred
with every clause a successor sent and every restriction that reaches the successor gives
nothing the context does not already hold. The check replays the clauses that each context
received from its successors, so it says nothing about a clause that a successor never
sent. A diagnostic build ran a version of the check that counted the clauses the replay
stored and the units it derived, so it could not see a context whose only missing
conclusion is a ground fact promoted to the root. It attempted the check in 157,672 runs on
each of three routes, rooted runs that count, rooted runs without counting and runs that
count without the root, over the generated and fixture ontologies on one and four requested
threads with both strategies. On each route 2,912 runs ended without a result, and 69,240,
5,944 and 142,684 runs on the three routes gave an answer without a result from the check.
The check therefore audited
85,520, 148,816 and 12,076 runs, and with the replay it found no context open in any of
them. With `SPARKLES_COUNTING_LATE_UNIT=0` it found open contexts in 5,902, 370 and 2,518
runs that reported a complete answer on those routes. The dedicated unit tests run the
check on the ontologies built around each order of arrival. Their version replays in a copy
of the run, reads only saturations that finished, and also counts the ground facts that a
hypothetical context promotes to the root.

On the same corpora and 4,000 further generated ontologies, 170,620 rooted runs that count
gave 89,134 answers in full. Apart from one row of a search whose temporary files
collided, the answers that differ from HermiT's are the four configurations of one of the
further generated ontologies, which has a second loss. That loss does not come from the
order of arrival, and ontologies built around individuals with at-most restrictions find
it often. The original at-most rule applied an individual's restriction only in the
context of its singleton. Of 10,222 complete answers on the generated at-most set, 312
differed from HermiT's. On the qualified set 256 of 10,894 differed. A containment that
counted even unqualified edges found these losses but gave up the consistent cases of
item 897's compound qualifier. Counting only explicit qualified edges kept those cases
but missed four answers on a file whose neighbour meets the qualifier under a queried
class. The broader check gave up 5,346 of the 10,222 answers on the at-most set,
7,340 of the 10,894 on the qualified set and 1,748 HermiT-confirmed answers on the
earlier generated and fixture sets.

The [ground at-most rule](#item-1229-at-most-restrictions-at-constants) now derives the
merge where its premises hold. Four regressions exercise named and anonymous values,
disjunctive premises and a merge conditional on the queried class. Further tests cover a
qualifier entailed under a query, a maximum above one, a holder with a second class
disjunct and a restriction on a successor of a constant. At revision `a271ea00`, all
568 previously incorrect generated answers finished and agreed with HermiT, including all four
configurations of the qualified case missed by the narrower containment. The
[agreement report](../../benchmarks/el-classification/RESULTS.md#rooted-at-most-agreement)
records coverage and the distribution of derived conclusions for that revision. The
subsequent repair narrowed the ground-body cut to ground inferences and charged
short index scans to the work bound. Tests exercise conditional counting in a successor,
the bounds on counting products and the propagation of an equality between two
successors of one individual. A maximum at the local element also reads role atoms
to individuals and their successor terms. The [counting argument](#closure-of-counting)
covers these premises and preserves the ground-body cut. Separate staged tests
put the filler and role last for each form of ground neighbour. When the holder
arrives last, the stored-role lookup also finds witness roles outside the
carried-role estimate. When the witness role arrives last, it supplies the
fixed premise and the lookup finds the stored ground neighbour. A separate
test rewrites a role onto a local witness and checks that Pred resolves the
successor's conditional predecessor merge with that role. When the first link
arrives after the other premises, replay supplies the predecessor product.
Tests cover both backward links and explicit registrations and keep the
residual disjunct of a lazy maximum. Further tests put the filler last in
both directions of an uncarried role over a witness. A maximum of two checks
the predecessor, a local witness and a ground neighbour in the same product
after the ground neighbour arrives. Two
classification fixtures recover `A ⊑ Ans` against HermiT 1.4.5.519 through a
query-conditional qualifier and through a disjunctive qualifier. Removing the
axiom that excludes the other disjunct leaves the subsumption open.

Item 1231 recorded a loss of rooted runs. A fact that holds in a context only under the
queried class and concerns an individual reached from another individual must reach the
contexts registered for that individual, and its consequences there must come back to the
context, and the departures above keep a context's conditional ground literals in that
context.
A rooted run with `Limits::rooted_decline` therefore looks after its saturation for such a
fact that cannot reach a registered context, and when it finds one it classifies again
without the rooted rules and sets `Stats::dl_rooted_declined`. The check exempts four kinds
of context without a proof, and it withdraws between 2 and 38 complete answers per generated
corpus, so it is partial containment. It was on by default until item 1231 turned the
repair on and the check off.

`Limits::rooted_marker_repair`, on by default, repairs the delivery. A context that holds
a ground literal as a condition tells the root, which sends the literal as a marker to the
contexts registered for its individuals that the root reaches, also to a context that
registers or becomes reachable later. The root returns its clauses whose bodies hold such
literals to the contexts that hold them. The classifier uses mode `129`
(`MREPAIR_ON | MREPAIR_CF`), in which both return arrival paths exclude any
holder premise whose body holds a literal mentioning neither `x` nor `y`, namely a constant
literal or a constant-successor `f_e(u)` literal. On initial return arrival the holder
records the returned clause under every literal of its body before filtering its candidate
premises, and on late premise arrival the holder registers itself with the root before
excluding an ineligible premise from replay. The sends and the returns count against the
work bound. The earlier comparison builds used `SPARKLES_ROOTED_MARKER_REPAIR=1` for
unfiltered returns that resolve against all live non-marker holder premises on both
arrival paths. They used `SPARKLES_ROOTED_MARKER_REPAIR=0` to disable the repair.
With the diagnostic `SPARKLES_ROOTED_MARKER_DIAG=1`, a run
reports in `Stats::dl_marker_deficits` the markers and returned products that its quiescent
contexts still owe; when mode `129` is active, the second deficit measures only the
eligible filtered return products, while mode `1` measures unfiltered products. In the
initial unfiltered measurements (`SPARKLES_ROOTED_MARKER_REPAIR=1`) with the check off, the
two generated corpora built around the loss give 1,168 and 262 runs that differ from HermiT
without the repair and none with it. Twelve fixtures built for particular orders of arrival
fail without it and pass with it, although no fixture isolates a returned clause that the
root subsumes later or a return followed by a late premise that it misses. No run that
finishes on the other generated corpora, with or without counting and on one and four
threads, differs from HermiT apart from g2-150. With the repair off, every corpus gives the
same answers and the same counts of derived conclusions as before, and every finished run
on the corpora owes no deficit with the repair. Unfiltered repair derives 1.02 to 1.13
times the conclusions on the larger generated corpora, up to 1.41 times on corpora of small
files, up to 1.28 times with counting and 1.4 to 1.65 times on the two built around the
loss, which now derive the missing entailments, so a few runs near the bound pass it and
give their default answer.

In the original uncut selection-off control (`SPARKLES_ROOTED_SELECT_GROUND=0` and
`SPARKLES_ROOTED_GROUND_BODY_CUT=0`, the setting of item 1220's earlier measurements),
unfiltered returns (`SPARKLES_ROOTED_MARKER_REPAIR=1`) derive more. On one purpose-built
ontology they add 24% to the derived conclusions, and on the generated ontology
g1-051_p0012 the run passes the work bound at 4 million conclusions and the memory budget
of 1 GiB at 400 million, against 455,967 conclusions without the repair. Filtering returns
alone with `SPARKLES_ROOTED_MARKER_REPAIR=129` on that uncut control loses no answer on the
corpora, takes the purpose-built ontology's cost from 24% to 10.5% and finishes ten runs
that unfiltered repair takes past the bound, but g1-051_p0012 still passes the bound of 4
million and finishes only at 63.2 million conclusions under a bound of 400 million. Its
growth is in Pred over successor terms of constants and in Join, and g1-051_p0121 derives
1.42 million conclusions against 1.17 million with unfiltered repair alone.

Item 1286 keeps the Horn share in rooted runs. A rooted run without counting left out the
functional, inverse-functional, asymmetric and disjoint properties and the number
restrictions that need counting, as the rules without the root do, and still took the
ontology for its disjunctive axioms, while a run without the option gave the same ontology
to the Horn rules, which take those axioms. A rooted run that was not asked to count now
checks the axioms outside OWL 2 EL before Tier D normalizes any of them. When the rooted
rules without counting would leave out an axiom only for a construct that needs counting,
and the Horn rules take that axiom, the run gives every axiom outside OWL 2 EL to the Horn
rules and does not try Tier D. The Horn rules then take the axioms in the same build, so
the run's memory budget, deadline, cancellation and partial answers apply as before.

The check mirrors both normalizations structurally. It reads the axioms, the interner and
the EL axioms without changing them, its walks allocate nothing, and it polls the run's
deadline and cancellation every 128 steps. On the Tier D side a minimum of zero hides its
filler, as the normalization reads it. An axiom that the rooted rules would also leave out
for a self restriction, a data restriction, the top or bottom property or nesting deeper
than they read does not refuse, and neither does an irreflexive property. The rooted rules
with counting unfold a minimum in a positive position, and the dual of a maximum in a
negative one, before they read its filler, so a minimum above 64 there does not refuse even
when its filler is empty and the Horn rules take the axiom. They read the filler of a
minimum in the minimum's own position, the filler of a maximum in the opposite one and the
filler of an exact cardinality in both, so a number restriction inside a filler has the
bound of its own position. On the Horn side the check follows the flattening of an
inclusion, the limit of 64 on a minimum that the rules unfold, the bottom property and the
simple roles that number restrictions and the property axioms need. The Horn rules remove
the repeats of an interned expression from a disjunction, and the check compares the
disjuncts it can match without interning them, such as an existential restriction and a
minimum of one with the same filler. Two disjuncts that it cannot match count as distinct,
and so do two whose comparison reaches its limit of 4,096 steps. The comparison charges the
operands of an intersection or a union before it reads them, polls as it reads each one,
and stops at that limit or at a cancellation without reading the remaining operands. A bounded search for a chain below a
role settles its simplicity, reads an equivalence of properties as the ring of inclusions
that the Horn rules build, and charges and polls every step. It follows that ring one
inclusion at a time and visits at most 64 roles beyond the one it starts from, so it
settles a member of an equivalence of 65 properties and not a member of one of 66. A role
that the search does not settle does not refuse. An axiom that both rules leave out, such
as a minimum above 64 with a filler that is not empty, therefore keeps the rooted run's
disjunctive axioms and their consequences. The test for an individual in the axioms walks
them without listing their individuals, and counts a step for every axiom and every
expression it reads, so it polls in a long stretch of property axioms or declarations as
well.

Over item 805's rewriting the rooted rules read the rewritten axioms, and the Horn rules
read the original axioms that each one stands for, with the role box of the original
axioms. A run whose rewriting refuses does not build the rewritten axioms, and its build
over the original axioms gives them to the Horn rules without asking again, since the
rooted rules leave out the universal property there for a reason of their own. A Horn
piece of a rewritten disjunctive axiom, such as the `≥2 r.∃U.A ⊑ ⊥` that a disjoint union
with two such minimums makes, does not refuse, and the run keeps the rewriting.

A refused run interns nothing before the Horn rules do. Its high-water mark equals the
default run's on sroiq-017, sroiq-030 and sroiq-032 and is 422 bytes below it on
mixed-031, and it is at most the default run's on the regression ontologies, including one
over item 805's rewriting, whose plan is released before the Horn rules build. A first
design tried the axioms that need counting with the Tier D normalization itself and
dropped the scope of the one it left out. Its trial classes and nodes stayed in the
interner, so under budgets near the default run's need it could stop a run that the
default run answered. A refused run counts as one that did not try Tier D, so
a memory refusal of its Horn build is the Horn rules' own and does not set
`Stats::dl_over_budget`, and it sets neither `Stats::dl_rooted_over` nor
`Stats::dl_rooted_declined`. A run asked to count that passes its bound starts again without
counting and leaves those axioms out, as before counting was built, which item 1327
follows. Item 768 follows the data axioms that the rooted rules leave out.

At b47b582b, `mixed-031`, `sroiq-017`, `sroiq-030` and `sroiq-032` left out 1, 1, 1 and 4
more axioms in a rooted run than by default, and `sroiq-032` was consistent where the
default run and HermiT find it inconsistent. At 17674a34 they left out 2, 1, 2 and 5 more,
and the consistency of `sroiq-030` and `sroiq-032` was unknown. All four now give the
default run's answer on one and four threads under both strategies, and `sroiq-030` and
`sroiq-032` agree with HermiT on inconsistency and taxonomy. With counting, the Nom rule
opens the rooted run of all three, which finds the inconsistency that HermiT finds, and the
runs of `sroiq-030` and `sroiq-032` still leave out axioms with self restrictions.

Across the 640 fixtures of item 603, a rooted run at 17674a34 left out an axiom that the
default run takes on 27 fixtures and missed 1,349 of HermiT's subsumptions, against the
default run's 1,254. A rooted run now misses 1,225, and no run of either kind answers a
subsumption that HermiT does not. The check before the normalization gives the same counts
on every fixture as the first design did. It recovers 127 subsumptions on `mixed-032`, `sroiq-013`,
`sroiq-030` and `sroiq-032` and loses 3 on `sroiq-029` and `sroiq-040`, whose disjunctive
axioms the rooted rules took beside the Horn axioms they left out. Those come back as the
rooted rules take the axioms that need counting, which items 896 and 1283 follow, and so
does the consistency of `sroiq-038` below. `mixed-032`,
`sroiq-030` and `sroiq-032` become inconsistent as HermiT finds them, three fixtures go
from unknown to consistent, and `sroiq-038` goes from consistent to unknown. A rooted run
still leaves out an axiom that the default run takes on five fixtures. `data-015`,
`mixed-001` and `mixed-010` leave out data axioms, which the disjunctive rules leave out in
every run, and `sroiq-004` and `sroiq-040` have a default run that takes the disjunctive
rules without the root, against which the rooted run leaves out fewer axioms. The
regression of [nominals in the disjunctive rules](#nominals-in-the-disjunctive-rules) that
left out a minimum above one while the rooted run took the rest now checks that the Horn
rules take the ontology. The crate's test of item 805's report of a rewritten axiom left
out now builds the run without counting that follows the counting bound. The disjoint union
of row 1304 keeps its rewriting, and its test checks a consequence that only the rewriting
gives the rooted rules.

Item 1250 decoupled the non-root ground-body cut from full ground-body selection. The
classifier uses both with item 1220's repaired selection and mode `129` for filtered
marker returns. Each stored clause in a non-root context carries `Stored::gbody`
alongside `Stored::sel`, while root clauses keep both flags false. A non-root clause
whose body holds a literal mentioning neither `x`
nor `y` sets `Stored::gbody` whenever either full selection or the decoupled cut is active
and sets `Stored::sel` only when full selection is active. `Stored::gbody` cuts non-local
ground Hyper, role-universal inferences with constant or `f_e(u)` fillers, head-side Join,
and purely constant or `f_e(u)` binary Eq and Factor. Mixed non-local Eq and Factor,
including query-form `x ≈ u` equalities, remain gated by `Stored::sel`. The repaired
selection lets Hyper over `x` and Pred over `f_e(u)` take selected clauses as partners.
The original uncut selection-off comparison used
`SPARKLES_ROOTED_SELECT_GROUND=0`, `SPARKLES_ROOTED_GROUND_BODY_CUT=0` and
`SPARKLES_ROOTED_SEL_PARTNERS_X=0`, together with `SPARKLES_ROOTED_MARKER_REPAIR=1` for
unfiltered returns. In a comparison build with the decoupled cut active under
`SPARKLES_ROOTED_SELECT_GROUND=0` and `SPARKLES_ROOTED_SEL_PARTNERS_X=0`, the full
19-axiom `g1-051_p0012` finishes complete
within the default 524,288 rooted work bound with zero marker deficits and matches HermiT
1.4.5's taxonomy (`C1` unsatisfiable and `C0` equivalent to `owl:Thing`) across repair off,
default filtered mode `129` and unfiltered mode `1`: on one thread cautious with default
mode `129` it takes 251,217 derived conclusions, 32,307 stored clauses and 10.9 MB peak
estimated memory, and on four threads eager it takes 336,298 derived conclusions, 41,450
stored clauses and 12.6 MB peak estimated memory, against 232,622 conclusions (10.2 MB)
with repair off and 262,033 conclusions (10.9 MB) with mode `1` on one thread cautious. The
synthetic family whose conditions nest two or more deep grows with the repair's sends,
which is item 1251.

Item 1231 turned the repair on by default in mode `129` and the check off. The measurement
covers the 33 generated corpus sets of the measurements above. They hold 18,916 input
files, and 18,870 of them have a usable HermiT 1.4.5 reference. Each of those runs in two
configurations. The first asks for one thread with the cautious strategy. The second, `4e`,
asks for four threads with the eager strategy, and since a rooted run with the default
steps saturates on one thread whatever the caller asks for, its saturation runs no workers
concurrently. The parser rejects 690 files of `fz` and `gen` in both configurations and in
every compared build, 1,380 rows in all, which leaves 36,360 result rows, 18,180 for each
configuration. On those rows the default run claims 34,810 answers against 32,674 for the
previous default, which had the repair off and the check on, and loses 3 claims, each to
the rooted work bound. The only answers that differ from HermiT's are the two of s2-g2-150,
which every setting gives and in which the rooted run derives four subsumptions that HermiT
does not. Against a run with both the repair and the check off, which differs from HermiT
on 1,456 answers, the repair leaves those two and loses 9 claims to the work bound, 6 of
them in item 1251's family. The ratios below compare the default run with that run with
both off, since the previous default claims no answer of the fixtures built for orders of
arrival or of item 1251's family. On the larger generated sets the previous default claims
the same answers as the run with both off, or a subset of them, while peak estimated memory
differs between the two baselines because the previous default runs the decline check. On
`g6`, where all three arms claim all 4,000 rows, the new default uses 1.0396 times the peak
estimated memory of the both-off arm and 0.9904 times that of the previous default, and on
`p3`, with all 2,400 claims in common, the ratios are 1.0349 and 0.9897. Over
the answers that the default run and the both-off run both claim, the repair derives 3 to 13% more conclusions on the
larger generated sets and 6.9% more over all sets, with 1.61 times on `av`, 1.96 times on
the fixtures built for orders of arrival and 34.6 times on item 1251's family. The peak
estimated memory of the same answers rises by 2.1 to 4.8% on the larger sets and 4.9% over
all sets, with 1.20 times on `av`, 1.26 times on the fixtures and 4.4 times on item 1251's
family. On `p2`, `g2` and `g6`, 93 to 98% of the added conclusions are the conclusion that
each notice of a held literal charges, and most of those notices send no marker and return
no clause. On `av` and `ps` the products of returned clauses and their consequences make up
about half. Three repeated runs used the former `--no-dl-steps` flag to saturate
on four workers on six sets, among
them `av`, `ps` and the fixtures, and a run through `Classifier` on nine sets give no
answer that differs from HermiT. On the forest set a run through `Classifier` claims the
same 976 answers with and without the repair. The 18 forest answers that it does not claim
against the saturation's pass the rooted bound without the repair too. The comparison validates the repair on these inputs. Item 1220 retains the global rooted proof obligations.

Item 1337 defers a holder notice when its literal is already a processed live root unit and
the root has yet to index a return body containing it. A ground trigger eligible for the
deferral is an extended atom, role atom or equality over constants. It is published only
after the root processes and offers the ordinary fact. A newly registered context receives
the fact through the root's registration replay. A clause that subsumes a root unit has an
empty body and a subset of its singleton head. Duplicate units are rejected and the empty
clause makes the root bottom. The rules that invalidate packed local heads do not touch
these extended literals. Thus the unit supplies every marker destination for which the
repair would suppress the marker. Ordinary successor markers still follow their own edges.

The holder records its first occurrence before trying to append to the deferred vector.
The append and the root's detachment of that vector use the same lock. Before matching a
root clause whose entire body consists of ground triggers, including a denial, the root
closes deferral for each literal of the body and indexes every detached holder. The match
therefore sees every holder whose append preceded the detachment. A holder that sees the
closed entry sends its ordinary notice, and that notice finds the newly indexed body when
the root processes it. A return body that arrived before the unit keeps the literal out of
the deferred set from the start. A later eligible premise in a holder still replays clauses
that have already returned there. These arrival cases preserve the marker and return
obligations of item 1231.

Deferred notices occupy only their holder vectors until a return asks for them. They
avoid an outbox entry, a root activation for that message and the root's holder indexing
and scans. The repair charges the vector capacity, admits holder indexes before restoring
a vector and polls as it restores them. The vector stays charged until it is dropped.
The table belongs to the same attempt as the root clauses, so a merge restart or split
starts with its own notice state.

On the 33 generated sets used for item 1231, the deferral keeps every rooted answer that
the baseline claims and adds the four-thread eager result for s2-g2-061. The two existing
s2-g2-150 disagreements with HermiT remain. Over the 34,810 claims in both builds, work
falls from 138,971,723 to 137,083,052 conclusions, and the median change in peak estimated
memory per claim is a decrease of 0.10%. With shared facts and merging, the one-thread
borrowed-input run of ore_ont_14924 finishes after 325,143 conclusions, against 587,367
under a raised bound before the change. The owned classifier gives the same HermiT
taxonomy in 325,926 conclusions when asked for one cautious or four eager threads.

Item 1338 checks the prototypes with the repair enabled. The cautious merge-only run of
shoi-022 finishes after 510,508 conclusions. With shared facts and merging the stepped
eager run finishes after 503,918. The fixture with 300 different individuals finishes
after 471,887, including the work before its merge restart. HermiT refuses anonymous
individuals in the two singleton class expressions in that fixture. Giving those
individuals fresh names preserves its class entailments, since a model supplies the two
witnesses and no axiom tests whether they have names. Its taxonomy agrees with the
classifier's on the original fixture. All 50 shoi fixtures also finish with HermiT's
taxonomies with shared facts, merging and equality splitting enabled. The eager
merge-only run of shoi-022 still exceeds the default bound. It finishes after 532,653
conclusions under a raised bound, and item 1425 follows its roughly 16,000 returned
products.

Item 1247 moved the repair's state out of the contexts. A run that uses the repair makes
one table with the repair's first use and charges it to the memory budget. Each context
that holds repair state keeps it in a slot of that table and names the slot with a 32-bit
index in the padding after the flags of its Tier D state. A run without the repair makes no
table, and each context with constants charges 8 bytes less than when it carried a pointer
to its state. A handler takes a context's state out of its slot and puts it back when it
finishes or unwinds. It puts the state back before a drain that can reach the same context
again, and a second take of state that is out of its slot panics. On the 33 corpus sets, on
one thread cautious and on four threads eager, the change gives the same claims, agreements
and counts of derived conclusions as the build before it, with the repair on, with both the
repair and the check off and with the old default. The one exception is an answer on `p3`
whose count differs by one between runs of the same build. The peak estimated memory of a
run with the repair off falls by a multiple of 8 bytes, at most 1,488 bytes. With the
repair on it rises by a median of 0.03% and at most 512 bytes, which is what the table and
its slots cost beyond the pointers they replace. Those rows come from the same two
configurations as item 1231's, so their `4e` rows also saturate on one thread. Two repeated
runs used the former `--no-dl-steps` flag to saturate on four workers that share
the table, on six sets, among them `av`, `ps` and the fixtures, give no answer that differs
from HermiT.

Item 1250 records a conditional argument for the cut. It holds for a run without
counting, and it rests on the obligations of the journal's proof that the departures of
item 804 already leave open, so it is not a proof that a rooted run with the selection off
is complete. A clause of a context other than the root is ground-bodied when its body
holds a literal that mentions neither `x` nor `y`, which is a ground literal, a literal
over a successor term `f(u)` of a constant or a ground marker. A marker over `x`, such as
`A(x) → A(x)`, does not make a clause ground-bodied. The cut leaves such a clause out of
four inferences in that context. The first is Hyper at a constant, apart from the
universals along a role atom between the constant and `x`, `y` or `f(x)`. The second is
Hyper on a role atom from a constant whose other end is a constant or `f(u)`, and on that
path the inferences with a disjoint role are skipped when either premise is cut. The third
is Join with the clause on the side of the head, and the fourth is Eq or Factor whose two
literals both mention neither `x` nor `y`. The clause stays a premise of Hyper over `x`,
of Pred and Succ, of Join on the side of the body, of Eq and Factor with a literal over
`x`, `y` or `f(x)`, and of the inferences local to the context. It also stays a premise of
the universals at `x` along a role atom `r(x, u)` to a constant `u`, in either order of
arrival, and these still merge the bodies of their premises, so `B(v) → (∀r.D)(x)` and
`E(w) → r(x, u)` give `B(v) ∧ E(w) → D(u)`. The root's clauses are never cut.

The argument has four parts. The first is the stage of facts. The model construction of item
1220's proof work starts from the clauses with an empty body of the query context and of the
root, none of which is ground-bodied, so the cut leaves every inference among them in place.
The second is the discharge of a ground body in the query context, and it covers only body
literals whose terms are all constants. Join takes such a literal as its pivot and no other,
the index of ground body literals holds only such literals, and registration with the root
uses the same test, so a body literal over a successor term of a constant, such as
`B(f(u))`, is not discharged by Join. Take a clause in the query context whose body consists
wholly of plain ground literals, each of them produced, and whose head is false in the stage
of facts. A literal is produced when a live processed clause with an empty body, held by the
query context or delivered to it as a root fact by registration, has that exact literal as
an active maximum and every other literal of its head false. The residues of all the
producers that the discharge uses are false in one and the same valuation of the stage of
facts. Truth in the model is not enough, since an equality `b ≈ c` of two constants that
both rewrite to `a` holds with no producer of that spelling. The induction uses two
properties of the producer. Its body is empty, so it is not ground-bodied and Join takes it
on the side of the head. Join with the clause on the side of the body and the producer on
the side of the head is not cut, and the Join exemption keeps its conclusion, since the
producer has no ground body literal. The conclusion has one ground body literal fewer, and
its head is the clause's head with the false rest of the producer's head. Otherwise a live
clause subsumes the conclusion with no more ground body literals and a head that is still
false. With the producers delivered and the saturation quiescent, a newly processed body clause
looks up an already processed producer through the index of maximal literals, and a newly
processed producer looks up an already processed body clause through the index of ground
body literals, so the order of arrival does not matter. After at most as many Joins as the body has literals, the query context
reaches a contradiction or a false clause that the stage of facts covers, and this endpoint
includes the exits of derivation by a unit and by bottom. The discharge promises no maximal
literal for a later inference, since a false residue can dominate an equality of the head
after Join and so change the maximal pivot that a later Eq would need.

The third part is the elements outside the stage of facts. Each inference that the same
construction needs at such an element has a pivot of its own, an atom over `x`, a literal
over `f(x)` or a role atom between `x` and a constant, and the cut keeps all of them. A
ground-bodied clause whose head holds a literal over a constant either has that literal
produced in the sense of the second part, where its consequences follow from its producer,
or is applicable with that literal false, and is then assumed to reach the query context or
the root by Pred with its ground body intact. A literal that holds in the model without a
producer is outside the argument, as in the second part. In the query context the second part discharges the ground body when its literals are
produced, while the root does not apply the ground-body cut. Pred accepts a clause whose body holds atoms over
`x`, role atoms `s(y, x)` and literals over constants alone, and whose head holds
predecessor triggers, constant inequalities or role atoms between `x` and a constant, with
the role-atom head handled on the rooted path over `f(u)` while ordinary Pred refuses it.
The assumption therefore covers a clause of a shape that `pred_ready` accepts and the
corresponding Pred path sends, and a clause of another shape needs a replacement of that
shape with the same residual head. The fourth part is item 1231's return in mode `129`. The argument resolves
a returned root clause against producers with an empty body in the query context, or
against live clauses that subsume them, and the filter keeps those premises, since it
excludes only holder premises with a ground body literal. The return finds a premise
through the index of maximal literals, so a live clause that subsumes a producer serves
as a premise only when it keeps the returned body literal maximal. A subsumer that drops
that literal needs a separate argument. A returned clause is recorded under every literal
of its body before the filter runs, and a late premise registers its holder before the
filter can exclude it, so the order of arrival does not matter here either.

The cut stops part of the growth as well. The side of the head of a Join is a clause
without a ground body literal, so a Join's conclusion holds part of the ground body of the
side of the body and never the union of two ground bodies. Hyper at a constant, Hyper on a
role atom from a constant to a constant or to `f(u)`, the inferences with a disjoint role on
that path and the ground equality inferences no longer copy a ground body into new
conditional ground heads. The conditional facts over constants and over `f(u)` that these
inferences made from other conditional facts, and that Pred took as partners, are no longer
made. The universals at `x` along a role atom to a constant are not cut and still merge the
bodies of their premises into a conditional fact over the constant, so the cut leaves that
route of growth in place. Pred itself keeps ground-bodied partners, since a candidate that
left them out broke the return of facts over `f(u)` that hold under a marker. The growth is
cut where the routes above make those partners and not in Pred.

Six obligations were left open when the cut landed. The first is the assumption of the third part, that an
applicable ground-bodied clause outside the query context with a false head literal, or a
replacement of the shape that Pred sends, reaches the query context or the root by Pred.
The second is the holder of such a clause. A clause with a ground body and a literal over
`f(u)` in its head can be held by a context other than the query context, and the argument
does not show that such a context can discharge its body or that another context holds a
replacement with the residual head and the maximality that a later inference needs, so the
second part covers the query context only. The third is the lifting of clauses with `f(u)`
to every context, which is the obligation of item 804's departures. The fourth is a body
literal over a successor term of a constant in the query context, which Join does not take
as a pivot. The argument needs to show that such a body cannot arise in this part of the
construction or how its literal is discharged. The fifth is a live clause in mode `129` that
subsumes a producer and drops the returned body literal. The sixth is that counting is not
covered and that the filter of the return is checked only against the uses of the return
that the argument names. No measured run loses an entailment to any of them. Item 1220's
proof takes them up, and the next paragraphs record which of them
it closes. An earlier design also proposed
selecting one ground body literal for Join and pruning a product early against the store.
The consult on the design found that the first needs the holder argument above, which is
open, and that the second breaks the product's guarantee that every union reaches the
redundancy test, so neither was built.

Item 1220's proof work closes the fourth and fifth obligations and the finite part of the
sixth, and an independent audit of the proof checked each argument against the code. The
fourth cannot arise. The body of a clause of a context other than the root holds only atoms
over x, the packed role atoms of predecessor edges and literals over constants. The core and
the hypotheses give atoms over x. The universals, the propagation of a universal, the
qualified roles and the at-most rule add role atoms, and each is the role atom of a
predecessor edge. `ground_trigger` admits a
marker's literal only over constants. Pred and Pred over `f_e(u)` carry only body literals over
constants, and the receiver of a returned root clause resolves the whole root body away. Every
other rule takes the union of its premises' bodies and rewrites only literals of the head. A
ground-bodied clause therefore has a body literal over constants, which Join takes as its
pivot. This settles the shape of the pivot, and the discharge still needs a live producer of
the literal in the query context.

The flags follow the bodies. A clause of a context other than the root that reaches the
rules gets its flags from its body before the rules run, and no root clause gets either
flag, so no clause with an empty body is cut. A saturation that stops after the store marks
a clause processed and before the rules run on it can leave that clause with the initial
flags, which are both off, so the census reads finished saturations only. The discharge in
the query context is the one that the second part states. The body is wholly plain ground,
and each of its literals is produced by a live clause with an empty body or a delivered copy
of one that has that exact literal as an active maximum. The residues of all the producers
are false in the same valuation of the stage of facts. A literal that holds in the model
without such a clause, such as an equality of two constants that rewrite to the same
constant, is outside the argument. Under that hypothesis, with delivery and quiescence, each
Join removes one ground body literal and keeps the false residues, in either order of
arrival, until the query context reaches a contradiction or a false clause that the stage of
facts covers, including the exits by a unit and by bottom.

The fifth obligation is vacuous under the hypotheses that the argument already uses. The
store compares literals in both sides of a clause without substitution, so a live clause
that subsumes a producer has a literally empty body. If it drops the returned literal, its
head lies inside the false rest of the producer's head, and the stage of facts would falsify
a live clause with an empty body. If it keeps the literal, that literal is still a maximum
and the subsumer is itself an eligible producer. The filter of the return passes the two
uses of the return that the argument makes, relative to the availability of the producers
and a completed saturation. The first returns a denial to the query context, where it
resolves with its one productive premise. In the second the root's Join first removes the
literals that the root produces, and the remaining clause returns to the query context,
where the producers of its remaining literals are eligible premises because their bodies are
empty. The filter reads the body of the holder and never the returned clause. A returned
clause is recorded under every literal of its body before its first filtered lookup, so a
producer that arrives later still finds it. That producer passes its own filter check before
it supplies the fixed side, even when an earlier holder that the filter excluded announced
the same literal, so both orders of arrival reach the filtered product. The diagnostic of
the return assesses the filtered products and adds no inference. Counting in the sixth
obligation belongs to item 1229. The audit did not check the construction of the stage of
facts, so the closed arguments stay relative to it.

**Transport along one Pred edge.** In a completed run without counting, a clause that
passes `pred_ready` can carry its plain ground body along an eligible edge when the
receiver accepts its head and holds an eligible partner for each remaining body atom.
The sender checks every head literal. An atom over x or a literal over `f_e(u)` in
the head fails the ordinary sender test. L19 adds a separate mixed-head return
for hypothetical witnesses on rooted edges. A role head between x and a
constant passes the sender and only the receiver for an edge over `f_e(u)` accepts it.
The ordinary receiver reads y as x and x as `f_e(x)`. The rooted receiver reads y as
u and x as `f_e(u)`. Each keeps literals over constants and unions the bodies and
residual heads of its partners with the transported clause. The premises are available
from the live send in `process`, from the sender's replay of its stored Pred clauses in
`dedge` and `back`, or from the receiver's replay in `pred_c`, on edge creation, and
with a newly processed maximal partner fixed in the product. The shared-fact path may
store an eligible constants-only clause directly because both substitutions leave it
unchanged. A root unit whose provenance is forwarded uses the root's delivery path.
These entry points preserve the one-hop product subject to redundancy and the rule's
partner conditions. Every further hop applies the sender and receiver conditions to the
new clause.

For example, along a rooted edge the sender's `G(v) → x ≈ w` can yield
`G(v) → f_e(u) ≈ w` in a holder outside the query context and the root. The resulting
clause fails `pred_ready` even when the holder has a registered predecessor, so neither
live send nor late registration relays it. Succ can open the edge over `f_e(u)` from
the maximum, but the equality fails `ground_trigger` and cannot be sent as a marker or
reported as a held trigger to the repair. The marker `G(v) → G(v)` has no head-side
Join. Promotion requires an empty body, and mode `129` can return a consequence of
a clause the root already holds. The rule-level test obtains the first product through
the actual sender and receiver, checks the missing second send with both registration
orders, and contrasts the two receivers on an x–constant role head. This limits the
Pred argument for the first obligation. An applicable clause with a false head at an
outside element still needs a replacement with the right residual at the query
context or root, or a proof that its reduct follows at that element.

**Discharge in the holder.** The Join induction for a wholly plain ground body also
applies in a context outside the query context and the root. The two Join entry points
use that context's processed maxima and ground-body indices. A head-side producer has
an empty body and the exact pivot as an active maximum, so the cut and the Join
restriction with exemption 2 both pass. Root registration requests every constant in
the body and root delivery can supply such a producer. Delivery asks for root facts
and leaves facts that hold only in a different non-root context with their holders.
In a false-head argument the producer residues must all be false in the same
valuation. The producers make the body literals true in that valuation, so a
false residue cannot coincide with a remaining body literal. After each Join
the number of body literals decreases. A literal-subset
subsumer keeps the smaller body and a subset of the still-false head. The endpoint is
an applicable false clause with an empty body, including the unit, bottom or
fact-promotion exits of `derive`. A test uses the actual root offer and replay paths
to deliver the unit for a conditional equality over `f_e(u)`, and observes promotion
after either activation order. A holder with only the marker keeps the condition.
The second obligation still needs producer availability in that holder, including
when different predecessors hold the condition and the head. If a later inference
needs a particular maximum, the false-head conclusion alone supplies no such
guarantee.

**Successor terms in the model.** The transport of `f_e(u)` gives a syntactic
boundary for the third obligation. In a run without counting, constant Hyper can
introduce the term by unfolding an existential at u. Rooted Pred introduces it by
substituting for x in an eligible successor head, and Eq can change the constant of
an existing term. Counting also supplies pairs of minimum witnesses to the root
initializer and constant Hyper and uses existing terms in its maximum rules. For
the other rules, a term in the conclusion comes from a premise, including the root's
clauses in a delivery or return. The two-hop test exercises constant Hyper and the
rooted Pred substitution. A separate test exercises both arrival orders of a
constant equality that rewrites inside the function term. Ordinary Pred cannot carry
an existing `f_e(u)` head, and a rooted
Pred conclusion containing it cannot use another Pred hop as it stands. Ground
markers carry only their constant trigger, and an empty-body root delivery can
carry a clause with `f_e(u)` to a registered context. A marker return uses a
root-owned clause and resolves its body with the receiver's own premises. To
complete the lifting argument, every applicable clause with a remaining
`f_e(u)` head literal needs either a true such disjunct in the stage-of-facts model
or a live replacement whose reduct is contained in the rest. This needs a construction
across shared successors and chains, including cases where no usable exact producer
is co-located with the conditional head.

**Eq and Factor in a reused query context.** In the ordinary predecessor, a
transported maximal `f_e(x) ≈ u` can rewrite the filler atom `A(f_e(x))` to
`A(u)` with the original condition. This simulates the query core's `x → u`
rewrite when the edge has that filler as a unit and the transported equality is
still maximal. The presence of `f_e(x)` makes the inference local under
`dl_rules::local`, and prevents the eligibility test for a purely ground pair.
Factor can also use two equalities of `f_e(x)` that arrive in one head with the
required maximum. It keeps that equality and the inequality of the two right
sides. The reverse query rewrite of `B(u)` to `B(x)` has no direct counterpart
on that edge because `f_e(x)` is above u and Eq refuses `u → f_e(x)`. A unit
producer in the query context can let Join discharge a condition without adding
a head literal. A disjunctive producer can add a false residue above the
required equality. The rule tests witness forward Eq and Factor in the
ordinary predecessor of a reused named context and check the blocked reverse
orientation. A further test performs the Join in both orders and shows its
ground role residue becoming maximal in place of `x ≈ u`.

On an edge over `f_e(u)`, the images of the query equalities and of the two
atom pivots in the query rewrites hold neither x nor y. Selection tests the
actual participating literals, independently of the local terms that the
transported clauses may still hold elsewhere in the head or body. The ground-body
cut blocks a pure Eq pair in a non-root holder if either premise is ground-bodied,
and a pure Factor pair if its clause is ground-bodied. The root has no such flag,
though the restriction on conditional ground conclusions still applies there.
Tests exercise both cut arms before and after exact discharge for the same rooted
Eq and Factor pivots. Reclassifying the transported pair identifies the rule it
faces. A completeness argument still has to supply the unblocked inference or
cover its conclusion. This leaves reverse Eq, loss of maximality and the rooted
edge case open in the query proof.

**The repaired partner lookups.** In Hyper over x a processed clause with
`A(x)` as a maximum cannot pass `pred_ready`, so `sel_x = sel && ready`
cannot prevent its activation. The lookup for every other x atom admits the
selected partners under the repair, or uses the existing unit. Rooted Pred's
atom lookup likewise admits selected maximal partners over `f_e(u)`. Its
fixed-premise path supplies the newly processed premise while the same lookup
finds the other partners. The role lookup reads its own eligible maxima.
The tests exercise both orders of two selected premises and check both the
received-clause and fixed-premise paths of rooted Pred. The same products are
absent with the partner repair disabled. These lemmas establish availability
for those two products. Compared with the cut alone, the full selection also
omits mixed non-local Eq and Factor. Eq checks locality on either pivot, while
Factor checks locality on the chosen maximum under full selection and checks
groundness on the pair under the cut. The comparison with the uncut run also
needs to account for the cut's ground Hyper and head-side Join cases. For a Pred-shaped clause
that depends on the right owner and surviving partners or maxima. For a clause
with a mixed head that cannot go by Pred, Hyper over x can keep the other
residues, which can still obstruct the ground or successor pivot. A reduct
argument or a decreasing replacement derivation is required for those cases.

**Extending item 1220's proof of the repaired selection and cut.** Seven further lemmas,
numbered L7 through L13 after the six earlier lemmas above (flags, non-root bodies,
holder-local Join, mode `129` return filtering, single-edge Pred, and repaired partner
lookups), establish the repaired locality and symmetric domination properties,
productive-trigger Join discharge and root delivery for bodies already in `M(I_0)`,
constants-only multi-hop Pred and single-hop local handoff, restricted outside `f_e(u)`
replacement, counting lifting, and `S_0` discharge for query and rooted-edge Eq and
Factor. Those results left four obligations. L14 below treats excluded body
triggers. L15 through L18 address cases of multi-context model-fragment lifting,
outside-origin induction and ordered Eq and Factor pivot recovery. L19 through L22 below give a reachable obstruction to strict production and further executable cases. The argument fixes a completed
saturation of
an admitted rooted run and works relative to a stage-of-facts model `I_0` (with convergent
ground rewrite system `R_{I_0}`) of the set `S_0` of uncut empty-body clauses of the query
context `Q` and the root `v_r`. In `I_0`, every clause `→ Δ ∈ S_0` is satisfied, every
`R_{I_0}`-irreducible ground atom `A ∈ I_0` has an exact empty-body producer `→ R ∨ A ∈ S_0`
with `A` strictly maximal and `I_0 ⊭ R`, and every oriented rule `(s ↦ t) ∈ R_{I_0}` has an
exact empty-body producer `→ R ∨ (s ≈ t) ∈ S_0` with `s ≈ t` strictly maximal and
`I_0 ⊭ R`. Let `M(I_0)` denote the set of those productive `ground_trigger` literals of `I_0`
(`R_{I_0}`-irreducible ground atoms true in `I_0` and oriented constant rules `u ↦ v ∈ R_{I_0}`),
and let `red_{I_0}(H)` denote the ground-reduct obtained from clauses of context `H` whose
ground body literals all lie in `M(I_0)`.

**Lemma L7 (Exhaustive locality and non-deadlocking domination over `x`, `y`, and `f_e(x)`).**
Exhaustive checking over every `XLit` shape mentioning `x` or `y` uncovered three calculus
defects that are now repaired. First, `dl_rules::local` previously returned true only for
literals holding `f_e(x)` and for role atoms between `x` or `y` and a constant or `f_e(u)`,
returning false for equalities mixing `x` or `y` with `f_e(u)`, for inequalities over `x`
or `y`, and for reflexive role atoms `r(x, x)` and `r(y, y)` while the earlier
`pred_ready` refused all of them. Second, `dl_rules::diagonal_literal` normalizes `r(x, x)` into
`XLit::Atom(d, RTerm::X)` whenever `d` is `Node::SelfLoop(r)` or belongs to `dx.self_atoms`;
`Eqs::admits_parts` explicitly admits `XLit::Atom(d, RTerm::X)` as an `Eq(x ↦ u)` target in
every context while `pred_ready` refuses it, yet `local` returned false. `dl_rules::local_in`
now extends `dl_rules::local` to return true for any literal holding `f_e(x)`, any literal
mixing `x` or `y` with `f_e(u)`, any inequality mentioning `x` or `y`, any role atom
mentioning `x` or `y` other than `s(y, x)` and its canonical inverse `s⁻(x, y)`, and any
diagonal `XLit::Atom(d, RTerm::X)` for `Node::SelfLoop(_)` or `dx.self_atoms` (with
`Eqs::query_forms_only` also requiring `dx.self_atoms.is_empty()`). Every literal with
neither `x` nor `y` nor `f_e(x)` keeps `local_in` false. Raw `r(y, y)` is marked local by
`local_in` as a shape check, yet `Rooted::over_y` omits raw `r(y, y)` from `maximal_rooted`
and `pred_ready` now sends it to the predecessor. Whenever `s` has a registered `Node::SelfLoop(s)`,
`dl_rules::diagonal_literal` normalizes `s(y, y)` to `Atom(Self_s, Y)`, which passes
`pred_ready` and transports to `Atom(Self_s, X)` via ordinary `pred`. Eligibility under selection still leaves the direction and target tests of
`Eqs::admits_parts` to check. Factor acts on pairs of equalities. Because DL normalization registers an inverse for every named object
property, every normalized literal over `x`, `y`, or `f_e(x)` falls into an exhaustive
partition: ordinary atoms over `x`, which stay unblocked in Hyper over `x` because
`sel_x = sel && ready` is false and `sel_partners_x` is true; `pred_ready` literals accepted
by ordinary Pred; and `local_in` literals that stay unblocked in `dl_eq` (Eq and Factor).
Third, under `Rooted::gt`, a maximal `no_xy` atom or role can dominate a non-`pred_ready`
`!no_xy` literal in two exact cases: a plain ground atom `A(u)` or `r(u_1, u_2)` dominates
`x ≉ w`, `y ≉ w`, or `x ≉ y`, and a constant-successor atom `A(f_e(u))` or `r(f_e(u), …)`
dominates either a non-`pred_ready` literal over `x` or `y` (`B(x)`, `r(x, x)`, `r(x, u)`,
`r(y, u)`, `x ≈ f_{e'}(w)`, `y ≈ f_{e'}(w)`, `x ≉ t`, `y ≉ t`) or a
local-successor atom or role (`B(f_s(x))`, `r(x, f_s(x))`, `r(u', f_s(x))`, `r(y, f_s(x))`)
ordered below it by `Rooted::succ_key` (`e > s`, or `e == s` with `u > 0`, or predicate and
term tie-breaking). Leaving such a clause cut on its maximal `no_xy` literal deadlocked it
under `gbody` and `sel` because `pred_ready` refused the clause while `maximal_rooted` hid
the dominated literal. `dl_rules::has_dominated_local_head` (metered via `Meter::scan`, with its counting-metered
counterpart `has_dominated_local_head_scanning`) evaluates
`Rooted::gt` directly for both shapes and bypasses `gbody` and `sel` symmetrically across
arrival orders on participating alternatives in `hyper_at` (including
`for_each_partner_at_mode`, `push_partners_admitted_mode`, and 2- and 3+-body
`dx.by_body`), `hyper_roles`, `on_role`, `dl_eq`, and pure-ground counting in
`dl_root/count.rs` (`on_max`, `on_filler`, `on_self_filler`, `Maximum::apply` counting
only eligible subsets before the hard cap, and `Maximum::product`), while
`restricted_parts` and `Found::ground_products_in` continue to forbid purely `no_xy`
conditional conclusions without pruning a surviving `!no_xy` residual against a smaller
`no_xy` residual. Likewise, `Clause::maximal_rooted` prevents an
`over_y` atom such as `B(y)` from hiding a non-`pred_ready` inequality `x ≉ y` (which
otherwise yielded an empty maximal set on a non-`pred_ready` clause), while keeping `max`
empty on `pred_ready` clauses such as `B(y) ∨ (x ≈ y)`.

**Lemma L8 (Transitive marker propagation, constants-only multi-hop Pred, and single-hop
local handoff across shared and chained successors).** Every processed clause whose maximal
literal passes `ground_trigger` runs `ground_out` before `!is_marker(c)` inside
`dl_root::on_max`, including ground markers `A → A`. Every productive trigger in `M(I_0)`
therefore propagates transitively down any ordinary successor chain `Q = v_0 → v_1 → … → v_k`,
including chains passing through a shared successor. A shared successor retains every
predecessor's markers in clause bodies rather than as unconditional facts, so distinct
predecessors' assumptions never leak across it and triggers outside `M(I_0)` never enter
`red_{I_0}(v_i)`. Transport back up the chain divides into two cases. First, by induction on
the chain length `k`, any `pred_ready` clause `Γ_g → Δ_c` whose head mentions only constants
(or is empty) transports along `v_k → … → v_0 = Q` as a constants-only `pred_ready` clause
`Γ'_g → Δ'_c` (with `Γ'_g ⊆ M(I_0)` and possibly enlarged constants-only body and head
residues drawn from the edge partners, where `I_0 ⊭ Δ'_c \ Δ_c` whenever each edge partner's
head residue is false in `I_0`) whenever each edge `v_i → v_{i-1}` resolves its core and role
needs against unit or constants-only-residual partners whose bodies lie in `M(I_0)`. Second,
when a `pred_ready` clause in `v_k` holds `A(y)`, `s(y, x)`, `x ≈ y`, or `x ≈ u`, or meets a
disjunctive edge partner in `v_{k-1}` whose residue mentions `x` or `f_{e_k}(x)`, one
ordinary `dl_rules::pred` hop substitutes `y ↦ x` and `x ↦ f_{e_k}(x)` into `A(x)`,
`s(x, f_{e_k}(x))`, `f_{e_k}(x) ≈ x`, or `f_{e_k}(x) ≈ u`. That image fails `pred_ready` and
does not take a second Pred hop directly; instead, every substituted literal lands in
`Atom(_, X)` (unblocked in Hyper over `x` under `sel_x = false` and `sel_partners_x = true`)
or `local_in` (unblocked in Eq, Factor, and local role and counting rules by Lemma L7), with
`has_dominated_local_head` preventing ground or successor domination deadlocks in `v_{k-1}`.
Closing multi-hop chains that retain non-`pred_ready` `!no_xy` disjuncts in an intermediate
context requires the multi-context model-fragment lifting invariant noted in the boundary
below.

**Lemma L9 (Productive-trigger discharge, root producer delivery, and syntactic origins of
outside `f_e(u)` clauses).** `join_body`, `join_head`, `m_offer`, and `rret` match exact
literal IDs and `dl_eq` never rewrites body literals, so an arbitrary stored clause
`(b ≈ c) → D` where `b, c > a` hold in `I_0` only via `b ↦ a` and `c ↦ a` has no exact Join
pivot in `Q`. Accordingly, `red_{I_0}` restricts ground bodies to productive triggers
`M(I_0)`. For any top-level query clause `Γ_g → Δ` in `Q` whose ground body already satisfies
`Γ_g ⊆ M(I_0)` (having `Γ_x = Γ_y = ∅` because top-level query derivations use `Q`'s core
units rather than predecessor hypotheses), every literal `L ∈ Γ_g` has an exact empty-body
producer `→ R_L ∨ L ∈ S_0` in `Q` or `v_r` with `L` strictly maximal and `I_0 ⊭ R_L`.
Whenever that producer lives in `v_r`, processing `Γ_g → Δ` in `Q` calls `register_body` in
`dl_rules::process` for every constant in `Γ_g`, and `v_r` delivers the empty-body producer
to `Q` via `dl_root::rpred_c`. Successive Joins remove `Γ_g` and add a residue
`R_*` false in `I_0`. A nonredundant discharge gives `→ R_* ∨ Δ ∈ S_0`. L3
uses a false *whole head* to rule out a tautology. L17 treats the difference
when a later inference needs one particular disjunct retained. While head literals mentioning `b` or
`c` can still rewrite under the productive markers of `R_{I_0}` (locally via `local_in`, or
in `Q` after `pred_ready` transport), a head rewrite leaves the excluded guard of
`(b ≈ c) → D(a)` unchanged. Lemma L14 gives a body inference for that guard.

For a purely `no_xy` conditional clause `Γ_g → Δ` with `Γ_g ⊆ M(I_0)` containing `f_e(u)`
in an outside holder `H` (neither `Q` nor `v_r`), the syntactic producer inventory gives
four origins:
1. **Origin A (constant Hyper in `H`).** `hyper_at` unfolds `(∃e.A)(u)` or a minimum witness
   holder `M(u)` either from an empty-body clause `→ R ∨ (∃e.A)(u)` with `(∃e.A)(u)` maximal,
   or from a ground-bodied clause `Γ_g → R ∨ (∃e.A)(u)` carrying a dominated non-`pred_ready`
   `!no_xy` disjunct via `has_dominated_local_head` (such as `G(v) → (∃e.A)(u) ∨ (x ≉ w)`).
   In the restricted proved case where the ancestor is empty-body `→ R ∨ (∃e.A)(u)` with `R`
   constants-only and false in `I_0` (`I_0 ⊭ R`), and every edge along `H → … → Q` resolves
   against unit or constants-only-residual partners whose bodies lie in `M(I_0)` and whose
   head residues are false in `I_0`, Lemma L8 transports `→ R ∨ (∃e.A)(u)` to `Q` as
   `Γ'_g → R' ∨ (∃e.A)(u)` with `Γ'_g ⊆ M(I_0)` and `I_0 ⊭ R'`. Applying the
   productive-trigger Join and `register_body`/`rpred_c` root-delivery argument above in
   `Q` discharges `Γ'_g` and adds only false producer residues `R_*` (`I_0 ⊭ R_*`),
   yielding empty-body `→ R_* ∨ R' ∨ (∃e.A)(u) ∈ S_0` with `I_0 ⊭ R_* ∨ R'`. Hence
   `(∃e.A)(u) ∈ I_0`, so `Q ∪ v_r` holds an exact empty-body producer
   `→ R_0 ∨ (∃e.A)(u↓)` with `(∃e.A)(u↓)` strictly maximal, which unfolds `f_e(u↓)` directly
   in `Q` or `v_r`, opens `W = hyp[e]` by `DEdge`, and receives `W`'s `pred_ready` clause
   directly. Establishing `I_0 ⊭ R` on general constants-only ancestors and edge partners,
   and handling dominated-`!no_xy`-disjunct ancestors, belongs to the open outside-origin
   induction and multi-context boundary below.
2. **Origin B (empty-body root delivery and root return).** When `f_e(u)` entered `H` from
   `v_r` (directly via `rpred_c` or via `rret`), `v_r` itself opened `W = hyp[e]`, so `W`
   lies in `reach_set`. Every `Q`-owned trigger in `M(I_0)` reaches `v_r` and `W` through
   `m_note` and `rmark`, root Join discharges every `v_r`-owned trigger of `Γ_g` under
   `join_exempt = 2`, and `v_r` then either returns the remaining conditional clause to `Q`
   via `m_offer` and mode `129` `rret` (when `Γ_g` stays non-empty, since every remaining
   body literal is a `ground_trigger` announced by `Q`) or delivers the resulting empty-body
   clause to `Q` via `rpred_c` upon constant registration (or derives `→ ⊥` directly in
   `v_r`).
3. **Origin C (empty-body Eq rebase `f_e(v) ↦ f_e(u)` in `H`).** Because `Eq(v ↦ u)` on
   `f_e(v)` is pure `no_xy`, a purely `no_xy` rebase inside `H` requires empty-body
   `→ R ∨ (v ≈ u)`, which is constants-only and `pred_ready`. In the restricted proved case
   where `I_0 ⊭ R` and edges along `H → … → Q` are unit or constants-only-residual partners
   whose bodies lie in `M(I_0)` and whose head residues are false in `I_0`, Lemma L8
   transports `→ R ∨ (v ≈ u)` to `Q` as `Γ'_g → R' ∨ (v ≈ u)` with `Γ'_g ⊆ M(I_0)` and
   `I_0 ⊭ R'`, and productive-trigger Join and `register_body`/`rpred_c` root delivery in
   `Q` discharge `Γ'_g` to empty-body `→ R_* ∨ R' ∨ (v ≈ u) ∈ S_0` with `I_0 ⊭ R_* ∨ R'`,
   putting `v ↦* u↓` in `R_{I_0}`. Discharging the outside rebase further requires a
   co-located `f_e(v)` counterpart in `Q` or `v_r` and false ancestor and edge residues,
   carried by the open outside-origin induction below.
4. **Origin D (local Eq `f_s(x) ↦ f_e(u)` or `x ↦ f_e(u)` in `H`).** For `f_s(x) ↦ f_e(u)`,
   rewriting the `local` equality `f_s(x) ≈ f_e(u)` to `f_s(x) ≈ w` simulates
   `Eq(f_e(u) ↦ w)` locally inside `H`, provided the source equality remains available as a
   maximal pivot. For `x ↦ f_e(u)`, `Eqs::admits_parts` admits `Eq(x ↦ f_e(u))` on ordinary
   `A(x)` in any context, whereas `eq_block` blocks `Eq(x ↦ w)` on ordinary `A(x)` in
   non-query `H`; rewriting `x ≈ f_e(u)` to `x ≈ w` therefore does not fire locally on
   ordinary `A(x)` inside non-query `H`. The local exceptions apply to diagonal unary
   predicates, a role on these endpoints with a registered diagonal, an irreflexive
   role clash, and the exact opposite inequality in L15. A unit `x ≈ w` is
   `pred_ready` and transports to `H`'s predecessor as `f_{e_H}(x) ≈ w`. Meanwhile `root_pred` via `W = hyp[e]`
   (`at_consts`) is never cut by `gbody` or `sel`, universals and mixed counting on
   `r(u, f_s(x))` or `r(u, x)` fire unblocked before the rewrite, and
   `has_dominated_local_head` prevents deadlock whenever a non-`pred_ready` `!no_xy` literal
   sits beside `A(f_e(u))`. Establishing maximal-pivot availability for the source equality
   and predecessor replacement for blocked ordinary `A(x)` rewrites belongs to the open
   outside-origin induction below.

Outside clauses whose Origin A or C ancestors, intermediate edge partners, or local heads
retain non-`pred_ready` `!no_xy` disjuncts (such as `→ B(x) ∨ (∃e.A)(u)`,
`G(v) → (∃e.A)(u) ∨ (x ≉ w)`, or `G(v) → A(x) ∨ (x ≈ u)`), or whose Origin A, C, or D
replacement requires an induction carrying false residues, co-located counterparts, and
maximal pivots across contexts, remain open in item 1220 under item 804's
global model construction. L14 treats the separate question of excluded guards.

**Lemma L10 (Lifting counting premises and conclusions under selection, disjunctive Join,
and the delivery filter).** Every local or mixed counting inference is unblocked by both
`gbody` and `sel`. Specifically, `at_most` at `x` looks up selected holders through
`for_each_holder` and `for_each_partner_x`, `at_most_edge` and `at_most_self` never check
`gbody` or `sel`, qualification along `on_rl` is unblocked, `count::on_max` and
`count::on_filler` cut only when both endpoints are ground, and `Maximum::apply` cuts only
when every participating literal is purely ground. In addition, `dl_root/count.rs`
(`on_max`, `on_filler`, `on_self_filler`, `Maximum::apply`, and `Maximum::product`) bypasses
the pure-ground `gbody` cut symmetrically across arrival orders whenever any participating
premise satisfies `has_dominated_local_head`, while `restricted_parts` and
`Found::ground_products_in` continue to filter purely `no_xy` conditional conclusions. Only
pure-ground counting inferences over constants and `f_e(u)` without a dominated local head
are cut while a premise carries a ground body. In `Q`, Join discharges `Γ_g ⊆ M(I_0)` on a
conditional guard `Γ_g → M(u)` (or counting edge `r(u, w_i)` or qualification atom `B(w_i)`)
to an empty-body clause `C' = (→ R ∨ M(u)) ∈ S_0` with `I_0 ⊭ R`. Even when a false residue
in `R` (such as a role atom `S(a, b) > M(u)`) dominates the counting pivot so `M(u)` is
inactive in `C'`, `I_0 ⊨ C'` and `I_0 ⊭ R` imply `M(u) ∈ I_0`. Hence `M(u↓) ∈ I_0`, so
`Q ∪ v_r` holds an exact empty-body producer `→ R_0 ∨ M(u↓) ∈ S_0` with `M(u↓)` strictly
maximal (`gbody = false, sel = false`) and `I_0 ⊭ R_0`, and likewise for each qualified
counting edge `q(u↓, w_i↓)`. If all producers live in `v_r`, `v_r` fires `Maximum::apply`
directly; if any lives in `Q`, its maximal literal registers `Q` with `v_r` for `u↓`
(`dl_root::on_max`), delivering the remaining `v_r` producers via `dl_root::rpred_c`, so
item 1229's arrival-order closure fires `Maximum::apply` unblocked at `u↓`. Under counting,
`dl_rules::meets` returns true unconditionally, `dl_rules::dedge` sets
`any = dx.counting || dx.root.is_some()`, and `dl_rules::process` checks
`rooted || role_of(ix, e).is_some_and(|r| meets(ix, c, r))`, so the successor delivery filter
drops no `pred_ready` counting clause. Non-`pred_ready` counting equalities `x ≈ f_e(u)`,
inequalities `x ≉ t`, and diagonal `self_atoms` over `x` stay local by Lemma L7, and
rooted counting runs in this proof model exclude inverse roles beside at-most
restrictions through the historical `needs_nom` guard. Item 1283 added bounded Nom
handling in the implementation.

**Lemma L11 (Loss of maximality in the ordinary query order for reverse Eq and Factor).** L17 below covers additional active pivots and the tautological discharge case. Suppose a
selected clause `Γ_g → Δ ∨ (x ≈ u)` in a query context `Q` has `Γ_g ⊆ M(I_0)` and
`I_0 ⊭ Δ`. Holder-local Join in `Q` (with `register_body` and `dl_root::rpred_c` supplying
any `v_r`-owned producers) has an empty-body resolvent. Suppose it is retained as
`C' = (→ R ∨ Δ ∨ (x ≈ u)) ∈ S_0` with `gbody = false`, `sel = false`, and `I_0 ⊭ R ∨ Δ`.
Since `I_0 ⊨ C'`, `I_0 ⊨ (x ≈ u)`. The initial model assumptions for `I_0` supply active
producers for irreducible ground atoms and oriented rules of `R_{I_0}`, while `x` is
incomparable with constants and a larger false ground residue in `R` (such as a role atom
`S(a, b)`) can dominate `x ≈ u` in `C'`. Recovering a live maximal empty-body producer
`→ Δ_0 ∨ (x ≈ u↓) ∈ S_0` inside `Q` itself (with `I_0 ⊭ Δ_0`) from `I_0 ⊨ (x ≈ u)` is
therefore an explicit proof obligation coupled to `S_0`'s model construction. Provided `Q`
holds that active maximal empty-body producer `→ Δ_0 ∨ (x ≈ u↓) ∈ S_0`, reverse query Eq on
any named-class atom `B(u)` true in `I_0` — whether originally empty-body or in a selected
clause `Γ_B → Δ_B ∨ B(u)` in `Q` whose `Γ_B ⊆ M(I_0)` Join discharges to empty-body
`→ R_B ∨ Δ_B ∨ B(u) ∈ S_0` — follows directly: `B(u) ∈ I_0` and `u ↦* u↓` imply
`B(u↓) ∈ I_0`, so `Q ∪ v_r` holds an exact empty-body producer `→ R'_B ∨ B(u↓) ∈ S_0` with
`B(u↓)` strictly maximal (`gbody = false, sel = false`) and `I_0 ⊭ R'_B`. Since `u↓` occurs
in `Q`'s maximal `x ≈ u↓`, `dl_root::on_max` registers `Q` with `v_r` for `u↓` and delivers
`→ R'_B ∨ B(u↓)` via `dl_root::rpred_c` when `v_r`-owned; reverse query Eq `u↓ ↦ x` in
`Eqs::admits_parts` then fires unblocked on both empty-body premises to derive
`→ Δ_0 ∨ R'_B ∨ B(x)` (forcing `B(x) ∈ I_0`). For Factor on a selected clause
`Γ_g → Δ ∨ (x ≈ u) ∨ (x ≈ w)` in `Q` with `Γ_g ⊆ M(I_0)` and `I_0 ⊭ Δ`, suppose
Join retains its empty-body discharge `C'' = (→ R ∨ Δ ∨ (x ≈ u) ∨ (x ≈ w)) ∈ S_0` (`gbody = false, sel = false`,
`I_0 ⊭ R ∨ Δ`). Because `C'' ∈ S_0`, `I_0 ⊨ C''` directly gives semantic satisfaction
`I_0 ⊨ (x ≈ u) ∨ (x ≈ w)`. Semantic satisfaction does not by itself yield an executable
Factor product on `C''`: when `R` contains a larger false residue such as a role atom
`S(a, b)` dominating both `x ≈ u` and `x ≈ w` in the shared ground order, neither equality
is maximal in the ordinary order on `C''`. L17 supplies Factor when the other
disjuncts are plain ground predicates. Mixed residues and the loss of a
required premise during normalization, redundancy elimination or transport
still require a replacement.

**Lemma L12 (Reverse query rewriting in a reused named-class context).** A named class `N`
participates in two distinct roles. When `N` is the top-level query context `Q` for `N ⊑ B`,
Join discharge clears `sel` on `x ≈ u` and `B(u)` inside `N`, and once Lemma L11's maximal
`x ≈ u↓` producer obligation is met, reverse query Eq `u↓ ↦ x` rewrites named-class atoms
`B(u↓)` to `B(x)` unblocked. When `N` is reused as an ordinary successor of a predecessor `P`
along an existential edge `f_e(x)`, `P` never requires reverse rewriting `u ↦ f_e(x)`.
Instead `N` transports `Γ_g → x ≈ u` to `P` as `Γ_g → f_e(x) ≈ u`, which is `local` because
it holds `f_e(x)` and orients forward `f_e(x) ↦ u`. Forward Eq in `P` rewrites
`r(x, f_e(x))` to `Γ_g → r(x, u)` and `N(f_e(x))` and propagated hypotheses over `f_e(x)` to
`Γ_g → N(u)`. On `Γ_g → r(x, u)`, `dl_root::univ_to_const`, `dl_root::on_role` (with
`f = RTerm::X`), and `dl_root::hyper_roles` (with `f = RTerm::X`) are never cut by `gbody` or
`sel`, so every local role consequence fires immediately in `P`. On `Γ_g → N(u)`, `gbody`
cuts `hyper_at` inside `P` when `P ≠ Q`, yet `Γ_g → N(u)` is constants-only and
`pred_ready`, so by Lemma L8 (over unit or constants-only-residual edges with residues false
in `I_0`) it transports to `Q`, where Join discharges `Γ_g` to empty-body
`→ R ∨ N(u) ∈ S_0` and `I_0` supplies an active maximal empty-body producer `→ R_0 ∨ N(u↓)`
on which constant Hyper at `u↓` fires unblocked.

**Lemma L13 (Rooted-edge Eq and Factor over `f_e(u_0)`).** Take a conditional Eq or Factor
step over `f_e(u_0)` with ground body `Γ_g ⊆ M(I_0)` in holder `H`. If `H` is the root
`v_r`, `restricted_parts` blocks conditional `no_xy` Eq and Factor inside `v_r`, yet root
Join discharges any `v_r`-owned triggers of `Γ_g`, and `v_r` either returns the remaining
conditional `f_e(u_0)` clause to `Q` via `m_offer` and mode `129` `rret` (when `Γ_g` stays
non-empty) or delivers the resulting empty-body clause to `Q` via `rpred_c` upon constant
registration (or resolves it directly inside `v_r` where `gbody` and `sel` are always
false); in `Q`, `rret` discharges the remaining body to an uncut empty-body clause in `S_0`.
If `H` is `Q`, query Join discharges `Γ_g` directly to an uncut empty-body clause in `S_0`.
Whenever such a clause is retained, `gbody` and `sel` are false on it, so Eq and
Factor over `f_e(u_0)` fire unblocked whenever the `f_e(u_0)` pivots are maximal and
co-located in the same context. L16 and L17 establish co-location on a shared
base and pivot availability in specified retained clauses. Subsumption that
removes a pivot and recovery of an absent outside counterpart still require an
argument. If `H` is neither `Q` nor `v_r`, Lemma L9's restricted proved origins supply the
empty-body replacement in `Q` or `v_r` (or local `Eq` simulation for `f_s(x) ↦ f_e(u)` in
Origin D when maximal), subject to item 1220's open outside-origin induction and
multi-context `!no_xy`-residue lifting obligations.

**Lemma L14 (Lifting true ground guards by decreasing conditional replacement).**
Work in the completed run with repaired ground selection, marker mode 129
and the named-constant normalization of L9. Selection enables conditional
guard replacement and delivery of its equality markers. The cut-only
comparison disables selection and does not use this lemma. In this normalization every step on an
individual name is a decreasing rule between names. Successor terms are
above names in `Rooted::a_gt`. Fix an interpretation of a holder's local terms that agrees with the stage on ground terms and
predicates. As in L3, it respects the context's core, implicit units, denied
query classes and built-in role constraints used by simplification. Suppose it satisfies
the holder's reduct and the root reduct. Then a stored clause whose ground
guards are positive plain ground triggers also holds before taking the reduct.
This implication is conditional on the interpretation. It does not construct
compatible interpretations for two holders.

Write a productive constant rule as `b ↦ a`, with `a < b`, and its equality
as `E`. On a ground guard mentioning `b` other than `E` itself, the body
rule replaces `b` by `a` in each plain class or role guard. If the chosen
guard is an equality, both occurrences in that guard are eligible. Every
other equality guard stays as written. Reflexive equalities drop out. The
rule keeps the original head and nonground guards and adds `E` to the body,
except when the holder already has the unit `→ E`. For soundness, a valuation
satisfying the new body satisfies `E` in either case. Substitutivity now
makes each replaced guard true. Reorienting an inverse role or using its
registered self predicate on a diagonal preserves truth. No disjunct of
the equality producer is used as an unconditional fact.

Consider delivery of `E` when the body is processed first or last. Each
new ground guard registers its constants with the root. If the stage
producer is root-owned, `offer` sends the empty-body clause to each
registrant and records it for later registrations. Its equality strictly
dominates the other disjuncts, all false in the stage. A literal-subset
subsumer has empty body. If it omits the equality, its whole head is false
on the ground interface, contradicting satisfaction of the reduct. Otherwise
the equality stays maximal in the smaller head. A promoted ground
conclusion holds in the root stage, and an incoming root fact is processed
with promotion disabled. For a query-owned producer, `on_max` announces
the equality to the root by `m_note`. Unit deferral applies only when the
root can already send the unit. On the first nonunit notice `rmark` queues
the root's own marker `E → E`. The root offers this marker to holders
registered for either endpoint, including holders outside its successor
tree. In both registration orders the message is `HypL`, which installs the
conditional marker. If a stored clause prevents a marker by literal-subset
subsumption, the possible proper subsumers are `→ E`, `E → ⊥` and `→ ⊥`.
The first supplies the equality and the other two contradict the reduct
since `E ∈ M(I_0)`. A previously processed spelling suffices as well.
The first exact head posting wakes nonmarker clauses indexed under the higher
endpoint. Each such clause contributes one joint predicate rewrite if it has
an eligible predicate guard, and a separate product for each eligible equality
guard. A later clause finds the earlier equality through its term posting.
Subsequent admission of a unit wakes the bodies again and can drop the equality
condition.

For the descent, suppose some original clause is false. Every ground guard
is true. Form the multiset of constant occurrences in guards *outside*
`M(I_0)`. An excluded true predicate has a reducible argument, since by
definition every true irreducible ground predicate is productive. An excluded true
nonreflexive equality has endpoints with the same normal form. At least one
endpoint takes a constant rewrite step, by convergence and the orientation
of the ground term order. Choose such a step on such a guard. It cannot be
the guard's own equality, which would be productive. In the replacement
all changed predicate guards were reducible. Each changed constant in those
guards and in the chosen equality decreases strictly or disappears. The
additional equality is productive, and existing productive equalities are
preserved. Thus the multiset of excluded occurrences decreases strictly.
The replacement still has true guards and a false head. A tautology or a
head satisfied by an implicit unit cannot have these truth values.
Simplifying away a true guard or false disjunct preserves falsity.
A subsuming clause still false has a submultiset of the remaining excluded
occurrences. A false empty-body ground product promoted to the root is
already contrary to the stage. Repeating therefore reaches a false clause
with no excluded guards, contrary to satisfaction of the reduct. This
covers arbitrary finite convergent constant paths, including a conditional
`b ↦ a ← c` and a lone `P(b)` with a nonunit producer for the step.
The argument concerns satisfaction of clauses. It does not guarantee that
a particular equality survives as a pivot for another rule.

**Lemma L15 (Predecessor diagonals and complementary local equalities).** Let
an admitted Pred premise contain a raw head disjunct `r(y,y)`. On an ordinary
edge its image is `r(x,x)`. On a rooted edge at `u` its image is `r(u,u)`.
Indeed, both arguments are occurrences of the predecessor variable, so both
receive the same substitution. The rule keeps the images of the other disjuncts
and the edge premises. A registered self predicate gives the same image in
unary form. Without one, `over_y` still omits the raw role from the maxima,
and `pred_ready` admits it for delivery and replay. A mixed residual that
fails the whole-head test can still prevent this return.

For Origin D, suppose a non-query holder `H` holds two selected premises with active pivots, `Γ → Δ ∨ (x ≈ u)` and
`Π → Λ ∨ (x ≉ u)`. Then `Γ, Π → Δ ∨ Λ` holds in `H`. If both bodies held
and all residues were false, the two premises would assign opposite truth
values to the same equality. On either arrival, the exact canonical opposite
is looked up among the processed maxima. The resolvent removes precisely the
two pivots. This step requires neither ordinary predicate transport across
`x ↦ u` nor a conclusion at a different predecessor. Distinct constants and
a nonmaximal opposite do not meet this rule's premises.

A different Origin D case can use the predecessor. Suppose the source
`Γ → x ≈ f_e(u)` and the unit `→ f_e(u) ≈ w` have active pivots at
`H`. Suppose further that `H` is reached by an ordinary unit existential
whose filler includes the named class `A`. Eq can replace the successor
term by `w` in the source, since the target equality contains `x`.
Pred sends `Γ → x ≈ w` to this edge as `Γ → f_s(x) ≈ w` when its
guards are plain ground. The predecessor holds the corresponding filler
`A(f_s(x))`. Rewriting it gives `Γ → A(w)` with the original conditions.
This proves the transport when the predecessor owns that filler and the
stated intermediate pivots survive. An ordinary atom obtained solely by
local reasoning in `H` need not have this particular predecessor premise.

**Lemma L16 (Co-location and strict production for a rooted successor pivot).**
Put `F = f_e(u)`. Suppose one live empty-body Eq premise is in `Q` and the
other in the root, both contain `F` in the intended pivot, and the query pivot
is active. Processing that pivot registers `u` with the root. Offering a root
fact indexes every head constant, including the base of `F`. A late registration
replays a previously offered fact, and a later fact reaches an existing
registration. Consequently both premises are available in `Q` up to
subsumption. No common constant other than `u` is required. If a stronger
clause omits the intended pivot, co-location of the original facts alone
does not prove that the particular Eq step executes.

There is also an order distinction in L13. Suppose a Join guard `G` is supplied
by an exact producer in which `G` is strictly **above every residue** under
`Rooted::gt`. No residue can mention a successor term. For an equality or
inequality containing such a term the multiset comparison would have to
dominate that term. A plain constant cannot do so, and a plain predicate
dominates neither a successor term nor a successor predicate under `t_gt`.
For a class or role atom containing such a term the successor predicate is
above every plain predicate. This exhausts `XLit`. Conversely no literal
without a successor can dominate an equality containing `F`, or a predicate
containing `F`. Hence adding these particular Join residues preserves an
already maximal successor pivot if the pivot is retained. Repeated discharge
has the same property by induction on the number of guards. With a producer
that is merely undominated, its incomparable residues require separate
treatment. For `a < b < c`, let `J = f_e(b)` and `F = f_e(a)`. In
`→ r(b,c) ∨ J ≈ c` the role and equality are incomparable. Joining it with
`r(b,c) → F ≈ b ∨ F ≈ a` leaves the foreign equality above both intended
pivots. Thus a claim about all executable Join steps cannot rely on the
strict-producer argument. This example alone imposes no choice of productive
stage and establishes no incorrect taxonomy.

**Lemma L17 (Eq and Factor from retained stage clauses).** Let `C` be a
live processed empty-body clause in a named query context or the query for
`owl:Thing`, with selection or the ground-body cut enabled. Suppose its head
consists of one or more `x ≈ u` disjuncts and one or more plain ground class
or role atoms. The equality with the greatest constant is active for Eq and
Factor even when a ground residue dominates it. This depends solely on the
head and covers both a Join discharge and an independently received clause.
It leaves smaller query equalities to the existing ordered rule. The root
and query also activate
`F ≈ b` when the same head contains `F ≈ a`, `a < b`, and `b` is the
greatest constant paired with that same `F = f_e(u)`. Other successor
terms in the head do not affect this comparison. If the pivot is hidden
and the head already contains `a′ ≉ b` for a smaller name `a′`, the stage
keeps the equality active for Eq and activates one such inequality. Every
further Factor with a smaller name on this pivot would
retain that inequality, so all those products hold wherever it is true. A
co-located active `b ≈ a′` discharges the inequality through Eq and preserves
the residues of both premises. The reduced head is tested
again when processed. This permits a subsequent Factor step after discharge
without enumerating subsets of the smaller alternatives.

Indeed, `Store::next_prepare_stage_id` retains the ordinary ordered maxima
and adds exactly these additional pivots before sizing the indexes.
`next_commit` indexes the resulting set in the same exact-literal and term
postings used by both premise orders of Eq. All these clauses have empty
bodies. Thus reverse query Eq can actually rewrite a co-located active
named atom `B(u)`, preserving the residues of both clauses. For the stated
Factor pair, `Eqs::factor` visits the other equality in the head. It replaces
`F ≈ a` by `b ≉ a`, keeps `F ≈ b`, and copies all other disjuncts.
The same calculation applies to an `x ≈ b, x ≈ a` pair in the query.
If the larger residue in L16 is `J ≈ c`, the result therefore contains
`J ≈ c ∨ F ≈ b ∨ b ≉ a`. Erasing the foreign disjunct would strengthen
the inference without a premise. The ordinary order on the head and the
additional rule eligibility are distinct properties.

There is a limit before pivot selection. Let `E = (x ≈ u)` and
`G = r(u,u)`, with the raw role above `x ≉ u` in the shared order. In a
query holder seed `→ G ∨ (x ≉ u)` and `G → E`. The first premise has the
strict maximum `G`. Join yields `→ (x ≉ u) ∨ E`, which the derivation
routine discards as complementary. The rule-level test checks both arrival
orders and the absence of any live empty-body equality producer in this
state. Locally the premises admit both `G,E` true and both false. In the
first assignment the residual `x ≉ u` is false. Thus false residuals and
an executable Join alone do not guarantee an empty-body premise on which
even the additional pivot rules can act. This is a counterexample to that
local inference about storage. To turn it into a counterexample about
classification would require a reachable ontology and a compatible global
stage. To prove the global step would require excluding this case there or
deriving the needed consequence by a different inference. In the journal,
Lemma 22 starts from a generative clause for the reduction of the fresh
query term and uses Lemma 8 to lift that clause with its pivot. The
stage hypotheses here give generative clauses for constant rules and
irreducible ground predicates. They supply no analogous clause for
identification of the query term. [Journal proof, Appendix D, Lemma 22](https://www.cs.ox.ac.uk/people/ian.horrocks/Publications/download/2021/CucalaGH21.pdf#page=49).

**Lemma L18 (Compatibility criterion for grounded outside fragments).** Fix a
candidate assignment of holders and predecessor edges to ground applications
of witness functions. Fix a congruence on the resulting ground term algebra
that restricts to the equalities of the stage on its interface. The same
term `f_e(u)` in two holders denotes one congruence class. Include the
applicable grounded core, edge and reduct requirements at each occurrence
of a holder. For this fixed assignment, a common interpretation of these
requirements extending the prescribed stage predicate values exists if and
only if every finite family of requirements admits compatible truth values
for its predicate atoms. Compatibility here means agreement on every
predicate and tuple of congruence classes mentioned twice, including tuples
shared by different occurrences of the same holder.

Necessity follows by restriction. For sufficiency, evaluate equalities
and inequalities in the fixed quotient. Replace each unary and binary atom
by the Boolean variable indexed by its predicate and tuple in the quotient,
using one orientation for inverse roles and expanding a diagonal predicate
as its role on equal arguments. Include the prescribed positive and negative
stage values as unit requirements. Enumerate the resulting countable set of
variables and the ground clauses. At depth `n` consider assignments to the
first `n` variables that agree with some satisfying assignment for the first
`n` requirements. Each depth is nonempty by hypothesis. Restriction to
the first `n − 1` variables gives a node at the preceding depth. Since the
tree has finite branching, start at the root and repeatedly choose a child
with descendants at arbitrarily large depths. On this infinite branch each
clause is satisfied once its index and all its variables have appeared.
Interpret the predicates by these truth values and the functions by their
term operations in the quotient. Every included ground requirement holds.
With a finite variable list, keep its full assignments at every subsequent
depth. With a finite requirement list, keep testing its whole list thereafter.

For a finite tree of edge occurrences there is a more local sufficient
test. Attach to each node a nonempty set of assignments satisfying its
local clauses and the fixed stage values. For each assignment at a parent,
each child must have an assignment agreeing on their common tuples.
Every tuple that appears at two nodes must also occur at each node on
the path between them. Choose any root assignment. Moving away from
the root, choose a matching assignment at each child. For a tuple
appearing twice, agreement along its path gives one truth value for both
occurrences. The union therefore satisfies every clause in the tree,
including mixed heads that ordinary Pred cannot transport. When this
test holds for every finite family, the preceding argument extends the
result to the full tree. A rooted successor term shared by two branches
must be included on their connecting path or checked as a separate shared
constraint. Merely duplicating the holder when unfolding the graph would
lose that constraint.

The rule-level shared-tuple test seeds two outside stores with
`→ P(x) ∨ G(u)` and `P(x) → G(u)`. Fix `G(u)` false. The first mixed head
fails `pred_ready`. Its store admits `P(x)` true and the other admits
`P(x)` false. If the two occurrences of `x` are assigned the same element,
neither choice satisfies both clauses. This checks the need for compatibility
in L18 without asserting that an admitted ontology forces that assignment.

This construction permits a local disjunct `B(x)` to be true at one
occurrence and false at another with a different query element. It also
prevents two holders from making contrary choices at the same tuple. L8
and L15 give agreement for particular Pred images. They do not show finite
compatibility for every reachable choice of edges and congruence. In
particular, an Origin A clause `B(x) ∨ (∃e.A)(u)` does not force its
ground disjunct when the local one is true. An Origin C equality at one
holder and a counterpart containing `f_e(v)` at a different holder likewise
do not constitute an Eq inference. For an actual unpruned Join
`Γ → R ∨ L`, `Π, L → Δ`, a valuation falsifying the conclusion makes both
`R` and `Δ` false and every guard of `Γ, Π` true. The truth of `L` then
selects a false premise. Pred has the same residual property after grounding
the sender and receiver along the actual edge, since it copies the images of
the residuals into the product. Induction backwards through a finite chain
therefore establishes falsity for each residual copied all the way to that
product under compatible substitutions. The argument cannot infer falsity
of a deleted disjunct from falsity of a stronger stored subclause. It also
cannot manufacture a maximal source after an Eq rebase. Establishing finite
compatibility from saturation and giving replacements for these losses remain
the existence and outside-origin obligations.

**Lemma L19 (A mixed head at a grounded witness).** Let the hypothetical
holder for an existential `e` have a clause whose body has the L5 form and
whose head consists of named class atoms over `x` and plain ground literals,
with at least one of each. In the repaired selection this clause is offered
to the predecessors and included in the replay list. Local Hyper over `x`
remains eligible. An ordinary receiver rejects the packed head atom over
`x`. A receiver on a rooted edge at `u` uses `F = f_e(u)` in its place,
leaves each plain ground disjunct intact and resolves the body by the same
product as L5. Each qualifying choice of edge partners thus contributes
the entire instantiated head together with their residues. The stored send,
edge replay and fixed-partner lookup cover the three possible last arrivals.

The [mixed witness fixture](../../../crates/sparkles-owl/tests/fixtures/dl1220/fragment.ofn)
asserts an `r`-successor in `H` at `u`. Every `H` belongs to `P` or has an
`s`-successor in both `{v}` and `K`. The root has the unit `H(F)`. The
hypothetical holder derives `H(x) → P(x) ∨ K(v)`. Its return on this edge
gives `P(F) ∨ K(v)`. Before the return, neither disjunct occurred in a
fact of the root or of the independent query `Q`. Prescribing both as
false was consistent with those facts and contradicted the outside clause
at this very occurrence of `F`. The return excludes that assignment and
preserves both choices. The test reads the live clauses after saturating
the normalized ontology. This covers the represented edge when another
holder refers to the same `F`. It leaves open edges whose partners are
themselves missing or whose residues need a choice shared across branches.
The [existential alternative](../../../crates/sparkles-owl/tests/fixtures/dl1220/fragment-exist.ofn)
uses the additional binary case `H(x) → (∃s.P)(x) ∨ K(v)`. Here `H` is
the filler of the incoming edge, and `P` and `K` are named classes. The rooted image again
preserves both alternatives, with the existential predicate now applied to `F`.

The [two-edge fixture](../../../crates/sparkles-owl/tests/fixtures/dl1220/nested.ofn)
shows why the choice of the interface matters even when every stage fact
is a positive unit. It asserts `(∃r.H)(u)`, `H ⊑ ∃t.Z` and `Z ⊑ P ⊔ B`.
In the root let `F` be the first witness. The root has the unit `H(F)`.
For the unrelated query `Q`, every explicit stage fact is a single class
or role atom. There is no equality rule. None of these facts produces
`(∃t.Z)(F)`, or an atom of `P` or `B`. The first outside holder stores
`H(x) → (∃t.Z)(x)` and `H(x) → Z(f_t(x))`. The next stores
`Z(x) → P(x) ∨ B(x)`. All three clauses survive the ground reduct.
Treating each irreducible true ground predicate as requiring an exact
stage producer sets `(∃t.Z)(F)` false. Preserving that value at the first
holder contradicts its clause at the represented term `F`. Requiring the
same production on new terms also rules out either choice at the second
witness. This obstruction holds even under ordinary undominated maximality.
A construction that fixes only part of the stage vocabulary can leave
witness facts to the outside holders. It must show that facts determined
there agree on every tuple shared with another holder and preserve the
query. The underlying ontology admits a model choosing either disjunct.

**Lemma L20 (A limit on strict production at the stage of facts).** The
[enumerated witness fixture](../../../crates/sparkles-owl/tests/fixtures/dl1220/witness.ofn)
asserts `A(a) ∨ B(a)`, `B ⊑ ∃r.H` and `H ⊑ {b,c}`. Take the query for
the unrelated class `Q` and let `F` be the witness for this existential at
`a`. The saturated root contains the empty-body clause
`A(a) ∨ F ≈ b ∨ F ≈ c`. For this input the store test checks three facts
about **every** live empty-body head of the root and the query. Each head
containing `A(a)` has a different disjunct that `A(a)` does not dominate.
Every positive individual equality in these heads pairs `F` with `b` or
`c`. Each such equality has `A(a)` beside it. The independent query's
implicit unary core unit supplies none of these literals.

Suppose that equality of ground terms is joinability in the convergent
stage rewrite system and that both true irreducible ground atoms and
rewrite rules have exact producers **above all other head disjuncts under
`Rooted::gt`**. All three constants are irreducible because no positive
constant equality is available. If `A(a)`
is true, it lacks the required producer. If it is false, `F` must reduce
to `b` or `c`. Its base `a` cannot reduce, so the first rule must act at
`F` itself. Neither possible equality dominates the predicate `A(a)`
because an individual term is never above a predicate term in `t_gt`.
This rules out the proposed stage under the above-all requirement even
before any outside-origin induction. The ontology has a model with
`A(a)` true and `B` and `H` empty.

An undominated literal can be incomparable with a residue. The example
permits such pivots. If strict maximality is taken only in that sense,
L16's argument that a productive plain guard introduces no successor
residue no longer applies. A construction using a total extension must
prove that the producers it chooses are executable and that their
incomparable residues permit the required subsequent steps. The two
meanings cannot be interchanged between the existence and lifting arguments.

**Lemma L21 (Source preservation for conditional products).** Fix a single
ground valuation at the occurrence and its incident edges. For a productive
source `Γ → R ∨ L` with true body, true `L` and false `R`, a literal-subset
subsumer with a true head must retain `L`. Removing disjuncts preserves
ordinary maximality of a retained `L`. This argument applies after a
grounding or rebase only if the image of the subsumer holds at that same
occurrence and the residues there are false. In particular the falsity of
a stored subclause alone says nothing about a removed ancestor disjunct.

For Origin C, a step `v ↦ u` and its target `P(f_e(v))` can start in
opposite stage holders. If both intended pivots are active and both clauses
have empty bodies, the query pivot registers `v` with the root in either
placement. Root offer and replay deliver the other premise on this shared
base. Eq rewrites the base inside the successor and carries the two sets
of residues. When each resulting target remains active, induction on a
finite path of constant rewrites repeats this argument at the next base.
A root-owned clause may be replaced by a live subsumer under the preceding
condition. This establishes co-location along the path from an available
stage target. It does not move a target held solely at an outside occurrence.

For Origin D an active equality and its active exact opposite can resolve
in a non-query holder even when only one has a ground condition. The
resolver looks up the opposite on either arrival and retains both bodies
and both residual heads. Complementarity justifies this independently of
the truth of any dropped ancestor or of the term's eventual normal form.
For Origin A, when L19 applies, the projected clause presents the grounded
local and existential alternatives together. If the local choice is true,
falsity of the existential's other residues does not follow. A proof must
use the choice made at the occurrence before it designates the existential
as a producer.

There is a reachable obstruction to pulling a maximal source back through
a change of holder. In the [shared-order fixture](../../../crates/sparkles-owl/tests/fixtures/dl1220/shared-order.ofn)
the root has a `t`-witness `F` at `a`, both `H(F)` and `K(F)`, and the
unit `F ≈ u` since `H ⊓ K ⊑ {u}`. Put `E = ∃r.Z`. The hypothetical holder
has `H(x) → E(x) ∨ P(x)`, and an assertion of `H(u)` gives the root
`E(u) ∨ P(u)`. At the outside holder the only active maximum is the
existential, which ranks above a named class at `x`. In the root the only
active maximum is `P(u)`, since `P` has the greater predicate ID in the
shared order on ground atoms. The unit identification makes these two
pairs of atoms denote the same pair of tuples. A strict order on the
quotient that extended both comparisons would have to rank each tuple
above the other. This excludes an induction that transports maximality
unchanged. The two clauses themselves have compatible truth assignments.

**Lemma L22 (Retained query alternatives).** Suppose the query equalities
in a live empty-body clause compare `x` with original named individuals. The
greatest of two or more `x ≈ u` disjuncts stays active for Eq under a larger
residue. Factor with a smaller name follows L17's rule for a retained inequality. On a head with
just one such equality, the L17 ground-predicate case also admits named
class atoms over `x` beside the plain ground predicates. These choices
depend only on the current head. Eq can rewrite an active named class
atom at `u` on either arrival. Factor on the greatest equality and any
smaller alternative keeps the greater equality and all uninvolved
disjuncts and replaces the smaller equality by the inequality of the
two constants. A tautological product is discharged during simplification.
An empty-body subsumer of the original head that drops the smaller
alternative subsumes that Factor conclusion. A subsumer dropping the
greater alternative need not have this property.

There is a positive normal-form case for Eq. Suppose the query holds
`→ Δ ∨ x ≈ u` where all disjuncts of `Δ` are false plain ground predicates,
and each step from `u` to its normal form is a live unit equality between
names in the root or query. Consider a decreasing step `u ↦ v`. L17
activates the sole query equality, also when it is a unit. Its registration
on `u` delivers a root-owned step. Constant-to-constant Eq is permitted,
and the occurrence of `u` in `x ≈ u` is eligible because `x` is not above
`u`. The product is `→ Δ ∨ x ≈ v`. If insertion keeps this clause or
represents it by a literal-subset subsumer, the latter must retain the
equality because every other disjunct is false. Its remaining predicates
still have the L17 form. Induction on the finite path gives an active
`x ≈ u↓` in the query under these insertion conditions. This covers a
normal-form producer starting from an actual premise. Disjunctive steps
that introduce foreign residues and a discharge with no premise need
separate arguments.

The same Factor argument applies to the greatest partner of an identical
`f_e(u)` under L17. Registration on a common base establishes delivery
for existing active premises. Neither delivery nor Factor creates a query
equality when the proposed discharge is a tautology. The stage construction
still needs to justify the identification of the query term with a name or
show that a different inference already covers the query consequence.

In fact the unconditional implication from query identity to an equality
producer is false when the query variable is grounded at a stage element.
The [query-term fixture](../../../crates/sparkles-owl/tests/fixtures/dl1220/query-term.ofn)
has just two logical axioms, `Q(u)` and `Q ⊑ {u} ⊔ ∃z.Z`. Use the free
individual-term algebra, assign `x` to `u`, and interpret `Q` and the
nominal predicate as the singleton containing `u`. Take `z` and `Z`
empty. The root supplies both true non-built-in atoms by units and no
individual rewrite is needed. The query core holds. Its stored facts
each contain the nominal predicate at `x`, first beside the existential
and then beside its unfolded role or filler. The nominal is true in all
three heads and the other disjunct is false. None of the facts contains
`x ≈ u`. The separate nominal context does derive that equality with
its own core assumption. Importing it as a query unit would assert
`Q ⊑ {u}`, although the ontology also permits a second member of `Q`
with a `z`-successor in `Z`. Thus the missing premise precedes the choice
of Eq or Factor pivots. A proof that instead starts with a fresh query
term must show when a generative clause forces that term to reduce to a
name. The example has no selected conditional equality and leaves that
narrower recovery question open.

**Proved boundary and remaining obligations.** Relative to a completed saturation, the
stage-of-facts model `I_0` of the uncut empty-body clauses `S_0` of `Q` and `v_r` under item
804's global departures (`ground_total`, `eq_block`, and `restricted_parts`, tracked under
item 823), item 1229's arrival-order counting closure, and item 1231's marker repair, Lemmas
L1 through L13 and the three calculus repairs (`dl_rules::local_in`,
`dl_rules::has_dominated_local_head`, and `Clause::maximal_rooted` for `over_y` vs
`XLit::Ne`) prove: flag and body invariants (L1–L2), holder-local Join and `register_body`/
`rpred_c` delivery for clauses whose ground bodies already lie in `M(I_0)` (L3, L9), mode
`129` return filtering (L4), single-edge Pred and repaired partner lookups (L5–L6),
exhaustive locality for normalized literals and symmetric non-deadlocking domination over
`x`, `y`, `f_e(x)`, and diagonal `SelfLoop`/`self_atoms` across `dl_eq`, `hyper_at`,
`hyper_roles`, `on_role`, and `dl_root/count.rs` (L7), transitive marker propagation and
constants-only multi-hop Pred (preserving constants-only shape with enlarged residues) plus
single-hop local-calculus preservation (L8), restricted outside `f_e(u)` replacement when
Origin A and C ancestors and edges are constants-only with false residues in `I_0` (L9),
counting lifting with maximal-pivot recovery from `I_0` at `u↓` (L10), Join discharge to
`S_0` and unblocked reverse query Eq once an active maximal `x ≈ u↓` producer is present in
`Q` (L11), two-role reused named contexts up to L11's producer obligation (L12), and
discharge to `S_0` for rooted-edge Eq and Factor in `Q` and `v_r` when `f_e(u_0)` pivots are
maximal and co-located (L13). L14 through L18 cover guarded body replacements,
predecessor diagonals, exact local clashes, co-location, active stage pivots on
retained clauses and a finite compatibility criterion. L14 supplies body-side
lifting for the positive plain ground triggers of L2 under its stage
hypotheses. L19, L21 and L22 extend the transport and pivot cases. The two-edge case in L19 rules out fixing every ground predicate from stage producers. L20
rules out the above-all stage assumption in general. Three obligations
remain for a revised construction.

1. **Multi-context model-fragment lifting** (`I_H` satisfying `red_{I_0}(H)` across contexts)
   for outside clauses whose Origin A or C ancestors, intermediate edge partners, or local
   heads retain non-`pred_ready` `!no_xy` disjuncts (such as `→ B(x) ∨ (∃e.A)(u)`,
   `G(v) → (∃e.A)(u) ∨ (x ≉ w)`, `G(v) → A(x) ∨ (x ≈ u)`, or multi-hop non-constants-only
   chains). L19 covers a mixed rooted return and shows that fixing every ground predicate from exact stage producers can preclude extension already at the first of two edges.
2. **Outside-origin residual and producer induction** across Origins A, C, and D, proving
   false ancestor and edge residues, co-located `f_e(v)` rebase counterparts, maximal-pivot
   availability for Origin D source equalities, and predecessor replacement for `x ↦ f_e(u)`
   on ordinary `A(x)` where `eq_block` blocks `x ↦ w` in non-query contexts.
   L21 supplies rebase delivery once a suitable stage target is known.
3. **Ordered Eq and Factor pivot recovery.** Construct the generative query equality
   at the normal form, or cover the requested consequence when discharge leaves
   no such clause. L22 supplies Factor on retained query pairs under larger
   residues subject to L17's inequality discharge, and normal-form Eq on retained
   ground-predicate heads along unit constant steps. Recovery for missing premises and for separated or hidden successor
   Eq pivots still requires the global argument.

The proof also excludes item 1251's deferred ground-holder optimization (tracked by items
1515 and 1516) and the bounded Nom rule added in item 1283. The rule introduces
auxiliary constants up to depth four, subject to the constant ID space.

Direct rule-level falsification tests in `rooted_lemma_tests::rule_cases` exercise the
repaired rule paths and proved lemma mechanisms:

The guarded-body cases check conditional root delivery to an unrelated holder,
two equality markers, a class atom, both arguments of a role, and absence of
an unguarded product. The diagonal and complementary
equality cases check both arrival orders and both original residues. The
split-owner successor case checks both placements and both registration orders.
The disjunctive Join case compares the maxima and actual Factor products for
a plain residue and a foreign successor equality. The complementary Join test
checks the earlier exit in which there is no stage clause to process.

- **L7:** fail-first `dl_eq` tests for selected `x ≈ f_e(u)`, `x ≉ hi`, `r(x, x)`,
  `y ≈ f_e(u)`, `y ≉ hi`, and `diagonal_literal`-normalized `Node::SelfLoop(r)` /
  `dx.self_atoms` `Atom(d, X)`, plus a Boolean `local_in` shape check on raw `r(y, y)` and a
  Pred transport check on normalized `Self_s(y)`
  (`selected_self_loop_and_self_atom_x_stay_local_in_eq`,
  `selected_reflexive_roles_and_y_fc_eq_and_ne_stay_local_in_eq`); exhaustive `XLit` +
  diagonal partition (`local_and_pred_ready_cover_every_xy_xlit_form`); fail-first
  domination-deadlock tests comparing cut and uncut controls across arrival orders for
  unary `hyper_at` (`G(v) → A(u) ∨ (x ≉ hi)`), `dl_eq` on `B(x)` and `f_s(x)` atoms and
  roles (`F`, `RL`, and `XL` under `Rooted::succ_key`), binary and 3-body `hyper_at`
  (`ix.disjoint_of` and `dx.by_body` with empty-body and marker partners and
  per-alternative domination), `on_role` and `hyper_roles` (disjoint roles and `∀s.⊥`),
  pure-ground counting in `dl_root/count.rs` (`Maximum::product` including competing
  subroles under `ground_products_in`, `on_max`, `on_filler`, and `on_self_filler`), and
  `over_y` vs `x ≉ y`
  (`dominated_ne_under_ground_atom_is_not_deadlocked_by_gbody`,
  `dominated_x_atom_under_fc_atom_is_not_deadlocked_by_gbody_eq`,
  `dominated_fx_atom_and_roles_under_fc_atom_are_not_deadlocked_by_gbody_eq`,
  `dominated_local_head_in_multi_body_hyper_at_works_in_both_arrival_orders`,
  `dominated_local_head_in_three_body_hyper_at_enforces_per_alternative_domination`,
  `dominated_local_head_in_on_role_and_hyper_roles_works_in_both_arrival_orders`,
  `dominated_local_head_in_pure_ground_counting_works_in_all_arrival_orders`,
  `dominated_local_head_in_competing_subrole_counting_is_not_pruned`,
  `dominated_local_head_in_on_self_filler_works_in_both_arrival_orders`,
  `over_y_atom_does_not_hide_ne_xy_from_maximal_rooted`); and separate default-cut tests
  for disjoint empty-body dominated queuing in 3-body `hyper_at` and `Maximum::product`,
  counting eligible-subset hard-bound symmetry across arrival orders and per-subset product
  payload-cap enforcement under `AT_MOST_PAYLOAD`, and metered domination and
  product-selection scans with refusal checks in `dl_root` and `dl_root/count`
  (`empty_body_dominated_alternative_is_queued_once_in_three_body_hyper_and_counting`,
  `counting_hard_bound_counts_only_eligible_subsets_across_arrival_orders`,
  `counting_payload_bound_accounts_for_multiple_products_per_subset`,
  `domination_scan_in_maximum_apply_charges_work_and_stops_on_refusal`,
  `group_ordering_and_product_selection_charge_work_and_stop_on_refusal`,
  `a_wide_step_makes_no_more_than_a_check_s_reads_between_two_checks`).
- **L8:** two-hop marker relay and constants-only Pred transport, head-changing two-hop
  `G(v) → x ≈ u` mapping to non-`pred_ready` `G(v) → f_{e2}(x) ≈ u` followed by local Eq
  to `G(v) → W(u)`, and shared-successor marker isolation between `Q1` and `Q2`
  (`chained_successors_propagate_markers_and_transport_pred_clauses_to_query`,
  `chained_and_shared_successors_handle_head_changing_pred_and_isolated_markers`).
- **L9 and L13:** Origin A rule-level recovery via a unit existential `→ (∃r.A)(u)`
  (`origin_a_outside_fc_clause_recovers_in_query_via_plain_existential_ancestor`),
  productive `R_{I_0}` rewrite markers vs non-discharged congruent `(b ≈ c) → D(a)` plus
  `register_body`/`rpred_c` delivery of `v_r`-only empty-body producers
  (`transitive_equality_uses_productive_rewrite_markers_and_root_delivery`), and Origin B /
  rooted-edge Eq and Factor recovery through mixed root Join and `m_offer`/`rret`
  (`rooted_edge_eq_and_factor_recover_via_root_return_and_mixed_root_join`).
- **L10:** pure-ground counting discharge, mixed counting feeding local `x ≈ f_e(u)` Eq,
  selected `x`-holder arrival orders, and disjunctive Join role domination on `M(u)`
  demonstrating hidden `M(u)` and verifying `Maximum::apply` on an injected active empty-body
  producer `→ M(u)`
  (`counting_lifts_mixed_premises_immediately_and_pure_ground_after_discharge`,
  `counting_disjunctive_join_domination_recovers_via_active_empty_body_producer`).
- **L11 and L12:** loss of maximality after query Join recovering reverse query Eq when a
  told denial falsifies the dominating residue
  (`query_join_loss_of_maximality_recovers_reverse_query_eq_when_residue_is_falsified`), and
  two-role reused named context showing `gbody`-cut `G(v) → N(u)` in `P` transporting to `Q`
  for constant Hyper alongside top-level reverse query Eq in `N`
  (`reused_named_context_recovers_via_forward_eq_and_pred_transport_and_top_level_join`).

Eight end-to-end HermiT 1.4.5 taxonomy fixtures under
`crates/sparkles-owl/tests/fixtures/dl1220/` (`hchain`, `hfc_a`, `hfc_b`, `hrev`, `hmax`,
`htrans`, `hcnt`, and `hrfac`) provide end-to-end taxonomy and census regression checks
across the three arms and both strategies without asserting internal per-fixture derivation
traces beyond the census totals below.

The census tests of `rooted_lemma_tests` check the flags and the bodies after every finished
saturation of the `shoi` fixtures, the hand cases with nominals, keys and the universal
property, the fixtures of item 1061 and nineteen ontologies built for this item (eighteen in
`TARGETED` without counting plus `hcnt` with counting). Each runs in
the default arm, in the cut with the selection off and in the uncut control, under both
strategies and with counting under the cautious one. A setting of the three switches and
the Join exemption for the test's thread lets one test binary run every arm. The census
computes the expected flags from the literals' terms and not from the rule's own test, and it
reads the bodies of every stored clause, processed or not. It fails on a flag that differs
from the body, on a body of a context other than the root that holds a literal over
`f_e(u)` or a literal over x or y of the kind that holds constants, and on a fixture that
does not parse. Over the whole family, an arm that cuts must meet ground-bodied clauses and
ground-bodied clauses with a head over `f_e(u)` outside a query context, which are the
holders of the second obligation, and the uncut arm must cut nothing. These totals show that
the family reaches the cases and do not show it for each file. Each of the nineteen ontologies must give HermiT 1.4.5's unsatisfiable named classes and its
subsumptions between declared classes with a satisfiable source in full in the arms that cut,
and the comparison leaves out the records of `owl:Thing`. Four of them (`hq1`, `hq2`, `hrev`,
and `hmax`), built around item 1220's query case, are regressions of the taxonomy only, since
the fixture harness reports selected query maxima without asserting that those end-to-end
runs reach a query-shaped Eq or Factor step. A mutation that lets markers carry literals over
`f_e(u)` makes the census fail on `shoi-000` and on the first hand case. Two ontologies
with two ground body literals in a successor's clause miss their subsumption with the
selection on and without the repair of Hyper's partners. A third, whose clause in the query
context has two ground body literals and an empty head, loses the unsatisfiable class
without the Join exemption. Tests check that both controls still lose. A set of 1,500
generated ontologies is built around the open obligations. Each has a query context that
mentions one individual and a successor that mentions another, with successor terms of
constants made in the successor or in the root, equalities between such a term and a
constant under a marker, facts at that constant derived in the root, named classes reused
as successors and residues on edges. Its 9,000 runs in the three arms, on one thread under
the cautious strategy and on four under the eager one, give 8,889 complete answers and none
that differs from HermiT. In the census of its cautious runs, the default arm and the cut
meet 3,937 and 4,763 ground-bodied clauses with a head over `f_e(u)` outside a query
context, and neither breaks the flags or holds a body over `f_e(u)`. With counting, the default arm gives
2,992 complete answers on the same set and none that differs. The run with the selection on
and without the repair also gives none that differs there, so the set has not shown that it
can find a loss of that kind, and its agreement is weak evidence for the open obligations.

The cut finishes the ontologies of the item. The measured set holds 104 generated input
files around g1-051_p0012, which are g1-051_p0011, g1-051_p0012, g1-051_p0121, 17 one-axiom
deletions, 22 further reductions, 25 ablations, 24 files of item 1251's family with ground
conditions nested one and two deep, the two files of part022 and 11 fixtures and reductions
from the tests of the cut. Some files share their axioms, such as `misc/d00.ofn` and
`q3b-del/d00.ofn`, so the 104 files hold 91 distinct ontologies, and every count below is
over the 104 files. Each ran on one thread under the cautious strategy and on four under the
eager one, with the selection off, the partners of item 1220's repair off, the check off, a
bound of 4 million conclusions and HermiT 1.4.5's taxonomy as the reference. These runs use
`Saturation::classify` over the logical axioms, as the `el_classify` example does, which
derives fewer conclusions than `Classifier` on the same file, so g1-051_p0012 takes 143,778
conclusions in mode `129` on one thread here against the 251,217 above. The harness
records a combined fallback flag (`dl_rooted_over || dl_over_budget`), which covers
work-limit and memory-budget fallbacks on the cut and uncut arms (where decline is off)
and also decline fallbacks on the selection-on arms. Without the cut and with the repair
off, 26 files fall back under the 4 million conclusion limit in 50 runs. Of these, 24 fall
back in both configurations, H3 only on one thread and min-C3 only on four threads.
Without the cut, 37 files fall back in 74 runs in each of modes `129` and `1`, and
g1-051_p0012 finishes only with the repair off, at 455,969 conclusions on one thread. With
the cut, every file finishes with the repair off except C4, which falls back with the
selection on as well. With the repair on, three files of item 1251's family with
conditions two deep fall back too. Every complete rooted disjunctive answer agrees with HermiT, in 204 runs with the
repair off and 198 in each of modes `129` and `1`. The two runs of `misc/r1_meet.ofn` in
each mode finish complete in Tier EL, so they are not among those runs, and they agree with
HermiT as well. g1-051_p0012 takes 141,886 conclusions with the repair off, 143,778 in mode
`129` and 145,794 in mode `1` on one thread, H1 takes 135,615, 138,457 and 140,992, and
g1-051_p0121 takes 95,081, 101,181 and 135,892. The runs with the selection on keep the
check on and were made with the repair off and in mode `129`. In each of those modes, 156
runs finish as complete rooted disjunctive runs both with the cut and the selection off and
with the selection on, and over them the cut derives 1.002 times the total conclusions of
the selection with the repair off and 1.006 times in mode `129`. With the repair off, 156
runs also finish as complete rooted disjunctive runs both with and without the cut, and over
them the cut derives 0.32 times the total conclusions of the uncut runs. C2, C3, min-C2 and
min-C3 finish between 602,198 and 2,590,900 conclusions with the repair off, above the
default bound of 524,288, with the cut as with the selection, and U4 does so in mode `129`.
On the original cut, part022 p01 took 568,223 conclusions on one thread with the cut,
390,545 without it and 507,837 with the selection. It exceeded the 524,288 default
bound with selection off, and also exceeded the bound with selection on under
four-thread eager expansion.

#### Work bounds for part022 p01 and C4

The rooted rewrite of item 1324 reads the largest set of pairwise different individuals
while it checks the input signature. In `∃U.D ⊑ N`, the universal existential covers
the whole domain whenever `D` has an instance. When `N` is bottom or an enumeration
with fewer members than the asserted lower bound on the domain, the inclusion is
equivalent to `D ⊑ ⊥`. If `D` is a complement, the rewrite puts the complemented
class above `owl:Thing`. The source inequalities remain in the ontology. So do the
original signature names, including individuals eliminated by the rewrite. A remaining
use of the universal property still receives the hub. If all disjunctive axioms
disappear, the run retains the lower-tier result under item 1313.

C4 contains four universal existentials whose superclasses are singletons. An asserted
inequality forces each filler to be empty. Before the rewrite, in the first 524,288
conclusions with selection and marker repair off, Pred along successors of constants
emits 280,189 events and ordinary Pred emits 115,361. Most of those rooted events have
the same ground literal on both sides of the conclusion. Replacing the four
existentials removes the shared universal hub from this reduction. C4 takes 311,854
to 384,946 conclusions with the ordinary queue and gives HermiT's named taxonomy.

In part022 p01 the original cut permits 75,579 more Eq and 47,590 more Eq-into
conclusions in the one-thread trace. The repeated rewrites involve successor
terms of a constant. A shorter-clause schedule makes more of the clauses that
subsume those rewrites available early. The comparison used the former setting
`SPARKLES_ROOTED_WEIGHT_CLAUSE_HEADS=1` to order a rooted queue by the body length plus
twice the head length. Ties preferred Horn clauses and then the earlier insertion.
The setting applied to rooted contexts, including the root and restarts, and defaulted to off.

The same switch skips a normalized product union before storing it in the final
product table when one of its first 16 head literals is an interned literal
present in its body. The literal must survive head normalization, so an atom of
`owl:Nothing` cannot justify the cut. An atom of `owl:Thing` makes the head true.
The check uses the final union, so earlier product-width charges and the
caller’s width checks still apply. A removed union takes no space in the final
table and does not use the work of emitting a conclusion. The test build
also derives each discarded union and asserts that it produces no stored or
sent conclusion.

With the switch on, the 24 part022 p01 runs with either selection setting, each
of marker modes 0, 129 and 1, both classifier entry points, one cautious thread
and four eager threads take 276,317 to 515,974 conclusions. Each of the 24 C4
runs also finishes within the bound. Both files give the exact HermiT 1.4.5
taxonomy in every cell. The [classification results](../../benchmarks/el-classification/RESULTS.md#rooted-work-on-part022-p01-and-c4)
give the configuration and work ranges. The weighted queue exceeds the bound on
some `dl603/shoi-022.ofn` runs with shared facts and merging enabled and on
`dl_repair_bounds/shoi-022-merged.ofn` under the ordinary profile with sharing,
merging and splitting disabled, where the ordinary queue completes. Item 1540
follows these configurations, and item 1541 follows default-mode recovery for
part022 p01.

Item 1251 defers one form of conditional unary premise when the marker repair is enabled.
When a non-root context holds a live, processed marker `G(u) → G(u)`, Hyper along a
local role can use that marker in place of a singleton premise `H(v) → G(u)` whose one
condition is a distinct plain ground trigger. The inference under `G(u)` remains, and
`H(v) → G(u)` stays in the store for Join and Pred. Both orders of arrival make the
same check. A denial can subsume the marker, in which case premises that arrive after the
denial stay eligible, while a premise deferred before a later denial is not replayed. A condition over a successor term of a constant stays eligible because Join
cannot discharge it. Premises with a residue or a local condition keep their original
rule.

Substituting the conditional producer in the local rule makes a separate successor
condition for each proof of each marker. In the generated family, the `H(v)` markers
reach the context of `F` and give alternative conditions for each `G(u)`. The
`G(u)` markers reach the context of `E`, where the inverse readings of the negative
existentials feed one conjunction. Its guard supplies both the role into the constant
and the universal on that role. Pairing their alternative proofs repeats the same
ground consequences. Pred copies those consequences into other contexts. Deferring
substitution at the local rule avoids expanding those independent conditions before
the conjunction.

The replacement is exact when discharge of `H(v)` produces a clause in which
`G(u)` stays maximal. That clause can meet the local role while keeping the
discharge producer's residual head. The argument is conditional when another ground
literal dominates the intermediate `G(u)`. The soundness consult identified
this case and a return to a holder of `H(v)` that never announces
`G(u)`. A fixture with an intervening ground disjunct agrees exactly with HermiT
1.4.5 in both declaration orders. Items 1515 and 1516 track the remaining proof
obligations for the stall, a denial arriving after deferral, and the return.

At `dcdf4726`, three of the 24 generated inputs pass 524,288 conclusions with the
repair on, also with its returns disabled. With the repair off their runs take 2,995,
2,233 and 3,861 conclusions. All 24 inputs now finish in both schedules in modes
`0`, `33` and `129`, and all 144 taxonomies match HermiT 1.4.5. The largest
run takes 147,952 conclusions with the default repair and 146,026 with only its
sends. The generated family has Horn rules apart from an independent disjunctive
axiom that selects Tier D. The separate residue fixture exercises a disjunction in
the dependency of the answer.

The repair keeps the resource contract of the rest of Tier D, and the contract is
cooperative. A run charges each conclusion that it derives to the work bound, and several
of the repair's scans also charge one conclusion for every 16 entries that they read.
Item 1280's meter, described below, counts the reads of the repair's other preparation
and of the rooted rules' premise lists. The redundancy test of each derived conclusion
against the stored clauses is not counted, here as in the rest of Tier D. The run checks the work bound, the memory budget, the deadline and a cancellation at
cooperative checkpoints, which come after every 256 choices of a product, after every 64
sends of a loop and whenever a worker adds its counts of applied conclusions to the run's
totals. Earlier builds added retained index growth to the memory estimate only after
allocation, buffered rooted initialization into one uncharged `Found` collection per
constant, and left non-ground product tables uncharged on the default path, so a counting
allocator measured the heap 6 to 31% above the charged estimate on the three files named
below and 1.04 GB above the 1 GiB budget on `ore_ont_8480`.

Item 1291 closes those gaps across Tier D. Root initialization streams directly through
`derive` with pre-admitted literal interning and store growth instead of buffering
constants times `owl:Thing` in `Found`. `Store` tracks exact incremental owned bytes across
its clause vector, literal slices, queue, predecessor list and index maps, pre-admitting
clause construction copies, `maximal_rooted` scratch and reallocation or rehash overlap
before mutating its containers. `DlSt`, `RootSt`, `MRep` and their index maps and vectors
are pre-admitted before allocation, `MRep::regs` empties replayed slots in place to stay
append-only and credits freed vectors after replay, and `Lits::lit_admitted` revalidates
growth bounds under the interner mutex while keeping caller callbacks outside the lock.
Committed Tier D growth stays inside the saturation's single memory counter so concurrent
checks never double-count a transfer, and temporary reservations in root initialization,
product enumeration and marker-repair handlers are guarded against callback unwinds.
Non-ground `fold` and ground products pre-admit candidate buffers, retained union payloads,
table rehashes, step-list growth and `prune` scratch, keep drained buffers charged until
emitted when switching to streaming at 4,096 unions, and account for live union payloads
beside any table slack that M-return reserved before item 1280 removed that reservation. The discretionary Horn and Tier
D memory allowance now uses a deterministic `.len()`-based logical input size independent
of thread count while `Limits::max_memory` and `Limits::charge` continue to observe full
container capacities, and `Saturation::retained_bytes` includes `DlRun::lits`. Counting-allocator
regression tests cover store mutations, backward subsumption, refusal without growth,
concurrent literal and ledger boundaries, non-ground and ground products, marker replay,
unwind cleanup and multi-chunk thread invariance. Remaining estimation boundaries outside
item 1291 are the upfront 32-slot `Segs` directory, `Table::push` segment allocations,
un-admitted `Lits::lit` calls outside root initialization, which remain post-counted in
`DlRun::bytes`, and the reads of premise-list preparation, which item 1280 meters as
described below.

Item 1075 delivers demand-driven binary case splitting over disjunctive constant
equalities in rooted runs. It originally used the default-off `Limits::rooted_eq_split` switch, as
[item 1075](#item-1075-binary-splitting-over-disjunctive-equalities-of-constants)
describes. When enabled on full classifications, branches that reach the probe threshold
or derive a pure constant-equality disjunction at depth one and below fork into equality
and disequality children, intersect their terminal leaves' closed subsumptions and public
instances under one shared work bound and pre-admitted memory ledger, and retain a compact
`SplitAnswer` for `describe` queries. On `shoi-042` it completes within the 524,288 bound
across all thread, expansion and step configurations with zero taxonomy differences against
the checked-in HermiT oracle and exact `describe` instances, and across all 50 `shoi`
fixtures it completes within the bound with zero taxonomy differences against HermiT.
This historical arm predates item 823 default activation. Items 1690 and 1691
track the outstanding Intel qualification and ORE costs.

Before item 1280, a returned clause reserved a bound on the tables of its product that is
not ground before the product ran, both on initial arrival and when a late premise replayed
saved returns. The bound took one union per choice of the product, which can exceed the
unions a step keeps by more than a thousand times, and on a product of 2^57 choices it
could not be represented at all. Item 1291 made the product charge its tables and step lists
directly as they grow, on both default and repair paths, so the upfront bound only
duplicated a charge that the product already made.

Item 1280 gives the repair and the rooted rules' premise lists one meter,
`dl_rules::Meter`. A read is one entry of the store's index, one literal of a clause, or one
step of a comparison of two premises. During saturation a meter checks the run's work bound,
memory budget, deadline and cancellation once every 1,024 reads. A step counts each read
before it makes it. A scan or copy of a premise, a side or a head reads one literal at a time
or in spans that end one read short of the next check, so that a step makes no more than
1,024 reads between two checks however wide one premise or clause is, and a check that stops
the meter comes before the rest of the scan. A count of many reads at once, such as the reads
that stand for one conclusion of the diagnostic, is split at each check with the rest carried
to the next. The library sorts of a list's sides by length, of an assembled clause's
literals and of the root fact offer's destinations are not split, and item 1323 follows
them. The count since the last check lives in the activation's
sink, which all meters of an activation share, so that many short scans in a row still meet
a check. The meter's checks are new, and its reads charge nothing to the work bound except
where a scan of the repair charged one conclusion for every 16 entries before. Those scans
keep that charge, so runs with the repair off and the repair's own counts of derived
conclusions are unchanged. A check that stops a meter ends the scan that made it at once.
The meter reads these steps.

- The premise lists of a returned clause are read twice, once to size them and once to build
  them, with a read for each body literal looked up, each index entry, each head literal of
  a premise, whose count sizes the premise's side, each literal that M-return-cf tests and
  each literal that the build pass copies, the fixed premise's and the base head's included.
  The buffer of the lists' sizes is admitted before it is made, and the lists, the product's
  slot and the pruning's scratch are admitted before the lists are built. The pruning of each
  list reads each side's literals for its signature and its test of order as it computes
  them, and a read for each comparison of two sides and for each literal that a comparison
  steps over. This holds on initial arrival, where the clause's index under its body literals
  reads through the same meter and the bounds are checked in full before the product is
  drained, and for every return that a late premise replays, with one meter across the
  replay, M-return-cf's test of the late premise's body and the search for its literal
  included, and a check of the bounds before each batch drains.
- The root's offer of a clause whose body is ground triggers reads through the meter for
  each body literal it tests, looks up in the index, adds to the index or compares to choose
  the holders it scans. A stop while the clause is indexed leaves the rest of its body
  unindexed in a store that the stop interrupts.
- On the default path, Hyper reads each body position of an ontology clause and each
  partner in the index, and its restriction, its test of a routable unit, its sizing and its
  copy read each literal of a partner and of the premise that they touch, in spans as they
  go. The build of a product's lists reads each body position again and copies the fixed
  premise in spans through the same meter. Hyper's test of root facts over a constant ends at the first refused read. Join reads each
  body literal of the given clause and each premise over a ground body literal, and its
  restriction, its count of the premise's head and its copy read in spans as they go. A stop
  inside Join's copy releases the conclusion's admission. The root's offer of a fact reads each literal of its head, each lookup of the
  registrations of a constant and each destination, and admits its list of destinations
  before it builds it.

The marker pass that the decline check and the diagnostic run after a rooted run saturates
is outside the saturation. Its redundancy test of each product reads the stored candidates,
the literals of their comparisons, the copies of the chosen premises and of the base's head,
each literal that the normalization of an assembled clause filters or compares as it removes
repeats, each literal that its test of a tautology compares, and each literal of the clause's
signature, through a meter of its own. The test of a tautology includes the search of the
head for each equality's inequality and each step of a walk over the sorted body and head.
The library sorts of the assembled clause and the lookup of its whole head among the root's
promoted facts read without the meter, and item 1323 follows them. That meter
checks only the deadline and cancellation through the diagnostic's callback, and it counts
its reads as separate deficit work, `dwork`, which neither the saturation's work bound nor
the admission of the deficit pass's scratch takes.

The upfront bound is gone. A return's premise lists are admitted exactly before they are
built, and the product charges its own tables as they grow. On a return of 64 × 64 premises
whose conclusions a stored unit subsumes, a counting allocator measures a heap that the
charged peak covers together with the return's retained record of the clause and its copy of
it, and the charge stays within four times the heap. A return over a wide body whose first
literal has no premise admits its buffer of the lists' sizes before it makes it, so that a
grant below the buffer refuses the return before the heap grows by it. A return of 2^57
choices now runs until the work bound or its tables' charge against the memory budget stops
it, where before it stopped at once on an unrepresentable bound. Under a budget of 4 MiB the
test fixture stops within the product's second step, before the product derives anything.

The tests of the meter cover these cases. They refuse each check of the bounds in turn
during a return's premise lists and their pruning, the index of a returned clause and of an
offered clause, an offered clause's holders, Hyper's lists and partners, the root's offer of
a fact, Join's premises and the search for a root fact. Each time they find no read asked
of the stopped meter and nothing held once the step returns. For a return's lists, Hyper,
its partners and Join, a wide premise of Join among them, they find the caller's guard
holding only what the step kept while the guard is still live, and for a return's lists
and Join no product or conclusion pushed. For the indexes and the offers they find the
store interrupted. A stop inside the index of an offered clause leaves the rest of its body
unlisted and sends nothing, and a stop in the root's offer of a fact sends nothing. A stop
while the 1,200 holders of an offered clause are scanned sends nothing, and a stop at a
check between the deliveries of their returns sends fewer returns than there are holders. A pruning of two wide sides reads every
literal of both, and a refusal of its first read ends it. A redundancy test of a product
whose head holds 4,096 distinct equalities stops at the first check inside its test of a
tautology, after exactly 1,024 reads since the check before, and asks no read of the
stopped meter. A redundancy test of a product whose body holds 4,096 distinct literals below
its one head literal stops at the first check inside the walk over the body in the same way.
A copy of a fixed premise of 3,072 literals in Hyper stops at each of its checks with the
caller's guard holding only what the step kept and no product pushed. A fresh meter that
charges and is refused at the first check of a count of 2,053 reads charges the 1,024 reads
up to that check and none of the rest, through a sink and through the diagnostic's
callback. A late replay whose preparation and flush are granted stops at the first
charge inside the drain, before it derives anything, and holds nothing. A return of one premise under a sink that
grants memory without the full check derives nothing after a stop that was already asked
for. A test reads through guarded views of one sink that keeps the activation's count, with
a check-only meter and a repair's meter that charges, and finds the check at the 1,024th
read of the two together and the repair charged one conclusion for every 16 of its own
reads. A late replay's batches keep M-return's rule across a flush. A test harness grows the
premises per literal, the length of a premise, the width of a single premise, the returned
body, the body that a late premise's literal is searched for in, the returns of a late
premise, the holders and body of an offered clause, the stored clauses of the diagnostic's
test, Hyper's premises, partners and fixed premise, the root fact offer's registrations and head, and
Join's premises and given body eight times over, as well as a premise, a partner, a side, a
returned clause's head and a late premise's body of up to 8,192 literals and a head of up to
2,048 equalities. It asserts each time that no more than 1,024 reads are counted between two
checks, that no more than 1,024 reads are made between two checks, as the scans and copies
count them where they make them, that every read the fixture needs is counted and that the
sink sees a check for every 1,024 reads. The fixtures are unit fixtures over one context's store, and
the harness does not run a whole saturation.

Item 1323 follows the scans that the meter does not read. These are Pred's lists in the
root, the pruning of the products of the other rules on the default path and of the unions
of one step of a product, the scans of the equality split and merge, which keep a counter of
their own, Join's head lookups, the universals over role atoms, the moves of universals to
and from constants, the registration of a context with the root, Hyper's restriction and
copy of its fixed premise alone for a conjunction or an existential restriction, the
materialization of the head atoms of a multi-head ontology clause in Hyper, the root fact
offer's list of constants and the sort, deduplication and delivery of its destinations, the
library sorts named above, the diagnostic's lookup of an assembled clause's whole head among
the root's promoted facts, and the copy of a returned clause that M-return takes before it
admits its lists. The diagnostic's counts and redundancy test check the deadline and
cancellation, and so does the marker pass that the decline check and the diagnostic run
after a rooted run saturates, as the next paragraph describes.

Item 1260 shortens the time from a stop of a rooted run to the end of its work. An
activation of a rooted run checks for a stop after each conclusion it applies and ends at
the first conclusion after one, as an activation of a run with named-domain rules does. It
used to apply and store up to 4,096 conclusions before its next check of the bounds. The
root's flush ends as soon as a stop interrupts the rules on a clause, before it offers that
clause to the registered contexts or takes the next one. It also ends when the root has
derived the empty clause, which waits on the root's own list until the activation applies
it and sends it to every registered context. The run marks that pending empty clause, the
root derives nothing more while the mark is set, and the root's next flush and the next
run clear it. The empty clause also ends the inference that derived it. The single
conclusions and products that follow it in the inference, the remaining choices of a ground
product and the remaining unions of a product's steps are left undone, so they admit no
scratch and cannot stop the activation before it applies the empty clause. The context is
not marked interrupted for that, since the empty clause makes it unsatisfiable, and the
root's start ends at the empty clause in the same way. The root's flush also gives way
after the clause it offered when the activation's `pause` answers true, as the flush of
another context does. A rooted run never takes the stepped driver, because the classifier
runs in steps only without a root, so no rooted run reaches that exit, and an unstepped
rooted run publishes its stop at the check of the bounds that the activation's break sees.
An activation of a run without a root or named-domain rules still checks for a stop after
every 4,096 conclusions, and item 1510 follows it.

The copies of the marker pass read each context's clauses, maximal literals, ground
triggers, registrations, units and successors through the diagnostic's meter, one entry at
a time where they visit or copy it, and each copy checks the deadline and cancellation as
it starts, after every 1,024 reads and at its end. A copy's successors read each edge,
successor of the root and subsumer they scan, and charge their sort before it runs. That
sort and the pair count's sort of a literal's registrations stay library calls that no
check splits, and item 1323 lists them. The removal of repeats after each sort reads one
entry at a time, and so does the root copy's sizing of its registrations before it admits
them. The pass sizes its search from counts that it adds up as it makes each copy, so it
scans no list for that. The pair count reads the contexts,
successors, registrations, units, constants and literals and the contexts and edges of its
searches in the same way, so that no more than 1,024 entries are visited between two
checks however long one list is, and checks at its end as well. Its searches read the successor and predecessor lists in place instead of
copying them. A stop ends the pass with the stop's error, not as a refusal of memory, and
it does so for a run that answers in part as well, as the stages after the pass fail such
a run once its saturation finished. The last step of a wide product that turns to deriving its unions as it makes them has
checked the bounds after every 256 unions since item 1291, the 4,096 unions it held when
it turned among them.

Unit tests count the conclusions that a rooted activation applies and stores after a stop,
which are all 4,100 of its batch without the stop. They find that the root's flush
processes 2 clauses of a store of 34 and offers none when the second derives the empty
clause, that it lists no clause for later registrations after a stop, and that it
processes one clause past the bound of a run in steps. They count the copies that the marker pass admits after a cancellation that comes
as the pass starts, with and without partial answers, where the same run without the
cancellation copies more than 64 contexts. A unit test refuses each check of the pair
count in turn and finds it ends with no answer and no further check, and another counts
the unions that the last step of a wide product derives between two checks. A rooted run,
which is off by default, gains a load of the run's stop for each conclusion an activation
applies and a load of the root's mark for each clause the root's flush processes and each
conclusion the root derives. A run that is not rooted tests the same flag for each
conclusion that it tested before. The marker pass, which runs only with the decline or the
diagnostic, gains its reads and checks. These costs were not timed.

Item 728 delivers the clauses of [counting over definitions](#item-728s-clauses-for-counting-over-definitions)
and their record. With counting, an exact or minimum cardinality in a negative position
is the calculus's own at-most clause with the neighbours in its body, an exact
cardinality of one is an existential restriction in a negative position, and a product
derives each distinct conclusion once with its record charged to the memory budget. The
three files of the item still passed the bound of the counting run and classified again
without counting, so counting stayed off by default, and the calculus change for the
equality reasoning over conditional successors that remains is item 894, which also takes
the design's third part, the witnesses' shared context.

Item 894 delivered [the order between number restrictions](#the-order-between-number-restrictions)
for counting runs and exposed it through the historical `Limits::number_order` option,
which defaulted to true. Its changes to the rules of the calculus, the cases of a union filler and the merge of successor terms, made no file
classify and are not kept, and its exploration round stayed on paper. The order changes
the clause set instead. A counting run without the root names each minimum, tells itself
the entailments between minimums and their contradictions with maximums, and makes no
witnesses for a minimum that a minimum of the context entails. With it ore_ont_6952 and
ore_ont_10140 classify with counting on and give HermiT's and Konclude's taxonomies, 6.3
and 6.5 times faster than Konclude 0.7.0 on four threads on `atlas` and 2.0 and 2.1 times
on one. ore_ont_6485 still passes the bound, and its classification with counting
requested, the failed attempt and the run without counting together, takes 1.28 times as
long with the order as without it, 157 ms against 123 ms on one thread. It took 3.1
times as long, 576 ms against 184 ms, before a context gave way to the contexts it woke.
The default accepts that cost, and item 896 follows that file and the default of
counting. With item 896's refinements the file finishes with counting, as
[their subsection](#item-896s-refinements-of-counting) records, and the default of
counting, which waited on items 1395 and 1396, is on since item 896.

Item 897 gives each compound qualifier of a number restriction
[a name of its own](#compound-qualifiers-of-number-restrictions) in a counting run. Before
it, a maximum or one of item 728's clauses over an intersection or an existential
restriction that no other axiom named counted no neighbour, and the run reported an answer
that missed the restriction's consequences as complete. The reported cases and a generated
ontology that was reported consistent now have HermiT's answers, and the 205 files of the
ORE 2015 DL development set that give a taxonomy with counting give the same bytes as
before. The names alone changed no time in single runs, and the step in which a context
gives way made the failed attempt of ore_ont_6485 cheaper. Counting the neighbours that were missed costs work. The fixture `shiq-038`
derives 815,758 conclusions on one thread where it derived 246,957, so it passes the
default bound of 262,144 and falls back there, and it finishes with HermiT's answer at a
raised bound. A context of the disjunctive rules now
[gives way](#the-disjunctive-rules) to the contexts it woke after 256 clauses, which
keeps a generated ontology of this item within the bound on one thread. Counting stayed
off by default until item 896 turned it on.

Items 1395 and 1396 make a counting attempt that fails cost little more than the run
without counting. ore_ont_541's attempt gave up in 0.16 s, but the run that started again
without counting had a bound of 4 million conclusions of its own, no limit on the width
of a product and the driver in steps, and it took 6.3 s where the run without counting
gives up in 1.8 s. That run is now the run without counting, with the bound of item 990,
the limit on the width of a product on one thread and the driver without steps, so a
classification whose counting attempt fails takes the path of the classification without
counting unless the run is rooted, in which case the run that starts again keeps the
rooted bound and driver, and the three development files whose attempts fail give its taxonomy. ore_ont_14817's attempt took 4.6 to 5.7 s on one thread, most of it in its
Pred rule, which read 35 million restrictions and derived nothing from them before the
attempt's first conclusions, so the bound did not see that work. A run that counts now
charges those reads, one conclusion for every 16 entries, and checks its bounds during the
scans, and in a trace of the prototype on one thread the attempt gave up after about 1 s. On one thread on a Boat worker, in two interleaved rounds of
five classifications, ore_ont_541 with counting requested takes 1.08 times its run
without counting, where it took 3.39 to 3.51 times, and ore_ont_14817 takes 1.23 to 1.49
times, where it took 3.35 to 3.74 times. ore_ont_9663 takes 0.93 to 1.09 times against
1.24 times. The charge adds about 400 units of charged reads to the work of
ore_ont_6485, ore_ont_6952 and ore_ont_10140, which finish with counting as before and
derive the same number of conclusions. In the same rounds ore_ont_6952 with counting
takes 1,047.2 and 1,000.0 ms against 985.5 and 979.0 ms before, 6.3% and 2.1% slower,
which item 1415 follows. The 206 development files that give a taxonomy give the same
bytes with counting as before. On four threads the run after a failed attempt has no limit on the width of a
product, as the run without counting has none, and it no longer ends at 4 million
conclusions. There ore_ont_14817 and ore_ont_9663 with counting requested cost about
what their runs without counting cost, 13.2 to 18.9 s and 9.6 to 14.1 s in two rounds
against 13.5 to 15.7 s and 11.6 to 16.1 s without counting, where they took 7.8 to
10.7 s and 6.8 to 6.9 s before, which item 1415 follows.
These figures are Boat measurements of commit c82f2030 against its base, and no quiet
Intel comparison has run, which item 1415 asks for. A later change of the same items
moved the probe for an ordinary edge out of Pred's scans in a run without the root and
made the scans count every entry they read toward the check of their bounds after
every 256 entries, and it has not been timed.
ore_ont_6485 still takes 4.0 to 4.2 times its run without counting in the same rounds,
and its classification with counting takes 29.7 to 32.5 ms against 26.9 to 30.0 ms before
these items, which item 1415 also follows. Only the run with counting answers that file
in full, and the default of counting waits on that file as item
896 states.

Item 896 turned counting on by default. An ontology without an axiom that needs counting makes no
counting attempt, and its run is the run without counting. The probe of item 768's data
attempt refused every run with counting requested, so the default alone would have left
out the data restrictions of ore_ont_11401 and ore_ont_7525, whose runs without counting
answer in full. The probe now refuses only a run with an axiom that needs counting, and the
data attempt itself never counts. The test that an axiom needs counting is the one that
decides whether Tier D counts, and it reads the fillers that the normalization reads, at
their positions, so a maximum inside the filler of a minimum of zero, which the
normalization reads as `⊤`, needs no counting. Nor does a minimum among disjoint classes
that the normalization never reads, as in `DisjointClasses(X X ≥2 r.Y)`, where the repeated
`X` becomes `X ⊑ ⊥` and leaves the minimum the only class that occurs once. The test reads
the groups of a disjointness in one pass with no scratch memory, and it checks the deadline
and the cancellation every 1,024 nodes it reads or compares, since the data probe and the
normalization call it before their own bounds apply. A refused run loses nothing that the run
without counting had, because a data attempt declines when Tier D leaves an axiom out, and
a run without counting leaves out every axiom that needs counting. The universal-property
cases of a rooted run, enabled for comparison by the former `SPARKLES_ROOTED_TOP_CASES=1`
setting, also split runs that were allowed to count but had no counting axioms. Their
leaves ran without counting. On a Boat worker the 207 development files
of the ORE 2015 DL sample were classified on four threads with the default, without
counting and with counting requested in the earlier build. The reader refuses ore_ont_9881
in every run. On 203 of the others the default gives the taxonomy, the completeness, the
consistency and the incomplete classes of the run without counting, and on ore_ont_6485,
ore_ont_6952 and ore_ont_10140 it gives the complete taxonomies of the run with counting,
which agree with Konclude 0.7.0's once both are read as the same subsumptions. Of the 3,868 fixture files, 3,708 give the answer of the
run without counting, 150 answer in full where that run does not, and none loses its
complete answer. The other ten have self restrictions or reflexive properties beside
axioms that need counting, which a run that counts normalizes again without the self
restrictions where a counted role reaches them. Seven of them gain subsumptions between
classes, `sriq-026` gains a known consistency with the same taxonomy, and `sriq-019` and
`sriq-033` lose some answers, the unsatisfiability of two classes and the known
consistency and completeness of the classes, while every answer stays sound against
HermiT. The maintainer accepted these two answers with the default, and item 1607 follows
them with item 1450. On one thread, in two interleaved rounds of five
classifications of the 39 files that the screen or the earlier measurements flagged, no
file other than ore_ont_6485 takes more than 1.66 times its run without counting in either
round, and every file whose run counts stays below 1.3 in both rounds. ore_ont_541 takes
1.10 and 1.04 times its run without counting and ore_ont_14817 1.01 and 1.29 times, which
is the cost of their failed attempts that item 1415 follows. ore_ont_6952 and ore_ont_10140
take 0.39 to 0.44 and 0.27 times. Seventeen other files of the 39 take between 1.01 and
1.66 times their run without counting in both rounds. None of them makes a counting
attempt, and each derives the conclusions of its run without counting, so their builds
take the same path apart from the probe's test. Boat timings decide no such difference, so item
1608 holds one line for each of them, and item 1605 settles them on `atlas`. The other 167 readable files were timed only on four threads,
in one screen. ore_ont_6485 takes 49 to 50 ms against 12 ms, 4.0 to 4.2
times, the cost of the only run that gives its complete taxonomy. That file stays above
item 896's bound of twice the run without counting, and the maintainer granted item 896's
exception for it, since only the run with counting gives its complete taxonomy. Item 1606
follows that cost. The maintainer waived the Intel confirmation that item 1415 asked for before
the change, and item 1605 takes these figures to `atlas` and Konclude. At item 896's
delivery, a run that counted or fell back from counting started again after every edit.
Item 753 later enabled reuse for eligible unrooted counting runs. In the item 896
comparison, the `dl897` fixtures kept contexts in none of 486 steps. The run without
counting kept them in 286 steps, and item 953 follows that cost. On ore_ont_6952 an edit with the
default still takes 957 ms on one thread against 1,904 ms for the kept run without
counting, since its run with counting is the faster one. A run that counts without the root rests on the replay of late
restrictions of item 1229, whose lemma is checked and not proved, so the answers of the
default rest on it too.

Item 727 introduced deterministic scheduling for bounded counting and rooted attempts.
Eligible attempts [proceed in steps](#steps-for-a-bound-that-every-schedule-shares), with
one-thread saturation for the remaining deterministic attempts. The former
`Limits::dl_steps` control selected this scheduling and was on by default. An attempt
with deterministic scheduling derives the same conclusions on one thread and on eight,
so it keeps or passes its bound and answers in full or falls back in the same way on every
schedule. The 150 counting fixtures and the generated ontologies of items 894 and 897
show it, with the answers of a run without steps. Since items 1395 and 1396 a fixture
that passes the counting bound, such as `shiq-028`, passes it on every number of threads
and then goes on with the attempt of a run without counting, which keeps the driver
without steps. On `atlas` on four threads the two ORE
2015 DL files that finish with counting take 4.0 and 4.9% longer in steps, and the three
whose attempt fails take 1.3 to 2.6 times less. With the steps ore_ont_6485's
classification with counting requested takes 213 ms with the order between number
restrictions against 188 ms without it on one thread. Item 950 follows the cost of the steps on
ontologies that classify in a few milliseconds. A rooted run and an eager counting
run saturate on one thread, which item 951 follows.

Item 962 composes each pair of links into the least properties of a chain's result. The
property hierarchy of the Horn rules is closed under inverses and every chain holds in its
mirror image, so a symmetric transitive property, which is its own inverse, also had the
transitivity of its inverse. The composition table then listed the property and its
inverse for every pair of links, each composed link was derived by both, and both were
composed again. A path of 60 links by such a property derives 548,060 conclusions on one
thread without the reduction and 72,284 with it, as many as the same path beside an
unrelated pair of inverse properties. A link by a property counts for each of its
superproperties in every rule, the table lists every pair of properties under a chain's
operands, and a property that clashes with itself is empty, so the least properties lose
no conclusion. Of equivalent properties the one with the smallest id stays, and the
reduction reads each result's superproperty list once and polls the run's stop as it goes.
Item 692 let the Horn rules take ore_ont_8737 and ore_ont_16744, whose inclusions under
the top property had made the rules refuse both files, and both have one such property. On
`atlas` on four threads ore_ont_8737 classifies with the Horn rules in 13.9 s with a peak
estimate of 3.0 GB, where it passed its budget of 7.05 GB and classified again by the EL
rules alone in 21.9 s, leaving its symmetric and inverse property axioms out.
ore_ont_16744 takes 3.9 s against 26.2 s, with 446 million conclusions against 2.23
billion by median and a peak resident set of 3.0 against 9.6 GiB. In three further rounds
of alternating order the item's build takes 13.4 s on ore_ont_8737 with the Horn rules
against 13.6 s with the EL rules alone, and 3.80 s on ore_ont_16744 against 3.71 s, so the
Horn rules now cost about what the EL rules cost on both files. The 210 files of the ORE
2015 DL development set that classify give the same taxonomies as before, and ore_ont_7192
passes the 13 GiB cap of the comparison on both builds. GO and ChEBI lite give the same
taxonomies, and in six rounds of rotating order on one and four threads the reviewed build
takes 0.981 to 1.019 times the base's time by median, within the spread of the rounds, and
item 968 follows ChEBI lite's 1.9% on four threads.

Item 710 lets the Horn rules pass over a successor that another dominates, as the section
[The Horn rules](#the-horn-rules) describes with its argument. A generated ontology of 15
axioms that derived 210 million conclusions in 5.06 s on one thread on `atlas` derives 2.0
million in 69 ms, and the 14,547 generated ontologies of the item's check derive 33 million
conclusions in all against 1.19 billion. Item 969 found why the failed disjunctive attempt
on ore_ont_9663 and ore_ont_14817 took from 10 s to more than 900 s. A product of the Pred
rule takes one premise from each of its lists, and on ore_ont_14817 thousands of products
had 100,000 to 1.4 million choices. A sample of 100 s of the attempt on four threads made
804 million choices in products of 100,000 or more, of which 6.6% gave a union of literals
not made before in the same product, and in the products small enough to check, 0.7% of
those unions contained no other. How many premises each list holds when the inference
runs depends on the order of the workers, so the attempt's length did too. A product that
is not ground now forms its unions list after list. Each step keeps each union once and,
up to 4,096 unions, only those that no other union of the step contains, and a last step
past 4,096 unions derives them as it makes them.

The argument for completeness is the store's subsumption. A union that contains another
union of its step gives, with every choice from the later lists, a union that contains the
other's union with the same choices. The conclusion it gives has every literal of the
other's in its body and its head, and `derive` changes a conclusion by literal, by dropping
body atoms that hold and head literals that cannot hold, and drops it when a literal holds.
The conclusion of the larger union is then subsumed by that of the smaller, or dropped
with it, and the store adds no clause that another subsumes and marks dead those that a new
one subsumes. Ground products of a rooted run keep the enumeration, since the restriction
on ground inferences filters their choices one by one. The steps' sets are charged to the
memory budget and each step releases what it drops. Past 4,096 unions of the steps before
the last, each further union counts toward a bound on derived conclusions, so a bounded
run still stops a wide product within its bound. The counting fixtures keep their answers
on every number of threads, and three more of them, `sriq-004` among them, finish within
the counting bound. Of the generated Horn ontologies with a union that meets nothing
beside them, 2,145 finish with counting on both builds, and seven more finish on this one,
whose answers equal those of the Horn rules. On `atlas` on four
threads three classifications of ore_ont_14817 take 19.9 to 38.9 s against 59.7 to 79.5 s,
and on one thread on the laptop the build before passed a timeout of 900 s where this one
finishes. The attempt still passed its budget before the Horn rules answered, until item
990 bounded it. On the Horn files that the sort of successors does not prune, such as
ore_ont_9855, ore_ont_8737 and GO, the build classifies in 1.01 to 1.06 times the base's
time on `atlas`, which item 991 follows. The sort adds its entries' memory at each check
of its bounds and at its end, and R6 its record's at the end of each rule. The run's sink
holds what they add in the activation and charges it once it reaches 16 KiB and when the
activation ends.

Item 990 bounds the conclusions that a run of the disjunctive rules without counting or
the rooted rules derives. `Limits::dl_attempt_work` takes 384 conclusions for each class
of the signature by default, and at least 2,097,152. Past the bound the run ends and the
Horn rules answer, as they do past the memory budget, with `Stats::dl_attempt_over` and
`Stats::dl_over_budget` set. The bound is a count and not a memory figure, so the number
of threads does not change it, and it grows with the classes, each of which has a context
in the EL saturation. Of the ORE 2015 DL development set, 12 files attempt the rules and
finish. Those with more than 5,461 classes, whose bound is above the floor, derive at
most 212 conclusions per class, ore_ont_16680 the most with 6.9 million. ore_ont_9663,
ore_ont_14817 and ore_ont_3215 pass their memory budget after 38, 49 and 791 million
conclusions on eight threads on the laptop, 660, 830 and 14,400 per class. A bound
relative to the conclusions of the EL saturation would not separate the two groups, since
ore_ont_16680 finishes after 2.8 conclusions per conclusion of the EL rules alone and
ore_ont_14817 passes its budget after 3.0. The largest attempt of the 2,166 generated
ontologies of item 969 that have a union derives 536,000 conclusions, and the dl603 and
dl897 fixtures derive at most 5,700, all within the floor. The bound keeps the driver
without steps, since on eight threads on the laptop the steps made the attempts of
ore_ont_5438, ore_ont_13103 and ore_ont_16680 1.7 to 1.9 times slower, which item 950
follows. Near the bound a schedule can therefore decide whether a run on several threads
answers in full. On `atlas` on four threads three classifications of each build took
7.5 to 8.8 s on ore_ont_9663 against 12.3 to 20.6 s, 7.9 to 11.3 s on ore_ont_14817 against
10.1 to 30.3 s and 4.4 to 4.6 s on ore_ont_3215 against 110 to 138 s, whose peak resident
set fell from about 7.7 GiB to about 2 GiB, with the same taxonomies. On one thread ore_ont_14817 took
57.7 s against 345 s and ore_ont_3215 13.6 s against 628 s, and ore_ont_9663 took 74.5 s
where the base passed the 900 s timeout. Of the 12 files whose attempt finishes,
ore_ont_10140, ore_ont_6952 and ore_ont_11460 classify 1.10 to 1.15 times slower than the
base on one thread and 1.06 to 1.10 on four, all of it in the saturation outside the
attempt's tests, and the others within 3% of the base apart from four files of under 10 ms
whose rounds vary. On `wally` the same build with the bound turned off was as slow, so the
check of the bound is not the cost, and item 1012 follows it. A sweep on the laptop classified GO, ChEBI lite, the 298 ORE 2015
EL files and the 207 DL development files once per build on one and eight threads. The
993 pairs that both builds classified gave the same taxonomy bytes, and no file changed
its tier. On one thread the base passed the 900 s timeout on ore_ont_9663, which this
build classifies in 70 s with the answer both builds give on eight threads. Neither build
answered on ore_ont_7192 within the sweep's limits, and the reader refuses ore_ont_9881. A
kept run counts the conclusions of the runs before it, as
[Incremental native DL classification](#incremental-native-dl-classification) describes,
and item 1010 follows the edits after which a kept and a fresh run fall on two sides of the
bound. Item 1011 follows the bound's form on other ontologies.

Item 1011 found what the attempts spend beyond their counted conclusions. On one thread
on the laptop the attempt took about 706 of the 728 G instructions of ore_ont_14817's
classification and 829 of 857 G on ore_ont_9663, and its cost per conclusion grew as its
clause stores grew. On the loaded laptop ore_ont_14817 took 5.1, 6.2, 7.9, 19.3 and 47.6 s
with bounds of 1, 2, 4, 8 and 16 million conclusions and 89 s with the default bound of
22.4 million. Half of the attempt's time went into the products of the rules, whose
choices below 4,096 unions a step count nothing toward the bound, and a fifth into pruning
their lists. The pruning of a product's lists now compares two sides by a signature of
their literals and then by a merge of the sorted literals, where it searched each literal,
and keeps the same sides in the same order. The Pred rule with a fixed premise moves its
lists into the last product instead of copying them. The 96 disjunctive files of the
development set derive the same conclusions with the same estimated bytes and taxonomies,
and the 15 that attempt the rules make the same products and clauses at every doubling
of the work. The classifications take 0.80 to 0.91 times the base's
instructions on the six files counted, with the limit below off. The times on the loaded
laptop are not measurements, but they show the classification of ore_ont_14817 taking 97
against 192 s on one thread in the sweeps with diagnostic counters. The
[laptop record](../../benchmarks/el-classification/runs/2026-11-20-disjunctive-products-laptop-53a51148/record.json)
holds the counts, the sweeps and the scripts.

On one thread an attempt also ends when one product of its rules has more choices than
`Limits::dl_attempt_width`, 1,048,576 by default. The 12 attempts of the development set
that finish make products of at most 256 choices on one thread, and the 2,166 generated
ontologies of item 969 with a union of at most 3,645. ore_ont_14817 makes a product of
120 million choices after 0.5 million conclusions, and ore_ont_9663 one of 4.2 million
after 4 million, where the bound is 22.4 million. Their classifications on one thread on
the laptop take 25.6 and 51.1 G instructions against 584 and 700 G without the limit, with the same
taxonomies, and every other file of the two sweeps keeps its answer and its statistics.
The width of a product depends on the order in which contexts receive their premises. On
four and eight threads the finishing attempts make products of up to 22,500 choices, and
in three runs on four threads ore_ont_9663 made products of at most 22,707 to 923,521
choices and ore_ont_14817 of 1.3 to 5.1 million, so the width does not tell an attempt
that finishes from one that cannot, and a run on more threads has no limit on it. Unlike
the bound on conclusions, the limit therefore depends on the number of threads. A run on
one thread may fall back to the Horn rules' answer, as any attempt that does not finish
does, on an ontology where a run on four threads answers in full with the disjunctive
rules, and the classifier accepts this. No file of the development set and none of the
generated ontologies does so, since their widest products on one thread stay 4,096 and
288 times under the limit. On one thread the order is fixed, and the
widest product of ore_ont_9663 falls from 999 million choices on one thread to 1.3 million
on two and 22,707 in one run on four, with 355, 71 and 24 million choices made by the products'
steps, which item 1225 follows. A kept run whose product passes the limit starts again in
full, as past the bound on conclusions. A run that leaves out an inference too wide to make,
for this limit or for an at-most restriction with too many candidates, now falls back even when it has
no bound on its conclusions, where it answered as complete without the inference before.

On one thread on forge the six files of the laptop counts classify in 0.79 to 0.91 times
the base's time with the pruning alone, and with the width limit ore_ont_14817 and
ore_ont_9663 take 2.3 and 4.9 s against 57.4 and 74.3 s for the base. GO, which has no
disjunctive attempt, takes 0.99 times the base's time. On four threads the rounds of one
binary spread by up to 24% on those two files, so the forge run decides nothing there,
and the four other files take 0.88 to 0.96 times the base's time. The
[benchmark report](../../benchmarks/el-classification/RESULTS.md#the-disjunctive-attempt-and-the-universals-on-the-benchmark-host)
gives every file.

Item 1011 measured the bound beyond the first development set at `e45808db` on a Boat
worker. The runs cover the development set, the 82 files of the ORE 2015 DL final set
with an axiom outside the Horn fragment by the scan of `scripts/elk-compare/ore-dl.py`,
and disjoint copies of item 969's generated ontologies, with the held-out set left out.
The other 105 files of the final set reach no attempt. Of the 32 files whose
classification reaches an attempt, two attempts that the bound ends finish when it is
off. In one run on eight threads with the bound and the width limit off, ore_ont_2738,
with 45,619 classes, finishes after 39,437,397 conclusions, where its bound is 17,517,696,
and ore_ont_1603, with 349 classes, after 9,003,225, where the floor ends it. Across all
the runs with the bound off they finish after 39.4 to 40.2 million and 9.0 to 12.1
million conclusions, and in the eight-thread run the attempt of ore_ont_2738 makes
products of up to 41,209 choices. On one and four threads with the bound off and the
default width limit, both give the same taxonomy as with the bound, and finishing takes
the axioms left out from 13 to none and from 86 to 14. The floor is one count for the
whole signature, so the attempt on four disjoint copies of a generated ontology whose
attempt finishes after 535,722 conclusions on 11 classes passes it on one thread, and the
attempt on three copies passes it on four threads, although both finish with the bound
off.

In the same eight-thread run, ore_ont_9663, ore_ont_14817, ore_ont_5162, ore_ont_11695 and
ore_ont_4669 passed their memory budget after 6 to 17 million conclusions, below their
default bounds except for ore_ont_11695, whose default bound of 4,525,824 comes first, and
ore_ont_3215 passed it after more than 50 million. These points are far below the 38 to
791 million of the laptop when item 990 chose the bound, for a reason not yet known.
ore_ont_541 passed its budget after more than 268 million conclusions in 598 s. The last
checkpoint of ore_ont_11554, with 95 classes, was at 201,326,592 conclusions about 644 s
after its first, and the run reached its 900 s timeout without a final count.

A diagnostic build counted the stores' additions, the conclusions they found subsumed,
the clauses they deleted, the largest store and the products at 65,536 conclusions and
at every power of two and every point halfway between two powers after it. The comparison
takes the files whose default bound is above the floor, labels each by the outcome of its
attempt in the eight-thread run with the bound off, and reads each run at its first
checkpoint at or past 2,097,152 conclusions. The matrix ran each of these files three
times on one, four and eight threads. The files that finish ran with the bound off. The
others ran with a bound of 8,388,608, at which 52 of their 54 runs ended, and the other two
ended at their memory budget. ore_ont_2738 ran ten more times on two, four and eight
threads with a bound of 2,400,000. The share of the stored or subsumed conclusions that
the stores drop as subsumed separates the two groups within one, four and eight threads,
the numbers of threads that measured both. The files that finish drop 0.638 to 0.709 of
them on one thread, 0.409 to 0.696 on four and 0.390 to 0.678 on eight, and the files that
pass their budget drop at most 0.469, 0.319 and 0.287, so in these samples no one share
separates them on every number of threads. On four and eight threads ore_ont_2738 alone
sets the lower end of the files that finish. The other signals, read on the same two
cohorts, overlap. At 2,097,152 conclusions in the eight-thread run, the largest store,
counted as the length of its clause array with deleted entries included, holds 13,131 to
24,934 entries on the files that finish and 770 to 109,484 on the files that pass their
budget, and the work per store that holds clauses is 282 to 713 and 152 to 47,663. On one
thread the live clauses grow 1.46 times for ore_ont_3215 from the checkpoint at 2,097,152
to the one at 4,194,304 conclusions, and 1.35 to 1.52 times for the files that finish and
reach both checkpoints, since ore_ont_13103 finishes before the second. The bound
therefore keeps its form, and item 1011 follows a stopping rule that lets such attempts
finish. The
[benchmark report](../../benchmarks/el-classification/RESULTS.md#the-bound-on-the-disjunctive-attempt-beyond-the-development-set)
gives the measurements.

Item 869 found where the Horn rules with individuals spend their time on four files of
the ORE 2015 DL development set with 7,856 to 114,957 property assertions,
`ore_ont_4510`, `ore_ont_12901`, `ore_ont_14375` and `ore_ont_10951`. A diagnostic build
counted no witness on them, so their worlds are not the cost. All but 44 to 116 of their
conjunction contexts held an individual and were real. R3 made the conjunction of `b`
and a filler for each assertion `r(a, b)` under a universal restriction or the range of a
transitive property, and that context derived `b`'s closure again and then exchanged
everything with `b`. R3 and R5 at a real context now send the individual the other
members of the conjunction and link to the individual's own context, as
[a successor that holds an individual](#the-horn-rules-with-individuals) argues. In four
rounds of alternating order on `atlas` the four files classify in 0.38 to 0.49 times the
base's time on one thread and 0.47 to 0.62 times on four, `ore_ont_4510` in 406 against
945 ms on one thread, with 116 conjunction contexts against 42,249 and 6.1 against 19.2
million conclusions. The Horn rules then take 2.0 to 2.2 times the EL rules' time on one
thread, against 4.2 to 5.6 times before, and item 1025 follows that remainder. The Horn
normalization also passes over an assertion about an anonymous individual before it
opens a scope for it, which takes 136 to 251 ms off the index stage of the four files
whose 243,972 to 457,662 such axioms the reader leaves out. Item 1281 replaced that
refusal, and those files now classify by the EL rules. GO, ChEBI lite, the 298 ORE
2015 EL files and the files of the development set keep their taxonomies byte for byte
on one and eight threads, as the
[benchmark report](../../benchmarks/el-classification/RESULTS.md#conjunctions-with-an-individual)
records with the files that pass its limits on both builds. The flush of R3 and R5 keeps
what it gives its own context, so that the context takes each conclusion once, and counts
what it sends an individual against the run's bounds. R5 could still give a context one
link for each pair of a role and a target before a bound counted them, as it did before,
which item 1026 ends.

Item 1025 measured what the Horn rules with individuals still derived beyond the EL rules
on the four files, and most of it was not the Horn rules' exchange. The files are
Phenoscape knowledge bases whose property `BFO_0000052` is functional and has a range,
in a run with the Horn rules also through the domain of its inverse. The index gave each
assertion over it the context of the individual and the range as its successor, 13,547
contexts on `ore_ont_4510`, and each derived its individual and repeated the individual's
closure, under the EL rules as well. The index now gives the restriction of an assertion
the individual's own context and tells the individual the range, as
[the EL classifier](#the-owl-2-el-classifier) argues for individuals and
[the Horn rules with individuals](#the-horn-rules-with-individuals) describe for the Horn
run. In four rounds of alternating order on `atlas` the four files classify in 0.60 to
0.63 times the base's time on one thread and 0.72 to 0.92 times on four, `ore_ont_4510`
in 240 against 401 ms on one thread with 2.48 against 6.08 million conclusions, and the
EL rules alone classify them in 0.65 to 0.71 times and 0.63 to 0.85 times. The Horn rules
then take 1.8 to 2.0 times the EL rules' time on one thread, against 2.0 to 2.1 times on
the base in the same rounds. On four threads they take 1.5 to 2.0 times, against 1.4 to
1.7 times, since the EL rules gain more there. Six further files of the development set
with such assertions classify in 0.45 to 0.84 times the time on one thread,
`ore_ont_9654` in 3.1 against 5.4 s. On `ore_ont_4510` the Horn rules still derive 2.48
million conclusions against 1.15 million for the EL rules alone on one thread. A
diagnostic build on the laptop counted the difference as five subsumers that every
context takes from `owl:Thing`, 300 thousand conclusions, the two conclusions that tell a
successor it is real, 548 thousand, the states of the automata, 103 thousand, 218
thousand further repeats of existential restrictions and 40 thousand successors. A
prototype in which a successor learns that it is real from one conclusion in place of two took 1.4 to 1.9% off the four files on one thread and was not kept, as
[the experiments page](../../PERFORMANCE-EXPERIMENTS.md#reasoning) records.

Item 1026 bounds what R5 gives a context before the activation applies it. A flush merges
the successors of one at-most restriction and leaves the other restrictions and R3
pending, as [the Horn rules](#the-horn-rules) describe, so the activation's own list
holds the links of one restriction. `ore_ont_9855` then makes 15,774 conjunction
contexts against 15,866 and derives 20.8 against 21.1 million conclusions on one thread.
A sweep on the laptop classified GO, ChEBI lite, the 298 ORE 2015 EL files and the 207
files of the development set with the base and with both items on one and eight threads,
and the 994 pairs that both builds classified gave the same taxonomy bytes, as the
[benchmark report](../../benchmarks/el-classification/RESULTS.md#assertions-under-a-range)
records with the files that pass its limits. GO, `ore_ont_1370`, `ore_ont_16744` and
ChEBI lite, which derive the same conclusions on both builds, are 2.3, 1.6, 1.5 and 0.9%
slower on one thread on `atlas` in every round, and item 1028 follows that. Item 1025
also timed `ore_ont_9663` against the build before item 869 now that item 990 bounds its
attempt. Over sixteen processes a side on four threads the build with item 869 takes a
median of 8.75 against 8.17 s and is slower in 12 rounds, and on one thread 76.3 against
75.8 s with the same conclusions in each of four rounds. Almost all of the difference is
outside the Horn rules' final saturation, in time that holds the attempt of the
disjunctive rules, which item 869 does not change. Item 1027 follows it.

Item 1025's guarded R7 search and covered link rules reduce classification time
on the four assertion-heavy ORE files. In six rounds on `atlas`, commit
`8b311a59` against `48344bca` takes 0.88 to 0.91 times the time on one thread
and 0.77 to 0.82 times on four by the median paired ratio. The Horn rules
take 1.63 to 1.68 times the EL-only time on one thread and 1.52 to 1.54 times
on four. On one thread `ore_ont_4510` takes 207.5 against 235.3 ms and
derives 2.21 against 2.36 million conclusions. Its 116 conjunction contexts
hold only 2,228 of 758,645 subsumers, so their duplication accounts for little
of the remaining work. On the rebased classifier the generated and hand-written
cases, including contexts whose witness verdict the covered successor changes,
agree with HermiT. The two paths with and without the witness clause select
identical sets of named classes for worlds when evaluated against the same
saturated state. This holds across 369 HermiT-checked cases and a set of 968
generated cases on one and eight threads. The clause changes a context's
witness verdict in 39 and 36 of the HermiT-checked cases, respectively.
Item 1028 follows the
one-thread costs on GO and EL-only `ore_ont_10951`. The
[benchmark report](../../benchmarks/el-classification/RESULTS.md#guarded-horn-rules-with-individuals)
gives the stages, controls and evidence.

Item 1025 then measured where the Horn rules with individuals derive more than the EL
rules on `ore_ont_4510`. Of 898 thousand extra conclusions on one thread, 463 thousand
are realness notifications, 61 thousand are the at-most restriction that every context
reads from `owl:Thing`, 14 thousand are singular contexts, and most of the rest are
universal restrictions and repeated subsumers. The Horn rules now send realness only
where R7 can read it, as the [Horn rules with
individuals](#the-horn-rules-with-individuals) describe. On one thread `ore_ont_4510`
applies 1.76 against 2.04 million conclusions and a classification takes 4.5% fewer
instructions than a base built in the same state. On a Boat worker the four
assertion-heavy files classify in 0.95 to 0.97 times the base's time on one thread and
near the same time on four. The 206 development files that both builds classify give the
same taxonomies on one and four threads, and 600 generated Horn ontologies with nominals
and the 1,350 input ontologies among the classifier's test fixtures give the same
taxonomies on one and eight threads. A review then found that a chain composes links
without the realness of their source, which can reach the context only along another
link, and the first version dropped that realness when the other link's role was
uncounted. The index now sends realness along every role when a chain's result is a
counted role. A generated family of 300 such ontologies, on which the first version and
level 2 gave different taxonomies in 51 cases, gives the same taxonomies at every level
with the fix, and the four files keep their conclusions. A narrower propagation of
singular contexts measured no faster and was reverted. Item 1620 later reduced the extra subsumers. Item 1621 owns the remaining
realness timing and item 1720 owns the later subsumer panel. The [benchmark
report](../../benchmarks/el-classification/RESULTS.md#realness-in-the-horn-rules-with-individuals)
gives the attribution, the levels and the evidence.

Item 1620 attributed the remaining extra subsumers on the four assertion-heavy
ORE 2015 DL files. The comparison builds measured the added reductions using levels
5 to 8 of the former `SPARKLES_HORN_RULES` selector.
On `ore_ont_4510` on one thread, lifting `owl:Thing`'s direct at-most
restriction into `HornIx::top_atmost` (level 5) removes 60,990 subsumers,
reusing equivalent and covering `∃r.⊤` entries for range inverses (level 6)
removes 113,421 conclusions, dropping direct `b.exist` entries duplicated by
non-automaton `∀r⁻.e` rules (level 7) removes 37,616 repeated sends, and
skipping R3 sends to nominal successors covered by R4 or an earlier real flush
(level 8) removes 47,652 conclusions. Total conclusions on `ore_ont_4510` drop
from 1,690,752 to 1,431,073 (−15.4%, closing 47.7% of the Horn-over-EL gap),
and per-classification instructions drop by 7.6% to 9.3% across the four files
at level 8 against level 4 of the same binary. On Boat worker `bx_8s6zyqwr`,
the candidate classifies the four assertion-heavy files in 0.885 to 0.924 times
the base time on one thread and 0.911 to 0.963 times on four, cutting Horn/EL
one-thread saturation ratios from 2.19–2.66 to 1.99–2.23, and classifies six
further heavily affected development files in 0.764 to 0.921 times the base
time on one thread (faster in 6 of 6 rounds on every file). Parity holds byte
for byte across all 410 passing 5 GiB ORE 2015 DL development pairs (74 files
with fewer conclusions, none with more), `ore_ont_7192` at 13 GiB, GO, ChEBI
lite, 1,800 generated Horn pairs, 2,714 fixture pairs and 1,948 debug-assertion
runs. Item 1720 repeats the timings on `atlas`. The [benchmark
report](../../benchmarks/el-classification/RESULTS.md#subsumers-in-the-horn-rules-with-individuals)
gives the full attribution, per-lever A/Bs, instruction counts and parity
evidence.

Item 693 reduces the automata by which a run with the Horn rules unfolds its universal
and negative existential restrictions, as [the Horn rules](#the-horn-rules) describe. It
merges the states that accept the same words, drops a transition that a superproperty
covers and drops the transitions by properties that no link of the run can have.
The comparison used `SPARKLES_HORN_AUTOMATA` to select reductions. The default
applied all three. Six rounds of alternating order on the benchmark host compared the
build with the base and with itself without the reductions. Without their disjunctive
attempt the Horn rules classify ore_ont_14817 in 0.80 times the base's time on one
thread and 0.85 times on four, 2.0 against 2.5 s on one thread, and ore_ont_9663 in 0.75
times on both, 2.7 against 3.7 s, with peak resident sets of 713 against 808 MiB and 951
against 1,215 MiB. `ore_ont_9654` classifies in 0.25 times the base's time on one thread
and 0.41 times on four, with 9.6 against 45.9 million conclusions and 665 against 1,359
MiB, and `ore_ont_9855` in 0.64 and 0.67 times with 247 against 371 MiB. GO, ChEBI lite
and the files whose conclusions stay the same take 0.99 to 1.01 times the base's time on
one thread, and every taxonomy of the rounds is equal on the four sides. The default run
of the two Uberon files does not gain. Its bounded attempt of the disjunctive rules takes
nearly all of its 58 and 75 s on one thread and sets its peak resident set, and the run
is 2.5 and 1.8% slower on the build of the reductions in each of six rounds, although its
Horn saturation is 0.5 and 0.9 s shorter. A pinned process on the laptop executes the same
instructions in the attempt of ore_ont_14817 on the base and on the build with and
without the reductions, which suggests that the attempt does the same work there. On four threads
`ore_ont_8737` takes 1.03 to 1.04 times the base's time on the build with and without
the reductions, within the range of the base's own rounds. Item 1090 follows both, and
the [benchmark report](../../benchmarks/el-classification/RESULTS.md#reduced-automata)
holds every file. Item 712 applies the first two reductions in the unfolding of the
disjunctive rules as well. Item 693 keeps the remaining cost of the Horn rules on the two files, which
still derive 22.1 and 35.6 million conclusions against 16.5 and 10.8 million for the EL
rules alone.

Item 712 reduces the automata by which the disjunctive rules unfold their universal and
negative existential restrictions, with the first two reductions of the Horn rules, as
[reduced automata of the disjunctive rules](#reduced-automata-of-the-disjunctive-rules)
describes. On BioTop, ore_ont_12141 of the ORE 2015 DL sample, the 22 unfoldings of its 11
automata make 62 fresh classes and 77 transition axioms where they made 111 and 357, and
the attempt's `Stats::dl_work` on one thread falls from 136,117 to 66,200, with 42,242
stored clauses against 75,182. On `atlas`, twelve rounds in alternating order of one
binary with `SPARKLES_DL_AUTOMATA` at 0 and at 2 took BioTop's classification from 56.2 to
31.0 ms on one thread, a median paired ratio of 0.552 with every round between 0.550 and
0.556, and from 23.7 to 14.3 ms on four threads, 0.599 with rounds from 0.550 to 0.657.
The run's estimated bytes fall from 21.2 to 12.8 MB. Two other releases of BioTop among
the final files of the ORE sample, ore_ont_16847 and ore_ont_9024, halve their work in the
same way. Every taxonomy is equal at both levels on the 205 development files and the 183
final files that both classify and on the 875 fixtures of items 603, 897 and 712. Item 712
stays open for its aim of three times Konclude's speed, which a comparison on one host decides.

Item 712 also changes two costs of the disjunctive rules' clause store and products. The
buckets that the search for a subsuming clause reads, `Store::by_last` and
`Store::empty`, hold for each clause its id, a copy of its signature and a hint that it
is dead. On BioTop the search reads 7.8 entries for each new clause, and 93% of them
fail the signature test or are dead, 39% of all entries being dead. With the copies the
search skips those entries without reading the clause. The hint is set only on a dead
clause, by backward subsumption and by the retirement of a head, and the search still
checks the store's retirement state when the hint says live. Each entry grows from 4 to
16 bytes, which the store's byte count carries.

A backward retirement of more than 64 clauses prepares a bitmap up to the highest
clause ID it needs. The store admits the replacement while the previous bitmap is still live. A
successful insertion swaps in the bitmap and updates the equality count. A cancelled scan
drops its private buffer. A shorter retirement fits between two checkpoints and sets the
individual dead flags and posting hints directly.

Head postings are visible once the store appends their clause. If insertion stops while
staging the postings, readers skip the unpublished tail ID. The store charges the
retained clause and posting capacity. Before reusing the ID, the next insertion removes
the staged tails with cancellation checks and releases the clause.

The scans of an insertion count their reads on one meter, which checks the run's bounds
every 1,024 reads, and they charge nothing to the work bound. The forward search for a
subsuming clause, the backward search for the clauses to retire and the staging of the
postings all read through it. The work bound counts the conclusions a run derives, and
the rule that derived a clause has counted it before the store reads it, so the bound's
defaults keep the counts they were sized from. A charge of one unit for every 128 reads
of an insertion past its first 128 had raised the work of `ore_ont_5303` of the ORE 2015
DL set on one thread from the 739,258 units that its rules charge to 1,309,894. It had
also put the counting run of `ore_ont_1853` past its bound of 262,144, at 309,798 units
where its rules charge 160,273, so that the classification left its 92 disjunctive
axioms out. Without the charge both runs count the units of their rules alone and
classify in full.
The search for a stable subsumer that a rooted run makes before a derivation still
charges a unit for every 128 reads, since it stands in for a conclusion that the run
then neither derives nor counts.

A product whose lists each hold one premise, 68% of
BioTop's products, has one choice, and `fold_single` builds it in the base's own
vectors without the candidate vectors, recorded copies and step lists of the general
steps. It counts the same choices between checks of the run's bounds as the general
steps do. Its charge at entry is at least `size_of::<Side>()`, so a product without
literals still makes the nonzero reservation that checks the run's bounds. It takes only
products whose premises after the first hold at most `size_of::<Side>()` bytes of
literals. Its peak is then within the general steps' first admission of a candidate, and
a product whose later premises repeat many literals takes the general steps, which
remove repeats after every list. A union that repeats literals moves to buffers of its
length before the deriver stores it, as the general steps deliver it. The search
for a subsuming clause already runs before the store builds a clause, since item 1291,
and a quarter of BioTop's new clauses end there. On one thread on a Boat worker the two
changes leave BioTop's instructions 3.1% lower, ore_ont_6485's 5.7% lower and
ore_ont_5438's 2.9% lower. The buckets alone remove 2.1% of ore_ont_5438's instructions
and 4.2% of ore_ont_16680's, whose stores are large, and add 0.4% to BioTop's. On one
thread the taxonomies and Tier D work are equal on ten development files, and on four
threads the taxonomies are equal on eight, while the work of a parallel run varies.
The [benchmark report](../../benchmarks/el-classification/RESULTS.md#subsumption-buckets-and-single-premise-products)
gives the builds, the host and the thread count of each comparison. Boat timings are
approximate and decide nothing. The profile of the run that remains spends about a sixth of its time admitting
memory, since a run of the disjunctive rules serializes its admissions behind one lock,
which item 1650 follows. An Intel comparison of the two changes and a run of Konclude on
the same host decide the item.

The rule for a new universal no longer searches the context's universals for the same
role and filler. A context derives each universal once, since a role and a filler have
one node, and a repeat would only repeat work, because the successor rule deduplicates
the fillers it collects. A debug assertion keeps the premise, and it held in the test
suite and in debug classifications of GO, ore_ont_14817 and ore_ont_9663 on one and four
threads. A corpus sweep of the release builds with and without the search gave the same
results on the 1,010 pairs that both classified. On
one thread on forge ore_ont_14817 and ore_ont_9663 classify 2.1% and 2.4% faster, and GO
0.2% to 0.7% slower in each round, a median of 0.6 ms, which item 1234 follows.

Item 693 leaves out the universal restriction on `owl:Thing` of a range of a property that
chains reach when the told ranges of the links that end the property's paths already give
it, as [the Horn rules](#the-horn-rules) argue. The rule leaves out all 6 such universals
of ore_ont_14817 and 13 of the 16 of ore_ont_9663, which then derive 8.2% and 7.2% fewer
conclusions and take 7.4% and 6.5% fewer instructions per classification on the laptop.
On `atlas`, without their disjunctive attempt and against the same binary with every
universal kept, they classify in a median over five paired rounds of 0.942 and 0.955 times
the time on one thread and 0.927 and 0.960 times on four, with peak resident sets of 638 against 697 MiB and 910 against
959 MiB on one thread. GO has no such universal and takes the same time. The taxonomies
are equal on the 389 development and final-set files of the ORE 2015 DL sample that both
sides classify, and on 3,537 generated Horn ontologies, of which the 853 that leave a
universal out and that HermiT accepts give HermiT's taxonomy. `ore_ont_7646` now
classifies within 8 GiB on one thread with the attempt bounded at 1, with 219.2 million conclusions against 398.7
million. The [benchmark report](../../benchmarks/el-classification/RESULTS.md#range-universals-that-the-links-cover)
holds the rounds and the sweeps.

Item 693 then took the two candidates that its row left. The negative existential
restrictions that the automata unfold leave the table of existentials when the reduced
automaton keeps the word of one letter, as [the Horn rules](#the-horn-rules) argue. Every
unfolded restriction of GO, ore_ont_14817 and ore_ont_9663 does, 691, 1,129 and 1,567 of
them. On one thread on Boat worker `bx_hdzfcc8d` the three runs derive 4.1%, 7.7% and 7.1%
fewer conclusions and take 0.39%, 1.14% and 0.70% fewer instructions per classification
than the same binary with every entry kept. Five paired rounds on the worker are not below
1 in every round on any of the three files, so the worker shows no change in time. On the
benchmark host, an Intel Core i5-13500, five paired rounds on one performance core are below
1 in every round on all three files, with median ratios of 0.995, 0.990 and 0.992, so the
change is kept. The
taxonomies are the same on the three files on one, four and eight threads, on the 205 ORE
2015 DL development files that
both sides classify and on the 3,537 generated Horn ontologies of the range universals,
of which the 853 with a stored output of HermiT from that sweep give HermiT's taxonomy. The other candidate had a conjunction context
read the conclusions of its largest member instead of deriving them again. A count with
every entry kept found that the largest member's context holds 67%, 49% and 60% of the subsumers of the
conjunction contexts, which apply 6.6%, 67% and 69% of the conclusions. A context that
took those subsumers from its member would still apply each of them once, and it would
skip only the told subsumers and conjunctions of those subsumers. On the Uberon files
that is 2.45 and 4.88 million conclusions against 2.21 and 4.56 million messages from the
member, 1.2% and 1.0% of the conclusions before the cost of sending them between
contexts, and on GO 0.06%. A member could leave out the classes that no rule takes as a
premise, which in a conjunction context only give their told subsumers, and then the
bound is 0.6%, 4.2% and 5.2% of the conclusions, before that cost and that of the record
of which contexts read which member. That candidate was not built. The
[benchmark report](../../benchmarks/el-classification/RESULTS.md#unfolded-negative-existentials-out-of-the-table)
holds the counts.

Item 868 asked for a cheaper criterion for the witnesses of a run of the Horn rules with
individuals, whose worlds can find nothing. A diagnostic build counted the witnesses and
timed the worlds on the 207 files of the ORE 2015 DL development set on four threads on
the laptop, with a limit of 120 s. The reader refuses one file and two pass the limit.
Of the other 204, 27 have witnesses, 1 to 160 of them with 1 to 470 classes
classified again in a world. The time from their first witness to the end of the run,
which holds the worlds and the build's own counting, is 89 ms of the 2,839 ms that the 27
files classify in, and at most 17.4 ms on one file, `ore_ont_9151`. The item closed
without a change, since a criterion with an argument of its own would save less than
that.

Item 753 first let a run after an edit of class axioms
[keep the contexts](#incremental-native-dl-classification) of a run with the Horn rules
without individuals and of a run of the disjunctive rules that does not count, with the
answer of a run that starts again. The subsequent delivery adds eligible Horn runs with
individuals and unrooted disjunctive runs with counting. Rooted runs and the run after
a passed counting bound remain outside that reuse.

The bounded named-class read phase of items 588 and 622, and the availability route
of item 726, publish an immutable completed result beside the incremental saturation.
`GET /$/ontology/{ds}/classification` and the Rust, Python, Node.js and JVM read adapters
return availability, producer/source identity, consistency and bounded direct-parent,
equivalence, source/warning and exclusion pages without classifying on a miss. This phase
adds no implicit classification, materialization or explanation source.

Item 588 answers the general entity accessors and inferred axiom listings from the same
kept result. The `entity` read and `GET /$/ontology/{ds}/entity` take
`classification=kept`, and `Ontologies::kept_entity` is the typed read. The selector adds
a `classification` member beside the asserted accessors with the kept read's status, reason, result and
outcome, the class's status, and the first page of its direct parents, direct children
and named equivalents. The pages are null unless the class is present in an available
result. The entity report still opens and maps the asserted ontology on a cold read, and
the guarantee that a miss maps nothing applies to the kept lookup. The `axioms` read and
`GET /$/ontology/{ds}/axioms` take the same selector, and `Ontologies::kept_axioms` is the
typed read, which lists the axioms that the kept taxonomy infers. Each group of
several equivalent classes gives an `EquivalentClasses` axiom and each direct parent group
a `SubClassOf` axiom from the group's first class to the parent's first class, in the
order of `Taxonomy::axioms`, which `format=ofn` writes for a classification. A listing
walks the retained taxonomy in node order without copying its node or child lists, polls
the request's controls inside large groups, and builds only its page's rows. It charges
their estimated bytes to the request's memory limit and the server pool's grant before it
builds each one, and holds the charge while the answer lives. The server admits a kept
listing to its query memory pool, and a pool refusal keeps its own kind, so a busy pool is
`503` and a page past the whole pool is `507`. The kept selection's input key includes the
digest of the import targets when imports are read, so a remapped import at the same commit
neither selects nor reuses the earlier result. `about` keeps the axioms that
mention a class, so a class that is not the first of its group appears only in its group's
equivalence, and its `entity` status says whether the class is present. A miss classifies, maps and warms nothing and answers its status with null
axioms, totals and pages, and a restricted view or synthetic snapshot reports
`unsupportedScope` without observing the shared slot. The selector refuses `inferences`,
the listing also refuses `assertions` and `format=ofn`, kept pages take limits from 1 to
1,000, and a continuation is pinned by `resultId` and `at=commit:N`. The routes' answers to
a `GET` that names the selector are `Cache-Control: no-store`, including the refusals of
authentication, the rate limiter and the pool admission that come before the route. A
kept HTTP read stops when its client disconnects, and the listing polls the request's
controls while it scans the taxonomy, renders its rows and serializes the page. The reads cover named classes. The Workbench reads these entity reports and pages
through the emitted taxonomy axioms. Item 1380 tracks property and individual entailments
for the trees and frames. Item 1381 tracks explanation links for matching F24
justifications.

`Ontologies::at_snapshot` pins a handle to a snapshot that a read transaction or a
historical view holds. Every read of the handle answers at that snapshot without
resolving history again, so a pinned memory snapshot keeps answering after its commit
has left the history. The pinned snapshot counts as the commit that a kept continuation
or a materialized read names. A read refuses a pinned snapshot of another dataset or branch, or
of a separately opened copy of the dataset with the same persisted UUIDs, before it reads
a cache. The methods that take a state, `open_at`, `head_at`, `kept_entity_at_opened` and
`dl_query_opened`, refuse every snapshot other than the pinned one, even a view of the
same commit with other data, and an ontology opened from another. Through an unpinned
handle, `open_at` and `head_at` refuse a state of another dataset, branch or copy before
they read a cache, and the opened entries refuse an ontology opened from one. A request
whose `at` names another state is refused at every entry, and so are edits, entity removals,
classifications that write, diffs and entity searches. A classification or DL class query
pinned to a commit older than the head reuses that commit's kept result while the slot
holds it, and otherwise runs without replacing the head's. A pinned run checks again once
it holds the classifier's flight, so a head that was classified while it waited keeps its
result. The FFI's `FfiReadTxn::ontology_call`
answers through such a handle only the kept reads of `axioms` and `entity`,
`keptClassification`, the materialized `hierarchy`, `individuals` and `term` reads, and
the frame projection of `classify` without a target, and checks those selectors before
dispatch. The JVM's `keptClassification`,
`keptAxioms`, `keptEntity`, frame projection and materialized hierarchy, individual and
term reads answer a pinned `DatasetGraphSparkles` and an active read transaction at their
own commit, and the live dataset outside a transaction at the head or at
`OntologyRead.at`. A write transaction is refused before anything is flushed, since kept
and materialized state describe commits and not pending writes. Library tests in
`kept/tests.rs` cover misses that admit and map nothing, the pages and their bound, the
listing's order, filters and continuations against `Taxonomy::axioms`, the memory refusal,
restricted scopes, mismatches, a pinned snapshot after its commit was pruned, pins of another
dataset or branch or of a separately opened copy, conflicting selectors and same-commit
views at the explicit entries, pinned diffs and searches, a pinned classification beside
the head's kept result, a pinned classification and DL query that the head passes while
they wait for the flight, import remaps, pool refusal kinds, cancellation inside a large
group, a large child list and the rendering of a large equivalence, and the pinned FFI
variants. Route tests cover both selectors, their refusals and `no-store`, including
authentication and pool-admission refusals, strict selectors, and pool admission with its
`503` and `507`, and the JVM's `OntologyTest`
covers pinned views and read transactions after a later commit and the refusal in a write
transaction without a flush. The Python and Node.js bindings do not take the selector
and are item 1339.

### XML literal values (item 663)

OWL 2 §4.8 takes the lexical and value spaces of `rdf:XMLLiteral` from RDF Concepts
2004 §5.1, which maps exclusive canonical XML with comments one-to-one onto XML values
that are disjoint from strings and from every XML Schema value space. Item 663 kept
every namespace-well-formed spelling well-typed and compared spellings by their
canonical forms. Item 1743 made the lexical space the strict one, since the RDF/XML
reader now writes `rdf:parseType="Literal"` content in its canonical form, as the F21
[decisions](../F21-ontology-api.md#decisions-and-departures-from-the-design) explain. `sparkles_owl::datatypes::xml_literal_value` gives the value of a well-typed
spelling as the spelling itself, and it still computes the exclusive canonical form of
other namespace-well-formed content. `"<a></a>"` is well-typed, `"<a/>"` is ill-typed,
and a leading line break makes another value.

A canonical form is computed only up to four times its spelling's bytes plus 1,024
bytes, since declarations that the source shares through an ancestor are repeated on
each element that uses them. `rdf:parseType="Literal"` content past that bound keeps the
reader's upstream spelling and is ill-typed. A spelling that declares a relative
namespace URI has no canonical form and is ill-typed too. The scratch bound of a literal check that the coverage pass admits now
covers the canonical form and its working state, which raises the bound of an XML
literal to about twelve times its spelling's bytes plus state for each tag and
attribute. That memory buys exact comparison of XML values.

Both classifiers compare XML values by their canonical forms. The EL lattice has an XML
value beside the datatype `rdf:XMLLiteral`, so a one-literal enumeration of an XML
literal meets the datatype, and two different XML values, or an XML value and a string,
have an empty meet. The datatype checker of the disjunctive rules represents an XML
value in its ranges' included and excluded values and counts the datatype as infinite,
so cardinalities and functional data properties count XML values. An axiom with an
accepted XML literal is no longer used in part on that account. Unit tests cover every
canonical rule against the fetched recommendations, the agreement of the canonicalizer
with the recognizer of canonical spellings, the idempotence of the form, the size bound
and the WebOnt-miscellaneous 202 to 204 spellings. Integration tests show that a
functional data property with two spellings of one XML value is consistent and with two
different values is not, in the EL-only and the default runs.

### Kept property and individual entailments (item 1380)

A kept result now holds, beside its class taxonomy, the named object and data property
hierarchies of the run and, for a result of classification with assertions (item 590),
the direct named types of each named individual. `Saturation::visit_property_hierarchy`
streams each named property's named superproperties from the role table, and
`Saturation::visit_realization` streams the individuals' types, both without copying a
name. The kept path captures both from the saturation that produced the class taxonomy
before it publishes the result, and never reads the live saturation for them again.

The capture counts the streamed rows before it allocates anything, and admits every
buffer it then allocates on the run's working memory first, with the realization's
query scratch, which the saturation's description estimate bounds. A hierarchy of more
than 100,000 properties of one kind or 4,000,000 superproperty entries, or a realization
of more than 1,000,000 individuals or 16,000,000 type entries, is left out and reported
as `tooLarge`. Each reduction to direct edges counts its steps against 64,000,000 and
polls the request's cancellation and deadline, so a part that cannot finish within them
is left out as `tooLarge` or `unavailable`. A refused admission leaves the part
`unavailable`. Each of these keeps the class taxonomy. What the capture keeps stays
charged on the working memory until the result's retention takes the charge over, so
no moment leaves it uncharged. Counting first means the capture streams the rows
three times, to count them, to copy the names and to read the types, so it trades
the CPU of reading each individual's named subsumers three times for admitting every
buffer before it exists.

The properties are those the role table holds that the ontology types as object or
data properties, and every property the ontology declares or types so, so that a
property no axiom relates is a root of its hierarchy and counts in its metadata. Each
hierarchy is reduced to groups of equivalent properties with their direct parents and
children. The reduction visits a group's supergroups closest first and marks the
supergroups above each direct parent, so it never compares two supergroups pairwise.
The types of an individual are reduced to the most specific class taxonomy nodes by
marking each type's ancestors once. A named class equivalent to `owl:Thing` makes the
top node a type, named by that class, and only the built-in `owl:Thing` alone is left
out. A members index maps each node to its individuals, so every class of an
equivalence group reads the same members. The result keeps the names once, with flat
index lists, and the entailments' bytes join its auxiliary retention, which the 1 GiB
cap covers with the taxonomy. This is the memory traded for reading property trees and
individual types without classifying again, and it grows with the number of
properties, individuals and direct types.

Every listed property subsumption is entailed, since the role table closes the told
subproperty, equivalence and inverse axioms. The table is that told closure, which the
result's `entailments.propertyBasis` names as `roleClosure`, so a subsumption that only
follows from a property's emptiness through an unsatisfiable domain or range, or from a
chain through a reflexive property, can be missing. Properties the table puts under the
bottom property are marked `empty`.

`GET /$/ontology/{ds}/classification` and the wire operation `keptClassification` take
the new parts `objectRoots`, `objectParents`, `objectChildren`, `objectEquivalents`,
their `data` forms, `types` and `members`, which page one immutable result like the
class parts do, at the selected authorized revision, with the same result pin,
continuation rule, labels and limits. `types` and `members` need `assertions=true`. The
result metadata lists the new capabilities that the result holds and reports each part
as `available`, `unavailable`, `tooLarge` or `notRequested`, with its counts. A part the
result does not hold is refused with `422` and the code `entailments-unavailable`, on the
first page as on a continuation, instead of answering an empty page. The property and
individual parts answer no class `entity` status, which the class parts and `members`
keep. A result reloaded from an `SPKCLSF` version 1 file keeps its class taxonomy only
and reports the entailments unavailable. A classification of the same commit reuses that
result, so the entailments return once the slot holds a result of a later commit. Unit
tests cover the group and edge reduction, declared properties without axioms, a long
chain within its admission, and the step bound, controls and refused admission, and
handle tests cover both hierarchies, direct types, a class equivalent to `owl:Thing`,
members, selector validation, the refusal after a reload and a stale result pin.

### Diagonal role atoms in Tier D

Item 1285 adds positive and negative self restrictions and reflexive roles to the
disjunctive and rooted rules. The diagonal has one representation at each term, so
equality, the clause order and successor transport share its identity. The preflight
reads active axioms only, and edits that change self restrictions still rebuild their
contexts under item 1258.

Of the 44 fixtures whose self restrictions triggered the original refusal, the
classifier returns HermiT's taxonomy on 26 with default limits, 27 with the rooted
option, 31 with counting, and 32 with both options. All 176 runs keep the same
named-class signatures as HermiT and return only entailed subsumptions. They keep
every subsumption the baseline returned. Runs with incomplete coverage report the
excluded axioms. The fixture `sriq-029` leaves none out with counting, with
or without the rooted option.

On the ORE 2015 DL development and final inputs, `ore_ont_12107` takes all axioms and
gives HermiT's taxonomy with counting and an explicit work limit of 8,388,608. It derives
1,434,960 conclusions on one thread. With stock limits it falls back with 14 excluded
axioms, which item 1451 follows. The data gate on `ore_ont_4827` leaves 12 axioms out and
its taxonomy misses seven HermiT edges. Every reported subsumption of that file is
entailed.

Item 1450 counts the current element as its own neighbour, as
[the disjunctive rules](#the-disjunctive-rules) describe. Counted runs with loops no
longer retry without their self and reflexive axioms, except a run without the root that
also has a minimum of two or more anywhere, which gets disjoint witness classes. That encoding assumes no holder is
its own neighbour, and a centre with two looped leaves under `≥2 r` and `≤2 r` is a
countermodel to it, so such a run keeps the fallback and item 1555 follows it. The
at-most rule keeps every pair equality among the current element and its other
neighbours, so a loop and two different witnesses under `≤2` leave both merges open.

On the 44 fixtures of item 1285's census, the classifier gives HermiT's taxonomy on 31
with counting and on 32 with counting and the rooted option, as before. The fixtures
`sriq-006` and `sriq-014` now take every axiom in both counting modes, so the axioms
left out fall from 101 to 98 with counting and from 106 to 103 with both options. All
176 fixture runs keep the earlier subsumptions and return only entailed ones. Every run
that reports a complete answer gives HermiT's taxonomy on one thread, on four threads
and with the rooted equality blocking turned off. The ORE inputs are unchanged.
`ore_ont_12107` leaves out 14 axioms with stock limits and gives HermiT's taxonomy with
counting and a work limit of 8,388,608 after 1,434,960 conclusions, and `ore_ont_4827`
leaves out 12 axioms and misses seven HermiT edges. The diagonal tests of `dl_self`
agree with HermiT in both counting modes. Their cases at named individuals and at
successor terms of individuals also pass through the nominal and successor contexts, so
unit tests of the rooted rules cover the maximum at a ground holder in each arrival
order, the qualified diagonal at a successor term of a constant and its crossing of a
mixed equality.

Item 1555 replaces that fallback and resolves item 1607. A run without the root that
counts a loop and has a minimum of two or more normalizes again with the encoding of a
rooted run. Each such minimum gets a holder of its own whose witness terms differ under
it, so no condition relates the witnesses of different holders and a witness may be its
own holder. That attempt disables number-order rewrites, although the discarded first pass
still applies the order and can shift expression IDs and derived work.
When the holder-conditional attempt passes the bound on derived conclusions, the run
retries without holder-conditional witnesses before dropping counting. If OWL 2 EL took no
self or reflexive axiom, the retry uses globally disjoint witness classes, leaves the self
and reflexive axioms outside OWL 2 EL out and reported. The historical comparison with
`Limits::dl_steps` disabled retained the one-thread schedule retry after a parallel
attempt. If OWL 2 EL already took a self or reflexive axiom, disjunctive normalization
declines the disjoint-witness
route and the classifier falls back to the Horn rules while keeping that EL axiom. On the
640 fixtures of item 603 with counting, 25 fixtures leave fewer axioms out and 24 of them
take every axiom. The runs that take every axiom rise from 416 to 440, the axioms left
out fall from 607 to 532, and the runs that give HermiT's taxonomy rise from 599 to 604.
Every run returns only entailed subsumptions and every complete answer is HermiT's
taxonomy, on one and four threads, with both expansion strategies and with and without
the number order. Runs without counting are unchanged.

The two fixtures of item 1607 now take every axiom with counting. `sriq-019` has `C0`,
`C3` and `C4` unsatisfiable, and `sriq-033` has `C4` equivalent to `owl:Thing`, each
with a decided consistency and no incomplete class, as HermiT has them. `sriq-010` takes
every axiom with a raised bound but needs 526,240 conclusions, past the default bound of
262,144. It therefore falls back to the witness classes and gives its earlier answer after
about 385 ms instead of about 10 ms in approximate development measurements on Boat
`bx_6924hp6p`, which item 1670 follows. The five ORE 2015 DL development files with self
restrictions or reflexive properties give the same answers as before. The working
measurements appear in the [classification results](../../benchmarks/el-classification/RESULTS.md#per-holder-witness-inequalities-beside-counted-loops).

### Item 1520 ordinary counting rule dispatch

The Tier D index groups original row IDs by the role required by each maximum,
lazy cardinality clause and qualification rule. A role premise selects the
buckets for its superroles, including itself. A synthetic qualified role selects
its own bucket. A qualification rule is posted under the inverse of its base
role, the role the ordinary edge test uses.

The dispatcher streams candidate rows in their original order and the rule
applies its existing eligibility tests to each candidate. The tables take space
linear in the rule count and the populated buckets. Construction pre-admits
their allocations and polls for cancellation. Small tables, dense matches and
memory refusals use the original scan. Filler, guard and first-predecessor joins
use the tables they already read. [Item 1535](#item-1535-rooted-counting-rule-dispatch)
extends the lookup to rooted tables of at least 128 rows.

### Item 1535 rooted counting rule dispatch

Rooted qualifier rows are posted under their own role, since the rooted rule tests
whether the premise's role lies below the qualifier's role. Rooted maximum rows are
read through the role postings of item 1520 and through postings by holder. The
rooted maximum rule tests whether the premise's role in one of its directions lies
below the row's required role. A role premise therefore visits, in ascending order
and once each, the rows whose required role lies above either of its directions, and
a ground atom premise visits the rows of its holder. Each candidate keeps the
original tests. The rooted loops charge one read for every row of a table, so the
dispatch charges the rows it skips in blocks of reads before the next candidate and
after the last one, and charges each candidate's own read as the scan does. The work
count and the work-limit checks fall at the same reads as in the full scan, so a run
bounded by work stops at the same read. This covers work charging only. Admitted
postings stay in memory for the run and the time to reach a check can change, so a
memory cap or a deadline can stop a run at a different point.

The rooted rules read a table through its index only when the table has at least 128
rows. A rooted run whose qualifier, maximum and lazy tables are all shorter builds
no dispatch tables, so it allocates nothing and keeps every scan, including the
ordinary lookups of item 1520. When one table reaches 128 rows, the run reserves
memory for all of its postings and, once the reservation succeeds, builds the
ordinary postings of item 1520 for the maximum, lazy and qualifier tables, the
shorter tables included, skipping tables of four rows or fewer. A refused
reservation or a table with too many keys leaves every table on the scan. The
density check runs later, at each lookup, so a lookup whose superroles meet too many
buckets or rows scans the table although its postings were built. A shorter rooted
table is still scanned by its rooted lookup, while its ordinary lookup can use those
postings. The postings of a longer table take space linear in its rows, are admitted
against the memory budget before they are built, and leave the scan in place when
the budget refuses them. Because skipped rows are still charged, an index saves only
the row tests that it skips, and short tables cannot repay the lookup.

A probe of the counting index found no rooted table of more than one row in the
measured unpadded inputs. These were the 1,352 fixture inputs of the classifier's
tests and 19 ORE 2015 DL development files, in both expansions. Row counts at the
rooted loops found the same for the 5,623 of the 6,000 generated at-most and
qualified inputs of item 1229 that parse, on one and four threads in both
expansions. The development files with long counting tables run without the root, so
the threshold leaves every measured unpadded input on the scan. Rejected row visits
divided by 16 come to an estimated 0.42% of the reported DL work on the generated
at-most set and 0.9% on the qualified set. The estimate compares scale and does not
measure where the time goes.

Release builds of the ungated dispatch in `bd0d69b6` and of the base agreed on 177
inputs, 158 fixtures and the 19 development files, with one and four workers in both
expansions. They matched in the answer, the completeness flags, DL work, stored
clauses and rooted spend. Nine four-worker runs of incomplete development files
differed in total conclusions, with equal taxonomies and no DL work on either arm.
Total conclusions of four-worker fallbacks also vary between repetitions of one
binary, as item 1520 found on `ore_ont_14817`, so the comparison shows equal DL work
but not equal total work for those runs. Of the 24,000 generated configurations,
22,492 gave answers that also matched in conclusions, and the other 1,508 failed to
parse on both arms. The release build of `dd48ee5f`, which added the threshold,
matched the base on the same 158 fixtures with one and four workers in both
expansions and on the 24,000 generated configurations, including total conclusions.
A unit test compares the dispatch with the same build forced to scan, on one thread,
on completed runs and under a sweep of work bounds. The sweep must stop some run on
the read of a skipped row rather than of a candidate or on entry after an earlier
stop. Both arms of that test hold the same optional allocations, so it does not
compare outcomes under a tight memory cap. Two further tests check the charge for
skipped rows against the scan's read by read, and the indexed traversal of a table
against its full scan, including a stop on a candidate row after a gap.

Generated inputs padded with unrelated qualified at-most restrictions measured where
the index pays, in three alternating rounds of 50 inputs on a Boat worker. Without
the threshold, the dispatch took 0.83 to 1.11 of the base time at 49 rows, with no
consistent difference, and less time in every round from 129 to 513 rows, at 0.80 to
0.99 of the base time. At 1,025 rows the rounds were mixed, at 0.90, 1.04 and 0.94.
The harness times whole classifications, so it does not show what made those rounds
mixed. With the threshold, the release build of `edc18e65` ran two passes of three
rounds on the same inputs. At 129 rows it took 0.83 to 1.00 of the base time, below
1 in all six rounds, and at 257 rows 0.81 to 1.02, below 1 in five of the six. At
one row and 49 rows it took 0.89 to 1.05 with no consistent difference. Against the
release build of `dd48ee5f`, which charged a candidate together with the gap before
it, the same passes gave 0.84 to 1.21, and no size fell on one side of 1 in all six
rounds. In the first pass the one-row runs, which take the same scan path in both
builds, were above 1 in all three rounds, so these timings cannot size the cost of
the extra stop poll. Every round's answers matched on all 50 inputs. These timings
are approximate, and their spread between rounds reached about 20%. The unit test
checks that padded inputs below the threshold never leave the scan and that inputs
at the threshold do. Its count includes the empty candidate list of a premise with
no ground direction, and the timing harness does not record which lookups read a
posting.

### The OWL 2 EL classifier

**The calculus.** `sparkles_owl::classify` follows the consequence-based calculus of
ELK (Kazakov, Krötzsch and Simančík, JAR 2014), written from the paper. Class
expressions are interned once, with intersections made binary. A context stands for an
instance of its root expression and holds the root's subsumers, the backward links from
contexts with an existential restriction it fills, the forward links that property
chains need and the role loops of `ObjectHasSelf` and reflexive properties. Each rule
reads the state of the context it runs in and sends conclusions to other contexts as
messages. Each worker takes root contexts in chunks from a shared cursor, activates up
to 1,024 of them in a round and then processes the contexts that its messages woke, in
the order they woke, before it takes more roots. A context is processed by one worker at
a time, and workers count their conclusions and memory locally and add them to the
shared totals in batches. Property chains are binarized, and transitivity is the
chain of a property with itself. A range is pushed into the filler of each existential
restriction on the property, which is complete under the range restriction of OWL 2 EL
(Profiles §2.2.6). A restriction to an individual that an assertion tells is the
exception, which the paragraph on individuals below describes. A chain that breaks the
range restriction is left out. A context with a role loop takes the role's range, and the
index registers every range as a positive occurrence, so the existentials and data
restrictions of a range that only a loop reaches have their successors and told
subsumers (item 1262). The taxonomy groups
the classes by mutual subsumption and computes direct superclasses by transitive
reduction, by greedy minimization or, for a class with more than 32 direct superclasses,
by marking the classes above each candidate. The subsumers, the equivalence classes and
the direct superclasses are computed in parallel chunks from the saturated contexts
alone, with the classes numbered in IRI order, so the taxonomy is the same for every
number of threads. The classes are gathered in parallel chunks and put in IRI order by a
parallel sample sort, the nodes are numbered in one pass and filled in parallel chunks,
and the lookup from a class to its node is a table in IRI order that a binary search
reads, in place of a hash map. The IRIs are distinct, so every number of threads gives
one order (roadmap item 646).

**Normalization and messages on several threads.** A run of 16,384 axioms or more on
several threads normalizes chunks of the axioms in parallel, each into an interner of
its own that keeps an intersection whole until the operands have their final ids. The
chunks then merge in order into the run's interner, so that each name and expression
gets the id a normalization on one thread gives it, the binary intersections are folded
from the final ids and every thread count gives the same ids and taxonomy (roadmap
item 644). A run whose chunks meet data ranges or literals, whose ids sit inside their
values, normalizes on one thread. Each IRI is hashed once, held once in a table that
keeps its hash, and a class's or an individual's expression is found by its id in an
array (item 647). On several threads a worker buffers the messages it sends to other
contexts and delivers them grouped by destination with a radix sort, taking each
destination's lock once per batch, when the buffer fills, when another worker is idle
and before it waits, and a long activation shares the contexts it woke with idle
workers as it goes (item 645). The count of pending work is the shared queue's entries
plus the busy workers, so a context marked active costs no shared counter. A context's
subsumers stay a list of up to 12 members, searched eight at a time, before they become
a hash set (item 648). The rules are compiled twice, and a run whose index has no
individuals, universal roles, nominal self restrictions or functional data roles uses
the copy without their checks (item 665).

`Saturation` keeps the contexts over axioms that the caller keeps, reads them in place
on every run and takes the axioms added and removed since the last run. `Classifier`
keeps a copy of the axioms on top of it, for callers that add and remove axioms one at a
time. The classes of the signature come from the run's normalization, which marks each
class it interns, and a signature walk covers only the axioms that the normalization
leaves out. The index holds one record per expression, with the told subsumers, the
conjunctions and the existential restrictions that use the expression as spans of flat
arrays.

**Scope of the reasoning.** The classifier covers OWL 2 EL, apart from the literals,
datatypes and chains this paragraph names last. Besides `owl:Thing`,
`owl:Nothing`, intersections, existential restrictions, equivalences, disjointness, the
object and data property hierarchies, chains, transitive and reflexive properties,
domains, ranges and `ObjectHasSelf`, it reasons with individuals in class expressions
and assertions, the datatypes, literals and data ranges of the profile, functional data
properties, data property ranges, datatype definitions, keys, negative property
assertions and the top and bottom properties, with the rules of EL++ (Baader, Brandt and
Lutz, IJCAI 2005 and OWLED 2008) written from the papers. Item 587 added them, as the
next three paragraphs describe. The profile checker validates XML literal namespace
conformance while retaining noncanonical spellings. Full canonical lexical acceptance
and canonical value comparison remain in item 663. A literal or a datatype that the classifier cannot
compare, which is an XML literal, an ill-typed literal or a datatype outside the OWL 2
datatype map, is an atom that only equals itself, and its
axiom is reported as used in part. So is a property chain through the top object
property, whose links the classifier does not compose. An axiom with an expression
nested more than 256 deep takes no part, since no stand-in for a left-out expression is
sound on both sides of a subsumption. Axioms outside OWL 2 EL that the Horn rules do not
take are left out and reported with the rule the EL check names. Annotations and annotation axioms carry no logical
content. A classification can include the store's assertions, which makes it a
consistency check of the individuals.

**Individuals.** A context stands for an instance of its root, and its conclusions hold
wherever the root has an instance. Named individuals, `owl:Thing` and every context they
reach through existential links have an instance in every model, and these contexts are
real. A context that derives `{a}` registers with `a`'s context and
takes every subsumer `a` has and gets later. A real context that derives `{a}` also gives
`a` every subsumer it has, which merges the two. A link by `r` from a context with `{a}`
to one with `{a}` is a loop by `r`, a loop meets the range of its role, and a link by a
role under the bottom property derives `owl:Nothing`. A restriction `∃r.{b}` that is told
of an individual, which a property assertion `r(a, b)` is, puts `b` in the range of `r`,
since `a` has an instance in every model. The index tells `b` the range and gives the
restriction `b`'s own context as its successor, wherever the restriction occurs, where
the context of `{b}` with the range would derive `b` and repeat everything `b` holds
(item 1025). A restriction `∃r.{b}` that only classes hold keeps the context of `{b}`
with the range, since `b` is in the range only where one of those classes has an
instance. What a context that is not real
knows of `a` holds only where its root has an instance. This is the reachability
condition of the completion rule CR6 of EL++, which Kazakov, Krötzsch and Simančík (KR
2012) show breaks goal-directed EL procedures. After the saturation, a context that is not
real, derives an individual and has a subsumer other than an intersection that the
individual lacks is a witness. A class whose instances reach no witness is classified
completely by the saturation, since merging a context with an individual whose
subsumers it already has changes no subsumer, link or loop of any context. Each named
class whose context reaches a witness through links is classified again in a world of
its own. A world is a copy-on-write layer over the saturated contexts in which the class
has an instance and every context it reaches is real. It keeps only the conclusions that
the saturated state lacks, runs on one thread and reaches the same fixpoint in any
order, and the worlds of different classes run in parallel. The classifier marks the
real contexts, in a second round of the saturation, and looks for witnesses only when a
context other than an individual's own derived the individual or the ontology has
individuals and keys or a universal role. Other ontologies, which include every one
without individuals, skip these steps and pay only for the rules of the first round. A
world is also where item 603's case
analysis can assume a disjunct over the same shared state, and the classes it needs come
from the same closure over links.

**Data.** The datatypes of OWL 2 EL form chains under `rdfs:Literal`, from `owl:real`
down to `xsd:nonNegativeInteger`, from `rdf:PlainLiteral` down to `xsd:NCName`, and
`xsd:dateTime` over `xsd:dateTimeStamp`, while `xsd:anyURI`, `xsd:hexBinary`,
`xsd:base64Binary` and `rdf:XMLLiteral` stand alone, and datatypes on different chains
have disjoint value spaces. Every value space is infinite, so a data range of the profile
is empty, one datatype or one value, and the classifier keeps it as an element of that
lattice. Integer, decimal and rational literals have exact canonical rational values
with arbitrary-precision numerators and denominators. Equivalent spellings and reduced
fractions compare and hash equally, including beyond 128 bits. Integer and decimal
datatype membership uses the canonical value. Other comparable values are a string,
a string with a lower-case language tag, decoded binary data, or for a date-time its
instant with its offset, since two date-times with different offsets are different
values (Structural Specification §4.7). Data values have no successors, so a data
restriction needs no context. The index gives a positive `∃d.E` the told subsumer
`owl:Nothing` when `E` meets an empty range of `d`, and every negative `∃g.F` with `d`
under `g` whose range `F` holds the value. A context keeps the meet of the ranges of its
data successors under each functional data property, and derives `owl:Nothing` when it
is empty and the negative restrictions it meets otherwise. The top data property links
every individual to every literal.

**Keys and negative assertions.** `NegativeObjectPropertyAssertion(p a b)` is `{a} ⊓
∃p.{b} ⊑ ⊥`, and the data form is `{a} ⊓ ∃d.{v} ⊑ ⊥`, which the rules above complete.
Keys (Structural Specification §9.5) apply between rounds of the saturation. Two named
instances of a key's class that share a named individual for each of its object
properties and a value for each of its data properties become one, and the saturation
resumes until no key merge and no fact of a universal role is new. Worlds apply them
too.

**Incremental runs.** The classifier keeps its contexts between runs. A run after
additions and removals clears the contexts that derived the left side of a changed
subsumption or part of it, the contexts whose links a changed existential restriction
can use, and every context that links to a cleared one, and saturates those again. The
other contexts drop their links from cleared contexts and keep what they take from the
index, which is rebuilt from the axioms on every run. A negative existential restriction
that an edit adds or removes has its filler among the changed parts, so every context
that takes it from the index is cleared, and a kept context renumbers the disjointness
sets it meets only when the run's sets differ from the last run's (item 1256).

An eligible edit that only adds OWL 2 EL axioms to a run whose contexts converged under the
OWL 2 EL rules clears no context, since those rules are monotone and every conclusion a
kept context holds stays valid. The run compares the rules of the last index with the
new one, or reads them from the index patch, and seeds only the kept contexts that the
new rules reach with the conclusions those rules give, which the saturation then
completes. This differential saturation covers added subsumptions, conjunctions and
existential restrictions, disjointness, and additions to the property hierarchy, chains,
transitivity, reflexivity, ranges, nominals and keys, when every
chain still meets the range restriction of OWL 2 EL Profiles §2.2.6. The run admits
its comparison, its seeding plan and the growth of the kept contexts on the memory
budget before it allocates them. A removal, an added axiom outside OWL 2 EL, a self
restriction addition, a chain
that breaks the range restriction, a new index that lacks a rule of the last one, or a
seeding that the memory budget refuses takes the invalidation above or starts the run
again. Outside differential saturation, a change to the property hierarchy, chains,
reflexivity or ranges saturates everything again, and so does a change to an axiom
with an individual, a data property, a datatype, a key or a self restriction.
So does any change after a run that marked the real contexts, which
merges, worlds, keys and the facts of universal roles tie together in ways the
invalidation does not follow, and a
run after a run that stopped before its saturation ended. A run that stops later keeps
its saturated contexts. Property tests check that an incremental run after random
additions and removals gives the taxonomy of a full run.

A self restriction starts the run again because a context can have a loop by a role
without holding the self restriction whose subsumer the loop gives. A loop also comes
from a self restriction on a subrole, a reflexive role or a chain, so the invalidation
cannot find the contexts that a changed self restriction reaches by the expressions they
hold. Until item 1258, an added `ObjectHasSelf(s) ⊑ C` beside `r ⊑ s` and
`owl:Thing ⊑ ObjectHasSelf(r)` cleared no context and left out `owl:Thing ⊑ C`.

This reuse applies to eligible EL edits. Normalization with Horn or disjunctive axioms
currently clears the contexts and marks the run entangled, so a later edited source
rebuilds those runs, unless the run is one that
[keeps its contexts](#incremental-native-dl-classification). Reusing the completed
result at the same commit is separate from incremental maintenance.

**Bounds.** A run stops at its deadline, at a cancellation and when the estimated memory
passes the budget. The deadline and the cancellation are checked while the axioms are
normalized, while the property closure is built, between the stages and while the
taxonomy is built, as well as during the saturation and in the worlds. The estimate
counts the classifier's copy of the axioms, the normalized axioms, the index with
the property closure, which stops as soon as it passes the budget, the context slots and
roots, the stored conclusions, the messages waiting in the contexts' to-do lists and
the taxonomy with its links, which the budget checks before the taxonomy is built and
again before the links are stored. The worlds count their copies, stored conclusions and
waiting messages while they run, and the subsumers they keep once they end. The chunks
of a parallel normalization count their interners and axioms with room for what their
merge adds, the merge counts what it adds past that room, and a run whose chunks pass
the budget or a refused grant normalizes on one thread instead. The memory pool is
charged for the growth of the peak, once, from the normalization on. A refused
estimate can raise the reported peak. Only successful grants count toward the
coverage that later phases reuse.
Numeric parsing and reduction poll cancellation and deadlines and admit construction
scratch before allocation. Large canonical values share immutable limbs whose live
storage remains counted until the last alias drops. Index copies, functional-data
groups and key scratch admit overlapping storage before growth. A numeric memory,
cancellation or deadline refusal stays a typed classification error through the Horn
and DL paths. It does not turn the value into an opaque atom or a completed fallback.
Standalone XML lexical validation scratch is uncharged.
A counting allocator measured each run's peak heap within 15% of the estimate on GO,
ChEBI lite and the largest ORE 2015 EL ontologies. A run that stops before its saturation ends
drops its contexts, since the next run starts again. In the handle the threads come from the
algorithm pool, and memory comes from the local limit and the request's grant or pool.
A live result and a kept saturation own separate credit. The dataset's retained branch
backs cached classifications when configured. Otherwise the shared work pool covers the
cache. A run past the memory budget answers `507` with `budget: "memory"`.

**Surfaces.** `Ontologies::classify` and `OntologyScope::classify` classify an open
ontology. `POST /$/ontology/{ds}/classify`, the `classify` operation of the shared JSON
surface, `sparkles ontology classify` and the Python, Node.js and JVM bindings run it. An
inferred read is refused, since a classification reads the asserted axioms. The dataset
keeps its last classification of an ontology for callers who read every graph across four
independent `(assertions, el_only)` slots keyed by the graphs, imports and mode.
`GET /$/ontology/{ds}/classification` accepts `assertions` and `elOnly` (both default to
`false`), while `GET /$/ontology/{ds}/axioms?classification=kept` refuses
`assertions=true`. A compatible classification at the
same commit answers from the retained result. At a later commit eligible EL additions
and removals, including edits involving individuals, nominals, keys, merges, universal
roles and conditional worlds, reuse unaffected contexts and worlds, as do Horn runs with
or without individuals, keys, universal properties and data restrictions and unrooted
cautious and eager disjunctive runs (including counting and `tierd_data` attempts), while
rooted runs and runs whose counting, property or data-attempt tables change rebuild after
edits. Item 753 delivered incremental native DL maintenance under item 603 on top of item
590's assertion retention and item 664's EL individual, merge, key and world invalidation
tracking. One kept classification
runs at a time, and a second caller waits for it under
its own deadline. The dataset keeps the saturation, the ontology it read (whose axioms
the open ontology shares) and, for `assertions: true` slots, the memory-admitted
streamed assertion multiplicity map, and at the next commit it passes the saturation the
axioms that differ between the two using commit-log assertion deltas with a full-scan
fallback when mapping context or unmapped triples change. The threads and preparation
memory are admitted before mutation, so a run that refuses or times out before mutation
leaves the prior kept slot (including an incompatible key's entry and publication) as it
was. The kept state is dropped after a run whose estimated size passes one gigabyte,
evicting least-recently-used slots across the four slots when combined retained bytes pass
that cap, and it costs memory while the dataset is open, about 74 MB estimated for GO.

The kept publication records the bound store/branch identity, snapshot family, commit,
ordered normalized graphs, imports and mapping mode, with actual producer flags and
streaming input/content/source fingerprints. Partial-request and expansion policies
remain original producer metadata rather than compatibility keys. A later DL query can
change the saturation's expression inputs while the published taxonomy and its source
remain unchanged. Slot status/reference updates are short; classification, fingerprints,
estimates and name reads run outside its lock. An owned flight clears active state on
success, errors and unwind. Refusal before mutable work preserves the prior pair, while
a mutating failure discards it, and subsequent callers can start a fresh flight.
An idle exact legacy classify hit still reuses the completed publication without compute
work under an expired compute deadline. Bounded frame projection and GET reads check
their own read controls. After an actual stopped partial computation, immutable source
hashing and response serialization finish using result-local options that preserve graph
access without resetting shared cancellation flags. This read-only work can outlast the
compute deadline but never resumes classification or retains partial state. Completed
result serialization continues to honor its original cancellation and deadline.

The between-run estimate includes retained source strings, the copied excluded axioms
and taxonomy metadata. A DL query's retention decision includes its latest saturation
and the still-published older taxonomy. Partial or oversized outcomes drop both retained
owners. Old publications may remain live during a newer same-input run, and readers
may hold an evicted publication until their requests finish. This increases peak memory
beyond a single current estimate. The one-gigabyte retention cap is not a hard RSS cap
or a combined active-flight/reader admission limit.

Availability first validates the caller's access and requested history. Restricted graph
or triple views and synthetic snapshots receive a stable unsupported-scope miss without
observing shared state. A pinned read serves only its exact result ID, input and commit;
it does not wait on a newer flight or substitute another result. Otherwise a matching
publication takes precedence, then an exact active run, a same-input stale publication,
and absence. Source warnings form a typed virtual sequence whose complete digest and
counts agree with bounded page traversal. Page output and per-page labels are bounded,
while counts/order can scan retained vectors. Names use the pinned authorized snapshot
and complete IRI fallback for unproven historical prefixes.

Kept roots and direct-child pages expose the taxonomy's existing retained vectors without
adding another reverse index or downloading a whole taxonomy. Each bounded row includes
one representative, its equivalence count and direct child/parent counts. Nontrivial top
and bottom groups remain explicit. Entity status identifies a selected equivalent name's
representative without changing its asserted edit target. The same revision, publication,
source and access checks apply to hierarchy continuation and frame clauses. Materialized
property/individual views use a separate recorded-profile source and never advertise the
class-only publication as their producer. Item 588's entity and axiom reads use the same
revision, publication, source and access checks. Matching arbitrary-axiom justifications
remain open under item 1381 and F24's remaining phases.

An optional explicit `projection=frame` on classify branches before legacy whole-node
and ancestor arrays. It preserves useful direct-parent/equivalent clauses even for an
isolated restricted computation, using its actual graph grant and already triple-masked
snapshot for names. Its bounded samples report totals and truncation, with no shared
continuation for a non-retained result. Legacy full-tree POST output remains available;
its multi-request clients pin the commit and compare exact input and complete taxonomy/
outcome fingerprints before appending, rather than comparing per-computation IDs.

**Files without a store.** `sparkles ontology classify FILE` and `sparkles ontology check
FILE` read a file of one graph straight into memory as `OntologyFile`
(`sparkles::handles::ontology::file`), with no store, and answer with the JSON, the
taxonomy, the diagnostics and the excluded axioms that a store read of the loaded file
gives (roadmap item 649). A file of triples in RDF/XML, Turtle, N-Triples or N3 is parsed
on several threads. Turtle and N-Triples are cut as the loader cuts them, and an RDF/XML
document whose root is `rdf:RDF` is cut between its top-level elements, each piece
parsed with the prolog and the root's start tag. A document with an `rdf:ID` or anything
the cut does not expect parses whole, and so does one with a piece that fails, so the
triples and the errors are those of a sequential parse. The triples are deduplicated as
a store's set is, the terminology is selected as an open ontology selects it, and the
triples go to the reverse mapping in the order of a store's scans, with the blank node
labels a store gives them. A functional-style document is parsed on several threads, cut
at the starts of its axioms, and its axioms stay as written without a mapping to
triples, but for the n-ary equivalences that the mapping writes as pairs. Its assertions
become the triples a store would stream. The file path answers only when it reproduces
the store's answer. A file that holds named graphs, a strict read of a functional-style
document, a request for an earlier commit or for inferences, and a file that fails to
parse go to the store path, which keeps reporting its errors. So do the triple files whose
answers depend on a store's own blank node labels or scan order, and the functional-style
documents whose triples the reverse mapping could read otherwise, such as one with an
anonymous individual, an undeclared entity, an `ObjectInverseOf` or two annotations that
the mapping writes as one triple. Library tests compare both paths on Turtle, RDF/XML and
functional-style files and on every case that goes to the store, and the
[file classification results](../../benchmarks/el-classification/RESULTS.md#file-classification)
compare the command line's answers on GO, ChEBI lite and the ORE 2015 sample.
`OntologyFile` holds the terminology, the assertions, the imports and the prefixes in
memory, so the ROBOT-compatible commands read their input through it, and
`read::Ontology::from_axioms` makes a command's output the next command's input
without a file.

**Writing the taxonomy.** A run with `target` writes the taxonomy to a named graph that it
does not read, through the handle's edit, in one commit. It adds the taxonomy's axioms
and removes the subsumptions and equivalences between named classes that the graph held
and the taxonomy no longer has. Provenance is written on the graph's ontology header,
not on each axiom as the MCP tool of F21 writes it, so that an unchanged axiom keeps no
stale activity and a run writes only the axioms that changed. The header carries
`prov:wasGeneratedBy` a `urn:uuid:` activity, `prov:generatedAtTime`,
`prov:wasDerivedFrom` each named graph read and an `rdfs:comment` with the commit read,
and a later run replaces them. The write reads the head under the writer lock, and when
the terminology read has changed since the classification it answers a conflict. The
taxonomy written is the full direct hierarchy, asserted and inferred, as ELK writes one.
Inferred-only export and redundancy removal belong to the export phase.

**Comparison with a reference.** The classifier's direct hierarchy of GO (release
2026-07-26, 51,986 classes) equals the asserted named hierarchy of GO's release, which
GO's pipeline computes with ELK and reduces, with 57,456 direct subsumptions on each
side and no difference. On ChEBI lite (release 256, 238,150 classes) every asserted
subsumption between named classes is entailed and every direct subsumption the
classifier gives is asserted. `scripts/el-oracle.py --asserted` makes these
comparisons. ELK 0.6.0, run through the OWL API by `scripts/elk-compare/elk.sh`, gives
the same taxonomy as the classifier on GO, ChEBI lite and all 298 ontologies of the ORE
2015 EL classification sample, with the same unsatisfiable classes and the same
inconsistent ontology. `scripts/el-oracle.py` found no difference to explain, including
on the 18 ORE ontologies with axioms the classifier uses in part and the 31 where ELK
reports possible incompleteness. HermiT 1.4.5.519, a complete OWL 2 DL reasoner, gives
the same taxonomy on the 36 ORE ontologies where either EL reasoner uses axioms in part.
Four test ontologies show what ELK misses when a property's range meets an individual,
two subsumptions and an inconsistency. Since item 587 the classifier derives them, as
HermiT, Konclude and Whelk do. Konclude 0.7.0-1138 gives the same taxonomy on all 298
ORE ontologies and ChEBI lite, and on GO it entails 14 more subsumptions between named
classes, with 7 more direct edges, all through
`InverseObjectProperties(part_of has_part)`, the GO axiom outside OWL 2 EL. Since item
603 the classifier takes that axiom with the Horn rules and entails the same 14
subsumptions, so its taxonomy of GO equals Konclude's and has 7 direct edges that ELK's
and GO's release do not. Whelk 1.2.1 agrees on GO, ChEBI lite and 296 ORE
ontologies and is incomplete on one. ROBOT 1.9.11's `reason`, `reduce`, `relax` and
`materialize` with ELK assert the classifier's direct hierarchy on GO and ChEBI lite, and
`sparkles ontology reason`, `reduce` and `relax` write the same outputs, as the
section below describes. The
reasoners are packaged in `nix/reasoners` from checksum-pinned releases and run through
`scripts/elk-compare/elk.sh`. On the benchmark host the classifier classifies GO, ChEBI
lite and the 8 largest ORE ontologies faster than Konclude and Whelk, and HermiT confirms
the 7 GO edges that come from the inverse property. Konclude takes 1.3 s on GO, 4.2 s on
ChEBI lite and 12.2 s on the largest ORE ontology, and `sparkles ontology classify` runs
3.1 to 3.3 times as fast as `robot reason` end to end
([results](../../benchmarks/el-classification/RESULTS.md#reference-reasoners)). SNOMED CT is not available to the project and was not used, so the acceptance
gate's SNOMED CT comparison remains open.

**Measurements.** On forge, beside ELK 0.6.0 and with the harness of item 591, the
classifier classifies GO in 280 ms on one thread and 83 ms on eight, against ELK's
1,216 and 608 ms, and ChEBI lite in 2.1 s and 0.84 s, against 6.7 s and 2.5 s. On the
largest ORE 2015 EL ontologies it is 2.5 to 11.5 times as fast as ELK on one thread and
5.1 to 13.3 times as fast on eight, and `ore_ont_868`, of 981,151 classes, classifies in
1.9 s and 1.0 s against 11.7 s and 5.5 s. Its peak resident set is below ELK's on every
run, 252 MiB for GO and 930 MiB for ChEBI lite on eight threads. Items 602 and 592 made
these changes. Before them the classifier copied each axiom twice on the way in and once
more for its signature, built the taxonomy on one thread with hash maps keyed by
expression, sent every activation through a shared queue and left out the taxonomy from
its estimate. An interleaved A/B on `atlas` against the build of commit aa0a41a6 took
ChEBI lite on eight threads from 2,955 to 1,009 ms, `ore_ont_868` from 8,226 to 1,393 ms
and `ore_ont_1559` from 8,099 to 781 ms, and the peak resident set from 1,337 to 804 MiB,
3,514 to 1,686 MiB and 3,593 to 1,773 MiB. Item 587's rules left the largest ORE ontologies within 3% of the build
before, on either side, and ChEBI lite within 3%, and cost GO 2 to 3%. Items 644, 645,
648 and 665 then took ChEBI lite on eight threads from 912 to 393 ms, `ore_ont_868`
from 862 to 599 ms, `ore_ont_13482` from 588 to 368 ms and GO from 88 to 77 ms, and GO
on one thread from 288 to 279 ms, on forge against the build of commit 790cffae with the
same taxonomy. On eight threads ChEBI lite's saturation fell from 737 to 273 ms and
`ore_ont_868`'s index stage from 495 to 263 ms. The parallel normalization holds each
chunk's names until the merge and the outboxes hold up to 4,096 messages per worker,
which raises the peak resident set on eight threads from 911 to 988 MiB on ChEBI lite
and from 279 to 295 MiB on GO, while that of the ORE ontologies falls, 1,739 to
1,688 MiB on `ore_ont_868`. The chunks count against the memory budget, and a run whose
chunks would pass it normalizes on one thread. Three variants measured no faster and
are in [PERFORMANCE-EXPERIMENTS.md](../../PERFORMANCE-EXPERIMENTS.md), the outboxes on
one thread, outboxes that sort and drop repeated messages, and subsumer lists of up to
32 members, and so is a merge of the chunks' names through sharded tables, commit
208b8efc, reverted in 9ea7a425. The rules for individuals run in functions of their own, outside the
saturation's loop, since a first build that kept them inline, commit 68a683b5, made the
saturation of ontologies without individuals 3 to 19% slower on one thread in an
interleaved A/B on `atlas` ([record](../../benchmarks/el-classification/runs/2026-11-03-el-inline-atlas-68a683b5/record.json)).
Release builds compile `sparkles-owl` as one codegen unit, since with four the time of the
index stage moved by up to 7% with changes to code that EL runs never reach. One unit
classifies `ore_ont_3836` on one thread on forge in 543 ms against 559 ms and
`ore_ont_13482` in 868 against 902 ms, with 3.8% fewer instructions on `ore_ont_3836`, and
the crate takes 25 to 27 s to compile instead of 9 to 12 s ([code layout
results](../../benchmarks/el-classification/RESULTS.md#code-layout)). The [benchmark
report](../../benchmarks/el-classification/RESULTS.md) has the numbers and the records.

**Testing.** Tests in `crates/sparkles-owl/tests/integration/classify.rs` cover worked examples of
each construct, the reports of excluded axioms, the bounds, incremental runs, a
comparison with an independent naive completion procedure for EL++ on random ontologies
of up to twenty axioms, incremental against full runs on random changes for both
`Classifier` and `Saturation`, in `tests/el_incremental_individuals.rs` targeted and
randomized differential runs over edits of assertions, nominals, merges, keys, universal
roles and conditional worlds, and in `tests/incremental_sweep.rs` incremental against
full runs on edits of class axioms beside fixed self restrictions, reflexive roles,
chains, ranges, individuals and the top and bottom properties, the same taxonomy on one, two and eight threads for an
ontology of 3,000 classes, and an estimate that bounds a run with its taxonomy. Unit
tests of the taxonomy check that the estimate counts every link of a wide hierarchy,
that an inconsistent ontology's taxonomy asks the budget and that every stage polls the
deadline. The library
tests cover the kept classification, the refusals, the taxonomy write with its
provenance and its replacement, the budgets, assertions and the JSON operation. Route
tests cover the answer, the functional-style form, dry runs and the caller's grants, a
CLI test classifies a file and a database, and each binding's tests classify and write a
taxonomy.

**Roadmap follow-ups.** An MCP tool was item 586. Complete reasoning with
individuals and datatypes was item 587, with item 605. The literals and datatypes the
classifier cannot compare and chains through the top property are item 663, and
incremental runs that follow merges, keys and worlds were item 664. Reads that
answer from the kept classification were item 588. DL queries answer from the kept classifier
through `Classifier::saturate` and `Classifier::describe`, as
[U12's DL Query outcome](../U12-ontology-workbench/SPEC.md#dl-query) describes.
Durable and automatic classification was item 589, as
[Durable and automatic classification](#durable-and-automatic-classification) describes,
and item 1495 keeps that classification across a restart on disk. A kept classification with assertions is item 590,
the comparison and measurements against ELK were item 591, the speed and memory work
against ELK were items 602 and 592, and normalization on several threads, the
saturation's scaling and the cost of item 587 on GO were items 644, 645 and 665.
Cheaper contexts remain item 648, integer class ids in the taxonomy item 647, the
saturation's sensitivity to axiom order item 683 and the rest of the index stage
on several threads item 684.

### Durable and automatic classification

Item 589 runs a classification as a durable job of [C26](../C26-durable-jobs-and-delivery.md)
and schedules one after commits, for ontologies whose classification takes longer than one
request's deadline. The built-in `classify` kind is registered beside `quads`, so a release
that does not know it refuses a `jobs.json` that defines it. A definition of the kind names
at most one graph, has concurrency 1 and is claimed only by the server's own worker,
`urn:x-sparkles:principal:builtin-worker`, through `Jobs::claim_builtin`. `Jobs::claim`
skips built-in kinds, so an external worker cannot publish a result for them. A payload
names the ontology read and the classifier's options and is checked at submission, and a
payload that reads the definition's graph is refused, and a recurring job of the kind
checks its payload in the same way. A submitter must read every graph, since the run reads
the whole ontology with the server's authority. It must also write the definition's graph
under a view that protects no triple, since the worker publishes with that authority. The
submission needs a durable identity, whose grants the worker checks again when it claims
the run, and `Jobs::claim_builtin` takes runs only for the built-in worker's principal.

`Jobs::run_classify` classifies the head it reads when the run starts, with no deadline. A
side thread renews the lease at a third of its length and reads the run's state every
200 ms, and it stops the classifier when the run is cancelled, its lease is taken or the
worker stops. A worker that stops records a transient failure, and a lease that a
restart interrupts expires, and either way the run spends an attempt and waits for the
retry policy's backoff. A renewal that waits behind a writer past the rest of the lease
ends the attempt the same way. A classification that read the definition's graph, such
as through an import, fails without writing, since its publication would replace that
graph. The side thread goes on renewing the lease and watching the stops while the
worker turns the taxonomy into quads and the publication digests it and waits for the
writer. The publication reads the worker's own stop rather than the side thread's copy,
since the side thread can wait for the writer that the publication holds. A stop at any
point up to the commit's last check before it publishes, during the wait for the writer,
the staging of the replacement and the write-time validation included, records a transient
failure and writes nothing. A stop after that check finds the publication committed and
the run succeeded. A lost lease ends the run without a record. The
publication replaces the definition's graph under the writer. It deletes every stored quad
of the graph that the new taxonomy does not hold, blank-node quads and quads written after
the classification read its snapshot included, and inserts the rest. The quads it changes
count against the definition's `maxOutputQuads`, so a first publication of a large taxonomy
needs a raised bound, while a reclassification that changes little counts only its
changes. The new content is the taxonomy and a header that carries `prov:wasGeneratedBy`
the run, `prov:generatedAtTime`, `prov:wasDerivedFrom` the
graphs read and the classified commit, all in the commit that completes the run. Its
checkpoint records the classified commit, the mode, completeness, consistency and the
counts. A run of the whole dataset becomes the dataset's kept classification of that commit
when it fits the 1 GiB retention bound, as an interactive run does.

The automatic classification is a setting of the main dataset in `ontology-classify.json`,
format 1, that names a `classify` definition, a payload, the debounce, the maximum delay
and the setting's activation, which `/$/ontology/{ds}/auto` reads and changes. A `PUT`
renews the activation whenever the definition or the payload differs from the stored
setting and keeps it otherwise, so a change of the timing alone classifies nothing. The tick reads it at each pass and
skips a file whose timing is out of range. The server's tick submits a run under an idempotency key of the
head, the payload's digest and the setting's activation once the head is quiet or the
delay passes, and only while no run of the definition's current revision is queued,
leased or waiting. The submission is admitted only under the revision the tick read, so a
definition replaced meanwhile, by one of another kind say, cannot take the payload, and a
definition that is not an enabled `classify` one takes no automatic run. A run that an
edit of the definition fenced neither holds the next submission back nor settles the head
whatever its outcome, and it stays in the ledger for inspection. An edit of the
definition, or disabling and enabling it again, classifies the head again under the new
revision. A run classifies the head when it
starts, so the commits that arrive while it waits are coalesced. A successful run marks its
checkpoint's commit as classified, and also the commit of its own publication when no other
commit came between, so the worker does not classify its taxonomy's commit. A failed run is
not repeated until the head changes, and neither is a cancelled one. A refused
submission, as when the dataset's queue is full, leaves the head unclassified, and the
tick tries it again after a delay that starts at the debounce, at least one second, and
doubles up to ten minutes. A change of the setting's definition or payload starts a new
activation, which classifies the head again, also when the setting returns to a value it
had before and when two changes come between the tick's passes. The server stops its runs when its drain starts, so each records a transient
failure before the runtime ends, and the worker looks for runs with the claim's own rules
of eligibility. The idempotency key
also names the process's boot epoch, so if the persisted kept classification is missing,
corrupt or stale after a restart, the next eligible automatic run can rebuild it.
Startup skips a redundant run when an eligible succeeded checkpoint covers the head
and the matching kept result is available. The [API restart contract](../../API.md#automatic-classification)
details checkpoint eligibility. Each run stays in the
ledger as a terminal record, and item 934 covers the retention of terminal records. A caller who does not
read every graph reads the setting without its payload and without the latest checkpoint.
The classification reads a snapshot, so writers do not wait while a run classifies. The
publication takes the writer for one commit, and while it holds it the publication encodes
the taxonomy and scans the definition's graph, so other writers wait for a time that grows
with the size of the taxonomy. Item 1497 computes that change off the writer. The
submitter's grants are checked when the worker claims the run and not again when it
publishes, so a grant revoked while a run of several hours works does not stop its
publication. Item 1498 checks them again under the writer.

A run of several hours holds the dataset's classification flight, so an interactive
classification of the same mode waits for it under its own deadline and times out, while
reads of the kept classification of an earlier commit go on. Persistent datasets write
the kept classification atomically to `<store-root>/kept-classification/` under a
commit-pinned, versioned format (`SPKCLSF` version 1) so a restart reloads it lazily
without reclassifying and refuses unknown newer format versions cleanly (item 1495). The run uses the server's per-query
memory budget, and item 1496 gives durable runs a budget of their own.
Library tests in `jobs/tests.rs` cover definition checks, payload and submitter checks, the
claim fence, publication and replacement of the taxonomy, the kept classification of a
run without a graph, a run that imports the definition's graph, a taxonomy past the
output bound, a run that outlives its lease length, a cancellation and a stop while the
run works, a run that a restart interrupted, the replacement of blank-node quads and of a
write made during the run, the count of a steady reclassification, a submitter whose
write view protects triples, a submission without a durable identity, a built-in claim by
another principal, a recurring job with a bad payload, a stop just before the publication
commits, a publication that waits past its lease length before it takes the writer, and a
live lease of another kind that holds the waiting check back. Server tests cover submission
over HTTP, the submitter checks of the route and of the worker's claim, a submitter who
does not write the definition's graph, the redacted setting, the built-in worker, the
automatic classification's debounce, coalescing, maximum delay and settings routes, a
refused submission tried again, a changed setting, a malformed timing on disk, the
waiting check, a shutdown that stops a running classification, a setting that returns to
an earlier value, a run that an edit of the definition fenced, and a payload with a null
member.

### The Horn rules

Item 603 classifies Horn ontologies outside OWL 2 EL with the consequence-based calculus
for Horn-SHIQ of Kazakov (*Consequence-Driven Reasoning for Horn SHIQ Ontologies*, IJCAI
2009), written from the paper over the EL classifier's contexts. It covers inverse
properties, universal restrictions, at-most-one and at-least restrictions in Horn
positions, functional and inverse-functional properties, self restrictions, property
chains and transitive properties through the automata of Horrocks, Kutz and Sattler,
disjoint, asymmetric and irreflexive properties, and complements, unions and universal
restrictions that move to the other side of an axiom as their duals. An at-least
restriction of up to 64 becomes that many existential restrictions with fresh, pairwise
disjoint fillers, as the paper's Lemma 2 does. The rules run when one of them can fire,
and not at all under `Limits::el_only`, the ELK mode, which leaves every axiom outside
OWL 2 EL out as ELK does and gives ELK's taxonomy. An ontology with individuals,
functional data properties or top properties runs them beside the EL rules of
individuals, as the section
[The Horn rules with individuals](#the-horn-rules-with-individuals) describes (item
692). Axioms that are not Horn stay left out and reported, and so do property
hierarchies that are not regular, automata of more than 65,536 states and data restrictions outside
OWL 2 EL. `Stats::tier` says which rules a run needed, `Stats::outside_el` counts the
axioms outside OWL 2 EL and those taken, and `Stats::conjunctions` counts the contexts
the rules created.

`Stats::conclusions` counts attempted rule applications, including duplicate messages,
rather than distinct stored consequences. The memory estimate charges a Horn successor
only when its role and target entry is new. Duplicate successor messages add no stored
charge. The estimate remains approximate, with waiting messages and dynamic contexts
accounted for separately.

A universal restriction on a successor's property extends the successor to the
conjunction of its classes and the restriction's filler, and at-most restrictions merge
successors and identify a predecessor with a successor. These conjunctions get contexts
of their own in a table beside the index, which the saturation's threads share. A context
extends its successors once at the end of its activation, with every universal it holds
by then, so that universals that arrive one after another create no context for each
conjunction on the way. OWL 2 RL and QL ontologies create no such context, since QL has
no universal or at-most restriction in a positive position and RL no existential one, so
they stay polynomial. A test checks that their contexts grow linearly.

The classifier's answers entail only what HermiT 1.4.5.519 entails on 640 generated and
hand-written OWL 2 DL ontologies, are the same on one and four threads, and equal
HermiT's on the 54 Horn ones that the rules take whole. On GO, whose
`InverseObjectProperties(part_of has_part)` the rules take, phase 3 created 2,577
contexts of conjunctions and derived 3.5 million conclusions where the EL rules derived
2.8 million. On the benchmark host GO classified in 325 ms on one thread and 95 ms on
eight, against 278 and 81 ms for the EL rules alone, 17 to 18% slower, and its peak
resident set rose from 195 to 248 MiB on one thread and from 288 to 331 MiB on eight
([record](../../benchmarks/el-classification/runs/2026-11-03-horn-forge-8966216c/record.json)).
The maintainer accepted this cost as the tradeoff for GO's complete taxonomy, and the
ELK mode keeps the EL rules' time and taxonomy. With item 693, GO derives 2.9 million
conclusions and classifies in 306 ms on one thread, against 320 ms for the rules of
phase 3 and 274 ms for the EL rules alone in the same A/B, 12% slower than the EL rules,
with a peak resident set of 223 MiB against 248 and 196 MiB. On eight threads it takes
91 ms against 87 and 92 ms, within the spread of the rounds
([record](../../benchmarks/el-classification/runs/2026-11-03-horn-cost-forge-320d4708/record.json)).
Item 693 follows the remaining cost. ChEBI lite's one `InverseObjectProperties` axiom
fires no Horn rule, so it runs the EL rules in the same time. The taxonomies of the 298
ORE 2015 EL ontologies and ChEBI lite are byte for byte those of the EL rules on one and
eight threads, and GO's taxonomy is the same before and after item 693.

A run with the Horn rules has a memory budget of its own. The budget is 64 times the
estimated bytes of the run's index and axioms, at least 1 GiB, and never more than the
caller's `Limits::max_memory`. A run that passes it classifies again by the EL rules
alone, as the ELK mode does, leaves the axioms outside OWL 2 EL out and reports them,
and sets `Stats::horn_over_budget`. The rules of phase 3 needed it on two ontologies of
the ORE 2015 DL sample derived from Uberon, ore_ont_9663 and ore_ont_14817. Their
transitive parthood properties are each other's inverses, and the contexts of
conjunctions composed the parthood chains again until the run passed 10 GiB, with most
of the memory in waiting messages. With the budget they classified in 4.2 s and 2.4 GB
on four threads on the laptop, with the EL rules' answer. Item 693's chain selection
below removed that composition, and both now finish with the Horn rules. The waiting
messages count toward the budget, so a run near it depends on the schedule.
ore_ont_16744 of that sample has a budget of 7.57 GB, and before item 962 its Horn run on
four threads on `atlas` peaked between 5.6 and 7.4 GB in the 11 of 16 runs that finished,
over five versions of the classifier, and passed the budget in the other five, which then
classified by the EL rules alone and reported the file's two Horn axioms as left out.
All 16 taxonomies are the same bytes. Its symmetric transitive property composed each link
twice, which item 962 removed, as the Outcome describes. On the
benchmark host ore_ont_9663 takes 4.0 s and 1.0 GiB on one thread and 0.89 s and 1.4 GiB
on eight, and ore_ont_14817 takes 2.2 s and 0.7 GiB and 0.46 s and 1.0 GiB. The EL rules
alone take 0.77 and 0.68 s on one thread, and Konclude 0.7.0 took 8.9 to 9.7 s and 3.5
to 4.2 GB on four threads on the laptop. The two taxonomies miss 33 and 27 of Konclude's
subsumptions, which follow from axioms that are not Horn, and give none that Konclude
does not entail. On one thread the Horn rules still derive 52.0 million conclusions on
ore_ont_9663 and 29.4 million on ore_ont_14817, where the EL rules derive 18.5 and 20.8
million, which item 693 follows. Of the files of the development set below that the
rules accepted before item 692, none reaches the budget with item 693's rules, and no
case of the differential test does. ore_ont_8737 and ore_ont_16744, which the rules accept
since item 692, stay within it since item 962. The largest Horn run among the files accepted
before item 692, ore_ont_9855, classifies in 1.5 s on one thread on the benchmark host
against 4.4 s with the rules of phase 3, with a peak resident set of 359 MiB.

A run with the Horn rules composes only the property chains that some negative existential
restriction needs, and carries every other property inclusion by the automata (item 693).
Two definitions are used here, both over the role hierarchy closed under inverses and the
told chains together with their mirror images, `r_n⁻ ∘ … ∘ r_1⁻ ⊑ s⁻` for
`r_1 ∘ … ∘ r_n ⊑ s`. A chain `s_1 ∘ s_2 ⊑ v` is left-linear when `v` is under `s_1`. A
property `s` is letter-closed when every chain whose result is under `s` has all its
operands under `s`, so that every path that implies `s` is a path of links by properties
under `s`.

A negative existential restriction `∃t.F ⊑ G` stays on composed links when the automaton
of `t⁻` has no transition by a property that a link runs under, which phase 3 calls not
linked. Its closure starts with `t`, and each chain whose result is under a property of
the closure adds the chain's left operand. It adds the right operand too, unless the chain
is left-linear and the right operand is letter-closed. The restriction is kept when every
chain of its closure has two operands. Every other negative existential restriction over a
property that chains reach becomes `F ⊑ ∀t⁻.G` and is unfolded by the automaton, as the
universal restrictions are. The run composes the chains of the kept closures and no
others.

- **Uberon.** The composition of the parthood chains, which the conjunction contexts
  repeated, is gone.
- **GO.** The regulation properties stay composed. Their automata would spread a state down
  every descendant of each regulated process.

The argument for completeness has three steps.

1. **The translation.** Replace every universal restriction and every negative existential
   restriction over a property that chains reach by the residual states of its automaton,
   and drop the chains. This preserves named subsumption.
   - A model of the ontology gives each state the elements whose accepted paths end in the
     filler.
   - A model of the translation, with its properties closed under the chains, satisfies
     each restriction by induction along the path that gave an added edge.
   - Simple properties gain no edge, so the at-most, self, disjointness, asymmetry and
     irreflexivity axioms, which take simple properties only, still hold.
2. **The calculus without composition is complete for the translation,** which has no
   chains left.
3. **Every conclusion of the run without composition is also derived with chain
   selection.**
   - A kept restriction's residual states move only backwards along links, by the rule for
     a universal restriction on an inverse. No link runs under their transitions, so the
     rule for a successor never applies to them.
   - Those states reach a context `P` only along a path of links from `P` to a context that
     holds `F`, whose properties spell a word that implies `t`.
   - By induction on how the word implies `t`, the kept chains compose a link from `P` to
     that context by a property under `t`. A left operand's links are complete, which the
     closure ensures. A letter-closed right operand contributes its links one at a time,
     each joined to the link built so far, which the chain being left-linear keeps under
     `s_1`.
   - The restriction's own EL rule then gives `G` at `P`.

Composed links are entailed and are never successors of the Horn rules. A restriction kept
on composed links and one unfolded by its automaton can share properties, and neither
takes a premise from the other. Two kinds of run compose every told chain and its mirror
image, and unfold only the linked restrictions, as phase 3 did:

- a run with a property under the bottom property, since closing the properties of a
  model could give that property an edge;
- a run with a negative existential restriction over a property that chains reach and
  whose inverse the run lacks, since that restriction cannot be unfolded.

Two further changes cut the cost of the Horn rules.

- **Merging by at-most restrictions.** At the end of its activation, a context merges
  every successor that an at-most restriction counts into one conjunction of their
  classes. Merging pairs created a context for each subset on the way. A flush merges
  the successors of one restriction and leaves the other restrictions and R3 pending
  until the activation has applied what the merge gave the context. The activation's own
  list, which no bound counts, then holds at most a link for each successor that the
  restriction counts, the members of their cores and the loops, all of which the
  context's charged state bounds, where it held the links of every restriction at once
  (item 1026). When two restrictions count overlapping successors, a run can make other
  intermediate conjunctions than one that merged for both at once, so its statistics and
  a budget outcome near a threshold can differ, while a finished saturation gives the
  same answer.
- **Fillers no rule reads.** The rule for a successor passes over a filler that no rule
  takes as a premise and whose told subsumers every context holds. The rule for a
  universal restriction on an inverse still takes such a filler to the predecessors.

R3 and R5 add a successor to a context and keep the successors it extends or merges, so
a context with inverse properties, at-most restrictions and nested existential
restrictions can collect many successors whose roles and cores others contain. Counted
for every at-most restriction, each of them would take R6 to every predecessor, which
would receive the successor's core and a link each time, and a few axioms would give
millions of repeated subsumers and links. A successor by `r'` in `N'` dominates one by `r` in `N`
when `r'` is under `r` and the core of `N` is part of the core of `N'`. A run of the
Horn rules without individuals, universal properties or functional data properties
passes over dominated successors. A context sorts its successors into those that another
successor dominates and those that no other does, as they come when it has an at-most
restriction and at the end of each activation when it has only universals, and R6 sends a
predecessor the core of each successor once. Each core carries a signature of one bit for
each of its expressions, so that most pairs of successors are told apart before their
roles and cores are compared.

The argument for completeness rests on one property of such a run. A context's
subsumers, loops and at-most restrictions follow from its core and from what its
successors send back, since the rules that read a predecessor send their conclusions to
that predecessor. By induction on the derivations, a context whose core contains that of
another derives every subsumer the other derives, and each successor of the other is
dominated by one of its own. Domination is transitive and the successors of a context
only grow, so at the end of the saturation every dominated successor is dominated by one
that no other dominates. Each rule that passes over a dominated successor is then covered
by an instance on the dominating successor.

- **R3.** The universals on the superroles of `r` are on superroles of `r'` too, so the
  extension of `N'` contains that of `N`, and R3 extends `N'`.
- **R5.** The dominating successor holds every filler that `N` holds, so the at-most
  restriction counts it. The union of the counted cores is the same, and a role clash of
  `r` with another member is a clash of `r'`, since clashes hold for subroles. When `r'`
  and the other member's role are one role, that role clashes with itself and is empty,
  which already makes the context unsatisfiable.
- **R6.** The predecessor receives the core of `N'`, which contains that of `N`, and a
  link by the inverse of `r'`, which is under the inverse of `r`. A clash of the
  predecessor's role with the inverse of `r` is one with the inverse of `r'`.
- **The successor's own rules.** `N` keeps its link from the context and still runs its
  rules, whose conclusions for the context `N'` also sends.

A dominating successor can come into the counted members later than the one it dominates,
when its context derives the filler later. The counting then runs R5 and R6 on it as on
any new member. Runs with individuals keep every successor, since a context there can
take conclusions from its predecessors, such as realness and singularity. A differential
check compared the taxonomies of 14,547 generated ontologies of 8 to 18 axioms with the
build before on one and eight threads, and of 2,145 of them, with a union that meets
nothing beside them, with the disjunctive rules counting, and found no difference.

A run reduces each automaton before it unfolds a restriction by it (item 693). The
closure over the ε-transitions leaves states that accept the same words, transitions by
a subproperty beside the one by the property, and branches through properties that no
link of the ontology has. Each state becomes a class in every unfolding, and each
transition a universal restriction that R3 and R4 carry to every context on the way, so
a redundant state or transition is paid for at each of those contexts. The automaton of
the inverse of `part_of` in ore_ont_14817 has 4 states and 10 transitions after the
closure and 2 states and 2 transitions after the reductions. Horn normalization
applies all three reductions.

1. **States that accept the same words by the same transitions become one.** The run
   takes the coarsest partition of the states in which the states of a block are final
   alike and have transitions by the same properties into the same blocks. The states of
   a block accept the same words, so the quotient accepts from each block what its
   states accepted. The translation of the completeness argument above reads only the
   words each state accepts, and holds for the quotient unchanged.
2. **A transition that another covers by a superproperty goes.** When a state has
   transitions by `l` and by `l'` into the same state and `l` is under `l'`, the axiom
   `X ⊑ ∀l.Y` of the first follows from the axiom `X ⊑ ∀l'.Y` of the second under the
   property hierarchy. The translation without it has the same models, and the calculus
   is complete for it as for any translation. Of two transitions by equivalent
   properties the run keeps one.
3. **A transition by a property that no link can meet goes.** R3 applies a universal
   restriction on `l` to the links under `l`, and R4 applies it to the backward links
   and loops under the inverse of `l`. No other rule reads it. A property is live when a
   link or loop of the run can be under it or under its inverse, or when it is a
   universal property. The automaton loses the transitions by the other properties, then
   the states that no longer reach a final state, and the states the start no longer
   reaches. The universal of a lost transition was the premise of no rule instance, and
   a state that reaches no final state gives a context only universals over other such
   states, so the run derives the same subsumers among the expressions of the ontology.

The third reduction rests on the list of properties a link or loop can have. A context
links to the successor of each existential restriction it holds, which includes the
negative restrictions `∃r.F` that the run makes fillers of universals, since a context
that derives one links to its successor too. Composition adds links by the results of
the chains the run composes. R6 gives a predecessor a link by the inverse of a
successor's property. A loop has a reflexive property, the property of a self
restriction, the property of a link when R6 identifies a predecessor with a successor,
or a chain's result, and each loop has its inverse. The rules of individuals copy links
and loops between the contexts of one element and keep their properties. The live
properties are all of these with their inverses, which is more than the rules can
produce. A run that composes every chain prunes nothing. The index keeps the properties
whose transitions went, and a debug build checks at every link and backward link of a
Horn run that none of them applies to it.

The fresh classes of an unfolding are positional, and an incremental run gives the
state at each position the class the last run gave it. The third reduction makes the
automaton depend on which properties have links, so an added axiom such as `A ⊑ ∃v.B`
can bring a branch back and move the positions. This needs no rule of its own. A state's
class carries the told axioms of its transitions, and a kept context is saturated again
when the told axioms of an expression it holds differ from the last run's. A changed
property axiom starts the run again, as before.

A reduction takes at most sixteen million steps for an automaton. A step is a state or
a transition that a pass visits, a comparison of a sort or a comparison of a search in a
list of superproperties. Each pass charges an upper bound of its steps before it starts,
which it counts from the automaton's size and the length of the longest list of
superproperties alone, so that every run reduces an automaton the same way. A round of
the refinement charges the sort of each state's transitions, and a pass over the covered
transitions charges two lookups for each pair of transitions with one source and one
target. A pass that would exceed the bound is left out, and the automaton stays as the
passes before left it. The refinement of a chain of tens of thousands of operands, which
takes a round for each state, is such a case, and so is a state with thousands of
transitions into one target. Pruning is not counted. Its time is linear in the automaton
up to a logarithm, and it tests a property against a table of the properties that have a
live property under them, which the run fills once from the superproperty lists of the
live properties.

On one thread and without their disjunctive attempt, the Horn rules derive 22.1 million
conclusions on ore_ont_14817 where they derived 29.1 million, and 35.6 million on
ore_ont_9663 where they derived 50.9 million. Merging gives 27.9 and 46.0 million,
covered transitions 24.2 and 41.1 million, and dead properties the rest. The EL rules
alone derive 16.5 and 10.8 million. The contexts of conjunctions hold 5.47 million
subsumers on ore_ont_14817 where they held 8.50 million. On the benchmark host the Horn
rules alone then take 2.0 against 2.5 s and 2.7 against 3.7 s on one thread, with peak
resident sets of 713 against 808 MiB and 951 against 1,215 MiB, as the Outcome records.
The taxonomies are equal at every level on one and eight threads. The disjunctive rules apply the first two
reductions in their own unfolding and not the third, as
[reduced automata of the disjunctive rules](#reduced-automata-of-the-disjunctive-rules)
describes.

A differential check generated small Horn ontologies with chains, transitive properties,
inverses, ranges and property hierarchies over six properties, of which the class axioms
use mostly three, so that the automata have branches without links. Of 8,288 cases, 8,274
take the Horn rules, and none differs in its taxonomy between the unreduced automata and
each reduction on one thread, all three on eight threads, and a build that checks the
dead properties at every link. The reductions change the conclusion count of 2,730 cases,
and the third one that of 2,658. GO, ChEBI lite, the ORE 2015 EL files and the DL
development set, 497 files that the laptop classifies within 8 GiB, give the same
taxonomies with and without the reductions on one and eight threads, and 67 of them
change their conclusion count.

A range of a property that chains reach is the universal restriction `⊤ ⊑ ∀r.C`, which
every context holds and unfolds into the states of the automaton of `r`. The run leaves
it out when the told ranges already give `C` at the end of every path that implies `r`
(item 693). Every word that the automaton accepts ends with the label of a transition
into a final state. The universal is left out when the start state is not final and,
for every such label `l`, `C` is a told range of `l` or of a property above `l`, with
`r` itself among them. The told ranges include the domains, each a range of the inverse
property, and the universal property is never such a label. On ore_ont_14817 the rule
leaves out all 6 range universals and on ore_ont_9663 13 of 16. The property 207 of the
second file keeps its universal, since its paths can end with links by properties 206,
329, 355 and 356, which have no range `C`, and without that universal the taxonomy
loses subsumptions.

Leaving an entailed axiom out is sound. The argument for completeness changes the first
of the three steps above and leaves the other two.

1. **A told range holds on every link.** For each told range `C` of a property `p`, the
   index gives `C` to the successor of each existential restriction on a property under
   `p`, and to the source of each link by a property under `p⁻` through `∃p⁻.⊤ ⊑ C`. A
   loop takes the ranges of its property and of the property's inverse, and the range of
   a reflexive or universal property holds everywhere. R3 and the merges of R5 keep the
   cores that carry the ranges, R6 gives a predecessor the core of the successor it is
   identified with, and the rules of individuals copy links with their properties. This
   is how the run treats the ranges of simple properties, which never have a universal.
   The translation of the first step therefore keeps `⊤ ⊑ ∀p.C` on the links of the
   chain-free model for every told range, whether `p` is simple or not.
2. **The translation without the universal preserves named subsumption.** A model of the
   ontology is a model of the translation without the states of the left-out universal.
   Close a model of that translation under the chains. An edge that the closure adds by
   `r` runs along a path whose properties spell a word that the automaton of `r`
   accepts, by the construction of Horrocks, Kutz and Sattler. The last edge of the path
   is an edge of the model by a property under the word's last label `l`. That label has
   `C` as a told range of a property `l'` above it, and `⊤ ⊑ ∀l'.C` holds on the edges
   of the model, so the end of the path is in `C`. The closure then satisfies
   `⊤ ⊑ ∀r.C`, and every other axiom as the first step shows.
3. **The rest is unchanged.** The calculus without composition is complete for this
   translation, and chain selection derives what that calculus derives, as before.

The argument holds for several universals left out at once, since each one's case reads
only the told ranges on links and not another universal. Its first point needs every
property that a link can have to count for the rule `∃p⁻.⊤ ⊑ C`. A context that derives
a negative existential restriction made positive by its unfolding links to its
successor, so the index gives those properties the same rule (item 693). Those rules
add conclusions on 27 of 3,537 generated ontologies, on none of the 389 files of the ORE
2015 sweep and on no file of the benchmark, and change no taxonomy. The
automaton's reductions and pruning do not affect the test, which reads the labels into
the final states of the closure over the ε-transitions before them. It finds them from
the transitions between a state that the start reaches and one whose ε-transitions reach
the end, without building the closure, in time linear in the automaton apart from the sort
of the labels and with polls of the run's deadline and cancellation, and it refuses
scratch whose upper bound passes the run's memory limit, as the property closure does. When the left-out universals were a run's only
universal restrictions and no other Horn rule can fire, the run takes the EL rules, which
compose every chain, as for any such run. A change to the axioms after a run with the
Horn rules normalizes them again, so a removed range that covered a universal brings the
universal back.
Tier D makes its own range universals and keeps them all. `SPARKLES_HORN_RANGES=keep`
keeps every range universal for a comparison.

A negative existential restriction `∃t.F ⊑ G` that the automaton of `t⁻` unfolds leaves
the index's table of existentials (item 693). The table's rule gives the node `∃t.F` to
the source of each link by a property under `t` whose target holds `F`, when the link or
`F` arrives. The unfolding gives `F` the universal `∀l.q` of each transition from the
start of the automaton, and the rule for a universal on an inverse gives `q` to the
source of each link by a property under `l⁻` at the same two moments. The entry leaves
the table when the reduced automaton keeps a transition from its start by a property `l`
above `t⁻` into a final state. Every link that the entry reads then runs under `l⁻`, and
the final state's told subsumers give the node, so the universal sends each conclusion
that the entry would. Loops, composed links and the links of individuals reach both rules
through the same pairs of a property and a conclusion, so the argument covers them too.
The unfolding makes the restriction's node a positive existential restriction, so the
property `t` has links of its own and the pruning keeps the transition. A restriction that
stays on composed links keeps its entry, and so does one whose transition is by a
universal property, since R4 passes over the universals of a universal property, which a
later build over the same interner marks as facts. Every saturation of an index with the Horn rules
applies the rule for universals, since the build gives the Horn axioms and those of Tier
D to different runs, and a run over its budget builds a new index for the EL rules alone.
An edit that moves a restriction between composed links and its automaton normalizes the
axioms again and rebuilds the table. `SPARKLES_HORN_UNFOLDED=keep` keeps every entry for a
comparison.

Item 693 also fixed a gap in completeness that phase 3 left. A chain
`r_1 ∘ … ∘ r_n ⊑ s` entails its mirror image `r_n⁻ ∘ … ∘ r_1⁻ ⊑ s⁻`, and the rules of
phase 3 composed the told chain only. With `r0 ∘ r2⁻ ⊑ r0` and `r2` the inverse of `r0`,
`r2` is transitive only through the mirror image, and `A ⊑ ∃r2.B` with `B ≡ ∃r2.C` did
not give `A ⊑ B`. The inputs affected were ontologies that the Horn rules take with a
chain that names an inverse, a chain of three or more operands over inverses, or a chain
whose mirror image's result sits under the inverse of a superproperty. A run with the
Horn rules now composes the mirror image of every chain that is not told itself. Runs by
the EL rules alone have no inverses and are unchanged.

A differential test found the gap. It generates small random Horn ontologies with chains,
inverses, transitivity and property hierarchies, compares the taxonomies of two builds on
one and eight threads, and shrinks each difference to a few axioms. Against the build of
phase 3, 6,000 cases gave this one difference. A scratch build with the mirror images
and with chain selection turned off by a switch served as the reference, and 6,000 cases
against it gave no difference, both for chain selection alone and for the final build. Chain selection changed the run's conclusion
count in 294 of 600 sampled cases, so about half the cases exercise it.

The development set of the ORE 2015 DL sample was compared on the laptop with four
threads and a 10 GiB cap, as an unpublished measurement. The classifier's taxonomy
equals the reference on 62 of the 206 files, 37 by the EL rules and 25 by the Horn rules.
It is sound on 137 files whose axioms it uses in part. 91 of these have axioms that are
not Horn, and 46 are Horn ontologies with individuals, functional data properties or top
properties, which item 692 covers. The comparison marks one file, ore_ont_15993,
as unsound because neither reference has an answer for it. Konclude read none of it and
HermiT refused its SWRL built-ins, and every subsumption the classifier reports is told
or follows from the file's told equivalences. Two files have no reference and the reader
refuses one. Three ran out of memory: ore_ont_9663 and ore_ont_14817, which the Horn
budget now classifies, and ore_ont_8737, whose 2.5 million existential restrictions take
the EL saturation past 10 GiB, item 695. The classification time is 0.16 of
Konclude's in geometric mean on the equal files and 0.23 on the sound ones, and never
above HermiT's. Two equal files and 11 sound ones classify slower than Konclude. The
largest gap is ore_ont_9855, an equal file at 2.5 s against 1.3 s.

With item 693's rules the same comparison gives 62 equal files and 139 sound ones, since
ore_ont_9663 and ore_ont_14817 now finish with the Horn rules and are sound, and only
ore_ont_8737 runs out of memory. Estimated from that run's times, scaled by the ratio of
item 693's build to the base's on `atlas`, the classification time is 0.15 of the faster
reference's in geometric mean on the equal files and 0.22 on the sound ones. It is 0.14
on the equal files that the Horn rules take, 0.16 on those of the EL rules, 0.30 on the
sound Horn files and 0.19 on the sound files with axioms that are not Horn. One equal
file and 11 sound ones are estimated slower than Konclude in one cold run, by up to 163
ms on ore_ont_8273, though warm runs of each beat Konclude's time, which item 709
follows. ore_ont_9855 takes 0.5 s on the laptop against Konclude's 1.3 s.

Item 709 measured the 12 small files on the benchmark host. A cold run of the smallest
of them on four threads spent most of its time starting helper threads that a saturation
of a few milliseconds does not need. The saturation now starts them once its first
thread has worked for 0.5 ms, or at once for 4,096 roots, and the parallel steps of the
normalization run on one thread below 4,096 axioms, while those of the taxonomy keep
chunks of 1,024 classes. Cold runs of the 12 files take 0.74 of the
time of the build before on four threads and 0.68 on eight, and a whole cold process of
each on four threads takes 1.9 to 21.8 ms, under Konclude's times on the laptop. The
item's estimates had come from the laptop while other work ran on it. Warm runs of five of
the files take 0.4 to 0.6 ms longer on eight threads, item 720. On one thread
ChEBI lite and `ore_ont_13482` classify 1.0 to 1.6% slower from code layout, item
722. Item 695 found that the peak memory of ore_ont_8737 is messages waiting in
to-do lists that repeat conclusions their contexts already hold. When the waiting messages
take more memory than the stored conclusions and 256 MiB, a delivery to a context whose
state is free drops the subsumptions and backward links that the context holds. The peak
resident set falls from 10.5 to 7.5 GiB on four threads on `atlas` and the run from 32.3
to 29.0 s, so the comparison's 10 GiB cap no longer stops it, while a run on one thread
still peaks at 9.4 GiB, item 721. Every ORE 2015 EL ontology, GO, ChEBI lite and
development file keeps its taxonomy byte for byte on one and eight threads, and
the [small files and memory results](../../benchmarks/el-classification/RESULTS.md#small-files)
give the numbers. Five variants that measured no better are in
[PERFORMANCE-EXPERIMENTS.md](../../PERFORMANCE-EXPERIMENTS.md).

Items 720, 721 and 722 measured these follow-ups on `atlas`, which has the benchmark
host's hardware. A process's first helper threads take much longer to start than later
ones, whose stacks it keeps. A warm run on eight threads that starts no helper takes 0.21
ms on `ore_ont_2775` against 0.29 ms when it starts them at once, and a cold run takes
0.64 against 1.55 ms. The saturation therefore records how long its first worker took to
start the helpers, and a later saturation of fewer than 4,096 roots starts them once the
first worker has worked that long, between 20 and 500 us. The first saturation of a
process still waits 0.5 ms. The first worker looks at the clock after each activation
until then, since an activation of the Horn or disjunctive rules can take tens of
microseconds. Warm runs of the five files of item 720 on eight threads take 2.1 to 3.8
ms, 0.04 to 0.21 ms longer than with the build before item 709 against 0.4 to 0.6 ms
before, and item 819 follows the rest. Cold runs keep item 709's gain. A run on one thread sends through its outbox
once it is congested, so that its deliveries drop the messages their contexts hold as
those of several threads do. A run that is not congested reads the batching flag at
each message it sends to another context, as before, and adds a comparison of its
waiting messages with its stored conclusions to each check of the bounds. On one thread `ore_ont_8737` peaks at 5.9 GiB against 9.3
GiB and takes 90.7 against 95.8 s, while its run on four threads keeps its 28 s and 6.8
to 7.9 GiB, which item 818 follows against Konclude's 11 s. The one-thread times of GO,
ChEBI lite, `ore_ont_3836`, `ore_ont_13482` and `ore_ont_7914` moved by up to 2% between
builds that differ only in code that one thread never runs. The build of item 720 is 0.6%
faster to 0.9% slower than the base on them in this historical arm. Item 722 later
delivered the layout work. Items 1695 and 1224 track the remaining layout and timing costs.
Two more variants that measured no better are in
[PERFORMANCE-EXPERIMENTS.md](../../PERFORMANCE-EXPERIMENTS.md), together with a
deduplication of congested deliveries that slowed the one-thread run of `ore_ont_8737`
to 119 s.

Item 819 found that the warm runs that item 720 left slower lose time in two places. A
saturation that starts its helpers spends the first worker's time on creating seven
threads, 79 to 114 us on a Boat worker with eight virtual processors, against
saturations of 0.5 to 2.2 ms on the files that start them. A saturation that never
starts them, as on the smallest files, reads the clock after each of its activations.
The helpers of a saturation that does not run in steps now run on threads that the
process keeps between saturations, so a warm saturation wakes waiting threads, which
takes the first worker 16 to 21 us on eight threads and 9 to 13 us on four. A run of Tier
D in steps (item 727) still starts threads of its own for each saturation. A kept thread
waits on a condition variable and ends two seconds after the end of its last job, a
deadline that a wake finding no job does not move. Each helper gets a thread of its own,
so the helpers of concurrent saturations never wait for one another, and a saturation
returns only once all of its helpers have ended, with the panic rules of
`std::thread::scope`. A saturation whose wait for its helpers fails aborts the process
rather than unwind while a helper still borrows its state, and so does a helper's panic
payload whose drop panics. A child forked from a process with a single thread starts a
pool of its own. A process that has classified on several threads keeps threads for up
to two seconds, and a child forked from a process with threads may call only
async-signal-safe functions until it calls `exec`, as POSIX requires, so such a child does
not classify. The kept threads hold their stacks and their allocator heaps for those two
seconds, which is the memory this costs.

A wake costs much less than a spawn, so the process keeps a record of what its last
start that woke kept threads took the first worker and one of what its last start that
created threads took, and a start that did some of each records neither. Before it
creates threads the first worker waits as long as the last spawn took, between 20 and
500 us as item 720 set. Before it wakes kept threads it waits as long as the last wake
took and at least 6 us for each helper, but never longer than the wait before a spawn,
because a wake makes a saturation that ends soon after it about 5 us longer for each
woken helper on the Boat worker, 32 to 40 us with seven and 12 to 15 us with three in the
runs that set this wait, and up to 58 us with seven in a later run. When that wait is
over, the first worker claims as many waiting threads as the saturation has helpers
under the pool's lock, all of them or none, so that a concurrent saturation cannot take
them between the count and the wake. If too few wait, it starts no thread and waits on
until the spawn's wait is over, and a look at the clock that is past both waits starts
the helpers at once. A process whose records hold 17 us for a wake and 90 us for a
spawn, as on the Boat worker, therefore neither creates threads after 20 us once its pool
has ended them nor wakes seven helpers for a saturation of 25 to 40 us. A spawn record
of 30 us would cap the wait before a wake at 30 us, and such a saturation could then
wake its helpers. The record of a spawn changes only on a start that
created all of its threads, so after the pool has ended its threads the first saturation
waits as long as the last such start took, which can be the process's first start at
200 us or more, and a saturation shorter than that does not start the pool again. The
first worker looks at the clock after about a quarter of the remaining wait at the rate
of its activations since its last look, and after at most 16 activations, so a
saturation of fast activations reads the clock about once every 16 while a Horn or
disjunctive activation of tens of microseconds still gets a look after it. Activations
that slow down within the last two strides of the wait can still end it up to 16 of the
slower activations late. A fixed wait of 40 us before a wake, whatever the number of
helpers, is recorded with the experiments not adopted.

On the Boat worker, 15 rounds of 100 warm classifications of each of the 12 small files,
one file per process, with builds of the base, of commit 2d049f4e and of the tip that
all carry the same timing instrumentation, put the tip's largest saturation at 0.81 to
1.13 of the base build's median on four and eight threads and its warm classification at
0.90 to 1.04. The rounds of almost every file fall on both sides of 1, which the rule
for such comparisons counts as noise. In these runs a file that starts its helpers
records a spawn in its first classification and wakes in the later ones, but the
smallest files never start their helpers and so never meet a recorded wake on their own,
and no process reaches an expired pool. So 27 rounds set both records before each
saturation, to 17 and 90 us on eight threads and to 8 and 45 us on four, as a process
whose earlier classifications of other files recorded them would hold them. There the saturations of
`ore_ont_2775` and `ore_ont_7663`, of 21 to 31 us, wake no helper and take 0.32 and 0.36
of the time of the build of commit 2d049f4e on eight threads, which wakes seven helpers
after 20 us, and their first classification in a process saturates in a median of 0.06
and 0.14 of that build's time, since that build creates threads after 20 us. On four
threads, where both builds wait 20 us, these files take 0.91 to 0.98 of that build's time,
and the larger files 1.00 to 1.09. On eight threads the larger files start their helpers
at 42 to 44 us against 21 to 22 us and saturate in 0.92 to 1.17 of that build's time,
with `ore_ont_5940` at 1.17 and its rounds on both sides of 1. The taxonomies of the 12
files and `ore_ont_7914` are the same as the base build's on one, four and eight
threads. The Boat worker runs these files about twice as slowly as `atlas` and spreads
by 10 to 30% between rounds, so the item stays open for its measurement on `atlas`.

Item 818 measured where the time of `ore_ont_8737` on several threads goes before it
changed anything. The ontology is 2.5 million axioms `C ⊑ ∃r.D` over one transitive
symmetric role with no class hierarchy, so its saturation composes a transitive closure
through backward and forward links, and each link of a component of k classes is derived
about k times. The run sends 3.0 billion messages, 1.49 billion backward links and 1.49
billion forward links, for about 32 million stored conclusions, and 0.7% of them go to a
context another worker holds, so the wait that the item's row supposed is not the cause. A
profile on four threads put 26% of the cycles in the outbox's radix sort of its messages by
destination, 18% in the congested delivery's filter, 12% in the sends and about 30% in the
rules, and the filter of item 695 never looked at forward links, which it let through as
repeats. Two changes follow. A congested delivery drops every kind of conclusion that
`State::holds` answers, forward links and loops included, since every rule returns at once
from a held conclusion. And the rules of `Back`, `Fwd` and the existential subsumers store
their link and leave its products, the subsumer each propagation gives each source and the
links the chains compose from each pair, to the activation, which sends them once its to-do
list is empty, or when idle workers wait, pairing what is new since its last flush with
everything and what is old with what is new, so that each pair is sent once as before. The
products for one source or target leave together, the outbox records these runs and sorts
the run headers rather than the messages, and a delivery then checks a long run against one
context's state. The ownership argument is unchanged, since a flush reads only the state of
the context its worker holds under the state's lock and sends through the same outbox and
to-do lists, and a run that answers in part flushes before it gives its conclusions back.
On `atlas` the saturation of `ore_ont_8737` takes 13.5 s on four threads against 25.2 s,
9.0 s on twelve against 18.5 s and 45.0 s on one against 83.0 s, applies 1.26 billion
conclusions on four threads against 2.12 billion, and peaks at 5.1 GiB of resident memory
on four threads against 6.9 GiB, with the same taxonomy on every thread count. In an earlier
slot the base took 28.6 s on four threads and the filter alone 22.0 s, and the runs take the
rest. Konclude 0.7.0 classifies the ontology on `atlas` in 9.5 to 9.7 s with one, four or
twelve workers, at 6.7 GiB, so the run on twelve threads is now faster than Konclude and the
run on four threads takes 1.4 times its time in three quarters of its memory. The 298 ORE 2015 EL
files, GO and ChEBI lite give the same taxonomies on one and eight threads. GO and
`ore_ont_3836` classify within 1% of the base on one, four and twelve threads, ChEBI lite
1.9% slower on one thread, within its spread on four and slower in three of six rounds on
twelve, and `ore_ont_13482` 3.4% slower on one thread and 3.1% on four, which item 890
follows for both files. The
remaining cycles of a four-thread run are the sends, 22%, the filter's probes of the
destination's tables, 29%, and the to-do list copies, 8%, which item 889 follows.

Item 889 takes up that cost in three changes. A flush writes each chunk of a group's link
products into the outbox once, and each destination's run header points at that copy, so
that the outbox holds one copy of the chunk for all its destinations and a delivery writes
each message once more, into the to-do list of each destination that does not hold it. A
run without an outbox takes each to-do list's lock once for the chunk, and a run in steps
keeps one message for each destination in its own list, in the order each destination
received them before. A congested delivery checks a run against the context's tables in
one inlined loop, which looks up the sources of a backward link's role once for each
change of role. An activation applies the batch it takes from its to-do list from the
list's buffer instead of copying it reversed onto its own conclusions, and a run that
answers in part gives back the rest of the batch in the order it did. Every destination
receives the same messages in the same order as before, so the derivations do not change.
On `atlas` the saturation of `ore_ont_8737` by the EL rules takes 8.9 s on four threads
against 13.7 s, 24.6 s on one against 45.0 s and 7.4 s on twelve against 9.3 s, the
medians of three rounds, with the same taxonomy. On this build its Horn attempt passes its
memory budget before that saturation, which item 962 has since removed, so these are the times of
the saturation and the classification times include the attempt. ChEBI lite classifies 8
to 14% faster, GO 1 to 3% faster, `ore_ont_13482` 1 to 2% faster and `ore_ont_3836` within
its spread, 0.3 and 0.4% slower on four and twelve threads, which item 890 rechecks, and
the 298 ORE 2015 EL files, GO, ChEBI lite and `ore_ont_8737` give the base's taxonomies on
one and eight threads. An open-addressing table for the sets of more than 16 members
measured no faster on `ore_ont_8737` and slower on ChEBI lite and `ore_ont_13482`, and was
not kept. In a profile on the laptop the filter's probes take 45% of a four-thread run's
cycles and the rules' inserts 13%, since the run still sends three billion messages for 32
million conclusions, and item 956 follows them.

Item 956 takes up the repeated links. A transitive role's closure was derived once for
each intermediate context, since a middle context composed its backward links with every
forward link it held, those that chains had composed included. A role is now linear when
every pair of roles equivalent to it composes into the roles it composes into with
itself, and every role that composes with one of its links on the right does so alike
with its equivalents, into roles that compose again with a further link by it into the
same roles. A link of a linear role that a chain composes from two links by its
equivalents then keeps no forward link at its source, and a middle context pairs its
backward links only with the forward links that the axioms and the other chains give.
Every backward link that the saturation stored before it still stores, by induction on
the composition of the links that keep no forward link, so the taxonomies do not change.
`SPARKLES_LINEAR_CHAINS=0` composes every pair as before, for measurements. On the
laptop a four-thread run of `ore_ont_8737` with an early build of the composition sends
296 million messages instead of the 2.98 billion it sends with the switch off, and stores
15.8 instead of 20.9 million conclusions. On forge, against the build
before the item, the file's saturation with the Horn rules takes 0.94 s on four threads
against 8.22 s, 2.99 s on one against 25.41 s and 0.70 s on twelve against 7.05 s, its
classification 1.39 s against 9.07 s on four threads, and its peak resident set 2.3
instead of 6.3 GiB on four threads and 2.1 instead of 3.8 GiB on one. ChEBI lite
classifies in 0.81 times the time on one thread, 0.69 on four and 0.48 on twelve, and
GO and `ore_ont_3836` within the noise. `ore_ont_13482` classifies 2.5% slower on four
threads and `ore_ont_9855` 1.0% slower on one, with the same
conclusions in those historical cells. Item 1224 retains the outstanding check. The six timed files give the same taxonomies on
both builds. On the laptop so do the 298 ORE 2015 EL files, GO and ChEBI lite on one and
four threads with commit 3f20f7db, and 205 of the 207 files of the ORE 2015 DL
development set on four with commit 05838a64, which has the item's engine code, where
both builds refuse one file at the reader and stop one at its memory budget. The
[EL classification results](../../benchmarks/el-classification/RESULTS.md#left-linear-chains-of-transitive-roles)
give the rounds.

Item 1269 removes allocations from the index stage. The profile check of each axiom ran
the profile checker, whose datatype pass copies each class and property IRI into a
signature. It now walks the axiom without allocating and falls back to the full check
only for an axiom that may break a rule, so the axioms left out keep their rules,
messages and order. Normalization looks up an object property's role by its IRI in a
table of role ids. On forge `ore_ont_13482` classifies on one thread in 898 ms against
999 ms, with an index stage of 216 against 345 ms, and in 0.918 of the time on four
threads. ChEBI lite classifies in 0.964 and 0.956 of the time. GO's index stage is
faster, but its saturation moved with the code's layout, and its classification takes
1.0% longer on one thread, which item 1288 recorded for that historical arm. The [later layout report](../../benchmarks/el-classification/RESULTS.md#page-aligned-hot-sections-and-four-element-list-checks) gives the matched reruns. On GO, ChEBI lite, the 298 ORE 2015 EL
files and the 207 DL development files on one and four threads, the 1,010 pairs that both
builds classify give the base's taxonomies and the base's axioms left out, with their
rules and messages, and both builds fail on the same two DL files. The
[EL classification results](../../benchmarks/el-classification/RESULTS.md#allocations-of-the-index-stage)
give the rounds.

Items 722 and 1288 stabilize the one-thread code layout of the EL and Horn classifier
under the release profile and resolve item 1269's GO layout regression. `Rules::run_worker`
separates the EL and Horn saturation workers from the disjunctive worker, and `Sink`
dispatch hooks keep cold `WorldSink` instantiations of `horn_rules::{sync, succ, flush}`
in ordinary `.text`. On Linux, the hot EL and Horn saturation functions carry
`.text.sparkles_sat` and the hot index functions carry `.text.sparkles_idx`, and on Linux
x86-64 and AArch64 `pin_page_layout()` requests 4 KiB input-section alignment via
`.p2align 12, , 1` inside `worker_sat` and `Index::build_counted`; under `sparkles-owl`'s single
codegen unit, all 20 attributed hot symbols kept identical virtual addresses across five
cold-code perturbations in `worker_disj`, `dl_rules::drain` and `WorldSink`. `has()`
checks `Subs::List` four elements at a time (`as_chunks::<4>()`) to match `SUBS_LIST = 12`,
avoiding the branchy scalar fallback on lists of four to seven members whose alignment
drove GO's DSB misses. In nine-round `forge` runs built with
`MBX_LEARNED_INCREMENTAL=false` (from the pre-commit working tree over `045c10db` matching
`crates` `598340077e15d7aea5dbd8cb07faa0f84b98efd5` by diffstat, with format, Clippy and
`sparkles-owl` tests independently verified on signed `e0872439`), GO classifies 6.2%
faster (`288.5` against `307.7 ms`, `0.9383`, 9.4% fewer instructions) with cold
perturbations within 0.30%, `ore_ont_3836` classifies 0.8% faster (`0.9920`) and
`ore_ont_9855` 0.5% faster (`0.9946`), while `ore_ont_13482` on one thread runs 1.12%
slower (`970.0` against `959.0 ms`, `1.0112`, interval `1.0033 to 1.0155`, instructions
`1.0000`), tracked in roadmap item 1695. In the historical `phase3` and `phase4-hist`
`forge` runs (whose reused historical baselines `5f3f69c2-o`, `0134cd85-o`, `b47b582b-o`
and `89deb60f-o` were built under default `MBX_LEARNED_INCREMENTAL`), `r2-cand` ran GO one
thread at `0.9506` against `b47b582b-o` (`288.3` against `303.5 ms`) and `ore_ont_9855`
one thread at `0.9925` against `5f3f69c2-o` (`931.6` against `939.3 ms`), while
`ore_ont_13482` four threads remained `1.0339` against reused `5f3f69c2-o` (`461.0`
against `445.7 ms`, flat against `9390dcc5` at `0.9939`), so item 1224 remains open for
its four-thread closure criterion and matched `MBX_LEARNED_INCREMENTAL=false` historical
comparison. The
[EL classification results](../../benchmarks/el-classification/RESULTS.md#page-aligned-hot-sections-and-four-element-list-checks)
and their immutable run record give the full measurements.

The references disagree on two files of the set. On ore_ont_15516, Konclude's parsers all
failed at the first SWRL rule and it classified an empty ontology. HermiT found the
ontology inconsistent, which its rules cannot cause, since the properties in their heads
occur in no other axiom. The classifier leaves out the assertions about individuals and
is sound against HermiT. On ore_ont_9540, HermiT makes `Image_type` equivalent to
`Image_with_uji_office_door`, which the ontology does not entail. `Image_type` is a single
image whose shapes each have all 60 of the enumerated line-to-line points, so none is a
quadrilateral with exactly four, and the image has no office door in some model. HermiT's
second equivalence follows from the first, so Konclude's answer stands for both.

The functional-syntax reader refuses a document with a SWRL rule. A read with
`ofn_read::Options::skip_rules` passes over the rules and counts them, which the
classification comparison uses to report them as left out.

### The Horn rules with individuals

Item 692 runs the Horn rules on ontologies with individuals, functional data properties
and top properties, as this section describes. The design keeps two promises. The answers equal HermiT's on the Horn files
with individuals of the ORE 2015 DL sample, and an ontology without individuals,
functional data properties or top properties is unaffected, so that its taxonomy is byte
for byte what it was. The second promise is about the taxonomy and the code the run
chooses, not about its time, which code layout can move.

A Horn ontology with individuals classifies by default with the Horn rules, in the same
run as the EL rules of individuals. Nothing changes for an ontology without individuals,
functional data properties or top properties, whose run chooses the code it chose before,
and nothing changes under `Limits::el_only`. The disjunctive rules keep a condition of
their own, which is the Horn rules' condition today and refuses an ontology with
individuals, data properties or top properties, so that lifting the Horn rules' condition
changes nothing for them. `Limits::rooted` lifts the refusal of individuals for the
disjunctive rules under the further conditions of its section, as it does today. When the
disjunctive rules decline an ontology, the Horn rules take what they can of it, with its
individuals, and leave out and report the axioms that need case analysis and the axioms
they left out before, which are at-least restrictions above 64, data restrictions that
neither OWL 2 EL nor the datatype checker accepts, and axioms over property hierarchies
that are not regular or whose automata pass the bound. Chains through the top property
stay partial, as item 663 records.

**One saturation.** Kazakov's rules read a context as the set of instances of its
conjunction, and every conclusion of a context holds of each of its instances. The EL
rules of individuals read a context the same way, so the two rule sets run in one
saturation. The saturation has four instantiations of its rules today, with and without
the rules of individuals, with the Horn rules and with the disjunctive rules, and gets a
fifth, with the rules of individuals, universal roles and functional data roles beside
the Horn rules, which it chooses when the index has the Horn rules and is not plain. The
four stay as they are.

The Horn normalization takes a singleton `ObjectOneOf` and an `ObjectHasValue` wherever
it takes a class, as the EL index's nominal and the existential restriction to it, and an
enumeration of several individuals in a negative position as the union of their
singletons, which becomes a fresh class above each of them, so that an at-most
restriction over such a filler counts the individuals together. An enumeration of several
individuals in a positive position is not Horn and stays with the disjunctive rules. The
normalization takes a class assertion `C(a)` as `{a} ⊑ C`, so that a Horn class
expression in an assertion reaches the rules, and an object property assertion over an
inverse property as the assertion over the property the other way round. The other
assertions are EL axioms already. A run with individuals takes a positive at-least
restriction above one, up to `MAX_AT_LEAST` over a simple role, by unfolding `≥n r.C`
into `n` existential restrictions `∃r.B_1 ⊓ … ⊓ ∃r.B_n` with fresh, pairwise disjoint
subclasses `B_i ⊑ C`, as Kazakov's Lemma 2 does without individuals.

Every model of the unfolding is a model of the original ontology, because pairwise
disjointness forces the `n` successors to be distinct. For the converse in the Horn
fragment with individuals, take any model `I` of the original ontology and set
`κ = max(ℵ_0, |Δ^I|)`. When `|Δ^I| = 1`, no element satisfies `≥n r.C` for `n ≥ 2`, so
interpreting every `B_i` as empty suffices. When `|Δ^I| ≥ 2`, form the direct power `I^κ`
with domain `(Δ^I)^κ`, coordinatewise atomic classes and object roles, and each named
individual interpreted as its constant tuple `(a^I)_{α < κ}`, lifting a fixed satisfying
valuation of the existentially quantified anonymous individuals in `I` to constant tuples
as well. By structural induction after root-level dualization, every negative-position
Horn expression `G` satisfies `G^{I^κ} ⊆ (G^I)^κ` and every positive-position Horn
expression `H` satisfies `(H^I)^κ ⊆ H^{I^κ}`, because positive nominals are singletons,
positive at-most restrictions have bound at most one, and no positive disjunctions occur.
Role inclusions, chains, inverses, `ObjectHasSelf`, reflexivity, irreflexivity,
asymmetry, disjointness, universal object roles, assertions, individual equalities and
inequalities, and keys over named individuals all hold in `I^κ`.

For OWL 2 EL data properties, resolve all EL `DatatypeDefinition` axioms first so that
every EL data range reduces to empty, a singleton `{v}`, a proper EL datatype `T`, or
`rdfs:Literal`. The OWL 2 EL datatypes form disjoint chains of finite height beneath
`rdfs:Literal`, and every proper EL datatype `T` has an infinite top atomic cell
`T^∘ = T \ ⋃_{T' ⊊ T} T'`. Distinguish the source data domain `Δ_D` from the target data
domain `Δ_D'` of `I^κ`. Under the full OWL 2 datatype map, `rdfs:Literal` already
contains values outside every proper EL chain, such as `xsd:boolean` values that do not
occur in EL data axioms, so `Δ_D' = Δ_D`. Over the strict EL datatype map alone, where
`Δ_D` has no value outside the proper EL chains, set `Δ_D' = Δ_D ∪ {u_⊤}` by adding one
fresh value `u_⊤` to `rdfs:Literal` outside every proper EL datatype. Pick one fresh
representative `u_T ∈ T^∘ ⊆ Δ_D'` avoiding all finitely many literal values in the
ontology for each EL datatype `T`, using `u_⊤` for `rdfs:Literal` when `Δ_D'` is
extended. Define `φ : (Δ_D)^κ → Δ_D'` by `φ(v⃗) = v` when `v⃗ = (v)_{α < κ}` is constant
and `φ(v⃗) = u_{T(v⃗)}` otherwise, where `T(v⃗)` is the unique smallest EL datatype or
`rdfs:Literal` containing `{v_α : α < κ}`. For every EL data property `d`, including
`owl:topDataProperty` and any role forced universal by inclusions, set
`d^{I^κ}(x) = Δ_D'` when `d^I(c) = Δ_D` and `d^{I^κ}(x) = d^I(c)` otherwise on each
constant tuple `x = (c)_{α < κ}`, and set
`d^{I^κ}(x) = {φ(v⃗) : v⃗ ∈ ∏_{α < κ} d^I(x_α)}` on each non-constant tuple `x`. On
`owl:topDataProperty` and any universal superrole, every constant tuple receives `Δ_D'`,
and every non-constant tuple's full product `(Δ_D)^κ` produces all values of `Δ_D` via
constant vectors `(v)_{α < κ}` together with `u_⊤`, when `Δ_D'` is extended, via any
non-constant vector combining values from two disjoint proper EL chains such as an
`xsd:integer` and an `xsd:string`. Applying the same map `φ` to every data property
preserves `SubDataPropertyOf` and preserves `FunctionalDataProperty` because
`|d^I(x_α)| ≤ 1 < |Δ_D|` gives `|∏ d^I(x_α)| ≤ 1` and never makes a fiber equal to
`Δ_D`. It preserves `DataPropertyRange`, `DataHasValue` in both polarities because no
`u_T` equals an ontology literal, and `DataSomeValuesFrom` in both polarities because
`u_{T(v⃗)} ∈ T^∘ ∩ T` forces `T(v⃗) ⊆ T` on the tree of disjoint EL chains. On constant
tuples, `DataPropertyAssertion` and `NegativeDataPropertyAssertion` hold because `u_⊤` is
distinct from every literal in `Δ_D`, and `HasKey` on named individuals holds without
spurious collisions because dummy values never enter non-full diagonal fibers and any two
diagonal fibers that share `u_⊤` were both equal to `Δ_D` in `I`, so those named
individuals already shared an existing value of `Δ_D` in `I`.

For each occurrence of `≥n r.C` processed bottom-up with already-unfolded filler `C'`,
every tuple `x` in `((≥n r.C)^I)^κ` has at least `n^κ ≥ 2^κ` distinct `r`-successors in
`(C^I)^κ ⊆ (C')^{I^κ}`, while `|Δ^{I^κ}| = |Δ^I|^κ = 2^κ`, so transfinite recursion
assigns `n` distinct unassigned `r`-successors of each `x` to `B_1, …, B_n ⊆ (C')^{I^κ}`
without reusing any element. Unfolding therefore preserves satisfiability and all
named-class subsumptions `A ⊑ B`, including named-class unsatisfiability, because any
counterexample `a ∈ A^I \ B^I` lifts to the constant tuple `(a)_{α < κ} ∈ A^{I^κ} \ B^{I^κ}`
with named extensions left uncoloured. Arbitrary non-Horn subsumptions over the original
signature need not be preserved, as `∀owl:topObjectProperty.{a, b, c} ⊑ owl:Nothing`
beside `DifferentIndividuals(:a :b :c)`, `IrreflexiveObjectProperty(:r)` and
`owl:Thing ⊑ ≥2 r.owl:Thing` illustrates.

When an ontology also contains a non-Horn finite data range handled by the datatype
checker, such as `DataOneOf` over three values alongside `≤1 r.(d = v)` restrictions, the
unfolded ontology can be semantically stronger under full case analysis over data values.
The Horn saturation still stays sound on such ontologies because the datatype checker
emits only valid Horn implications `⋀ Γ ⊑ ψ`: `owl:Nothing` for incompatible local
premises, a single entailed body atom, or a shared told positive consequence of a cover.
Non-told uses such as at-most qualifiers cannot trigger a grouped told consequence, and
any unresolved cover sets a diagnostic and is reported as used in part. Replacing each
checker atom with a fresh atomic class interpreted coordinatewise as a unary predicate
from `I` rather than from concrete OWL data values, and replacing the checker axioms with
the finite set of emitted Horn implications, yields a pure Horn ontology satisfied by `I`
whose unfolding `I^κ` models, so every Horn derivation stays sound.

Three mechanisms of the EL rules of individuals have to reach the links and contexts of
the Horn rules.

- A real context's successors are real. The rule for an existential restriction sends
  `Real` to the EL successor, and the Horn rules send it to the successors they create
  when the context that links to them is real, which are the conjunction that R3 extends
  a successor to, the conjunction that R5 merges successors into and the link that R6
  gives a predecessor. A context that becomes real tells its Horn successors as well as
  its EL ones.
- A context that derives an individual stands for the individual wherever it has an
  instance, and the two exchange their subsumers today, from the individual to the
  context always and from the context to the individual while the context is real. In a
  run with the Horn rules the context also gives the individual its backward links, with
  what it knows of each predecessor, real or not, since a link from `P` by `r` to a
  context that stands for `a` is a link from `P` to `a` whether or not the context has an
  instance. While real it gives the individual its loops and its Horn successors too,
  since its one instance is `a`, and takes the individual's subsumers, Horn successors
  and loops, as it takes the subsumers today. A Horn successor is a link that R6 gives a
  predecessor without an existential restriction among its subsumers, so a partner that
  takes only subsumers would miss it, and it travels as the `Succ` conclusion it is.
  What a context knows of a predecessor is whether the predecessor holds each at-most
  filler, which `PredIn` carries, and whether it is real, which the conclusion below
  carries, and both go with the link and as they come later.
- A universal restriction `∀t.A` on a universal role `t` held by a real context is a
  fact that holds everywhere, as a negative `∃t.F ⊑ x` whose `F` is real is today. The
  index lists the restriction among the facts of universal roles, the rounds between
  saturations and the worlds apply it as they apply the negative restrictions, and the
  Horn rules pass over it, since R3 and R4 would only spread `A` along links. An at-most
  or self restriction on a universal role, which OWL 2 DL forbids because the property
  is not simple, is left out and reported. The universal role is its own inverse in the
  role box. The top data property needs nothing new, since its rules are the EL index's,
  and so do the functional data properties, whose rule is local to a context and runs in
  the conjunction contexts as in any other.

**Singular contexts.** A context is singular when it has at most one instance. A context
that derives an individual is singular. A context `M` that links by `r` to a singular
context `N` holding `≤1 S.B`, with `r⁻` under `S`, and that holds `B` is singular too,
since every instance of `M` is an `S`-neighbour in `B` of `N`'s one element, and `M` is
empty when `N` is. A context keeps the flag and tells each predecessor that it is
singular, when it becomes singular and when a predecessor comes later, and a predecessor
that one of its at-most restrictions counts takes the flag from it. Singularity says
nothing about having an instance, which `Real` says.

**R7, the predecessors of a singular context.** Kazakov's rules have no rule over two
predecessors of one context, because without nominals the contexts of a Horn ontology
unravel into trees in which every element has one predecessor, and R5 and R6 cover the
successors and the predecessor of each element. A nominal is one element with any number
of predecessors, and so is every context that singularity reaches from it. This is the
interaction that HermiT's NI rule and the Nom rule of the rooted calculus handle, and the
earlier design work on this item recorded its simplest case, `A ⊑ ∃r.{a}`, `B ⊑ ∃r.{a}`,
an inverse functional `r` and `B(b)`, which entail `A ⊑ {b}` and which no rule above
derives. R7 closes it. At a singular context `N` holding `≤1 S.B`, two real
predecessors `M_1` and `M_2` that the restriction counts, linked by roles whose inverses
are under `S` and holding `B`, have one instance each and the two instances are one,
since both are the `S`-neighbour in `B` of `N`'s element. The two contexts exchange their
subsumers, Horn successors, backward links with what they know of each predecessor, and
loops, now and as they come, and the two roles are checked against the disjoint and asymmetric roles, as R5
checks the roles of merged successors. A loop of `N` by a role under `S` counts `N`
itself among the neighbours when `N` holds `B`, and then `N` and a real counted
predecessor exchange the same way, where the loop case of R6 today gives the predecessor
`N`'s core and loops only. R7 creates no context and no fresh individual. A context learns
that a predecessor is real from the predecessor, through a conclusion beside `Real` that a
real context sends to each successor it links to and that a context sends to its
successors when it becomes real. Only the fifth instantiation sends it.

**R8, role clashes at a singular context.** Disjoint and asymmetric roles clash on a pair
of elements, and the Horn rules check them today where R5, R6 or a loop puts two roles
between one pair. A nominal puts two roles between one pair without any of these, which
the design review of this section found. With `r` and `s` disjoint, `A ⊑ ∃r.{a}` and
`A ⊑ ∃s.{a}` make `A` unsatisfiable, and with `r` asymmetric, `{a} ⊑ ∃r.A` and
`A ⊑ ∃r.{a}` make the ontology inconsistent, while no at-most restriction fires and no
context derives a nominal beside `a`'s own. R8 has two cases, both at a singular context
`N` and both unconditional, since each concludes that a context is empty. Two backward
links into `N` from one source `M` by roles that clash make `M` unsatisfiable, since
every instance of `M` would have both roles to `N`'s one element. A forward link from `N`
to a context `X` by `r_1`, among the successors of its existential restrictions or its
Horn successors, and a backward link from `X` by `r_2`, where `r_1` and `r_2⁻` clash,
make `N` unsatisfiable, since `N`'s element would have an `r_1`-successor in `X` and
every instance of `X` has `r_2` to `N`'s element. The second case covers the asymmetric
example at `a`, whose forward link goes to `A` and whose backward link comes from `A`,
without a chain in the ontology. The first covers the disjoint example at `a`, whose two
backward links come from `A`. It also covers two sources that are one element, since the
exchange gives either the other's subsumers and Horn successors, so that the target sees
both links from one source, and two targets that stand for one individual, since each
gives the individual its backward links. R8 runs on a singular context's own state and
sends only `owl:Nothing`.

The soundness of the additions follows the reading of a context. A conclusion moves
between two contexts only when every instance of each is the same element, which the
exchange between a real context and its individual and the exchange R7 makes both
establish, and a backward link moves to a context without that condition only when the
link holds of the context's individual, which `P ⊑ ∃r.M` and `M ⊑ {a}` give.
Singularity propagates along a link into a singular context through an at-most
restriction, and the argument above is the whole of it. R7 needs both predecessors real
because `M_1 ⊑ X` for a subsumer `X` of `M_2` holds only when `M_2` has the instance that
every instance of `M_1` equals. R8 concludes emptiness, which needs no instance.

**A successor that holds an individual.** R3 and R5 link a context to the conjunction of a
successor with the fillers of its universals, or of the successors an at-most restriction
counts, and make a context for the conjunction. When the context is real and the
conjunction holds an individual `a`, they send `a` the other members of the conjunction as
subsumers and link the context to `a`'s own context, and make no context. The step is
sound, since the context has an instance, the instance's successor is in the conjunction,
and the only element of the conjunction is `a`, so `a` is in every member and the instance
has `a` as the successor. It loses nothing, by the list of what reads the conjunction's
context. That context would be real, as the successor of a real context, and would derive
`a`, so the exchange above would give `a` its subsumers, its loops, its Horn successors
and its backward links with what they know of each predecessor, and would give it `a`'s.
The rules that read a successor are the EL rules over a backward link, R2 and R4, the
`SuccIn` conclusion that R5 and R6 count, the `LinkTo` conclusion, the singular flag that
a counted predecessor takes, and R7 and R8 at the successor, and each of them reads the
successor's subsumers, loops, flags and backward links, which `a`'s context holds as the
conjunction's would, with the context's link, its fillers and its realness among them.
The context's own state differs only in the id of the successor it names, which four
readers observe. R3 and R5 read the core of the successor with that id, which for `a`'s
context is `a` and for the conjunction's is a set that holds `a`, so a later extension or
merge of either holds `a` and takes the same step. R6 sends a predecessor the core of
the successor that is the same element, which is `a` where it was the conjunction, and a
context that derives `a` takes `a`'s subsumers, the other members of the conjunction
among them. R8 compares the ids of a singular
context's successors with the ids of its predecessors, to find an element that two
clashing roles join to the context. The conjunction's context and `a`'s have the same
Horn successors after their exchange, so one of them is a predecessor of the context by
a role exactly when the other is. The comparison therefore finds `a` on both sides where
it found the conjunction on both, and a contradiction that it sends a predecessor reaches
`a` in either form. The step itself compares the id of the successor it extends with `a`
and adds no link when they are equal, since the context already names `a` by that role.
The set of a context's successors, the `SuccIn` conclusions that name their sender and
the record of the cores R6 has sent are keyed by the id and hold `a` where they held the
conjunction. The order of dominated successors compares ids as well, and a run with
individuals does not use it. When `a` is the context itself, the members go to the
context's own list, each once in a flush, and the activation applies them before it
ends. A context that is not real keeps the
conjunction, since what the conjunction holds is then true of `a` only where the context
has an instance, which a world decides. To let the step apply from the first saturation,
a run with the Horn rules
over an ontology with individuals makes `owl:Thing` and each individual real when it
initializes their contexts, where the rounds between the saturations did so before, and
the rounds keep the facts of universal roles and the keys. A context that becomes real
after R3 or R5 made a conjunction for one of its successors keeps the conjunction, which
is then real and exchanges with its individual as before, so the conjunctions a run makes
depend on the order of delivery while its answer does not. On the four assertion-heavy
files of the development set, whose property assertions between individuals lie under
universal restrictions and ranges of transitive properties, every conjunction but 44 to
116 of 3,098 to 42,249 held an individual and was real, and each repeated its
individual's closure.

**An assertion under a range.** A domain of `r⁻` is a range of `r` in a run with the Horn
rules, so an assertion `r(a, b)` over a role with either had the context of `{b}` with
the range as its successor. That context derived `b` and exchanged with `b` as every
context that holds an individual does. It also took `b`'s Horn successors, so where `b`
is a predecessor that an at-most restriction of a singular context counts, the context
was a second such predecessor and R7 identified it with `b`. Every subsumer of `b` then
went three ways. The index links the restriction of an assertion to `b`'s own context
and tells `b` the range, as [the EL classifier](#the-owl-2-el-classifier) argues for
individuals, so the run makes none of these contexts (item 1025).

**Guarded Horn rules.** When a new predecessor triggers R7, the rule looks for
pairs only if the predecessor is real and the current restriction counts it.
The rule visits the same predecessor pairs in the same order when the run
continues. It checks the run's bounds periodically during the scans and after
a restriction that makes a pair or sends a message. The scan of the roles that
clash is charged before the lookup. Successor counting and singular propagation
read the existing at-most restrictions one at a time.

A Horn link to a successor is covered when the context already holds a link
by a different subrole to that same successor. When the new role has an inverse,
the covering inverse must exist and be a subrole of that inverse. This preserves
what R6, R7 and R8 can read at the target. The retained link matches the
superroles needed by the forward rules, the two operands of a composition,
and clashes inherited under subroles. The link retains the same source and
target for filler and realness propagation. The rule applies the coverage
check to Horn links in runs with individuals while the source already holds
at most sixteen successors. If the broader link arrives first, it stays.
R6 also omits a repeated core at a predecessor that is itself the successor,
whose core was scheduled when that context was initialized.

**Realness where R7 reads it.** R7 is the only rule that reads which predecessors of a
context are real, and it reads only the predecessors that an at-most restriction `≤1 S.B`
of the context counts, through a backward link by a role whose inverse is under `S`. R7
keeps that a predecessor is real by the predecessor alone, so the fact that one link
brings serves every counted link from the same source. Every at-most restriction that a
context can hold is an expression of the index, so the index lists the roles that none of
its restrictions counts in this way, and a link by such a role carries no `RealBack`. A
link by any other role carries it as before, from the rule of an existential restriction
and from the Horn rules when a real context makes the link, and from the context when it
becomes real, in the saturation and in a world. A context that stands for the same
element as the successor takes the backward link with its role, and the realness of the
link's source with it, and a loop's own member is counted through the context's loops.
A link that a chain composes carries no realness of its source, which can then arrive
only along another link from the same source, possibly by an uncounted role. When the
result of a composition is a role that a restriction counts, the index therefore keeps
no list, and every link carries `RealBack` as before. A chain can reach a counted role
through an inclusion of the top property under the restriction's role, which the check
that the restriction's role is simple does not see. A run of the Horn rules over an index
with individuals makes `owl:Thing` and every individual real as it initializes their
contexts, and a context is initialized before it applies a conclusion, so in that
saturation the rule of an existential restriction sends them no `Real`. A world and a run
of the EL rules over the index still send it, since a world can reach an individual that
the global saturation never initialized and makes it real only then.

The former `SPARKLES_HORN_RULES` switch selected the comparison level. Level 0 uses the
earlier rule bodies. Level 1 adds guarded R7 and reads restrictions without copying
the list. Level 2 also uses covered links and omits the repeated core. Level 3
also sends `RealBack` only along a link that a restriction can count, and level
4 also sends `owl:Thing` and the individuals no `Real` from the rule of an
existential restriction. Level 5 reads `owl:Thing`'s direct at-most restrictions
from the index instead of copying them into every context, level 6 reuses
equivalent or covering negative `∃r.⊤` entries for range inverses, level 7
drops duplicate direct `∃r.F` index entries when an unfolded-free universal
`∀r⁻.∃r.F` propagates the same pair, and level 8 skips R3 sends to nominal
successors already covered by R4 or an earlier real flush. The classifier uses all of
the level 8 reductions under their structural guards.

**At-most restrictions of `owl:Thing` on the index (level 5).** In a Horn run
without disjunctive rules, an at-most restriction `≤1 S.B` told directly of
`owl:Thing` that appears as no premise of any told subsumption, conjunction,
existential, disjointness, universal-role fact or at-most filler is lifted out
of `owl:Thing`'s told list into `HornIx::top_atmost`. Every Horn rule that
reads a context's at-most restrictions (`succ`, `back`, `fill`, `succ_in`,
`pred_in`, `self_loop`, `propagate_singular` and R7) reads `HornIx::top_atmost`
ahead of the context's own list, and `at_most` passes over restrictions already
present on the index. Contexts therefore derive neither `Sub(≤1 S.B)` nor a
private copy of the restriction or pending merge, and a leaf context with no
loops and no successors returns from `back` without allocating `Extra`. In
absorption, any `≤1 S.B` listed in `HornIx::top_atmost` is treated as global,
and incremental table reuse checks `HornIx::top_atmost` for equality.

**Equivalent and covered range inverses (level 6).** A property range `Range(s, C)`
with an inverse role `i = s⁻` acts as the negative existential `∃i.⊤ ⊑ C` on
`owl:Thing`. When `owl:Thing`'s existential table already holds a negative
entry `(r, e_r)` with `i ⊑ r` and `e_r` already implies `C`, every link under
`i` already derives `C` through `e_r`, so the index adds no second entry. When
an existing entry `(r, e_r)` has an equivalent role `i ≡ r` with `e_r = ∃r.⊤`,
the index attaches `(e_r, C)` to `e_r`'s told subsumers instead of allocating a
duplicate `Node::Exist(i, ⊤)` and duplicate backward links into `owl:Thing`.

**Direct negative existentials beside universal restrictions (level 7).** In a
Horn run without disjunctive rules, a negative existential `∃r.F ⊑ G` whose
filler `F ≠ ⊤` has an inverse role `i = r⁻` that is linked, is not universal
and has no chain automaton receives the told subsumption `F ⊑ ∀i.∃r.F`. Because
`∀i.∃r.F` is neither unfolded nor global and `i⁻ = r`, R4 on `∀i.∃r.F` pushes
the identical `(r, ∃r.F)` pair onto `props` and sends `∃r.F` along every
backward link under `r`. Dropping `(r, ∃r.F)` from `F`'s direct existential
table avoids pushing the pair twice and sending `∃r.F` twice across every
backward link.

**Nominal successors covered by R4 and flushed prefixes (level 8).** When a
real, satisfiable context holds a universal `∀s.A` whose filler `A` is not a
nominal, and links by `r ⊑ s` to a nominal successor `n` from which the context
already holds a backward link under `s⁻`, R4 over that backward link already
sends `Sub(A)` to `n` (and `BOTTOM` reaches `n` if the context later becomes
unsatisfiable). Because extending `n` at a real context with non-nominal
fillers only calls `send_named(n, ...)` without creating a conjunction context
or a new link, R3 skips queuing or sending any non-nominal filler already
covered by R4. When domination tracking is off, `HornSt` also records the
prefix `(flushed_alls, flushed_succ)` already flushed during a real,
satisfiable dirty flush, so later dirty flushes inspect only new universals for
previously flushed nominal successors while still inspecting all universals for
newly added nominal successors and falling back to full `extend` whenever a
filler is a nominal.

**Witnesses and worlds.** The reachability condition of the EL rules of individuals stays
the mechanism that makes a conclusion that depends on a class having an instance hold
only where it does. The rules that read whether a context is real are the exchange from
a context to its individual, R7 and the facts of universal roles, and the keys between
the rounds, and every other rule, R8 included, runs the same in the global saturation and
in a world. A world for a class makes the class and what it reaches real, so a class
whose global subsumers are incomplete reaches a context that one of these rules would
read as real. Each such context is a witness. A context that is not real, derives an
individual and has a subsumer, a Horn successor or a loop that the individual lacks is
one, which extends the EL witness by the Horn successors and loops. At level 2
the individual already has a Horn successor when its own retained link covers
it by the rule above. The witness check applies this criterion at any successor
count. The individual may have obtained its subrole link without ever receiving
the broader link. A context that is not real and that an at-most restriction of a
singular context counts as a predecessor is one, since R7 identifies it with another predecessor only where it has an
instance. A context that is not real and holds a fact's restriction on a universal role
is one, as today. The keys read the links of a real context to named individuals and its
data values, which come from its subsumers and its Horn successors, so a context that
derives an individual and is not real adds a key record only when it has a subsumer or a
Horn successor the individual lacks, which makes it a witness of the first kind. The
world's check that no real context is unsatisfiable reads realness too, and an
unsatisfiable context that a class reaches makes the class unsatisfiable by the EL rule
for `owl:Nothing` already. The simplest case of R7 shows the
second kind, since `A` is not real in the global saturation, derives no individual and
reaches no context that does, so without it `A` would get no world and `A ⊑ {b}` would be
missed. The kinds are sufficient, by the list of rules that read realness, and not
necessary, since `A ⊑ ∃r.{a}` with an inverse functional `r` alone makes `A` a witness
whose world finds nothing. A cheaper criterion would need an argument of its own and is
not built, since the worlds cost little on the files measured, as the
[Outcome](#outcome) records for item 868. A run with the Horn rules marks the real contexts whenever the ontology has
individuals, from the first saturation on, where a run of the EL rules does so only after
a merge, a key or a universal role, because R7 reads the real predecessors of the global
state and R3 and R5 read whether their own context is real.

Each named class whose context reaches a witness is classified again in a world, as
before, and the worlds extend to the conjunction contexts. The global table of
conjunctions outlives the saturation, which it does today for the statistics, the views
over the contexts include its contexts, and the witnesses and the classes reaching them
are found over them too. A world has a table of its own for the conjunctions that its
rules create, whose ids lie above the global table's. The world's sink looks a
conjunction up in the global table first, which no world changes, and then in its own,
and reads a conjunction's core from whichever table holds it. A core is a sorted set of
the index's expressions and never names a conjunction context, so a world's table is
bounded as the global one is. The world's copies, its table and the states of its own
contexts count against the world budget beside the saturated state, as the copies do
today, and the Horn budget and its fallback to the EL rules cover the world's bytes and
the global table as they cover the first saturation. A world makes a context real from
the global state without a copy today, and then sends `Real` to its EL successors and its
subsumers to its individuals. In a run with the Horn rules it also sends `Real` to the
Horn successors and the predecessor's realness to every successor, and a context that
the world copies does so through the rules. The world runs the fifth instantiation of the
rules on one thread, keeps only the conclusions the global state lacks, and flushes the
pending work of R3 and R5 at the end of each activation as the saturation does. Its
answer, the class's subsumers and whether it is unsatisfiable, is the same in any order of
delivery, since every rule derives a consequence of the ontology and the fixpoint is the
least one over the conclusions, while the set of conjunction contexts a run makes on the
way can depend on the order, as it does in the global saturation today. The facts of
universal roles and the merges of keys apply in a world between its saturations as
before, and in a run with the Horn rules a key merge exchanges the two individuals'
backward links and loops with their subsumers, through the exchange above, since each
individual's context derives the other and is real.

**Completeness.** The argument is Kazakov's with the identifications below, and this
section states it as an argument and not as a proof. For a named class `D`, take the
world of `D`, in which `D` is real, whether or not the run executes it. When `D` reaches
no witness, the list of rules that read realness says that the world's subsumers of `D`
are the global saturation's, which is what the run answers, so the model below serves
for both. Build a model from the real contexts of `D`'s world as the paper's Theorem 4
does, with the paper's choice of the successor that holds the most and its reuse of the
predecessor where it serves, and with three identifications. `D` has an element in it,
which is what a subsumption the world does not derive needs. Each individual is one
element, which every real context that derives the individual stands for, and these
contexts agree on their subsumers, backward links and loops by the exchange, with their
ids and bookkeeping apart. Each real singular context that derives no individual has one
element, which the contexts R7 identified it with share, and they agree the same way.
Every other real context unravels into trees from these elements. The told axioms hold
at each element by the paper's argument for the axioms without nominals. A nominal `{a}`
holds at `a`'s element alone, and every context that derives it maps there. An at-most
restriction `≤1 S.B` at an element counts its successors, which R5 merged into one, its
predecessor in a tree, which R6 identified with the successors, its loops, and, at a
singular element, every predecessor, all of which are real and which R7 identified
pairwise, so they are one element. Disjoint and asymmetric roles hold on each pair by the
checks of R5, R6, the loops and R8, which together cover every pair that two roles can
share, since a pair shares two roles only through a merge, a loop or a singular element.
A universal restriction holds through R3, R4 and the automata as before, and one on a
universal role holds everywhere through its fact. The data restrictions hold by the EL
rules' argument, and the keys by the rounds. The gate below is evidence for the argument
on the ORE 2015 DL sample and on generated ontologies, and not a proof.

**Termination and cost.** The normalized vocabulary is finite, so a run has at most
exponentially many conjunction cores, each with finitely many subsumers, links, loops,
flags and partners, and the rules add conclusions only, so a fair saturation ends, in a
world as in the global saturation. R7 and the exchange add no symbol, and the conclusions
they move can make R3 and R5 create contexts, which the same bound covers. The number of
worlds is at most the number of named classes, and each can approach a Horn saturation of
its own, so the Horn budget counts them, and the scans of R7 and R8 over a singular
context's predecessors, which are quadratic in their number, poll the run's stop as the
long rules do. `Stats` gains no count of the witnesses and the worlds, since the API
compatibility check guards the struct. An ontology without
individuals, functional data properties or top properties runs the code it ran before,
which the EL identity gate checks byte for byte, and the Horn files without individuals of
the development set are checked the same way. The Horn files with individuals were
measured against the build that left their Horn axioms out, in interleaved rounds on
`atlas`, which the gate paragraph below and the
[benchmark report](../../benchmarks/el-classification/RESULTS.md#horn-individuals) give.

**Gate.** The gate is the Horn stratum of the ORE 2015 DL development set, 73 files, of
which HermiT 1.4.5.519 classifies 68 within 1200 s, and among them the 47 files with
individuals, functional data properties or top properties, whose Horn axioms the
comparison before this item left out, 44 of which have a reference. On four threads the
classifier's taxonomy equals
HermiT's on 34 files and is sound on 33, with no difference against HermiT on any file,
where the build before the item was equal on 23 and sound on 44. Every axiom the 33 files
still leave out is outside the Horn rules' scope: anonymous individuals in 29 files, and
datatypes outside OWL 2 EL or data cardinalities in 4. The reader refuses `ore_ont_9881`
for an invalid IRI in both builds. The 25 Horn files without individuals and the 298 EL
files of the EL identity gate keep their taxonomies byte for byte, on one and eight
threads for the EL files, and the disjunctive rules keep every refusal of individuals,
data properties and top properties. Hand cases cover each rule above, on one and eight
threads, each with HermiT's answer: the simplest case of R7, a cascade of three singular
contexts, a loop that an at-most restriction counts at a nominal, the two examples of R8
and their forms through a context that derives the individual and through two contexts
R7 identified, R5 and R6 with a nominal on either side and with a nominal acquired by a
merge, a universal restriction on the top property and on its inverse held by a real
context and by one that is not, a functional data property beside a universal
restriction, a key beside an inverse functional property, a Horn class assertion, a
conjunction context that a world creates, an at-least restriction of two with a nominal
filler, and a world whose first new conclusion is `Real`. Three unit tests deliver the
conclusions of one context in each order a saturation can produce them, for a Horn
successor made after its source became real, a member registering after its individual
has loops and Horn successors, and the filler of a counted loop arriving last. A
differential run of 300 generated Horn ontologies with nominals, inverse roles,
functionality, universals, self restrictions and disjoint and asymmetric roles, written by
the dl603 fixture generator with a family of its own and seed 692, equals HermiT's
taxonomy on every file on one and eight threads, where the build before the item left
axioms out on 290 of them. The `dl_*` suites and the `sparkles-owl` library tests pass.
The [record](../../benchmarks/el-classification/runs/2026-11-10-horn-individuals-atlas-0f944b5c/record.json)
holds the judgements, the exclusions, the generator and the timings, which the
[benchmark report](../../benchmarks/el-classification/RESULTS.md#horn-individuals)
discusses.

**Out of scope.** Enumerations of several individuals in a positive position need case
analysis and stay with the rooted run. Chains through the top property stay in item 663. A cheaper
witness criterion is not built. Item 1281 later took anonymous individuals, as
[Anonymous individuals and top-property inclusions](#anonymous-individuals-and-top-property-inclusions)
describes. Data cardinalities
beside the disjunctive rules are item 768, keys over data properties item 1385, counting
with item 728 and incremental runs after a change with item 753.

### The disjunctive rules

Item 603 classifies ontologies whose axioms outside OWL 2 EL need case analysis with the
consequence-based calculus of Bate, Motik, Cuenca Grau, Tena Cucala, Simančík and
Horrocks (*Consequence-Based Reasoning for Description Logics with Disjunctions and Number
Restrictions*, JAIR 2018), written from the paper over the EL classifier's contexts. It
covers ALCHI, which adds unions, complements and universal restrictions in every position
to the EL classifier's language, with inverse properties and property hierarchies.
Transitive properties and chains are taken through the automata of Horrocks, Kutz and
Sattler, which unfold the universal restrictions, negative existential restrictions and
ranges on the properties they reach, after the reductions that
[reduced automata of the disjunctive rules](#reduced-automata-of-the-disjunctive-rules)
describes. A run that does not count reads an at-least
restriction in a positive position and an at-most restriction in a negative one as the
existential restriction they imply, which keeps ALCHI's models. The rules run when an
axiom needs case analysis and the ontology has no individuals, data properties, or top
and bottom properties. Otherwise the Horn rules
take what they can, and the axioms that need case analysis stay left out and reported, as
do nominals and property hierarchies that are not regular. A run whose only obstacle is its
data properties takes them as the datatype checker's atoms, with the valid clauses of each
checker component, with counting or without it and in a rooted run, as the
[Outcome](#outcome) describes for items 768, 1385 and 1386. `Stats::tier` is `Disjunctive` for such a run, and
`Stats::clauses`, `dl_contexts`, `dl_stored`, `dl_tests` and `dl_testing` count its
clauses, the contexts that held them, the clauses they stored, the candidate subsumers it
tested and the time the tests took.

Both positions of `ObjectHasSelf(r)` use the unary atom for the diagonal of `r`.
The property of a self restriction must be simple, including a restriction normalized
by OWL 2 EL. The same atom represents the diagonal of its inverse. A reflexive property supplies
the atom at every element. Role inclusions connect the diagonal atoms, and a universal
or negative existential meets a diagonal with both endpoints bound to the same element.
The unfolded transitions of role chains use the same rule, so a loop can be the first
or last edge of a chain. An irreflexive property makes its diagonal unsatisfiable.
Asymmetry and disjoint roles use the ordinary role-clash conditions with the endpoints
identified. A successor stored in the same context as its predecessor remains a
separate term. Only a diagonal atom establishes that the endpoints coincide.

The counted rules count the current element as its own neighbour. A run without the
root does so when its diagonal sources can reach a simple counted role in either
direction, and a chain cannot produce a loop on a simple role. A rooted run does so
whenever it has diagonals, since equality can turn any edge into a loop. For each
counted role S and filler B of an at-most or lazy clause, normalization then adds the
unary atom of `S(x, x) ∧ B(x)`. It is the diagonal of S when B is ⊤, and otherwise the
conjunction of that diagonal with B, which the same atom represents for the qualified
role and its inverse. Every counted pair gets the atom, because an equality can give a
second role a loop that no role inclusion predicts.

The at-most rule takes x as a candidate beside the predecessor and the successor terms,
with the clauses of that atom as its premises, and a new premise of the atom fires the
rule with x fixed. The head keeps every pair equality, such as `x ≈ f(x)` and `x ≈ y`,
together with the premises' bodies and other head literals, since the current element
can equal either of two witnesses that differ from each other. A run without the root
packs `f(x) ≈ x` with the other equalities of a successor term, ordered above the atoms
over x. The Eq rule with it rewrites `B(f(x))` to `B(x)`, an edge `s(x, f(x))` to the
diagonal of s and `f(x) ≈ y` to `x ≈ y`, and Factor can give `x ≉ y`. These two literals
of x and y take the run's general form. A clause whose head holds `x ≈ y` beside
literals over the predecessor goes to the predecessor through Pred, where `x ≈ y` becomes
`f(x) ≈ x`. A clause with `x ≉ y` in its head stays in its context, since that literal is
not a trigger of Pred and dropping it would strengthen the clause.

A rooted run keeps these equalities in the general form, and the rules at the constants
count a ground holder the same way. The maximum over a constant or a successor term of
one takes the holder itself from its qualified diagonal, and a new premise of that
diagonal fires the rule with the holder fixed. The Horn rules of the root combine two
atoms only at a constant, so a separate rule derives the qualified diagonal at a
successor term of a constant from its two premises. The qualified diagonal crosses a
mixed `x ≈ u` as the diagonal of a role does, and the blocking of other rewrites by
`x ≈ u` is unchanged.

A run without the root gives a minimum of two or more globally disjoint witness
classes, which assumes that no holder is its own neighbour. A holder with a loop can
make that encoding unsatisfiable when the ontology is not. A run without the root that
counts the current element and has such a minimum, even on a property that no loop
reaches, therefore normalizes again with the witness terms of each holder (item 1555).
A fresh holder M stands for the minimum `≥n r.F`, with `M ⊑ ∃r.B_1 ⊓ … ⊓ ∃r.B_n`, each
B_i below F, and the clauses `M(x) → f_i(x) ≉ f_j(x)`, as in a rooted run. A unit of M
or a clause whose maximal literal is M over x gives the inequalities, and the Eq, Ineq
and Factor rules treat them as they treat the inequalities that Factor makes. Every
model of the ontology extends to this encoding by choosing n different neighbours of
each holder as its witnesses, which may include the holder itself, so it keeps the
models that the disjoint classes lose. The attempt disables number-order rewrites,
whose names and blockers stand for the disjoint classes, although the discarded first
pass still applies the order and can shift expression IDs and derived work. When the
attempt passes the bound on derived conclusions, the run retries without holder-conditional
witnesses before it classifies without counting. If OWL 2 EL took no
self or reflexive axiom, that retry uses the disjoint classes and leaves out self and
reflexive axioms outside OWL 2 EL. The historical comparison with `Limits::dl_steps`
disabled retained the one-thread schedule retry after a parallel attempt. If OWL 2 EL
already took a diagonal, disjunctive normalization declines the disjoint-witness route
and the classifier falls
back to the Horn rules while keeping that EL axiom. The earlier
fallback also covers a role that is not simple in a number restriction, a disjointness,
an irreflexivity or a self restriction, and the cases of the Nom rule. It retries
without the self or reflexive axioms outside OWL 2 EL, and a diagonal already taken by
OWL 2 EL sends the run to the Horn rules. Both paths report any excluded axioms. The
uncounted run uses the same fallback when its new eligibility would leave out a counting
axiom that the Horn rules take.

The axioms with two or more disjuncts become clauses, and the others stay told subsumers
of the EL index, so the EL rules still derive every unit. Each context keeps its clauses in
a store with indexes by maximal literal, and a new clause that a stored one subsumes is
dropped, while the stored clauses it subsumes are deleted. A marker `A → A` stays, since it
records a hypothesis a predecessor sent. All contexts share one total order on literals,
with fresh classes first, then named classes, then other atoms, and the literals over a
successor above those over the context's own element. Under a total order a context decides
its units and its satisfiability, and a named subsumer that only a case analysis gives
stays inside a clause. The run therefore takes the canonical model of each class's
context, built from its clauses with an empty body in the order of the literals, and tests
each named class that model makes true and that is not a unit. A test is a context whose
core is the class with the candidate's complement. All of a class's candidates are tested in
one context first, and when that context is unsatisfiable each is tested alone, since most
fail. A test that holds adds the subsumer to the class's units, and the saturation goes on
until no class has a new candidate. An earlier order kept the named classes incomparable,
so that every context answered for them at once, but on ore_ont_5438 it let clauses keep
many maximal literals and the run did not end within 300 s.

The Succ rule takes the cautious strategy of the paper by default. A unit existential
restriction uses the EL rules' successor, and a conditional one uses a hypothetical
successor of its own, whose core is empty and which takes the hypotheses as markers.
`Limits::expansion` set to `Expansion::Eager` makes the successor's core everything that
holds of it for certain, with a context of that conjunction when it is more than the EL
successor's core. Both strategies give the same answers on the fixtures and the random
tests.

`Limits::partial` makes a classification that its deadline, its cancellation or its memory
budget stops after saturation begins answer with what it proved instead of failing. The
flag was introduced for the disjunctive rules and is now shared across the EL, Horn and
disjunctive tiers (item 714; see the Outcome subsection below and
[the reasoning guide](../../reasoning/README.md) for the EL and Horn phase-by-phase
recording and memory-admission details). The answer's `Classification::complete` is false,
`incomplete` lists the classes whose subsumers it may miss, and `consistency` is
`Consistent`, `Inconsistent` or `Unknown`. A stopped worker gives back the conclusions it
did not apply and delivers the messages it holds, and an inference the stop cut off marks
its context, so that every context with work left shows as open. In the disjunctive rules,
a class is complete when every context it reaches is closed, none of its candidates is left
untested and the ontology is consistent; consistency is decided when `owl:Thing`'s context
is unsatisfiable, or when it and every context it reaches are closed, and when it is unknown
no class is complete. The taxonomy of a partial answer is built from its proved subsumptions
closed transitively, after non-taxonomy saturation state is freed. A partial answer that
still exceeds the memory budget fails with the memory error without downgrading to a weaker
tier, and the next run starts again. A class whose context the stop came before is open too,
and so is the consistency while `owl:Thing` has no context.

Phase 7's surfaces give the partial answer to every caller of a classification.
`ClassifyRequest::partial` and `ClassifyRequest::expansion` carry the flag and the
strategy, and the JSON operation, `POST /$/ontology/{ds}/classify`, the Python, Node.js
and JVM bindings and `sparkles ontology classify --partial --expansion` take them. Every
answer gives `tier` and `consistency`, and a partial one has `partial` true, `complete`
false and the open classes under `incomplete` with `incompleteCount`. The `complete` of
the JSON and of `Classified::complete` stays true only for a run that finished and reported
no axiom left out. The flag records the run's termination and coverage. Item 823
tracks calculus completeness, including the selection and delivery assumptions
that item 1229's [counting argument](#closure-of-counting) uses. The dataset
keeps no partial answer. A request that writes its taxonomy,
asks for the functional-style answer or runs a ROBOT-compatible command refuses or ignores
the flag, since none of them can say that a taxonomy is partial. The command line takes
`--timeout`, notes a partial answer on stderr and exits with status 2 for one that is
otherwise clean. Each surface's tests classify a generated ALCHI ontology under deadlines
from a fiftieth of a full run's time upwards, and check that a partial answer is never
complete, that it lists its open classes and that its consistency agrees with the full run
or is unknown, which an inconsistent ontology gives when stopped early. Item 719 extends
the Workbench with deadline, partial-answer and expansion controls and displays partial
hierarchies, open classes and unknown consistency, as [Outcome](#outcome) records.

A run of the disjunctive rules has the Horn rules' memory budget, 64 times the estimated
bytes of its index and axioms, at least 1 GiB, and no more than the caller's. The clause
stores and the table of clauses that contexts send each other count against it, and the
case analysis of one inference derives its choices one at a time and checks the bounds as
it goes. A run without the partial flag that passes the budget classifies again with the
Horn rules, leaves the axioms that need case analysis out and reports them, and sets
`Stats::dl_over_budget`. A run that neither counts nor is rooted also has a bound on the
conclusions it derives, `Limits::dl_attempt_work`, of 384 for each class of the signature
and at least 2,097,152, past which it falls back in the same way and sets
`Stats::dl_attempt_over` too (item 990). On one thread such a run also falls back when one
product of its rules has more than `Limits::dl_attempt_width` choices (item 1011). ore_ont_3215 of the ORE 2015 DL sample, with
18,323 unions over a transitive property, needs this, item 713.

Counting is part of the disjunctive rules and became the default in item 896. The
classifier attempts counting when the ontology calls for it and the caller allows
rules beyond OWL 2 EL. Callers can select EL-only classification with `Limits::el_only`
or the example's `--el-only` option. If the counting attempt passes its bound, the
classifier can retry without counting. That retry reports the axioms that need counting
and treats a minimum as the existential restriction it implies.

Before item 896, five files of the ORE 2015 DL development set attempted counting. Without the
order between number restrictions none of them finished, and with it the two versions of
the Protein Ontology finished, as [its subsection](#the-order-between-number-restrictions)
records. The other three spent their attempt before they gave up where the run without
counting finishes. Item 728 replaced the clauses of every context and the hypothesis about
the predecessor, as [its subsection](#item-728s-clauses-for-counting-over-definitions)
records, item 894 added the order, item 897 gave compound qualifiers their names, and
item 896 refined counting and turned it on, as [Outcome](#outcome) records. A run that counts takes a number restriction that the Horn rules
cannot take, a functional or inverse functional property, disjoint properties or an
asymmetric property. The terms of a clause then include
equalities of the successor terms and of a successor with the predecessor, and the order
puts the literals of one function symbol above those of any smaller one, with the role
literal above the atom, the atom above an inequality and the inequality above an equality.
A minimum of two or more in a positive position becomes that many existential
restrictions with fresh fillers below the original and pairwise disjoint, which is
Kazakov's reading of the inequalities of the witnesses. A maximum in a positive position
becomes a fresh class that holds the at-most restriction, counted over the neighbours
of the qualified role that the filler defines. In a negative position a maximum or a
minimum above one is replaced by its dual. The rules are Eq, Ineq, Factor and the at-most
and qualified-role clauses of the paper's Table 1, with Succ and Pred reading the role
literals. A certificate that two successor terms differ, taken from a disjointness of
their atoms, cuts an equality between them from a clause whose body and head contain the
certificate's, so that the equalities of products of counting restrictions are not made.
An at-most clause that would equate more than 12 terms, make more than 16,384 subsets or
hold more than 65,536 literals in its products passes the work bound at once. A number
restriction on a role that is not simple declines the rules, as does an irreflexive role
that is not simple. A minimum above 64 is left out and reported, as in the Horn tier.

The equalities can make a context derive millions of conclusions that subsumption
discards, which the memory budget does not see. A run that counts therefore has a bound
of 262,144 derived conclusions, kept or redundant, which `Limits::dl_work` sets. In the
earlier comparison with `Limits::dl_steps` off, a run that passed it on several threads
started again on one because its count depended on the order of message delivery.
A run in steps keeps or passes its bound in the same way on every
number of threads and does not repeat on one. When the run that counts passes the bound,
on one thread or in steps, the run starts again without counting. That run leaves the
axioms that need counting out and reports them, as the classifier did before it counted,
and sets `Stats::dl_counting_over` and `Stats::dl_over_budget`. Unless it is rooted, it
takes the attempt policy of a run without counting, the bound of item 990,
`Limits::dl_attempt_work`, the limit on the width of a product on one thread and the
driver without steps, and it falls back to the Horn rules past that bound with
`Stats::dl_attempt_over` set. It differs from a run without counting in that it shares the
caller's deadline with the run that counted, keeps that run's memory peak in its
statistics and keeps no contexts for a later run, and on several threads an attempt near
its bound can answer in full on one schedule and fall back on another, as any attempt
can. A rooted run that starts again keeps the rooted bound. Any other run that neither
counts nor is rooted has the same bound, past which the Horn rules answer without a
repeat on one thread or a run without counting, as [Outcome](#outcome) describes. A run
that counts also charges the candidate entries that its Pred rule reads for a successor,
one conclusion for every 16, with the remainder carried in the context, as it charges the
reads of its scans for blockers. A rooted run that counts charges in the same way the
entries it reads when a shared ground clause looks for an ordinary edge to its successor.
That probe reads the context's explicit edges first and stops at the first eligible edge,
so it is charged only for the entries it read.
Such a run checks its bounds before each of these scans and again after every 256
entries the scan reads, whether they match or not. Pred can read millions of entries in such a run and derive nothing from them,
and without the charge the bound would not see that work. The entries an activation reads
depend on its premises alone, so a run in steps still keeps or passes its bound in the
same way on every schedule. In the earlier comparison with `Limits::dl_steps` off,
a parallel counting run's schedule still determined whether it passed its bound.
Of the 150 counting fixtures, all but four derive at most 21,747 conclusions on
one thread. `sriq-004` derives 369,367, `shiq-038` 815,758 and `shiq-046` 1.1 million, and
these need a raised `Limits::dl_work`. `shiq-028` passes any bound, which item 729
follows. `shq-041` derives 17,844 conclusions with the order between number restrictions
and 71,345 without it.

A context that has processed 256 of its clauses in one activation gives way to the
contexts that its worker woke. The count includes the minimums whose witnesses the
context released. It goes behind them in the worker's queue with its other
clauses left in its store, and its next activation takes them up. Before it gives way it
sends the products of the links and propagations that the activation stored, which a
context otherwise sends once its to-do list is empty, since its next activation pairs
only what that activation stores. A generated ontology in which the clause that gives a
context a class is the last of its share shows the need. Its context stored the
propagation of `owl:Nothing` over a role and gave way, and 375 of 511 unsatisfiable
classes were satisfiable on one thread. Without this step a
context on one thread derives everything it can before any other context runs, and what
the others conclude can make most of that work unnecessary. The generated ontology
`qz-0048` of item 897 shows it. Its class `C1` has six successors under a maximum of
three, and the successors have no model. The context of `C1` equated its successors in
2,122,545 conclusions on one thread before the successors' contexts ran, where three
runs on four threads derived between 2,152 and 26,775 because the successors'
contradiction arrived early.
With the step the run on one thread derives 29,625. Of the 750 ontologies of the counting
fixtures and the two fuzz sets, 25 derive a different number of conclusions on one thread
with the step, and 18 of them derive fewer. Seven come within the default bound, among
them `qz-0048`, and none leaves it. `shiq-013` derives 15,468 conclusions where it derived
102,896. The fixture `shq-041` without the order between number restrictions passed a
bound of 8 million conclusions on one thread, and it finishes in 71,345 with HermiT's
answer. One ontology of item 894's fuzz that derived 5.4 million conclusions passes a
bound of 8 million with the step, and it passes the default bound either way. Shares of
64 and of 256 clauses measure alike, a share of 1,024 loses the seven, and shares of 16
and of one clause move ontologies across the bound in both directions. The step does not
make the bound deterministic, which the steps of item 727 do.

A comparison run using the former `dl_steps: false` setting could answer in full or
fall back near the bound depending on the thread schedule. For `sriq-010`, the store
at the fixpoint held 3,229 to 6,762 clauses on four threads against 3,253 on one.
A fallback is always reported through the statistics and the axioms left out and is
never a different complete answer, so a caller learns from `dl_counting_over` whether
counting finished. [Deterministic scheduling](#steps-for-a-bound-that-every-schedule-shares)
removes this dependence for bounded counting attempts.

The generated `shq`, `shiq` and `sriq` fixtures equal HermiT 1.4.5.519 on every case that
Tier D takes whole with counting on, on one and four threads and under both strategies. Of 50 cases each,
Tier D takes whole 49 of `shq`, 48 of `shiq` and 16 of `sriq`, where the others name
individuals or pass the bound. Random tests of counting ontologies check that minimums of
two answer as the existential restrictions they imply and that a functional property
answers as a maximum of one on every class. No development file of the ORE 2015 DL
sample is taken whole with counting. Its counting files fall back when counting is on,
ore_ont_6485 after 205 ms on one thread against 7 ms without counting, and ore_ont_6952
and ore_ont_10140 after 1.4 and 1.7 s against 0.6 and 0.5 s. Bounds of 1, 4 and 16
million conclusions do not finish ore_ont_6485 either, and the last stops after 63 s. Its
20 clauses `⊤ → y ⊔ ≤(n-1) r.F ⊔ ≥(n+1) r.F`, one for each exact cardinality in a
definition, are copied into all 156 of its contexts, which hold 173,476 clauses at the bound of 262,144
conclusions. The copies are 3,120 of those clauses, and 12 contexts hold 6,190 to 7,199
clauses each, so sharing the copies would not end the run. With the definitions absorbed,
as in the experiment that PERFORMANCE-EXPERIMENTS.md records, the run stores 25,818
clauses at the stop, and the hypothetical successor of `∃s.HeteroAtom` holds 10,295 of
them. Their bodies combine the markers that each predecessor sends, such as
`∃r1.H` and `∃r1.Alkyl`, and their heads are disjunctions of `Y` literals for the cases of
the HeteroAtom union together with the qualified-role and successor literals of the at-most
clauses. The symmetric bond properties make those clauses count the predecessor too, item
731. The cost is not counting alone. A copy of ore_ont_6485 that replaces every exact and
minimum cardinality `=n r.F` and `≥n r.F` by `∃r.F`, with `owl:Thing` for an unqualified
filler, does not finish in 120 s on one thread on the build before counting, and takes
105 s with the premise index and the Pred check below. A copy that replaces only the exact
cardinalities classifies in 44 to 50 ms but leaves its four minimums of two out. Item 728
chose among the remedies, as its subsection below records, and item 894 holds the
calculus change that remains.
The normalization of a clause with a universal or a maximum
beside a class or an existential restriction keeps the class in the clause's body, which
classifies BioTop in 56 ms on one thread and 27 ms on four against 940 and 350 ms before.
Each clause store then indexes its processed clauses by their maximal literal over a
successor term, so that the premises of one such literal are found without scanning the
others of its term, and Pred checks that a new premise fits a place of a predecessor clause
before it gathers the clause's other premises. The inferences are the same, and in
interleaved runs on the laptop BioTop classifies in 0.59 of the time of the build before
on one thread and 0.44 on four, 44 and 23 ms, about Konclude's 23 ms, item 712. The
index holds one more id for each processed clause whose maximal literal is over a successor
term, which raises the peak heap of a one-thread run by 9.6% on BioTop, from 17.7 to 19.4
MiB, and by 3.3 to 3.5% on ore_ont_5438, ore_ont_13103 and ore_ont_16680. The speed costs
that memory, and the estimate counts it.

The classifier's answers equal HermiT 1.4.5.519's on the generated and hand-written
`alc`, `alch` and `shi` fixtures that the rules take whole, and are the same on one and
four threads and under both strategies. A random test of 20,000 small Horn ontologies with
inverses, chains and transitive properties gives the disjunctive rules' answer and the Horn
rules' the same taxonomy, and a random test of ALCHI ontologies stops each run at every
point of its cancellation and checks that each partial answer is part of the full one and
whole for every class of its signature that it reports complete. The deadline tests stop
runs before every class has a context. On the development set of the ORE 2015 DL
sample, the disjunctive rules take nine files of the `dl` and `dl-i` strata whole, and
their taxonomies equal the reference on all nine. Eight files of the strata have
individuals or data properties and stay sound, and ore_ont_3215 passes the budget. Of the 13
development files that classify slower than Konclude without them, the disjunctive rules
take only ore_ont_5940, whose taxonomy is now complete and faster than Konclude's. ore_ont_12141, BioTop,
classifies in Konclude's time on four threads, item 712. The taxonomies of the 298 ORE 2015 EL
ontologies, GO, ChEBI lite and every development file that the disjunctive rules do not
take are byte for byte those of the Horn tier on one and eight threads. The saturation's
arms for the disjunctive rules compile away in other runs. They first made the one worker's
activation too large to inline, and GO and ChEBI lite classified 0.9% and 1.4% slower on
one thread on the benchmark host. Each rule set now has a worker of its own that inlines
its activation, and with `sparkles-owl` in one codegen unit GO classifies on one thread in
0.99 of the time of the build before and ChEBI lite in 0.98, with the same taxonomies, as
the [code layout results](../../benchmarks/el-classification/RESULTS.md#code-layout) give.

#### Item 1525: anchored conditional contradictions

Before a context stores a clause, it searches its store for a live clause that subsumes
the new one. A clause with a nonempty head subsumes it only when its last head literal is
in the new clause's head, so the store keeps those clauses by that literal. A clause with
an empty head has no such literal. The store kept every one of them in a single list, and
every search read the whole list, even for a new clause with an empty body, which no
clause with a nonempty body subsumes.

The store now keeps the clauses with an empty head in two parts. The clauses with an empty
body as well, which subsume every clause, stay in the list. Each clause `B → ⊥` with a
nonempty `B` goes under one literal of `B`, its anchor. Such a clause subsumes a new
clause only when `B` is in the new clause's body, so its anchor is a literal of that
body. The search reads the list, then the buckets of the new clause's body literals, then
the buckets of its head literals as before. It reads body literals only, so a literal in
the new clause's head never reaches a clause through its anchor. A new clause with an
empty body reads no bucket. The signature test, the dead flag and the two subset tests
decide each clause that the search reads, as they did, so the search gives the same
answer as the list did. The anchor is the body literal whose bucket holds the fewest
clauses, and the greatest such literal on a tie. The choice reads only the store, so the
bound that admits an insertion and the insertion choose the same bucket.

The memory budget admits the buckets as it admits the store's other indexes. Before an
insertion it admits the growth of the bucket, a new key and a rehash of the map, the store
counts the exact bytes that the insertion adds, and the store's independent byte scan and
its copy include the map. A bucket costs a map entry and a vector beside the 4 bytes that
the list held for each clause, and the least-loaded choice favours buckets of one clause,
so the index takes more memory than the list for the speed of the search. Dead clauses
stay in their bucket, as they stayed in the list, and the search skips them by their
flag. The backward pass of an insertion with an empty head still reads every clause of
the store.

`SPARKLES_DL_ANCHOR_CONTRADICTIONS=0` keeps every clause with an empty head in the list
again, for measurement. The search reads both parts whatever the switch says, so a store
filled under both settings still answers exactly. With the switch off the map stays
empty, the search skips it without a read, and the metered search of the rooted rules
(item 1280) makes exactly the reads of the list. With the switch on, the metered search
reads one per body literal that it looks up and one per clause of a bucket. In a default
run those reads only set when the meter checks the bounds, since the meter charges no
conclusions for them. Only the marker diagnostic of item 1231 charges such reads to the
work bound, so its charges change with the search. The index spares the reads of
clauses outside the buckets that a search reaches, but each body literal that it looks up
is one more read. A store with one clause `A → ⊥`, searched for a clause `C, D → E`,
charges two reads for two lookups that miss, where the list charged one read for the
clause that its signature rules out.

Each store also holds the map when it is empty, which adds 32 bytes to every context's
store under both settings. On ore_ont_6952 with counting, whose run has 5,728 contexts,
the classifier's peak estimate rose by about 183 KB, from 124.18 MB to 124.37 MB.

The tests compare the index with the list. A unit test inserts random clauses into
stores under both settings and under a mixture of them, and checks after every insertion
that each clause with an empty head is in exactly one place, that the byte count equals
the scan and that the admitted bound covers the growth. The answers of the boolean and
metered searches must equal the list's after every insertion. Other unit tests cover
polarity, the genuine empty clause, a dead anchored clause, a metered search that stops
inside a bucket and an insertion that the budget refuses. The fixture test classifies
the `dl603`, `dl1061`, `dl1220`, `dl897` and `dl_repair_bounds` fixtures on one thread,
rooted and not, under both settings. Both settings give the same taxonomy, consistency,
completeness and incomplete classes. They also give the same twelve work counters,
including the stored clauses, the derived conclusions and the rooted counters, and the
same fallback flags. In the run with the index, an oracle checks every search against
the scan of all clauses with an empty head.

A census on the ORE 2015 DL development files ran in two passes, under both settings,
with one thread, the bound of 524,288 conclusions and a 20-second deadline. A run counts
as finished below when both settings returned an answer within 18 seconds. The first
pass ran each file ordinarily and stopped there for the 188 files whose run took and
stored no Tier D clause, and one file did not parse. It ran the other 18 files also with
counting and with the rooted option, 54 runs, and 43 of them finished. The second pass ran
every file with the rooted option alone, and 201 of its 206 runs finished. The rooted run
of ore_ont_16744 gave a complete answer under both settings after more than 18 seconds,
so it is left out of the finished runs, and it reached no Tier D store. Every run gave the
same answer and counts under both settings, or was stopped by the deadline under both.
Few stores hold many clauses with an empty head.

The census counts the entries of the list and the buckets that the searches reach,
taking each list or bucket at its whole length when the search reaches it. A search that
stops at an early hit inspects fewer clauses, so these totals bound the clauses that the
searches inspect from above and are not counts of them, nor of the reads that the meter
charges. In the 43 runs of the first pass that finished, the searches reached 46,926
entries, where the list's searches reached 134,858. In the 201 runs of the second pass
that finished, they reached 450,002, where the list's reached 2,061,190. Most of those
entries come from ore_ont_541, whose Tier D attempt passes its work bound, after which the
run classifies with the Horn rules. In the runs that finished, the lists and buckets that
the searches reach are therefore 2.9 to 4.6 times shorter in total. The backward pass,
which reads every stored clause, read 37,996 and 135,870 clauses in those runs, fewer than
the entries that the anchored searches reached. The runs that the deadline stopped hold
most of the entries. In the stopped run of ore_ont_9663 with the rooted option, the
anchored searches reached 979,422 entries and the list's 5,427,694, while the backward pass
read 10,003,593 clauses. Item 1565 follows the backward pass. The
[development results](../../benchmarks/el-classification/RESULTS.md#anchored-conditional-contradictions-on-ore-2015-dl-development-files)
record the census and the timings.

Release timings on one Boat worker found no difference that the rotation's own rule
separates from noise. Each arm carried the switch with a one-byte value, so that the size
of the environment was the same in all of them. Each of ore_ont_12141 ordinarily,
ore_ont_6485 with counting, ore_ont_541 rooted and ore_ont_6952 with counting ran twelve
rotated rounds of the base, the index and the list. The median ratio of the index to the
list was 0.99, 0.97, 1.02 and 0.97, and each file had rounds on both sides of 1. Four
alternating rounds of ore_ont_9663 with the rooted option, whose Tier D attempt passes
its work bound before the Horn rules classify it, took 11.4 and 11.5 seconds with the
index and 12.5 and 10.7 seconds with the list, with the same taxonomy, conclusions and
peak estimate. The comparison leaves the difference unresolved, and the timings of whole
runs cannot separate the cost of the clauses that the index spares from the rest of the
run.

#### Item 728's clauses for counting over definitions

This subsection is the design of item 728, written before its code. It decides how a run
that counts, without the root of a rooted run, takes an exact or minimum cardinality in a
negative position, which is the form the right-to-left direction of a definition such as
`AcylGroup ≡ CarbonAtom ⊓ =1 hasDoubleBondWith.OxygenAtom ⊓ =2 hasSingleBondWith.OrganicGroup`
gives, and where the witnesses of a minimum saturate, so that ore_ont_6485, ore_ont_6952
and ore_ont_10140 of the ORE 2015 DL sample classify with counting on. The three files are
in the `dl-q` stratum. The first has 15 definitions of this shape over the symmetric bond
properties, with the union fillers `HeteroAtom`, `HalogenAtom` and `CarbonGroup` and
pairwise disjoint atom classes. The other two are versions of the Protein Ontology with
1,014 and 1,020 cardinalities in 30,363 definitions such as
`PR_000024883 ≡ =3 has_component.MOD_00041 ⊓ PR_000024871` over 83,036 classes, six
transitive properties, 26 unions and no universal restriction. Rooted runs keep their
order, their rules and their witnesses as the section on nominals describes, and nothing
here changes them.

The normalization before this item follows the paper's Table 1 after the structural
transformation. `=n r.F ⊑ y` becomes the clause of every context `⊤ → y ⊔ M ⊔ H`, where
`M` is a fresh class that holds `≤(n-1) r.F` through the at-most clause DL4,
`M(x) ∧ r_B(x, z_1) ∧ … ∧ r_B(x, z_n) → ⋁ z_i ≈ z_j`, with `r_B` the qualified role of
`r` and the negative form `B` of `F`, and `H` is the conjunction of `n+1` existential
restrictions with fresh pairwise disjoint fillers below `F`, which is the paper's DL2 with
the inequalities read as disjointness. For `n = 1` the maximum is the universal
restriction `∀r.N` in place of `M`, where `N` is the fresh complement class of `F`,
disjoint with `B`. A minimum `≥n r.F` in a positive position makes `n` witnesses in the
same way, `∃r.b_i` with fresh `b_i ⊑ F` pairwise disjoint, and each witness has the
context of its own filler `b_i` as its successor, since the index gives an existential
restriction its filler's context. The paper names this translation as the source of its
own reasoner's difficulty with number restrictions, where each application of an at-most
clause to the clauses that define the neighbours gives a complex clause that gives rise
to numerous others, and it writes that the problem seems inherent in transforming number
restrictions as Table 1 shows.

The traces of the counting attempts, at the bound of 262,144 conclusions, show two
different costs. On ore_ont_6485 the attempt derives 281,019 conclusions in 137 contexts,
90,522 of the universal rule over successors, 38,264 of the at-most rule, 32,118 of the
unfolding, 30,341 of the qualified-role clauses, 26,229 of the disjointness certificates,
21,808 of the universal rule over the predecessor and 17,089 paramodulations, and every
context begins with the 20 body-less clauses. The form costs in three ways there. The
clause has an empty body, so Hyper derives it in every context. For `n = 1` the disjunct
`∀r.N` sends the marker `N` to every `r`-successor of the context and, since the bond
properties are symmetric, derives `N` of the predecessor. `H` is an expression, which the
order of atoms ranks above every fresh and named class, so it is the maximal literal of
the derived clause and Succ makes its hypothetical successors in every context. Those
successors share one context per fresh existential restriction and gather the markers of
every predecessor, each counts its predecessor over the symmetric role, and the equalities
of the at-most clauses rewrite the literals of a known successor onto a hypothetical one,
which sends them down the chain as markers. Absorbing the definition's named conjuncts
into the body of the clause, the experiment that PERFORMANCE-EXPERIMENTS.md records, cut
the stored clauses at the bound from 285,856 to 56,635 and still passed the bound, because
the named guard holds in every context of a carbon atom and the clause still spawned `H`
and sent `N` from each. On ore_ont_6952 the attempt derives 280,093 conclusions in 4,870
contexts against 214 without counting, 156,882 of the unfolding of the transitive
properties and 107,536 of Pred, and only two body-less clauses fire in a context. The
extra contexts are the witnesses, 1,575 of the minimums in a positive position and 2,589 of
the `H` disjuncts, and each repeats the unfolding of its filler's transitive properties in
a context of its own and sends the clauses back through Pred.

The decision has three parts, the clause, the rank of `H` and the context of a witness.
All three are choices the paper's calculus leaves open, and none departs from it.

The first part writes the at-most disjunct of such a clause as the paper's at-most clause
itself, with the neighbours in the body and no holder. With counting, an exact
cardinality `=n r.F` in a negative position with `n ≥ 1` becomes the DL-clause

`r_B(x, z_1) ∧ … ∧ r_B(x, z_n) → y ⊔ H ⊔ ⋁_{i<j} z_i ≈ z_j`

and a minimum `≥n r.F` in a negative position that stands alone, with `n ≥ 2`, becomes

`r_B(x, z_1) ∧ … ∧ r_B(x, z_n) → y ⊔ ⋁_{i<j} z_i ≈ z_j`,

where `B`, `r_B` and `H` are as above and the `z_i` range over distinct neighbour terms,
the successor terms and the predecessor. Distinct variables do not assert distinct
elements, since the equalities in the head cover two variables that name one neighbour,
and an instance that repeats a term is a tautology, so the rule enumerates the subsets of
distinct terms. Both clauses are DL-clauses of the paper's Section 2.4, whose bodies may
hold atoms `S(x, z_j)` over neighbour variables and whose heads may hold any DL-literal,
with each `z_j` in the body, and the paper states that DL-clauses outside Table 1 are
handled correctly by its algorithm. For `n ≥ 2` the clause is the resolvent on `M` of the
two clauses it replaces, and `M` occurs in no other clause, so the two sets have the same
models over the ontology's signature. A model of the new clause satisfies the old pair
when `M` is read as `¬y ⊓ ¬H`, since where `M` holds with `n` qualified neighbours the new
clause gives `y`, `H` or an equality, and the first two are false. For `n = 1` there is
no holder to resolve on, and the clause is `r_B(x, z) → y ⊔ H`, which replaces
`⊤ → y ⊔ ∀r.N ⊔ H` together with `N ⊓ B ⊑ ⊥`. Where `y` and `H` are false the old pair
puts every `r`-neighbour in `N` and so outside `B`, and the new clause forbids every
`r`-neighbour in `B`, which is the same constraint, and where one of them holds both are
satisfied, so the two forms agree on every model of the normalized signature once `N` is
read as `¬B`, with `B` and whatever constraints it has kept as they are. Each form relates
to the original axiom through the structural transformation as the old one did, whose
models extend to the fresh names and restrict back to the original signature. The change
for `n = 1` is therefore a change of proof shape and not of meaning. The old form derives `N` of each successor and of the predecessor as markers,
and the new form waits for a neighbour's own context to derive that it is in `B`, which
the qualified-role clause of DL4 turns into `r_B` and Pred carries back. Soundness is the
paper's Theorem 8 and completeness its Theorem 9, which hold for any set of DL-clauses,
any expansion strategy and any context term order in the sense of its Definition 3, for
a query whose conditions C2 and C3 hold. The runs of this spec test subsumption through
refutation, in a context whose core holds the class and the candidate's complement and
whose query has an empty head, so C2 is vacuous and C3 is the Core rule. The rules that
apply the clause exist, since the at-most clauses of the holders already take their
candidates from the qualified-role literals over the successor terms and over the
predecessor, make one product per subset of `n` candidates under the bounds on the widest
clause, the subsets and the payload, and cut an equality that a disjointness certificate
contradicts. The new clause is such a product with an empty holder and with `y` and `H`
added to its head. It is derived whenever a new premise of a qualified-role literal over a
successor term arrives, with that premise fixed in the product, as the holders' clauses
are now, so that a term first counted under a conditional premise is counted again under
a later unconditional one, and for `n = 1` also once when a context starts, for the
predecessor alone.

The measurement revised the `n = 1` case. The clause `r_B(x, y) → y ⊔ H` with the
predecessor as its one neighbour is a hypothesis about the predecessor's type, and the
engine's hypotheses are the paper's markers `A → A`, which Pred discharges in the
predecessor, so every context that carries the inverse of the role speculates on it, and
with the symmetric bond properties of ore_ont_6485 that is every atom context for every
one of the fifteen definitions. Under the present rank `H` is maximal there and Succ
makes its witnesses everywhere, which a functional holder then equates with the
predecessor and with each other, and under the low rank `y` is resolved into the
definition's class wherever its guard holds, whose own holder then counts every
hypothetical witness in the context. Both attempts passed the bound, and the traces are
in the lane record. The `n = 1` case therefore takes the form `∃r.F ⊑ y ⊔ H`, which is
`=1 r.F ⊑ y` written as `⊤ ⊑ y ⊔ ∀r.¬F ⊔ H` with the universal restriction moved to the
left, and an existential restriction in a negative position as any other of the
normalization. A context derives `y ⊔ H` once it knows a neighbour in `F`, a successor
through the successor's own context and Pred, or the predecessor through the universal
rule over the predecessor, which derives `∃r.B(y)` in the neighbour's context from `B`
and the edge and sends it back, and never from a hypothesis. The two regressions of the
acceptance cover the predecessor as the only neighbour and beside a successor. The lazy
clause with the neighbours in the body remains the form for `n ≥ 2`, where it fires only
with `n` qualified neighbours, the predecessor among them.

The predecessor is a candidate neighbour whenever the context carries the inverse of the
qualified role, as a premise `r_B(x, y)` in the body of the product and not as a fact, so
the new clause for `n = 1` is derived with the body `r_B(x, y)` in every context that
carries the inverse, which with symmetric roles is every context the role reaches. That
clause does not go to the predecessor, since a clause goes there only when it has no
maximal literal of its own, every head literal being over the predecessor, and this head
is over `x`, and it has a body, so it never takes part in the canonical model. What it can
do is give its maximal literal to the rules, and under the present rank that literal is
`H`, so Succ would make `H`'s hypothetical successors from a conditional body in every such
context, and the first part alone would not stop the expansion of `H` on the symmetric
bond properties. The second part of the decision therefore ranks `H` below every fresh
class and every named class, as the lowest rank of the atoms over `x` in the order of a
run without the root, for the at-least conjunction of every clause that a cardinality in
a negative position makes, the exact cardinality's, the minimum's and the maximum's
`≥(n+1) r.F`. The paper's Definition 3 leaves the order of the atoms over `x` free, and
its Theorem 9 holds for every order the definition admits. The rooted order keeps the
named classes minimal and incomparable for its own completeness argument, and the second
part does not touch it. Under the new rank the derived clause `Γ → y ⊔ H ⊔ E` with `E` the
equalities first resolves its equalities, which rank above every atom over `x`, through
Eq, Ineq and Factor with the certificates, and then has `y` as its maximal literal. Hyper
takes `y` into the definition's clause `G ∧ y ∧ … → A`, whose conclusion has the named
class `A` and then `A`'s told subsumers as its maximal literals, and `H` becomes maximal
only once every literal above it is resolved away. The rank delays the expansion of `H`
and does not confine it. A class context resolves the literals above `H` away when it
holds a complement, as a context of `X ⊑ ¬A` does for `→ A ⊔ H` through the disjointness
of `A` and its complement, or a universal restriction or a negative existential
restriction that makes a case false, and then expands `H` itself, and a clause whose head
still holds a literal over a successor term or an equality above `y` keeps that literal as
its maximum. Where nothing resolves them, the clause `→ y ⊔ H` with an empty body enters
the canonical model of the context, which is built from such clauses in the order of the
literals, and makes `y` true when no other atom of its head already holds, so the
definition's class becomes true when its other conjuncts hold, and a candidate of the
context. The test context of that candidate holds its complement, resolves the class
away, and is left with `Γ → H ⊔ …` where `H` is maximal, so Succ makes `H`'s successors
there, the holder's at-most clause equates them with the known neighbours, the
inequalities of DL2 refute the equalities, and the test derives `⊥` when the count is
exact and stays satisfiable when it is not. This is the order in which the hypertableau
explores the disjunction, where the at-least restriction is expanded only when the other
disjuncts fail. The expectation is that most expansions of `H` move from the contexts that
have the neighbours to the tests, and the measurements record how many conditional
predecessor clauses each rank derives and how many hypothetical successors they make. A
candidate adds a test and never a subsumption, so the rank carries no soundness risk, and
the completeness obligation is the one the runs already meet, that candidates come from a
model of the context and that no required test is missed. The present rank is measured
beside the new one as the control.

The measurement of the rank. The low rank stays behind `SPARKLES_DL_LOW_H=1`, off by
default. On the fixture sriq-010 it diverges where the present rank finishes, because the
ontology's own clause `⊤ → ∃r1⁻.¬(C2 ⊔ C5) ⊔ ∀r0.¬C0 ⊔ ≥2 r1.C1` shares a clause with `H`
after Hyper, and once `H` ranks lowest the `≥2 r1.C1` witnesses are the maximal literal
in its place, Succ makes two more successor terms, and the functional role equates them
with the other neighbours, which multiplies the at-most products and the paramodulations
by about ten in one context. The rank moves the exploration onto the other disjuncts of
such a clause rather than delaying it. On the three files of this item both ranks pass
the bound, with the clauses of the first part and with the `n = 1` revision above, and
the products of one shared hypothetical successor context are the cost that remains.
That context, the hypothetical successor of `∃hasSingleBondWith.HeteroAtom`, is
registered by fourteen predecessors, holds the markers of all of them, and resolves the
union cases of `HeteroAtom` and `HalogenAtom` against every disjoint marker and the
predecessor-direction existential restrictions into tens of thousands of distinct clauses
over the predecessor, whose bodies combine the role atoms of different predecessors. Their
Pred products in one class context, with the at-most products and paramodulations they
feed, pass three million conclusions. A product now derives each distinct conclusion once,
since two choices whose premises share their literals merged to one conclusion and each
counted toward the bound, and that alone removed two thirds of the Pred conclusions of
that context. The product's record of the conclusions it has derived lives until the
product ends and is charged to the run's memory budget as it grows, so a wide product
whose conclusions are all redundant still stops the run at its budget. The remedy this leaves is the one named below, a hypothetical successor
keyed by the predecessor's restriction, so that no context combines the markers of
different predecessors.

The measurement of the keyed successor. The keyed successor was built and measured and
is not kept, and PERFORMANCE-EXPERIMENTS.md records it. A run that counts, without the
root, sent a conditional existential restriction to a context made during the run and
keyed by the predecessor's own existential restriction, when the predecessor is a
hypothetical successor, and by the predecessor's context otherwise, against the shared
context as the control. On ore_ont_6952 and ore_ont_10140 the two choices take the same
time and both pass the bound, since their cost is the witnesses' unfolding and not the
shared markers. On ore_ont_6485 both choices pass the default bound and the bound of four
million conclusions. With the keyed successor the
cost moves out of the hypothetical successors into one EL successor context, the
successor of a witness `∃r.b_i` whose fresh filler lies below a union, which derives 1.9
million paramodulations and 1.7 million lazy products of the four million. Its clauses
hold the union's cases, each case's existential restrictions as conditional successor
terms, eighteen of them, the lazy clauses equate the conditional qualified successors
under the cases, and each equality, maximal in its clause since the terms rank above the
atoms over x, rewrites every stored clause whose maximal literal is over the larger term,
and the rewritten qualified-role literals feed the products again. Without the keyed
successor the same four million spread over three class contexts. The keyed successor
removes the combination of predecessors' markers and leaves this cost, which is the
equality reasoning over conditional successors that the paper's Section 7 names as
inherent in its translation of number restrictions, so it is not a remedy for this file.

The third part gives the witnesses of one filler one context. A minimum `≥n r.F` in a
positive position keeps its `n` witnesses `∃r.b_i` with fresh fillers `b_i ⊑ F` pairwise
disjoint, since the terms must differ and the disjointness is what certifies that they
do, but each witness takes the context of `∃r.F`'s successor, the filler `F` with the
role's range, as its successor in place of a context of its own. The facts of a witness's
term and the core of its successor context are two different things, and the design
keeps them apart. The facts of the term `f_i(x)` are `b_i`, `F` and the role's range, and
the predecessor holds them in both paths that make a successor. For a unit witness it
holds them as unit clauses `⊤ → b_i(f_i(x))`, `⊤ → F(f_i(x))` and `⊤ → range(f_i(x))`,
which are DL2's `B_1 → B_2(f_i(x))` with `b_i ⊑ F` and the range unfolded, and for a
witness of `H` it holds them under the clause's body and beside its other head literals,
as `Γ → Δ ⊔ b_i(f_i(x))` and so on, since the unfolding of a conditional existential
restriction must give the term's own facts and not only the shared successor's. The
disjointness certificates read `b_i(f_i(x))` and `b_j(f_j(x))` from those clauses, unit
or conditional, so a clause `Γ → H` whose two witnesses of a maximum of one are equated
still derives `Γ → ⊥`. In both paths `b_i` goes to the shared context as a marker, which
the unit path must send as well, since making an EL successor sends a backward link and
no marker today. The selection is the paper's Definition 7 applied as its cautious
strategy applies it to DL2, whose witnesses all have `B_2(f_i(x))` as their one certain
atom and all take the context `v_{B_2}`, and the fresh filler changes only the name of the
term. The definition's condition is on the set `K_1` of the Succ rule, the successor
triggers that the predecessor holds as unit clauses over `f_i(x)`, and on the chosen
context's core being equal to the chosen subset of `K_1`. For a unit witness `K_1` holds
`b_i`, `F`, the range and the components of the flattened conjunction of `F` and the
range, since the predecessor holds each as a unit clause, and the chosen context's core
is exactly `F` with the range, the core the index gives `∃r.F`'s successor, so the
condition holds by the predecessor's premises and not by entailment. For a witness of `H`
the chosen context has the empty core, which is a subset of whatever `K_1` holds, and a
witness that later becomes a unit, through unit premises of its own, takes the unit
contract above from then on. The
marker `b_i` has no rule of its own beyond `b_i ⊑ F`, which the core satisfies, and its
disjointness with its siblings, which gives the clause `b_i ∧ b_j → ⊥` in the shared
context and nothing else. The witnesses of `H` are conditional, so nothing is certain of them and
their core is empty, and the hypothetical successors of all the witnesses over one role
and one filler share one context in place of one per fresh filler, which the definition
allows since an empty core is a subset of anything. Sharing is measured against one
context per witness, and the measured one is kept. The sharing follows what the trace of
ore_ont_6952 shows, that the witnesses repeat their filler's unfolding 4,164 times, and it
leaves each predecessor its copy of the shared context's clauses over the predecessor for
each witness term, which Pred makes once per term as DL2 requires.

Counting meets a union filler through the qualified roles, and only through clauses that
Pred can carry. The atom `r_B(x, z)` for a neighbour `z` is derived in the neighbour's
context from DL4's clause `r(y, x) ∧ B(x) → r_B(y, x)` and reaches `x` through Pred, so a
neighbour counts toward `=n r.F` only when its own context has derived that it is in `B`,
and the qualified-role clauses apply for every qualified role of a filler the neighbour
derives, whatever role the edge from the predecessor has. When the neighbour's filler is
a union, as `HeteroAtom → HalogenAtom ⊔ NitrogenAtom ⊔ OxygenAtom ⊔ SulfurAtom`, Hyper
resolves each case that has a qualified role in use into that role's atom over the
predecessor, and a conclusion goes to the predecessor once it has no literal of its own
left, as a disjunction of qualified-role atoms such as `r_B(y, x) ⊔ r_C(y, x)` or of
qualified-role atoms with other atoms over the predecessor. A case that is still an atom
over the neighbour's own element blocks that clause, and the case is resolved by the
neighbour's further inferences, Hyper, a disjointness, a universal restriction or a
negative existential restriction, which can remove it or turn it into an atom over the
predecessor, or stays and keeps the clause in the neighbour's context, where its canonical
model settles it. In ore_ont_6485 the qualified roles are those of the fillers of the
at-most restrictions, `OxygenAtom` over the double bond and `BromineAtom`,
`HalogenAtom`, `OrganicGroup`, `HydrogenAtom`, `Alkyl`, `CarbonAtom` and `CarbonGroup`
over the single bond, so a hetero atom gives a qualified-role atom under the halogen case
and under the oxygen case over the double bond, and the nitrogen and sulfur cases have
none, so a clause that holds them stays until something resolves them. The case analysis
therefore runs in the neighbour's context and, when a clause crosses, in the predecessor's
products, and not in every context of the ontology. One application of the at-most rule
is bounded in the number of its subsets, the width of its clause and the literals of its
products, and each subset's conclusions are the product of the premise lists of its
candidates, so a neighbour with several conditional premises multiplies them, which the
bound on derived conclusions covers as it does now. A disjointness certificate cuts an
equality only when the certificate's body and head fit the conclusion, so two cases known
to be disjoint cut the equality of two neighbours only once each neighbour's case is in the
clause. In ore_ont_6485 every pair of atom classes is disjoint, so fillers of different
cases are cut once their cases are derived.

The paths of the normalization that the decision leaves as they are. A minimum
`≥n r.F` beside named conjuncts in a negative position moves to the head as the holder of
`≤(n-1) r.F` with the named conjuncts as the body, as `dual` does now, so the four nested
minimums of two in ore_ont_6485, as in
`SulfurAtom ⊓ ∃d.OxygenAtom ⊓ ∃s.HeteroAtom ⊓ ≥2 d.OxygenAtom ⊑ y'`, give
`SulfurAtom ∧ ∃d.OxygenAtom ∧ ∃s.HeteroAtom → M ⊔ y'`, whose holder fires its at-most
clause only with two qualified neighbours and so is already lazy. A maximum `≤n r.F` in a
negative position keeps `⊤ → y ⊔ H` with `H` for `≥(n+1) r.F`, which the second part
ranks lowest as well, so that the clause makes `y` true in the model and expands `H`
where `y` is resolved away. Without counting a minimum in a negative position still reads
as the existential restriction. The eager strategy is not the remedy, since the
hypothetical successors of `H` have no certain core beyond the filler and the range, so
the strategy chooses the same shared context, which its measurement past the bound
showed.

The bounds and the fallback are unchanged. A run that passes the bound on derived
conclusions, the widest at-most clause, its subsets or its payload starts again as the
section above says, on one thread and then without counting, and reports it through
`Stats::dl_counting_over`. Every inference of the design is an inference of the paper's
calculus on DL-clauses, so a run that finishes is complete, and a run that does not finish
falls back and is sound. What the decision removes from the trace of ore_ont_6485 is the
body-less clauses, their holder premises in the products, and the universal rule's
propagation of `N`, and from the trace of ore_ont_6952 the repeated unfolding of the
witnesses' fillers, and what it leaves is the qualified-role clauses, the resolution of
the unions, the at-most products, the equality reasoning, Pred's copies per witness term
and the expansion of `H` where a test or a context with a maximal `H` asks for it. The
share of the universal rules in the first trace is not a predicted saving, since those
rules also serve the universal restrictions the ontology states. If the measurements show
the hypothetical successors of `H` still dominate, the next remedy is a hypothetical
successor keyed by the pair of the predecessor's own existential restriction, or its
class, and the successor's existential restriction, in place of one shared by every
predecessor of that restriction, which the paper's Definition 7 allows since a strategy
may return a fresh context for each application of Succ, and whose contexts are bounded
by the finite set of such pairs, with its context count and memory measured. A filter that
would derive the new clause only in a context whose clauses mention an at-most holder over
a role above `r` is not a remedy this design admits, since the argument that a model with
`n` successors and no such holder extends to one with `n+1` by a copy of a successor's
subtree fails with inverse roles, where a filler with an at-most restriction over an
inverse role forces every such successor to be a neighbour over another role that the
context does bound. Items 727, 729 and 731 keep their scope.

The acceptance is the gate of the roadmap row. The three files classify with counting on,
with `Stats::dl_counting_over` and `Stats::dl_over_budget` false and every axiom that
needs counting taken, so that neither the fallback of the bound nor the fallback of the
budget passes as a success, and no development file of the ORE 2015 DL sample costs more
than twice its run without counting, so that counting can be on by default. The
development files, the generated fixtures and the `shoi` and nominal fixtures give the
taxonomies of HermiT with no new timeout, on one and four threads, under both ranks, both
strategies and both choices of the witnesses' contexts. Two regressions cover the
predecessor, one where the predecessor is the only qualifying neighbour and one where it
counts beside a successor, and two cover the shared witness context, one where a maximum
of one equates two conditional witnesses of `H` and the certificates must derive `⊥`
under the clause's body, and one where a unit witness's marker must reach the shared
context. The two large files are measured apart from the first, with
the time of their normalization, their saturation, their candidate tests and the
completion of their counting, and the counts of the conditional predecessor clauses and
of the hypothetical successors under each rank are recorded.

The item ends with its gate not met, and it ships its clauses and its record. The first
part is kept, with the `n = 1` revision above, so an exact or minimum cardinality of two
or more in a negative position is the at-most clause with the neighbours in its body, an
exact cardinality of one is `∃r.F ⊑ y ⊔ H`, and rooted runs keep their former translation.
A lazy clause over a non-simple role fails the simple-role check as an at-most clause does,
and the run then leaves every disjunctive axiom out and reports it, as it did before the
item. The `n = 1` form needs no such check, since it counts no neighbours. The second part,
the low rank of `H`, stays behind `SPARKLES_DL_LOW_H`, off, since it diverges on `sriq-010`
and finishes none of the three files. The third part, the witnesses' shared context, is
not built, since the keyed successor's measurement showed that the cost of ore_ont_6485
lies in the equality reasoning over conditional successors, which no choice of the
witnesses' contexts touches, and it goes to item 894 with the two versions of the Protein
Ontology, whose cost it addresses. The product dedup and its memory charge are kept. On
`atlas` on one thread, release, with the binary of the keyed experiment set to the shared
contexts and the control rank, which is the path the revert keeps, the whole classification
of ore_ont_6485 takes 11 ms without counting and 190 ms with counting requested, where the
attempt passes its bound and the run classifies again without it, ore_ont_6952 takes 907
and 1,105 ms, and ore_ont_10140 927 and 1,128 ms, each with `Stats::dl_counting_over` set
and the answer of the run without counting. The generated fixtures with the 150 counting
cases and the `shoi` and nominal fixtures keep their results against HermiT on one and
four classifier workers, with the five `shoi` fixtures of item 822 falling back as before,
and the Tier D suite holds the regressions of the predecessor, of the simple-role check,
of the rooted translation and of the product record's charge. The development files of
the ORE 2015 DL sample were measured for time and not compared again against HermiT in
this item, since counting stays off and the run without counting is unchanged. The two
regressions of the shared witness context go to item 894 with the third part. Item 894 is
the calculus change for the equality reasoning that remains, from published calculi only,
with the hypertableau's merging of equated terms and Kazakov and Klinov's exploration as
the candidates named above, and its design precedes its code.

#### Item 894's cases and merging for counting

This subsection is the design of item 894, written before its code. It decides how a run
that counts, without the root of a rooted run, takes the case analysis that a union filler
puts into a successor, and it records what a replacement of the equality reasoning between
two successor terms must satisfy before it can be a decision, so that ore_ont_6485,
ore_ont_6952 and ore_ont_10140 classify with counting on. Rooted runs keep their rules,
their order and their terms, and nothing here changes them. The design cites the calculus
of Bate and others in JAIR 2018, the hypertableau calculus of Motik, Shearer and Horrocks
in JAIR 2009, the nondeterministic consequence-based procedure of Kazakov and Klinov at DL
2014 and the Horn-SHIQ calculus of Kazakov at IJCAI 2009, which [the Horn rules](#the-horn-rules)
of this spec implement.

The trace shows the cost that remains after item 728. The counting attempt on
ore_ont_6485 at the bound of 262,144 conclusions, with item 728's clauses, derives 274,640
conclusions and processes 73,403 clause records, where a record is a clause the store
queued and the rules then took as a premise, and its clause ids show at least 76,781
entries made across the contexts. The hypothetical successor of
`∃hasSingleBondWith.HeteroAtom`, which fourteen predecessors share, derives 140,889 of the
conclusions and processes 19,921 records. Of its derivations 109,560 resolve a case of the
`HeteroAtom` union against a disjointness certificate of another case, in clauses whose
bodies hold one to eight marker atoms after duplicates are removed, among them the role
atoms of three bond properties and the hypothesis `HeteroAtom` in two spellings, as the
class and as the conjunction that unfolds to it, and whose heads hold four to twelve
literals, the union's remaining cases beside the literals over the predecessor. At the
bound of four million conclusions, with the hypothetical successor keyed by its
predecessor so that no context combines predecessors' markers, one EL successor context,
the successor of a witness `∃r.b_i` whose fresh filler lies below the union, derives 1.9
million paramodulations and 1.7 million at-most products over the conditional successor
terms of the union's cases. The two costs have one shape. A context clause's body names
the hypotheses under which its head holds, so a clause is the conclusion of one branch of
a case analysis, and its head is the disjunction of the branches not yet taken. The
deterministic calculus derives every branch's conclusion as a clause of its own, two
spellings of one hypothesis give two clauses with different bodies that Definition 4's
syntactic subset does not relate, and two orders of the same premises give the same clause
twice as two attempts the store merges. An equality between two successor terms takes part
in the Eq rule when it is the maximal literal of its clause, and the rule then rewrites each clause whose maximal literal is over the larger
term into the equality's clause, each with the union of the two bodies and heads, and the
rewritten clauses are premises of the at-most products and of the next equality. The
hypertableau takes the same equality in one branch as the ≈-rule, which merges `s` into
`t` by replacing `s` with `t` in every assertion after pruning `s`'s descendants, a rewrite
of a few unit assertions. Kazakov and Klinov explore the branches of one context one at a
time, with units on each branch and the common conclusions of all open branches as the
entailed ones, and their Theorem 2 shows that a split of a disjunction into branches is
sound for each element separately. Kazakov's Horn-SHIQ calculus takes two successors that
an at-most restriction identifies as one successor whose filler is the conjunction of
theirs and whose roles are both, and never writes an equality.

The decision has two parts that are built, the cases and the witnesses' context, and a
third that is specified and not decided, the merge.

The first part gives each case of a union filler a successor of its own. With counting, an
existential restriction `∃r.F` in a positive position whose filler `F` is a union
`C_1 ⊔ … ⊔ C_k` in the ontology, or a fresh filler `b ⊑ F` of a witness of `H` or of a
positive minimum below such a union, is normalized as the disjunction of one existential
restriction per case, `∃r.(F ⊓ C_1) ⊔ … ⊔ ∃r.(F ⊓ C_k)` and
`∃r.(b ⊓ C_1) ⊔ … ⊔ ∃r.(b ⊓ C_k)`, each with a fresh conjunction class and a function
symbol of its own. The two forms are equivalent in every interpretation, since
`∃r.(A ⊓ (C_1 ⊔ … ⊔ C_k))` is `∃r.(A ⊓ C_1) ⊔ … ⊔ ∃r.(A ⊓ C_k)` and
`b ⊑ F ⊑ C_1 ⊔ … ⊔ C_k` makes `b` equal to `b ⊓ (C_1 ⊔ … ⊔ C_k)`, so the normalized
ontology has the same models over the original signature once the fresh names are read as
the conjunctions, and Theorems 8 and 9 give soundness and completeness as they do for the
Table 1 translation, since only the set of DL-clauses changes and the rules do not. The
case restrictions are conditional in the predecessor, since the clause that holds them is
`k - 1` literals wider than the clause it replaces, so each lies in `K_2` of the Succ rule,
and in `K_1` only where a context supports it as a unit, and its successor is what the
engine's `target` makes today for the restriction. Under the cautious strategy a
conditional case restriction gets a hypothetical successor context with an empty core and
the filler, the case and the union as markers, a case restriction that a context supports
as a unit gets its EL successor, and the eager strategy may give the context a core of the
atoms that are certain, with the markers of `K_2` outside the core sent as they are today.
What changes is which contexts exist and what each is sent. Each conditional case
restriction has a hypothetical successor of its own, and the distributed clause itself sends it the filler,
its own case and the union and never another case's existential restrictions. The Succ
rule still sends every marker of `K_2` that holds of the term, from every predecessor that
reaches the context and from the universal restrictions they carry, so a case's context
can receive another case's marker from a predecessor whose universal restriction puts the
successor in that case, or an exclusion marker that is disjoint with one of the cases, and
the union clause `F → C_1 ⊔ … ⊔ C_k`, conditional on `F`'s marker, can then resolve more
than once against disjointness certificates, each resolvent with the exclusion markers in
its body and not redundant against the marker clause of the case. The saving of the part
is therefore a measured hypothesis and not a guarantee, that the case contexts of the
three files hold fewer cases' restrictions and resolve the union fewer times than the
shared successor does, and the regressions include a restriction with two predecessors of
which one sends another case through a universal restriction and one sends a marker
disjoint with a case. The predecessor's clause carries the `k` alternatives, and the
Succ rule makes up to `k` successor terms for the restriction, one per case, whose
qualified-role literals are candidates of the at-most products. A product over two terms
of two cases of one restriction is redundant under this lemma. If the two qualified-role
premises both descend from one occurrence of the `k`-way clause `Γ_0 → Δ_0 ⊔ E_1 ⊔ … ⊔ E_k`,
if each keeps in its head the alternatives of the clause other than its own case, and if
each keeps `Γ_0` in its body, then the product's head holds `Δ_0` and every `E_i` and its
body holds `Γ_0`, so the product contains the `k`-way clause up to redundancy by
Definition 4 and the Elim rule drops it. A candidate of the at-most rule is a term with a
list of supporting premises, and the products enumerate every combination of the
candidates' supports, so the lemma certifies one combination and not a subset. The rule
drops a subset before the bounds on the widest clause, the subsets and the payload count
it only when two of its candidates have every pair of their supports covered by the lemma,
with an occurrence of the `k`-way clause in the context's store as the witness of the
redundancy, since then every product of the subset is redundant on arrival. A subset with
a support outside the lemma, such as an independent conditional support `A → r_B(x, f_1)`
beside the source-derived one, stays with its accounting, and only the individual
conclusions the lemma covers are skipped. Every other product keeps its equality
reasoning. In particular a case restriction that a context supports independently, as a
unit or under a premise that has dropped the alternatives, is not covered, and neither are
two cases of two different restrictions whose classes overlap, so an equality between
terms of different cases can still be derived and the Eq, Ineq and Factor rules take it as
before, and a regression holds source-derived and independent conditional supports of
one candidate together. The part applies in runs that count and without the root, since those are the runs
whose witnesses and hypothetical successors carry union fillers, and it applies to a union
of pairwise disjoint classes and to any other union alike, since the identity does not
need the disjointness. The witnesses of one restriction keep their pairwise disjoint
fillers `b_i`, and the certificates of the inequalities are unchanged, since the
inequality of two witnesses is between their fillers `b_i` and `b_j` and not between the
cases. A union of more than sixteen cases keeps the former translation. That number is a
heuristic that bounds the terms one restriction adds to a context, and it does not by
itself keep a context within the at-most rule's bounds on the widest clause, the subsets
and the payload, which stay as they are and are the measured quantities of this part,
since sixteen candidates and a maximum of five give 3,003 subsets for one fixed candidate
and pass the payload bound before any product is derived. The measurement records, for
each of the three files, the terms per context, the subsets the lemma skips, the products
derived and the work at the bound, under the former and the new translation.

The second part is item 728's third part, the witnesses' shared context, as that design
states it, applied after the first part, so that the `n` witnesses `∃r.b_i` of one case
share one successor context per role, filler and case, with `b_i` kept in the term's core
for the certificates and sent as a marker, and the unit path sends the marker as that
design says. It targets ore_ont_6952 and ore_ont_10140, whose cost is the witnesses'
repeated unfolding of the transitive properties, 156,882 of the 280,093 conclusions of the
attempt, and not an equality. The first part is measured on the two files before this one
is built, and this one is built when either file still falls back or still misses the
speed gate after the first.

The third part, the merge of two equated successor terms in place of the Eq rule, is
specified here and not decided, since the review of this design found that the simple
form of Kazakov's at-most rule over context clauses is not complete, and the item builds
the first two parts and measures them before it returns to this part. The simple form
derives from `Γ → Δ ⊔ f_1(x) ≈ f_2(x)`, where the terms are the successors of `∃r_1.K_1`
and `∃r_2.K_2`, the clauses `Γ → Δ ⊔ ∃r_1.(K_1 ⊓ K_2)(x)` and `Γ → Δ ⊔ ∃r_2.(K_1 ⊓ K_2)(x)`.
Each is entailed by the premises, so the form is sound, and it is not a replacement for
the equality, because the two conclusions do not say that one element carries both role
edges and both terms' accumulated facts. The ontology with `r_1 ⊑ r`, `r_2 ⊑ r`, `r_1` and
`r_2` disjoint, `A ⊑ ∃r_1.K`, `A ⊑ ∃r_2.K` and `A ⊑ ≤1 r.K` has `A` unsatisfiable, which
the Eq rule finds by rewriting one role literal onto the other term, and the simple form
derives only `∃r_1.(K ⊓ K)` and `∃r_2.(K ⊓ K)`, which add nothing, while a shared context
that takes both role markers derives the clash under both markers in its body, which the
Pred rule cannot discharge for either term, since neither term carries both edges. This
example is a regression of the item whatever form the part takes. A replacement must
therefore carry the identity of the element. Its merged restriction is `∃(r_1 ⊓ r_2).(K_1 ⊓ K_2)`
over the conjunction of the roles and of the fillers, as the Horn rules' successors carry
a set of roles and a conjunction of classes, and its context must take every positive and
negative fact of both terms, the certificates of their inequalities and the universal
restrictions their predecessor sends, so that the model construction of Theorem 9 can map
the term `f_1(t)` to the merged context in place of the rewrite `f_1(x) ⇒ f_2(x)` and find
every clause over either term true there. Its fillers are canonical conjunctions over the
finite set of the ontology's atoms, so that a merge of `K_1 ⊓ K_2` with `K_1` returns the
restriction it has and a repeated merge makes no new name, and the number of merged
restrictions is bounded by the subsets of those atoms and the role sets, which is the
eager strategy's bound and exponential in the ontology, not by the pairs of the initial
restrictions, since a merged restriction can merge again. Its function symbols take a
global well-founded order compatible with that reuse, since a symbol that is below its
inputs and reused for a merge with one of them cannot be below itself, and Definition 3
needs the order on function symbols to be well founded. Its schema must say which equality
of an at-most conclusion over a maximum above one it replaces and how the other equalities
of that head and their dependencies survive, how it takes an equality that arrives through
the Pred rule or through the Eq rule rather than through the Hyper rule directly, under
what certificates the qualification of each term by the counting qualifier `B` holds when
the term's filler does not imply `B` and the qualification comes from a conditional fact or
a universal restriction, and how the Ineq and Factor rules keep their contribution to
completeness once the equalities they consume no longer exist. Until a round of this
design meets those requirements and its completeness argument is reviewed, the Eq rule
stays for every equality, between two successor terms and between a successor and the
predecessor alike, and the first two parts are the item's implementation. If the first
two parts leave ore_ont_6485 past the bound or the speed gate, the item returns to this
part or to the nondeterministic exploration of Kazakov and Klinov as the remaining paths,
and the decision between them is a further round of this design.

The acceptance is the gate of the roadmap row. The three files classify with counting on,
with `Stats::dl_counting_over` and `Stats::dl_over_budget` false and every axiom that needs
counting taken, within the speed target, which for ore_ont_6485 is a run of at most the 18
ms of Konclude 0.7.0 on four threads and a goal of three to five times faster, and no
development file of the ORE 2015 DL sample costs more than twice its run without counting.
Each part is measured apart, behind a switch of the lane that the landing removes, on the
three files and on the counting fixtures, with the conclusions derived, the clause records
processed, the entries made and the contexts made under each setting, on one thread on
`atlas` beside the run without counting. The development files, the generated fixtures
with the 150 counting cases and the `shoi` and nominal fixtures keep their results against
HermiT on one and four classifier workers under both strategies, which means the full
taxonomy for every run that is taken whole and finishes, soundness and a reported fallback
for the cases the suite already records as falling back, `shq-041` and `shiq-028` of item
729 among them, and `shiq-046`'s raised work bound as it is, with no new timeout and no
new fallback. Regressions cover a union filler whose cases are not disjoint, where the
distribution is still the identity and a successor may be in two cases, a witness
`≥2 r.(C ⊔ D)` with `C` and `D` disjoint and a maximum of one for each case, whose two
witnesses must be free to take different cases, two case restrictions one context supports
independently so that the lemma does not apply and the equality is derived, two cases of
two different restrictions whose classes overlap, a conditional inequality certificate
after the distribution, a qualification by DL4 that reaches the predecessor by Pred, the
unfolding of a transitive property under a case, the rooted run's unchanged
normalization, the disjoint-role example of the third part, and the two regressions of
the shared witness context from item 728's design. The measured effect of each part is
recorded here when the item ships, and a part that measures no faster is not kept and
goes to PERFORMANCE-EXPERIMENTS.md.

#### Item 894's decision between merging and exploration

This subsection is the further round that the design above calls for when its first two
parts leave ore_ont_6485 past the bound. It records what the first part measured and why
the second was not built, shows where the three files' attempts spend their bound, and
decides between merging two equated successor terms and the nondeterministic exploration
of Kazakov and Klinov. The measurements are debug builds on one thread with the derivation
trace's tallies by rule and by context, which count derivations and not time, at the
default bound of 262,144 and at a work bound of 4,194,304.

The first part, built behind a switch of the lane, does what it was meant to do in the
contexts of the union's cases, where the derivations of the disj rule on ore_ont_6485 fall
from 110,668 to 28,407, and it makes no file classify. ore_ont_6485's attempt spends the
freed bound in the hypothetical successor of `∃hasSingleBondWith.CarbonAtom`, which 48
predecessors share and which derives 100,421 Pred conclusions at the default bound, and
spends the larger bound on lazy products, 245,820 of 594,991 derivations. The attempt on
ore_ont_10140 is the same with and without the part and the attempt on ore_ont_6952 nearly
so, since neither file has a union filler in the axioms that Tier D normalizes. On the
generated fixtures the part adds work wherever it applies, because each case of a
restriction is a successor term of its own and so a candidate of the at-most products.
`shiq-013`, `shiq-045` and `sriq-010`, three of the six fixtures that classify within a
raised bound, pass that bound and fall back, `shq-038` grows past 9 GiB, and fourteen more
fixtures derive two to a hundred times as much. The decision below does not use the part,
so it is not kept.

The second part is not built. Its target was the witnesses' repeated unfolding of the
transitive properties, 156,882 of 280,093 conclusions in a trace of ore_ont_6952 taken
before item 728's clauses landed. With those clauses the attempts on ore_ont_6952 and
ore_ont_10140 derive 3,350 and 3,698 unfoldings at the default bound, about one percent of
their work, so the part cannot change their fallback.

Every attempt stops at the work bound, which counts the derived conclusions and, at one
per sixteen, the certificate clauses that the equality simplification reads. On
ore_ont_6952 and ore_ont_10140 the largest rule at the default bound is again, with 46,709
and 72,613 derivations. The rule derives once more every stored clause with an equality or
an inequality of a successor term each time a new certificate of that term is processed,
so that a certificate that comes after the clause still simplifies it. In the hottest
context of ore_ont_6952, a protein complex with three successors of exact cardinalities
over `has_component` beside the successors of its definition, the rule derives 46,709
conclusions from 356 processed clauses at the default bound and 240,338 from 775 processed
clauses at the larger one. A diagnostic build that reports each rederivation that changes
the store found none among those 46,709, of which 46,617 are ones that the filter below
skips. The count is between 0.37 and 0.40 times the square of the processed clauses, since
each processed certificate derives every live equality clause over its term again and both
sets grow as the context saturates, and each rederivation reads the certificates of both
of its terms again, so the work grows faster than the square of the clauses. This is why
the rule's cost grows with the bound and why a larger bound only stops the attempt at a
context that has processed twice as many clauses. A filter that skips the rederivations
that the new certificate cannot change, kept as an experiment and not adopted, removes all
but 118 of them on ore_ont_6952 and all of them on ore_ont_10140. The attempts then spend
the larger bound on paramodulation, 247,395 and 223,556 derivations, in contexts that have
processed 1,681 and 2,276 clauses and are still deriving. ore_ont_6485's attempt without
the first part derives 1,522,033 conclusions at the larger bound, 575,550 of them
paramodulations and 127,945 rederivations, and 1,065,930 of them in one context. The three
files therefore spend their bound on equality reasoning between successor terms, through
the rederivation of the equality clauses that paramodulation makes and through
paramodulation itself once the rederivation is filtered.

The Eq rule makes this cost in two ways. It rewrites into the equality's clause every
clause whose maximal literal is over the larger term, so that each equality clause
multiplies the clauses over its terms, and the rewritten clauses, with the unions of the
premises' bodies and heads, are premises of the next products and equalities. And since an
equality is a literal of a stored clause, the certificates that refute it reach it only
through the rederivation above. Merging, as Kazakov's Horn-SHIQ calculus merges two
successors that an at-most restriction identifies, writes no equality between two
successor terms. Without such equalities the again rule has no clause to derive again, no
equality is rewritten into another, and the Factor and Ineq rules have nothing to take,
which the merge gives by construction. The transfer rule below still combines each clause
of a merged atom with each clause of a fact of a term it merges, so a merged term with `k`
clauses of its atom and `l` clauses of facts of its terms can take `k × l` transfers, and
a fact moves to every merged term whose atom holds and whose set contains its restriction.
That is the shape of the paramodulations of one equality. Whether the transfers and the
merged terms' contexts cost less than the paramodulation they replace is therefore a
hypothesis of this design, which the traces above do not show and the measurement below
decides.

The exploration of Kazakov and Klinov instead keeps no disjunction and takes one branch of
a context at a time. Its published calculus is for ALCHI, with no number restrictions, no
equality, no transitive properties and no nominals, so it says nothing of an at-most
restriction or of the predecessor's part in a count. Taking counting into it would mean
merging two terms within a branch, as the hypertableau's ≈-rule does, which would be an
extension of ours with a completeness argument of its own. It also replaces the store of
context clauses that the Pred rule, the hypothetical successors, item 728's lazy clauses
and item 804's rooted run are built on, so it is a new Tier D and not a rule of the
present one. Both paths change the inference system behind Theorem 9 and need an argument
of completeness. The merge's argument is given below, and it keeps every rule of the
calculus except the equalities of the at-most conclusions.

The decision is the merge. It changes the rule whose cost the traces measure and keeps the
calculus, its contexts and its other rules. The exploration stays the remaining path if
the merge's measurement fails, and the questions above about counting and completeness are
the design work it would then need. The merge applies in runs that count without the root.
Those runs have no nominals, no self restrictions and no reflexive roles, so no clause
holds a loop `S(x, x)` or an equality of `x`, and every equality is `f(x) ≈ y` or `f(x) ≈
g(x)` for successor terms `f(x)` and `g(x)`. Rooted runs keep the Eq rule for every
equality.

A merged term is named by the set `S` of the existential restrictions of the normalized
ontology whose successor terms it merges, with the function symbol `m_S` and the merged
atom `M_S`. A restriction `e` of the ontology has the set `{e}` and its own symbol `f_e`.
The merge of two terms with the sets `S` and `T` is the term of `S ∪ T`, interned during
the run in a table beside the Horn rules' table of conjunctions, so a merge with a term
whose set contains the other's returns that term and a repeated merge makes no new symbol.
The name is the set of restrictions and not a pair of unions of roles and fillers, since
two different pairs can have one union, as `∃r.A` with `∃r.B` and `∃r.A` with `∃r.(A ⊓ B)`
do, and the transfer below may move facts only from the terms of the restrictions in the
set. A merged atom is a name of its own and never an existential restriction of the
ontology, so the rules do not unfold it, and a merged term has the facts that the transfer
and the calculus's other rules derive for it and no others. The merged symbols are bounded
by the subsets of the ontology's existential restrictions, an exponential bound like that
of the calculus's own contexts, so the run terminates. The function symbols are ordered by
the size of their set, then by its sorted members. Each set names one symbol, so the order
is total on finitely many symbols and well founded as Definition 3 requires, and a symbol
is above every symbol whose set is a proper subset of its own. A merge that returns one of
its inputs adds no symbol and no pair to the order. The context order places the merged
atoms over `x` above the named classes, as it places every atom that the normalization
makes, and no merged atom is a predecessor trigger, so condition 5 of Definition 3 holds
as before.

The at-most rule and item 728's lazy clauses are the only rules of these runs that would
write an equality between two successor terms. No clause of the ontology holds one, since
a minimum is normalized to witnesses with pairwise disjoint fillers. The Eq rule rewrites
a successor term only into the predecessor once such equalities are gone, and the Pred
rule of these runs sends only atoms and role atoms over the predecessor, so neither rule
makes one. Where the at-most rule or a lazy clause would write `s(x) ≈ t(x)` for two
successor terms with the sets `S` and `T`, it writes the merged atom `M_{S ∪ T}(x)`, which
is the atom of the larger term when one set contains the other. Each equality of an
at-most conclusion over a maximum above one becomes a merged atom of its own, and the
conclusion's equalities with the predecessor, its other literals and its body stay as they
are, so `Γ → Δ ∨ ⋁ s_i(x) ≈ s_j(x)` becomes `Γ → Δ ∨ ⋁ M_{S_i ∪ S_j}(x)` with `Δ`
unchanged. A merged atom leaves the head when it is made if two of its terms have
certificates of classes in one disjointness set under the clause's body and the rest of
its head, as the equality leaves it today. The disjoint-role rule derives the clash of two
disjoint roles over the merged term once both role literals are transferred, which decides
the disjoint-role example above. Neither needs a later rederivation, since a certificate
that arrives after the merged atom reaches the merged term through the transfer, and the
clash in the merged term's context returns to the atom's clause through the Pred rule.

The merged symbols are sound under definitions that add no consequence over the ontology's
signature. Read `M_S(x)` as the statement that the terms `f_e(x)` of the restrictions `e`
in `S` are one element, and `m_S(x)` as that element where `M_S(x)` holds. Where it does
not, read `m_S(x)` as the element that corresponds to `f_e(x)`, for the least `e` in `S`,
in another copy of the model. The disjoint union of a model with a copy of itself is again
a model of the ontology, since these runs have no nominals, and no role relates an element
to the other copy. The disjoint union of any model with its copy therefore has an
expansion that satisfies the definitions, and it satisfies the same clauses over the
ontology's signature as the model, so the definitions add no consequence there. A rule's
conclusion is a consequence of the ontology with the definitions. A role literal of
`m_S(x)` makes `M_S(x)` true, so an at-most conclusion's merged atom holds where its
equality does, whether its terms are terms of the ontology's restrictions or merged terms,
since the equality of `m_S(x)` with `f_e(x)` or with `m_T(x)` makes every term of `S ∪
{e}` or of `S ∪ T` one element. A transfer holds since `M_T(x)` makes `f_e(x)`, for `e` in
`T`, and `m_T(x)` one element, and the simplification by certificates holds since two
terms in disjoint classes are two elements while `M_{S ∪ T}(x)` makes `m_S(x)` and
`m_T(x)` one.

The transfer rule gives the merged term the facts of the terms in its set, which the
requirements above call the identity of the element. From a clause `Γ_1 → Δ_1 ∨ M_T(x)`
whose maximal literal is the merged atom and a clause `Γ_2 → Δ_2 ∨ L(f_e(x))` with `e` in
`T`, whose maximal literal `L` is a class atom over `f_e(x)` or a role literal between `x`
and `f_e(x)` in either direction, it derives `Γ_1 ∧ Γ_2 → Δ_1 ∨ Δ_2 ∨ L(m_T(x))`. A unit's
literals over `f_e(x)` take part in place, as they do in the Eq rule. These are the
literals over a successor term that a clause of these runs holds apart from the equality
`f_e(x) ≈ y`, which the transfer does not move and need not, as the argument below shows.
A merged term's own facts do not move to a larger merged term, since the model below maps
only the terms of the ontology's restrictions, so every transfer starts at a term
`f_e(x)`. The context of a merged term thus takes every fact of its terms, their
certificates among them, and the universal restrictions of the predecessor reach it
through its transferred role literals. The Succ rule makes the merged term's successor
context as it does for any successor term and sends it the transferred facts as markers.
The merged terms are candidates of the at-most rule like any successor, through their
transferred role literals, so a count that needs three terms in one element merges a
merged term again.

The completeness argument extends the proof of Theorem 9 in Appendix C. Appendix C.2
builds the model fragment `R_t` from the ground clauses `N_t` of the context of a term
`t`, and Appendix C.3 unfolds the context structure into the rewrite system `R`. Both
constructions and Lemmas 13 to 28 rest on the forms of context clauses, on the order of
Definition 3 and on the saturation under the Core, Eq, Ineq, Factor, Pred and Succ rules.
The merged atoms are unary atoms over `x` and the merged symbols are function symbols of
sort a, the order extends as above, and those rules are kept, so `R` is built as there and
the lemmas hold, with the merged symbols in its Herbrand universe. The proof uses this
productive interpretation and not an arbitrary model of the clauses, since in `R` every
atom that is true in `R_t*` and whose terms `R` does not reduce is the maximal literal of
a generative clause of `N_t` whose other literals Lemma 16 makes false, and such a clause
is an instance of a context clause that can be a premise of the rules. Lemma 29 shows from
the saturation under the Hyper rule that `R*` satisfies each clause of the ontology, and
its proof holds unchanged for every clause except the at-most clause of DL4 and item 728's
lazy clauses, which have its form with atoms over `x` added to the head and whose Hyper
conclusions are changed. For these clauses the same proof gives a weaker property. If the
body atoms over `t` and `S_B(t, u_i)` hold in `R*` for `n + 1` different neighbours `u_i`
of `t` that `R` does not reduce, then Lemma 27 makes each of these atoms true in `R_t*`,
the rule applies to the context clauses behind their generative clauses, and by Lemmas 18
and 22 its conclusion is in `N_t` up to redundancy and true in `R_t*` while its premises'
other literals are false. One of its head literals is therefore true. It is an atom over
`t`, an equality of a `u_i` with the predecessor, which would reduce `u_i`, or a merged
atom `M_{U_i ∪ U_j}(t)` of two of the successor terms, where `U_i` is the set of `u_i`.

The qualification of a term by the counting qualifier `B` is the first clause of DL4 at
that term, which Lemma 29 covers at a merged term as at any other term, whether its `B`
comes from a conditional fact, from a universal restriction of the predecessor applied to
a transferred role literal, or from the term's own context. So `S_B(t, m_T(t))` holds in
`R*` when `S(t, m_T(t))` and `B(m_T(t))` do, and Lemma 27 makes it true in `R_t*`, where
the weaker property reads it.

The model is then the part of `R*` that the merged terms leave uncovered. A successor term
`u` of `t` that `R` does not reduce, with the set `U`, is covered when `R*` makes `M_T(t)`
true for a set `T` that strictly contains `U`, so the atom of a merged term never covers
that term itself. For a covered term choose such a `T` that is maximal by inclusion. Then
`m_T(t)` is not covered, since a true atom of a strictly larger set would contradict the
choice, and since the sets are finite every covered term has such a representative. The
interpretation `I` has as elements the terms that `R` does not reduce and that are reached
from the constant `c` through successors that are not covered. Its atoms and role atoms
are those of `R*` over these elements, and the value of a function symbol `f_e` at an
element `t` is the normal form under `R` of `f_e(t)` when that term is not covered and of
`m_T(t)` for the chosen `T` when it is. The representative occurs in `R_t`, since the
transfer gives it the atoms of `f_e(t)`, so its normal form is an element of `I`.

`I` satisfies the clauses of the ontology. A clause with no function symbol and no
equality in its head, such as DL1, DL3, the first clause of DL4 and DL7 to DL9, holds in
`I` since it holds in `R*` and `I` keeps the atoms of `R*` over a subset of the terms that
`R` does not reduce, closed under predecessors, with the role atoms between neighbours as
there. The at-least restrictions of these runs are witnesses with disjoint fillers, so the
clauses of DL2 are `B_1(x) → S(x, f_e(x))` and `B_1(x) → B_2(f_e(x))`, and no clause of
the ontology holds an inequality. At an element `t` with `B_1(t)` the proof of Lemma 29
makes both atoms over `f_e(t)` true in `R_t*`. If `f_e(t)` is neither reduced nor covered,
it is an element and both atoms hold of it. If `R` reduces `f_e(t)` to the predecessor,
both hold of the predecessor as in Theorem 9. If `f_e(t)` is covered, each atom and the
atom `M_T(t)` have generative clauses in `N_t`, the transfer of the context clauses behind
them is in `N_t` up to redundancy and true in `R_t*`, and its other literals are false, so
the atom holds of `m_T(t)` and of its normal form. For the at-most clause and a lazy
clause, suppose that an element `t` with the body atoms and none of the head atoms over
`t` had `n + 1` elements `u_i` with `S_B(t, u_i)` in `I`. Each is the predecessor of `t`
or a successor that is not covered, and the weaker property makes `M_{U_i ∪ U_j}(t)` true
for two of the successors. If `U_i ∪ U_j` strictly contains `U_i`, that atom covers `u_i`,
and otherwise `U_j` is a proper subset of `U_i` and `M_{U_i}(t)` covers `u_j`. Either
contradicts the choice of elements, so every count holds in `I`. `I` agrees with `R*` over
`c`, so it does not satisfy the query clause, and the ontology does not entail it.

The equalities and inequalities that remain need nothing more. An equality `f(x) ≈ y` of a
stored clause needs no transfer. When `R` makes it true at `t`, `R` reduces `f(t)` to the
predecessor, so the term is not covered and its value is the predecessor as in Theorem 9.
A merged term that the at-most rule equates with the predecessor is reduced in the same
way, and the terms it covers take the predecessor as their value, where the transferred
atoms hold. When `R` makes the equality false, its clause holds in `R_t*` through another
literal, and `I` need not keep the equality or its negation for a covered term, since `I`
is checked against the clauses of the ontology and not against the context clauses, only
the at-most and lazy clauses have equalities in their heads, and no clause of the ontology
holds an inequality. The Ineq and Factor rules keep their part in Lemma 21 without work.
Every equality of these runs is `f(x) ≈ y`, so two equalities of one term have one right
side and Factor has no premise. No clause of the ontology holds an inequality, Factor is
the only rule that makes one from equalities and the Eq rule makes one only from another,
so no clause holds an inequality and Ineq has no premise. The Pred rule's trigger `x ≈ y`
never fires, since no clause of these runs holds an equality of `x` and their Pred rule
sends only clauses whose heads are atoms and role atoms over the predecessor. The
argument assumes a run that does not count the current element as its own neighbour. A
run that counts it makes `f(x) ≈ x` and `x ≈ y` in the at-most rule's head and relies on
the Eq, Factor and Pred rules that
[the disjunctive rules](#the-disjunctive-rules) describe for them.

The merge is built behind a switch of the lane and measured on the three files at both
bounds, with the tallies by rule and context above, on the generated fixtures and the
`shoi` and nominal fixtures, before any timing on `atlas`. Beside the rule tallies the
trace counts the transfer attempts, the transfers the store keeps, the transfers it
already holds up to redundancy, the merged terms and their contexts, which test the
hypothesis that the transfers cost less than the paramodulation they replace. The again
rule then has no equality clause between successor terms to derive again, so its
experimental filter stays unadopted. The acceptance is the row's, as the design above
states it. The regressions add a count that needs three terms in one element, a merged
atom refuted by certificates when it is made and one refuted by a certificate that arrives
after it, made by the at-most rule and by a lazy clause, two true merged atoms whose sets
overlap without a true atom of their union, a merged term equated with the predecessor, a
merged term that takes a conditional fact of each term, and a qualification that reaches a
merged term only through a transferred role literal and a universal restriction, beside
the regressions above. If the merge leaves a file past the bound, the item returns to this
round with the exploration.

The merge was built as above behind a switch of the lane and measured, and it is not kept.
It makes no file classify. The attempts of ore_ont_6485, ore_ont_6952 and ore_ont_10140 at
the default bound derive 281,066, 186,129 and 242,027 conclusions and stop at the work
bound, and at the larger bound they derive 562,845, 1,189,769 and 506,166, where
ore_ont_6485 and ore_ont_10140 pass the at-most rule's width limit and ore_ont_6952 the
work bound. The hypothesis holds for the part it names. The transfers are few, 21,086, 516
and 270 at the default bound, of which the store keeps 8,696, 310 and 180, and the again
rule and the paramodulation between successor terms are gone. The cost moves into the
at-most rule and item 728's lazy clauses, which make 219,789, 168,148 and 219,295
conclusions at the default bound and 499,544, 1,170,975 and 480,842 at the larger one.
Each merged term is a candidate of the at-most products beside the terms in its set, and
every at-most conclusion is a disjunction of merged atoms, four to six in the hottest
context of ore_ont_6952, which the transfer carries into the role literals of the merged
terms. In that context the 15 terms of the restrictions have one or two role literals each
as premises and the 15 merged terms 2 to 20, so the products cross long lists of
conditional premises, and one processed role literal of a merged term gives up to 12,768
conclusions. The Eq rule rewrote an equated term into the other and so kept the candidates
few, and the merge keeps every term and every merged term as a candidate. On ore_ont_6485
the unions of these candidates make 15,284 merged terms at the default bound, 490 of
them with a successor context. On the generated fixtures the merge gives no taxonomy that
HermiT does not, and 42 of the 640 fixtures change, none for the better. Seven pass their
bound and fall back, `shiq-006`, `shiq-013`, `shiq-036`, `shiq-045`, `shq-017`, `shq-047` and
`sriq-010`, and the others derive 2 to 300 times as much, `shq-023` 145,915 conclusions in
place of 684. The merge's code is reverted with an entry in PERFORMANCE-EXPERIMENTS.md, and
its seven regressions stay in the Tier D suite, where the Eq rule passes them. The item
returns to this round with the exploration, which the next subsection takes up.

#### Item 894's exploration round

This round takes up the nondeterministic exploration of Kazakov and Klinov after the merge
left the three files past the bound, and weighs it against a narrower repair of the merge.
It counts from the derivation traces what the contexts that spend the bound hold, states
what counting inside a branch needs beyond the published calculus, and recommends how item
894 ends. The traces come from debug builds of the reverted engine on one thread with
counting, at the default bound, and for ore_ont_6952 and ore_ont_10140 also at a work bound
of 4,194,304 with the again rule's experimental filter, so that those attempts reach the
contexts behind the first one. The partition counts below read the processed clauses and
the at-most and lazy conclusions of one context, as the trace holds them when the attempt
stops, as ground clauses. An equality holds when its two terms are in one block of a
partition of the successor terms, an atom over a successor term is read once per block, a
successor term takes part only where its existential restriction holds, and the fillers of
one minimum's witnesses are pairwise disjoint, as the normalization makes them. A partition
counts when some values of the atoms satisfy every clause. These are exact counts for the
clauses of each snapshot. They are not the branches of a finished exploration, since the
ontology's other clauses and the neighbouring contexts can remove partitions or add choices.

On both versions of the Protein Ontology the hottest context at the default bound is that
of `PR_000024883`, a complex that the ontology defines as `PR_000024871` with exactly three
components of `MOD_00041`. The context derives 55,040 of the attempt's 55,560 conclusions
on ore_ont_6952 and 88,320 of 90,218 on ore_ont_10140. Its successor terms are the three
witnesses of the minimum, a successor of `∃has_component.MOD_00041`, and the witnesses of
three alternatives that the definitions of other classes put in its heads. The definition
of `PR_000024901`, which allows at most two such components, gives the clauses that either
the context holds that class or three more witnesses with pairwise disjoint fillers exist.
Two other definitions give alternatives with four such witnesses, and the trace holds the
at-most conclusion over each group of four with no literal besides the alternative's
guard, so no partition admits either four-witness alternative. With `PR_000024901` true,
3 partitions of ore_ont_6952's terms admit the context's clauses, in which the successor
of the existential restriction joins one of the three witnesses, although the class's own
maximum of two refutes them once its definition is applied. Without it, 18 partitions
admit them, the 3! ways of merging the alternative's three witnesses with the minimum's
three, times the 3 places of that successor. ore_ont_10140 also states the exact
cardinality in a told `SubClassOf` axiom beside the definition, which gives the context a
second group of three witnesses, so 18 partitions admit its clauses with `PR_000024901` and
108 without it, 3! × 3! × 3. Every such partition has exactly three blocks. A search that
merges a pair of the first four blocks while more than three remain, as the hypertableau's
≈-rule follows the at-most clause, visits 49 nodes on ore_ont_6952 and 319 on ore_ont_10140
and ends in the 18 and 108 partitions when it skips the pairs known to be different, and
meets 138 and 948 more clashes when it tries them.

The larger bound with the filter shows the contexts that follow. The attempt on
ore_ont_6952 derives 161,338 conclusions in the context of `PR_000024923`, which has the
same shape and the same counts of 3 and 18 partitions, 98,516 in that of `PR_000024883` and
57,088 in that of `PR_000026735`. The attempt on ore_ont_10140 derives 231,936 of its
233,068 conclusions in the context of `PR_000024883`. `PR_000026735` has exactly six
components of `PR_P08034` and inherits exactly six components of `PR_000007997` from
`PR_000026734`, and `PR_P08034` is a subclass of `PR_000007997`, so the six witnesses of
each group must be the six of the other. 720 partitions admit the context's clauses, the
perfect matchings of the two groups, and none with fewer merges, while its 55,466
paramodulations had not saturated it when the attempt stopped. A census over the told
axioms takes, for each class, the groups of its stated and inherited exact cardinalities
over `has_component`, and for each pair of groups whose qualifiers are equal or related by
told subsumption it counts the ways of mapping the smaller group one to one into the
larger, then multiplies these counts. It finds 72 classes with such a pair in ore_ont_6952
and 81 in ore_ont_10140. The largest products are 331,776 for `PR_000027411` and
`PR_000027412`, which each have four pairs of groups of four, 720 for `PR_000026735` and
`PR_000026737`, and 120 for `PR_000027403`. The products are counts of mappings and not
measured searches, and they leave out the candidates' alternatives, which add groups as
they do for `PR_000024883`.

The two files therefore spend their bound on contexts whose clauses admit a few dozen to a
few hundred partitions. The Eq rule and paramodulation derive clauses that hold in all of
them together, through each combination of the terms' facts and equalities, and the merge
derived them through the combinations of conditional premises of its merged terms. A
branch of the exploration takes one partition at a time, with every fact of the branch
unconditional. It stores no equality clause, so nothing is derived again when a
certificate arrives, and an at-most step over `n + 1` present neighbours offers at most
`n(n + 1)/2` merges of facts, with none of the products of conditional premise lists that
gave the merge 12,768 conclusions from one role literal. The cost moves into the number of
branches. A test that needs one open branch, such as a candidate that does not hold, can
end in the first partition that survives. A candidate that holds in every branch, or the
collection of the subsumers common to all branches that the paper's branch exploration
performs, visits every branch unless the search avoids some. As an illustration that
assumes the four pairs of groups of `PR_000027412` are independent matchings, a search that
skips known-different pairs takes 64 merges to enumerate the 24 matchings of one pair, and
enumerating all four while keeping the shared prefixes takes 64 × (1 + 24 + 24² + 24³) =
923,200 merges. Dependency-directed backtracking, which HermiT adds to the hypertableau,
skips choices that a clash does not depend on, and the paper reduces classification work
through the taxonomy, but neither is shown here to remove that enumeration, and the round
does not establish how an exploration would charge such work against the present bound.

ore_ont_6485's attempt at the default bound derives 258,378 conclusions, 140,857 of them in
the hypothetical successor of `∃r.HeteroAtom` over one of the bond roles, which 21
predecessors share, and 29,424 in the hypothetical successor of a restriction over the same
role whose filler is a name of the normalization, which 4 predecessors share. The first
context spends its work on case analysis. The second's largest rule is paramodulation, with
12,240 of its 29,424 derivations, over equalities of a successor term with the predecessor
such as `y ≈ f(x)`, which the merge keeps. In the first, 109,560 derivations are the disj
rule's, which takes the cases of unions such as `HeteroAtom`, a union of four classes one
of which is the union of five halogens. It processes 19,901 clauses whose bodies hold one
to five of 21 markers, the atoms over `x` that a predecessor can send, in 267 distinct
sets. The second processes 4,843 clauses, 148 with one marker, 4,485 with two and 210 with
three, out of 12 markers in 36 distinct sets. The present calculus thus keeps one context
and conditions its clauses on the sets of markers. The exploration instead makes a
successor a conjunction of its filler and the facts that one branch of one predecessor
sends, so each hypothetical successor becomes one conjunction for each set of markers that
a predecessor's branch sends, each with branches of its own. In the processed clauses of
the predecessors' contexts when the attempt stops, every marker is sent under a condition,
5 to 13 markers for each predecessor of the first successor and 10 for each predecessor of
the second, so that snapshot allows up to 14,208 and 4,096 sets. A finished saturation
could send more, and the conditions, inclusions and overlap between predecessors could make
far fewer occur. The bond roles are symmetric, so a successor also counts its predecessor
in its own exact cardinalities, and a conjunction must state whether the predecessor has
each qualifier that counts it. The ontology's exact cardinalities over the bond roles have
the seven qualifiers `OxygenAtom`, `BromineAtom`, `HalogenAtom`, `HydrogenAtom`,
`CarbonAtom`, `Alkyl` and `OrganicGroup`. Under its told disjointness and inclusions, where
`BromineAtom` is a halogen and `Alkyl` is a carbon atom and an organic group, they allow 13
combinations for a predecessor, and the cardinalities of the classes of oxygen and
nitrogen, with the qualifiers `HydrogenAtom`, `CarbonAtom` and `Alkyl`, allow 4. For this
snapshot the conjunctions of the two successors are therefore at most 14,208 × 4 = 56,832
and 4,096 × 13 = 53,248, against the 267 and 36 sets of markers that the calculus
conditions on. The number that the predecessors' branches send in practice is known only
from an implementation, so these figures show no pass and no failure.

Counting inside a branch needs more than the published calculus, whose rules are for ALCHI
without number restrictions or equality and whose implementation takes transitive roles
through an encoding. First, the branch needs an at-most step over present neighbours with
the hypertableau's merge, where two successors merged in a branch become the successor of
the conjunction of both labels and keep their distinctness from the other witnesses and
the roles that reach them. Second, the step needs the qualification of each counted
neighbour. A neighbour whose label the branch does not decide needs a guess between the
qualifier and its negation, in the way that the paper's R←∃ rule guesses between `H ⊑ ∃S.C`
and `H ⊑ ∃R.(K ⊓ ¬C)`, so each counted qualifier can double the successor conjunctions.
Third, a count over an inverse or symmetric role needs the predecessor's part. The
successor conjunction must carry a guess of the predecessor's qualification, and the
predecessor must refute the guesses that it does not satisfy, as the R←∀ rule does for
universal restrictions. A merge of a successor's own successor with the predecessor sends
facts back to the predecessor, which the guesses must also cover, and the backtracking of
one local branch must stay independent of the others after such a merge. Fourth, the
counts must follow the role hierarchy, counting a qualified neighbour once across the
subroles that reach it, keep the simple-role restriction, and keep the transitive roles'
encoding apart from the counted roles. Fifth, the extension needs a finite vocabulary of
conjunctions and neighbour configurations for termination, and a proof that a set closed
under the rules gives a model, extending the paper's Theorem 1 as Appendix C of Bate and
others proves Theorem 9 for the disjunctive calculus with number restrictions. None of the
sources that this round reads gives that proof. The exploration also replaces the store of
context clauses that the Pred rule, the hypothetical successors, item 728's lazy clauses
and item 804's rooted run are built on, so it is a new Tier D beside the present one.

The narrower repair keeps the merge and changes what its at-most rule counts. In the
merge's traces, a merged term is a candidate beside the terms that its set covers, and the
session that measured it proposed that a product never take two candidates one of whose
sets strictly contains the other's. The member sets of the merged terms follow from the
filler facts that the transfer moves into them, since each witness has its own filler. In
the merge's hottest context of ore_ont_6952, 108,839 of its 168,146 at-most and lazy
conclusions at the default bound take such a pair, which leaves 59,307, and in that of
ore_ont_10140, 69,929 of its 211,275 take one, which leaves 141,346. The products that
remain are those of merged terms whose sets are incomparable, such as the merged terms of
one witness of each group, whose number grows with the matchings above, and the merge's
attempt on ore_ont_6952 at the larger bound derived 1,170,975 at-most and lazy conclusions
without finishing. The repair has no demonstrated pass on ore_ont_6485. In the reverted
engine, that file's hottest context spends its work on case analysis, which the merge does
not change. Under the merge, that file's hottest context, the one of `AcylBromideGroup`,
makes 219,761 at-most conclusions over maximums of one, and the attempt interns 15,284
merged terms. A maximum of one merges any two incomparable candidates, so the repair does
not stop those unions, while the share of comparable products that it removes there is not
measured. Its completeness argument looks provable. Fix an element `t` of the model. A
merged successor term of `t` that `R` does not reduce and that is reached through a true
role literal has that literal from the transfer, which derives it only from a clause whose
merged atom is then true, so the term covers every successor of `t` with a strictly smaller
set. The successors of `t` that are elements, neither reduced nor covered, are thus
pairwise incomparable, and the weaker property of Lemma 29 needs to hold only for `n + 1`
such neighbours, which the restricted products still derive. A merged term that `R` reduces
to the predecessor counts as the predecessor, as before, and a lazy clause keeps the atoms
of its head, so the same contradiction applies when they are false. The argument would
state this local restriction for each parent.

The options rank as follows, with their expected cost. Closing item 894 at its measured
outcome, with counting off by default and the axioms that need it left out and reported as
they are now, costs a change to F24, the roadmap row and a follow-up item, and it leaves
item 894's acceptance unmet, which is a scope decision for the maintainer. Item 603 already
names saturation with a tableau as the path where the calculus cannot finish, and the
partitions and conjunction counts above are what a follow-up item for counting by search
would start from. The merge with the restricted products comes next. It costs one to two
sessions, since the merge's code is one revert away and the change to the proof is small,
and it is a bounded experiment whose snapshot leaves 35 and 67 percent of the at-most and
lazy conclusions in the hottest contexts. It has no demonstrated pass on ore_ont_6485,
where the reverted engine's hottest context spends its work on case analysis, so it is
unlikely by itself to let counting be on by default. A split that builds the exploration
for the two versions of the Protein Ontology costs a new Tier D with the counting extension
above and its proof, and since ore_ont_6485 would still fall back, counting would stay off
by default after it. Exploration for all three files costs the same with no demonstrated
path for ore_ont_6485, whose snapshot alone allows tens of thousands of conjunctions for
two successors. The round recommends closing the item, and treats the restricted merge as
an optional experiment for the record rather than a path to the item's acceptance.

#### The order between number restrictions

Item 894 changed the normalized clause set for unrooted counting. The earlier changes
to the inference rules left three files past the bound. The item 894 comparison used the
then-available `Limits::number_order` switch. Counting was disabled by default at the time.
With counting and the order enabled, ore_ont_6952 and ore_ont_10140 gave the same taxonomy
as HermiT and Konclude. The ore_ont_6485 attempt still exceeded the bound.

The traces of the earlier rounds show where the two versions of the Protein Ontology spend
the bound. The normalization relates no two number restrictions. `PR_000026735` holds
`=6 has_component.PR_P08034` and inherits `=6 has_component.PR_000007997`, with
`PR_P08034 ⊑ PR_000007997` told, so its context makes twelve witnesses and the at-most rule
searches their 720 matchings. `PR_000024883` holds `=3 has_component.MOD_00041`, and the
definition of another class by `=2` over the same role and filler puts the alternative
`≥3` with three witnesses of its own into the context's heads, which the context's maximum
of three then matches with its own three. A minimum that the context already holds
entails the second minimum in both cases, and the second group of witnesses adds nothing
to any model.

With the option, a minimum `≥n r.F` with `n ≥ 2` in a positive position becomes a fresh
name `G` with the told inclusion `G ⊑ W`, where `W` is the conjunction of the `n`
existential restrictions over fresh pairwise disjoint fillers below `F` that the
normalization made before. The alternative `H` of item 728's clauses is such a minimum and
gets a name in the same way. No rule builds `G` from the witnesses, so `G` holds only
where an axiom or a clause states the minimum, and `G` ranks with `W` in the order of
atoms. After the axioms are normalized, `dl_norm::number_order` closes the told role
inclusions under reflexivity and transitivity, and closes the told class inclusions in the
same way from each filler, with the operands of an intersection above it and `owl:Thing`
and what the ontology tells of it above every filler. Each closure is a preorder of
consequences of the ontology. A minimum `≥m r.F` then entails `≥n s.F'` when `m ≥ n`,
`r ⊑ s` and `F ⊑ F'` are in the closures, and it contradicts a maximum `≤k s.B` when
`m > k`, `r ⊑ s` and `F ⊑ B`. The normalization adds three kinds of relation from this.

- The minimums of one bound, role and filler have a representative, the least name. Each
  of the others is told equivalent to it and has it as its only blocker.
- Between representatives, the name of a minimum is told to be below the name of each
  minimum that it entails, and it is a blocker of that minimum. Two representatives that
  entail each other, through equivalent roles or fillers, are told equivalent, and the
  smaller name blocks the larger.
- The name of a minimum and the holder `M` of a maximum that it contradicts are a
  disjointness set, for the representative and for the names it stands for.

A name that is told below one of its blockers keeps no inclusion into witnesses of its
own. That is every name beside its representative and the larger name of two
representatives that entail each other. Wherever such a name holds, as a unit or under a
clause, the told inclusion gives the blocker under the same clause, and the blocker's
witnesses are the name's.

The blockers lie within a strict order, strict entailment and then the names, so they have
no cycle. The normalization checks this, and a run would block nothing if a cycle showed.
The relation is not transitive as stored, since a name that is not a representative has
only its representative as a blocker. The relations are found through buckets of the
minimums and the maximums by role and filler, so the cost is the size of the closures and
not the square of the number of minimums. They number at most 1,048,576. Past that the
rest are left out, which is sound and complete, since each is a consequence that the run
can do without and a minimum without a blocker makes its witnesses. A name gets both
inclusions to its representative and the blocker together or none of them. The closures
poll the run's stop. The tables are charged to the estimates of `DlAx::bytes`,
`DlIx::bytes` and `DlSt::bytes`. This memory buys the run's speed on ontologies with many
related cardinalities, and on the two Protein Ontology files the peak resident memory with
the order is 319 to 403 MiB against 267 to 343 MiB without counting.

Two places in the engine read the tables. The first is blocking. A unit `G_2` that has
blockers and witnesses of its own does not derive `W_2` with its other told subsumers.
Its name waits in the context, in `DlSt::pending`, until the context has taken its units,
which is when `dl_rules::flush` runs, and it then derives `W_2` unless the context holds
as a unit a blocker of `G_2`. A clause `Γ → Δ ∨ G_2(x)` whose maximal literal is `G_2` skips the told
step to `W_2` when the context holds such a unit, and takes it otherwise. A context with a
waiting name is not idle, so a run that a deadline, a cancellation or the memory budget
stops in that window reports the context's class incomplete. The second place is a cut.
`dl_rules::derive` removes from the head of a derived clause an atom over `x` that is in a
disjointness set with a unit of the context. The cut applies only in a run with the order,
so a run without it derives what it derived before.

The argument has a part for the clause set and a part for the two rules. Let `T` be the
ontology after the structural transformation, with each positive minimum read as a
minimum, and `O` the clause set of the run without the order, in which each such minimum
is its conjunction of witnesses. `T` and `O` have the same consequences between the
ontology's classes by Kazakov's Lemma 2, as before. Its argument does not extend an
arbitrary model of `T`. It takes a model that refutes a subsumption, unravels it into a
tree, and colours the neighbours of each element with the fresh fillers from the root
down. An element's neighbours over a simple role are its predecessor and its successors,
the predecessor carries at most one filler of a group when the element is reached, and
the element is free in the fillers of its successors, so the colouring exists. Let `O⁺`
be the clause set with the names, the inclusions `G ⊑ W` and the relations. In one
direction every model of `O⁺` satisfies `T`, which the next paragraph shows for a weaker
clause set. In the other direction, the coloured tree model becomes a model of `O⁺` when
each `G` is read as the set of elements with `n` neighbours over `r` in `F`. Every such
element has its witnesses by the colouring, the told inclusions between names hold because
the closures hold in the model, and a name and a maximum's holder that it contradicts
share no element. So `O⁺` has the consequences of `T` between the ontology's classes and
no others.

For blocking, let `O'` be `O⁺` with each clause `G_2(x) → W_2(x)` replaced by
`G_2(x) → W_2(x) ∨ ⋁ G_1(x)` over the blockers `G_1` of `G_2`. `O⁺` entails `O'`, so `O'`
is sound. `O'` also entails every consequence of `T` between the ontology's classes. In a
model of `O'`, by induction on the blockers, which is well founded since they have no
cycle and are finitely many, an element of `G_2` has `n` neighbours over `s` in `F'`. It
either satisfies `W_2`, or it is in a blocker `G_1` for a minimum `≥m r.F`, has `m`
neighbours over `r` in `F` by the induction, and these are neighbours over `s` in `F'`
because the told inclusions are clauses of `O'`. So every model of `O'` satisfies each
axiom of `T` that states a minimum, and the other clauses of `T` are in `O'`. A context of
the blocked run is saturated for `O'` up to redundancy. Where a blocker holds as a unit,
the Hyper conclusion `Γ → Δ ∨ W_2 ∨ ⋁ G_1` contains that unit's atom and is redundant.
Where none holds when the step is taken, the run derives `Γ → Δ ∨ W_2`, which subsumes the
conclusion. A blocker that becomes a unit after `W_2` was derived leaves sound clauses
behind, and a unit is never withdrawn. For a name `G_2` that is told below a blocker
`G_1`, the clause `G_2(x) → W_2(x) ∨ ⋁ G_1(x)` of `O'` is subsumed by the told clause
`G_2(x) → G_1(x)`, so `O'` without it is the same clause set up to redundancy, and the run
leaves the name's witnesses out everywhere. Without this, a cardinality that two axioms
state made two groups of witnesses in a context that holds both only under a clause, such
as a hypothetical successor, where no minimum is a unit and nothing was blocked. The
paper's Theorem 9 holds for any set of DL-clauses and therefore for `O'`, with the order
of atoms unchanged apart from the rank of the names. The cut is the Hyper conclusion of
the clause, the unit and the disjointness set. It is a consequence of the context's
clauses and it subsumes the clause it replaces.
In a hypothetical successor and in a test context the units it reads are conclusions of
that context, relative to its core, and never the markers of a hypothesis.

An earlier form of the design shared the first `n` witnesses of a larger minimum with a
smaller one over the same role and filler. That is unsound with inverse roles. An element
whose predecessor is the third witness of the predecessor's minimum cannot count it as the
first or second witness of its own `≥2`, since the fillers are disjoint, so `≥2 r.F ⊓ ≤2 r.F`
at that element would be unsatisfiable when the predecessor is one of its two neighbours.
The order shares no filler. A blocked minimum makes no witnesses at all, and the model
reads its neighbours from the blocker's. A regression holds this case.

The measurements are of commit 35fb0f31 on `atlas`, with one process at a time in a 13 GiB
scope, as medians of five classifications in one process, and for Konclude 0.7.0 of three
processes. The whole run is the wall time of one process, with reading the file. The
taxonomies with the order equal HermiT 1.4.5.519's and Konclude's on both versions of the
Protein Ontology, where HermiT takes 392 and 228 s on the laptop. Without counting each differs from
them by four missing and four extra edges.

| File | Threads | Without counting | Counting without the order | Counting with the order | Whole run with the order | Konclude, classification | Konclude, whole run |
|---|---|---|---|---|---|---|---|
| ore_ont_6952 | 1 | 875 ms | 1,039 ms, falls back | 1,154 ms | 1,313 ms | 2,336 ms | 3,169 ms |
| ore_ont_6952 | 4 | 288 ms | 756 ms, falls back | 365 ms | 538 ms | 2,310 ms | 3,132 ms |
| ore_ont_10140 | 1 | 913 ms | 1,107 ms, falls back | 1,178 ms | 1,404 ms | 2,510 ms | 3,694 ms |
| ore_ont_10140 | 4 | 301 ms | 950 ms, falls back | 373 ms | 609 ms | 2,422 ms | 3,590 ms |
| ore_ont_6485 | 1 | 7.0 ms | 184 ms, falls back | 576 ms, falls back | 609 ms | 40 ms | 55 ms |
| ore_ont_6485 | 4 | 6.5 ms | 245 ms, falls back | 688 ms, falls back | 719 ms | 37 ms | 60 ms |

On four threads the two Protein Ontology files classify 6.3 and 6.5 times faster than
Konclude and their whole runs are 5.8 and 5.9 times faster. On one thread the
classification is 2.0 and 2.1 times faster. The run with the order derives 23,282 and
27,078 conclusions of the bound's 262,144 on one thread, and it costs 1.24 to 1.32 times
the run without counting. On four threads it is also faster than the counting run
without the order, which spends its attempt before it classifies again.

The 207 development files of the ORE 2015 DL sample were classified with counting on
four threads on `atlas`, without the order and with it, with 300 s and 13 GiB for each
run. The reader refuses ore_ont_9881, and ore_ont_7192 passes the memory limit in both
runs. The other 205 give a taxonomy in both runs, and the two taxonomies are the same
bytes on 203 of them. The other two are ore_ont_6952 and ore_ont_10140, which fall back
without the order and finish with it. Five files attempt counting, and ore_ont_6485,
ore_ont_14817 and ore_ont_9663 pass the bound with the order as without it, in 646
against 257 ms, 6.7 against 6.5 s and 3.8 against 4.1 s for the whole run. No run with
the order passes its time where the run without it finishes. The runs are judged against
HermiT's taxonomy for 67 files and against Konclude's for 135. Konclude cannot parse
ore_ont_15516 and ore_ont_15993 and passes 300 s on ore_ont_7192, and the comparison
passes its memory on ore_ont_10621, so those have no judgment. With the order 85 runs
equal the reference and 117 leave axioms out and answer only entailed subsumptions,
against 83 and 119 without it, and no run answers a subsumption that the reference does
not entail.

Both sweeps were repeated after a context [gives way](#the-disjunctive-rules) to the
contexts it woke. Each of the 205 taxonomies is the same bytes as in the sweep before
it, with the order and without it, so the same two files finish only with the order and
the judgments stand. The three files that pass the bound take 232 against 208 ms, 6.9
against 6.5 s and 3.8 against 3.7 s for the whole run with the order and without it.

The order is on by default for a run that counts because of these measurements. Two more
files of the sample finish with it and none that finishes without it stops finishing. Of
the 296 generated ontologies below, 270 finish with the order and 255 without it on one
thread. Sixteen finish only with it, and one, `fz-0081`, finishes only without it, in
218,013 conclusions against 1,671,639 with the order. Of the 206 fixtures with a minimum
or exact cardinality of two or more, 202 stay within the bound on one thread with the
order and the same 202 without it. No answer differs from a finished run without the
order. Its measured costs are ore_ont_6485 and `fz-0081`.

When the order became the default, a context did not yet
[give way](#the-disjunctive-rules) to the contexts it woke. Two fixtures and 26 generated
ontologies then finished only with the order, and none finished only without it.

ore_ont_6485 remains a measured limitation. Its counting attempt still passes the bound
with the order, and the failed attempt is dearer. The classification with counting
requested, which is the attempt and the run without counting together, takes 157 against
123 ms on one thread on `atlas`, 1.28 times as long, and 205 against 170 ms on four, 1.21
times, as medians of three interleaved rounds of five classifications. Before a context
gave way to the contexts it woke, it took 576 against 184 ms on one thread, 3.1 times as
long, and 688 against 245 ms on four, and the counts of derivations in the rest of this
paragraph are of that run. With a context that gives way, the attempt on one thread
spends its 262,144 conclusions differently. The Pred rule and the lazy witnesses make
60,038 and 45,432 of them, which are cheap, and the universal rule and the qualified
roles make 50,841 and 9,688. The order removes the cheap
derivations of the disjointness rule, which fall from 110,800 to 1,078, and the bound is
then spent on the universal rule and the qualified roles, which rise from 30,563 and
10,036 derivations to 118,258 and 68,900 and cost more each. What remains is the
alternative `H` of a definition `=n r.F ⊓ … ⊑ C`. A context with `n` qualified neighbours
derives `y ∨ H` with `H` maximal and makes `n + 1` hypothetical witnesses. The file has
nine such restrictions over the symmetric bond roles, and a witness has a known neighbour,
its predecessor, so it derives the same alternatives. Three hypothetical successors
derive 69,109, 63,521 and 58,201 of the attempt's 281,121 conclusions. Two ideas were
untried at the end of item 894. A minimum could be blocked by a strictly stronger one that
holds under the same clause and not only as a unit. A positive `∃r.F` whose negative name
the context already holds could stay unexpanded, which needs a proof that the name is
witnessed in the model. Item 896 takes up both, with the default of counting, as
[its subsection](#item-896s-refinements-of-counting) records. Two other changes to the
clause set were measured with item 894's order and not kept then, one name per compound
expression and a name of its own for a negative existential restriction, as
[PERFORMANCE-EXPERIMENTS.md](../../PERFORMANCE-EXPERIMENTS.md) records. Item 896 adopts
the second with the qualifiers rewritten.

This item also found that a counting run missed a maximum over a compound qualifier
that no other axiom names, with the order or without it, which
[item 897 repairs](#compound-qualifiers-of-number-restrictions).

The regressions are in `tests/dl_number_order.rs` and in the unit tests of `dl_norm.rs`
and `dl_rules.rs`. Four hand cases pass the bound without the order and finish with it,
the inherited cardinality over a wider filler, the cardinality stated twice, equivalent
and wider roles, and recursive cardinalities over a symmetric role and an explicit
inverse. The others cover the told contradiction with a maximum, fillers equivalent
through `owl:Thing`, intersection and union qualifiers, unqualified minimums, unsatisfiable
fillers, minimums under clauses, a refused axiom, every bound on the relations and the
predecessor case above. One case runs with the default limits and counting, where it
finishes, with the field set to false, where it passes the bound, and without counting,
where the field changes nothing. The 206 fixtures of item 603 with a minimum or exact cardinality
of two or more run with the order on one thread and on four with the eager strategy. Each
answer is among HermiT's subsumptions, each case taken whole has exactly HermiT's, no case
that stays in the bound without the order leaves it with the order. When the order was
added two more stayed in it on one thread, `shq-041` among them. Both now stay in it
without the order too, since a context gives way to the contexts it woke, so of item
729's two fixtures `shiq-028` remains. A fuzz of 300 generated ontologies with related cardinalities, role
hierarchies, an equivalent, an inverse and a symmetric role, judged against HermiT on the
296 that HermiT finishes in 60 s, gives 264 equal and 31 sound answers with the order on
one thread, 265 and 30 on four, and 238 equal and 57 sound without it. Every ontology
that finished without the order in these runs finished with it. The one that differs, with the order
and without it, is the ontology of the qualifier gap above, which item 897 repairs. The fuzz also found the
cardinality stated twice under a clause, which passed the bound with the order before a
name beside its representative lost its own witnesses, and that ontology is a regression.

#### Item 896's refinements of counting

This subsection records the design of item 896 and its argument. The item changes four
things in a run that counts without the root and with the order between number
restrictions, and nothing in any other run. A minimum is blocked by a stronger minimum
that holds under the same clause and not only as a unit. A generated inclusion between two
minimums is applied to units only. An existential restriction over a simple role in a
negative position gets a name of its own. An exact or minimum cardinality on the left side
of an axiom keeps the axiom's other conjuncts as its guard. The historical
`Limits::number_order` switch disabled all four along with the order. The second
idea of item 894's subsection, a positive existential restriction that stays unexpanded
where the context holds its negative name, is not built, and the last part of this
subsection gives the reason.

Each part states the change, the clause set that the run saturates, and why that clause
set has the consequences of the ontology between its classes and no others. Completeness
is then the paper's Theorem 9 for that clause set, since it holds for any set of
DL-clauses, as the subsection on the order states. Soundness is the paper's Theorem 8 for
a clause set that contains every clause the run applies. Where the run applies clauses
beyond the saturated set, such as the unweakened told step `G_2(x) → W_2(x)` or an
inclusion that only units take, that clause set is item 894's `O⁺` with the names of the
third part and the guarded clauses of the fourth, and the part says so. The parts build on
`O'`, the weakened clause set of [the order's argument](#the-order-between-number-restrictions),
in which the told step of a minimum's name `G_2` to its witnesses is
`G_2(x) → W_2(x) ∨ ⋁ G_1(x)` over the blockers `G_1` of `G_2`.

**A blocker under the same clause.** Item 894 skips the told step from a clause
`C = Γ → Δ ∨ G_2(x)` whose maximal literal is `G_2` only when the context holds a blocker of
`G_2` as a unit. The step is now also skipped in two more cases. In the first, a blocker
`G_1` is an atom of `Γ`. In the second, the context's store holds a live clause
`D = Γ_D → Δ_D` with a blocker in its head, whose body is within `Γ` and whose head is
within `Δ`, the conjunction `W_2` and the blockers of `G_2`. `dl_rules::blocked_clause`
tests the three cases in this order. A unit `G_2` still waits in the context until it has
taken its units, as item 894 describes.

Each skipped step has a conclusion that the context already contains up to redundancy.
Hyper on `C` and the clause of `O'` gives `Γ → Δ ∨ W_2(x) ∨ ⋁ G_1(x)`, in which `W_2` is
the one interned conjunction literal that the told step derives, and the conjunction rule
then gives its conjuncts one by one. A unit blocker subsumes this conclusion, as before.
In the second new case `D` subsumes it, since `dl_clause`'s `has_clause_blocker` accepts
in `D`'s head only the literals of `Δ` other than `G_2`, the literal `W_2` itself and the
blockers of `G_2`. A redundant conclusion is not derived, and saturation up to redundancy
needs no inference from it, so its projections onto the conjuncts of `W_2` are not needed.
In the first new case the scan tests
only the class atom `G_1(x)` of `Γ` and no other atom of the body, such as the role atom
that the rule of a qualified role adds. In a run without the root a class atom over `x`
enters the body of a context clause only through the marker `G_1 → G_1` of a hypothesis,
which `dl_rules::hyp` adds when a predecessor sends `G_1`, and the other rules only carry
such an atom from the bodies of their premises into their conclusions. The marker's body
and head are both within the conclusion, so the marker subsumes it. The paper's
elimination rule deletes a clause only when another clause of the context contains it, so the marker, or `D`, is either kept or replaced by a clause that
also subsumes the conclusion, which is the unit `G_1`, the clause `G_1 → ⊥`, a stronger
blocker clause or the empty clause. Where no case applies, the run takes the told step and
derives `Γ → Δ ∨ W_2(x)`, a conclusion of the clause `G_2(x) → W_2(x)` of `O⁺` that
subsumes the conclusion on `O'`'s clause. The clause `G_2(x) → W_2(x) ∨ ⋁ G_1(x)` that this
argument uses is also a clause of `O_b`, the clause set of the next part, so a context of
the run is saturated for `O_b` up to redundancy, and Theorem 9 applies to `O_b`, which the
next part shows has the consequences of `O'`. A blocker that arrives after `W_2` was
derived leaves sound clauses behind, as with units. The scan reads every literal of `C`, every blocker
and every stored clause it inspects, dead or alive, charges this work to the run in chunks
with the remainder carried from scan to scan, and polls the run's bounds, so cancellation,
a deadline, the memory budget and a work bound stop it. A stopped scan marks the context
interrupted before the told step, so the context's class is reported incomplete.

**Inclusions that only units take.** Among the told inclusions that the order adds, those
from a name `G_1` to a name `G_2` that `G_1` blocks are generated consequences that a
clause which is not a unit does not need. They are the inclusions from a representative
into a weaker one and from a representative into the names it stands for. When no bundle of
equivalent minimums and no relation was left out at the bound, and every name that lost its
own witnesses keeps an inclusion to a blocker that is not of this kind, a clause that is not
a unit does not take these inclusions, and a unit still takes all of them.
`DlAx::skip_weaken` lists the pairs. A pair is left out when `G_2` is on the left of a told
inclusion other than its witness inclusion and the order's, when `G_2` is in a disjointness
set that the order did not add, and when the normalization told the inclusion before the
order added its own.

Let `O_b` be `O'` without the clauses `G_1(x) → G_2(x)` of these pairs. The run applies
the clauses of `O_b`, the removed clauses to units, and the told step `G_2(x) → W_2(x)`
where nothing blocks it. These are all clauses of `O⁺`, so each conclusion is a
consequence of `O⁺` by Theorem 8, and `O⁺` has the consequences of the ontology between
its classes and no others by item 894's argument. The extra conclusions do not disturb
completeness, since Theorem 9 needs only that each context be closed under the rules for
`O_b`.

`O_b` entails every consequence of `T` between the ontology's classes by item 894's
induction on the blockers, which reads no inclusion between two names of minimums other
than the inclusion of a name that lost its witnesses into a blocker. In a model of `O_b`,
an element of a name `G_2` that keeps its witnesses satisfies `W_2` or is in a blocker
`G_1`, by `G_2`'s clause, which `O_b` keeps. An element of a name that lost its witnesses
is in a blocker through the mandatory inclusion that the condition above requires, and a
mandatory inclusion is never in `skip_weaken`. By induction over the blockers, which have
no cycle, the element has the neighbours of `G_2`'s minimum over its role in its filler,
through the told role and class inclusions, which are clauses of `O_b`. So the name of a
minimum is within its minimum in every model of `O_b`. The argument uses the condition on
the names that lost their witnesses. The run also requires that nothing was cut at the
bound, and when the relations were cut, `skip_weaken` is empty and every clause takes
every inclusion, as in item 894.

This suffices because a name `G` of a minimum `≥n r.F` occurs only in positive positions,
apart from its witness clause and the order's relations. The induction gives
`G ⊆ ≥n r.F` in every model of `O_b`, and replacing a positive occurrence of a class by a
larger class keeps an axiom true. Replacing each positive occurrence of `G` by its minimum
therefore keeps the axiom of `O_b` true and gives the axiom of `T`.
`dl_norm`'s `at_least` is the one site that makes such a name, and it returns the name as
the positive form of the minimum to `pos`, its only caller. No site of `dl_norm` places a
result of `pos` on a left side. The left sides of inclusions, the disjointness sets, the
bodies of clauses, the guards of lazy clauses and the qualifiers come from `neg` and
`qualifier`, from fresh names that the site makes, such as the name of a union in a
positive position, and from expressions over these, and `shadow_negative` rewrites only
negative positions. A name of a minimum therefore occurs in heads, in
positive conjunctions and as the filler of a positive restriction, and on the left only in
its witness inclusion and in the inclusions and disjointness sets that the order adds. So
every model of `O_b` satisfies each axiom of `T` that states a minimum, and the other
axioms of `T` are clauses of `O_b`. The exclusions of `skip_weaken` for a name on the left
of another told inclusion, for a name in a disjointness set of the normalization and for
an inclusion that the normalization told never apply to the normalization's output. They
keep this premise if a later change of the normalization places a name of a minimum in a
negative position.

**Names of negative existential restrictions.** After every axiom is normalized and
committed, `dl_norm::shadow_negative` replaces each existential restriction `∃r.g` over a
simple role in a negative position, and every existential restriction in the qualifier of
a maximum or of item 728's clauses, by a fresh name `N` with the told inclusion
`g ⊑ ∀r⁻.N`, or `∃r.g ⊑ N` where the role has no inverse in the run. The pass rewrites a
filler before the restriction around it, so nested restrictions are named from the inside
out, and one name stands for each role with each rewritten filler. A negative existential
restriction over a role that is not simple keeps its role, since the automata unfold it,
and its filler is rewritten. A compound qualifier keeps item 897's name. The pass runs on
the committed axioms, so an axiom that the normalization refused leaves no name and no
definition behind. A range `r` with class `c` becomes `⊤ ⊑ ∀r.c` in such a run in place of
`∃r⁻.⊤ ⊑ c`, which is the same constraint and makes no negative existential restriction.

`N` occurs in a positive position only in its definition. A model of the ontology becomes
a model of the rewritten set when each `N` is read as `∃r.g`, from the innermost name
outwards. A model of the rewritten set has `∃r.g ⊆ N`, and `N` replaces `∃r.g` only where
a larger class makes the constraint stronger. These places are the left side of an
inclusion, a disjointness set, the body of a clause, the guard of a lazy clause and the
qualifier of a maximum or of a lazy clause, since a maximum and the body of a lazy clause
count fewer neighbours in a smaller class. So the model satisfies the original axioms, and
the two sets have the same consequences between the ontology's classes. A neighbour
therefore derives `N` and not the positive restriction `∃r.g`, whose successor term the
at-most rule counted and equated with the neighbour. Item 894's experiment with these names
left the qualifiers unrewritten, and a maximum over `∃s.C` lost its neighbours. Here the
qualifiers take the same names as the other negative positions.

**Guarded cardinalities.** Item 728 normalizes an exact cardinality `=n r.F` in a negative
position on its own, so the definition
`AcylGroup ≡ CarbonAtom ⊓ =1 hasDoubleBondWith.OxygenAtom ⊓ =2 hasSingleBondWith.OrganicGroup`
gives clauses that fire for every atom with an oxygen neighbour or two organic neighbours,
whether or not it is a carbon atom. With the order, `dl_norm::sub_order` normalizes an
axiom `⊓L ⊑ ⊔R` whose left side holds an exact cardinality or a minimum of two or more as
one guarded clause. Each `=n r.F` on the left adds `≥(n+1) r.F` to the head, listed among
the at-least conjunctions `DlAx::low` as item 728's alternative `H` is, and leaves
`≥n r.F` on the left. A left `≥1 r.F` is the
negative existential restriction `∃r.B`, with `B` the negative form of `F`, which the
previous part names. The first of the minimums of two or more on the left, in a fixed
order, becomes a lazy clause whose guard is the conjunction of the other left atoms with
a fresh name `Y_i` for each other minimum, and whose head is the head of the axiom. Each
other minimum `≥n_i r_i.F_i` becomes a lazy clause with the plain guard,
`n_i` qualified neighbours and the head `Y_i`. A lazy clause has the qualified role of its
own qualifier, and its neighbours range over the successor terms and the predecessor with
equalities in the head, as item 728's clauses do.

The guarded set has the consequences of the axiom. The qualifier of each clause is the
negative form `B` of its filler, with `F ⊑ B`, and the qualified role holds for the
neighbours in `B`. A model of the axiom extends to the guarded set when `Y_i` is read as
`≥n_i r_i.F_i` on the elements of the plain guard, and `B`, each name of a negative
existential restriction within it and the qualified role are read exactly, as the
expressions they stand for and as the edges into `F`. A clause then counts only
neighbours in `F`. The clause of another minimum `≥n_i r_i.F_i` can fire where the axiom's
left side is false, such as at an element of the plain guard with enough neighbours in
`F_i` and none in the first minimum's filler, and its head `Y_i` holds there because `Y_i`
is read as that minimum. The first clause fires where the plain guard, each `Y_i` and its
own minimum hold, which is the left side of the normalized axiom. A minimum that came from
an exact bound `=n r.F` can then have more than `n` neighbours in `F`, and the disjunct
`≥(n+1) r.F` that the normalization added to the head holds. Otherwise the original left
side holds and the axiom gives its head. A model of the guarded set may put further
neighbours in `B`, and the converse direction does not need the reverse inclusion. In
such a model, an element of the left side satisfies the plain guard and each minimum, every neighbour in a filler `F_i` is in
its `B_i` and so qualifies, the clauses of the other minimums give each `Y_i`, the first
clause applies with its `n` qualified neighbours, and the head holds, which is the axiom.
These are DL-clauses of the paper's Section 2.4, and the rules that apply item 728's clauses apply
them, with the guard as a premise that a unit, a maximal literal of a stored clause or a
later derivation can supply, in any order of arrival. No at-most holder is made for a
left minimum, which is how this form differs from the experiment that
[PERFORMANCE-EXPERIMENTS.md](../../PERFORMANCE-EXPERIMENTS.md) records for item 728. The
guarded walk keeps the depth limit of 256 and the limit of 4,096 visited expressions of
the walk it replaces, and a negative intersection that passes the second limit falls back
to item 728's form.

**Positive existential restrictions with a known witness.** The second idea leaves the
expansion of a positive `∃r.F` out where the context already knows that the element has an
`r`-neighbour in `F`. After the previous parts, the knowledge that the context has takes the
form of a name `N` of a negative existential restriction `∃r'.B'` with `r' ⊑ r` and
`B' ⊑ F`, held as a unit, as an atom of a clause's body or in the core. The three forms
differ in what they need.

The form that blocks the expansion where `N` is a unit is not complete. It would skip the
told step from a holder of the restriction, here `A` or `B` with `A ⊑ ∃r.F` and
`B ⊑ ∃r.F`, to `∃r.F` while the context holds `N` as a unit, so that the restriction never
enters the context's units. A unit `∃r.F` already gives the context its role and filler in
place, which the universal rule reads, so the form has to act before that step. Take
`X ⊑ A ⊔ B`, `A ⊑ ∃r.F`, `B ⊑ ∃r.F`, `X ⊑ U_1 ⊔ U_2`, `U_1 ⊑ ∀r.D_1`, `U_2 ⊑ ∀r.D_2`,
`F` disjoint with `D_1` and with `D_2`, and `∃r.F ⊑ C`, whose name `N` has `F ⊑ ∀r⁻.N`. The ontology
entails `X ⊑ ⊥`. In one admissible schedule, the context of `X` takes the case `A`, and the
witness of `∃r.F` sends `N` back through Pred, which gives `B ∨ N`. The case `B` then gives
the unit `N` through its own witness, and the unit deletes the clauses of `B`'s witness,
which all hold `N` in their heads. The cases `U_1` and `U_2` then refute the witness of
`A` and give the unit `B`, which deletes the clauses of `A`'s witness. The told step from
the unit `B` to `∃r.F` is the only step left that derives the restriction, and the unit
`N` would skip it, so `∃r.F` never becomes a unit, no witness is made and nothing is left
to refute. The name was derived from the restriction's own witnesses and then blocked the
restriction. This is a schedule of the clause-level rules and not a measured run. The
ontology needs no counting and so turns no order on by itself, and the regression
`section_4_1_counterexample_with_counting_trigger_entails_x_unsatisfiable` adds
`Z ⊑ ≤1 u.⊤` to turn counting on and checks that `X` is unsatisfiable, which the present
rules give since they block nothing on `N`. A regression of the unit form itself would
need a schedule that the test controls.

The forms that block where `N` is in the body or in the core read `N` from the predecessor,
so the cycle above cannot occur. Their completeness needs a lemma that the model of
Theorem 9 makes `N` true at a successor term only where the predecessor is in `B'` with an
`r'⁻`-edge to it, so that the predecessor witnesses `∃r.F`. An argument by a smaller
interpretation of `N` and of `∀r'⁻.N`, which Pred, the universal rule and the cuts keep a
model of the context's clauses, does not cover two cases of the paper's Appendix C. An
equality of a successor term with the predecessor makes the smaller interpretation give
the two equal terms different values of `N` unless the modification is defined on the
classes of equal terms. And where Appendix C stops unfolding at a successor term that is
equal to another term, there is no fragment of the model for that term, so the step from
the truth of a successor's clause body in the predecessor to the clause's head has no
context in which to apply. These forms are not built while the lemma has no proof.

The form whose restriction is unqualified, `∃r.⊤`, needs no lemma. A clause
`Γ → Δ ∨ G(x)` whose body holds the role atom `s(y, x)` of the edge from the predecessor,
with `s ⊑ r⁻` told, has the predecessor as its witness. At a successor term `t` of the
model whose instance of the clause applies, the predecessor `p` has `s(p, t)` and so
`r(t, p)` holds, which satisfies `∃r.⊤` at `t` after equal terms are identified, under
either expansion strategy. The root and a test context have no predecessor, so no
instance of such a body applies there and nothing is blocked in them. This form is a
candidate if a measurement shows a need for it. ore_ont_6485's attempt after the first
four parts finishes within the bound, as the measurements below state, so item 896 builds
none of the three forms. Whether the unqualified form is worth building is open.

The regressions of the four changes are in `tests/dl_number_order.rs`, the cases of
blocking under clauses with the return between equivalent representatives, the names of
negative existential restrictions over symmetric, nested and transitive roles with
ranges, the guarded cardinalities of the shape of ore_ont_6485 with their arrival orders,
fillers and compound heads, a predecessor merge that only a lazy equality makes, and the
memory budget and cancellation over all four. The unit tests of `dl_norm.rs` cover the
pairs of `skip_weaken` and their removal on any truncation, the pass over refused axioms,
and the depth and size limits of the guarded walk, and those of `dl_rules.rs` and
`dl_clause.rs` cover the scan's charges and polls.

**Measurements and the default.** The measurements are of commit 95ed2961 on a Boat worker
with 8 vCPUs and 16 GiB, with one process at a time in a 12 GiB scope. A Boat measurement
is approximate and decides nothing, so the timings of record wait for `atlas`. The
timings below are medians of five classifications in one process on one thread, in two
rounds. With counting, ore_ont_6485 finishes within the bound in 30,056 conclusions and
28.4 to 28.6 ms, against 7.2 to 7.5 ms without counting and 199 to 215 ms for the failed
attempt and the run without counting when `Limits::number_order` is false. Its taxonomy
equals Konclude 0.7.0's, and the run without counting differs from it by 18 missing and
12 extra direct edges. ore_ont_6952 and ore_ont_10140 finish with counting in 0.97 to
1.03 s and 0.89 to 0.92 s, against 2.15 to 2.29 s and 3.28 to 3.40 s without counting,
and their taxonomies equal Konclude's. The run without counting on these two files spends
1.39 and 2.53 s of its time in the coverage of the axioms it leaves out, which a run that
leaves nothing out does not need, and its saturation takes 0.80 and 0.66 s against 0.88
and 0.74 s with counting. Item 894's measurements on `atlas` came before that step.

The 207 development files of the ORE 2015 DL sample were classified on four threads, once
without counting and once with it, with 300 s and 12 GiB for each run. The reader refuses
ore_ont_9881. The other 206 give a taxonomy in both runs, the same bytes on 203 of them.
The other three are ore_ont_6485, ore_ont_6952 and ore_ont_10140, which finish only with
counting. The order and the four changes act only in a run that counts, and of the
development files only these three and the three below have axioms that only counting
takes, so the identical taxonomies of the others say nothing of the
changes. The other files differ between the two runs only in the number of conclusions
on four threads, which varies from run to run. Three files pass the bound with counting and classify again without it.
ore_ont_541 has no number restriction and counts because of one functional property, and
its classification with counting requested takes 5.7 to 6.0 s against 1.6 to 1.8 s
without counting, with the order or without it. ore_ont_14817's classification with
counting requested takes 10.7 to 11.9 s against 3.1 to 3.5 s, and 7.0 s when
`number_order` is false, whose attempt passes the memory budget before the bound of
conclusions. That of ore_ont_9663 takes 10.6 to 11.1 s against 8.4 to 8.8 s. Every time
here is of the whole classification. A time with counting requested covers the failed
attempt and then the run without counting under its own bound of 4 million conclusions.
On ore_ont_541 and ore_ont_14817 that run also passes its bound, and the Horn rules
follow. The times without counting include no counting attempt. The medians do not separate the attempt's own time from the fallback's.
The single runs on four threads put three more files above twice their time without
counting, and on one thread ore_ont_8273, ore_ont_11110 and ore_ont_12141 derive
the same conclusions in both runs and take the same time within the rounds' spread.

The parent of the merge of these changes, commit fbe62c12 with the order, and the merge
itself, commit 3ba8f6d6, were measured in the same way in one more pair of rounds.
Before the changes, ore_ont_6485's attempt passes the bound and its classification with
counting requested takes 230 to 244 ms, and after them the file finishes in 26 to 28 ms,
so the four changes and not the order make it finish. Before them, ore_ont_14817's
attempt passes the memory budget first and the classification with counting requested
takes 7.0 to 8.0 s. After them the attempt runs to the bound of conclusions and the
classification takes 11.5 s in the round that the host's load did not disturb. Both times
include the fallback, so the attempt's flags show that its stopping condition changed,
and the time of the attempt itself needs the phase timings. ore_ont_541 takes 6.0 to
6.5 s in both builds, and ore_ont_6952 finishes in both.

After these four changes counting stayed off by default. The condition of item 896 that
no development file costs more than twice its run without counting failed on ore_ont_541
and ore_ont_14817 at 3.4 to 3.5 times, and on ore_ont_6485 at 3.8 to 3.9 times, where
only the run with counting gives the complete taxonomy. The default waited until every development file other than
ore_ont_6485 meets that condition. ore_ont_6485 then has to meet it as well, or the maintainer has to accept
its cost for its complete taxonomy as an exception for that file alone. Its run with
counting also has to be within the speed target, or its attempt cost no more with the
order than without it, which the comparison on `atlas` decides. A run that counts also
rests on item 1229's repair, which is not proved, as the section on the disjunctive rules
states. ore_ont_541's cost, which the four changes do not change, is item 1395, and the
cost that they add to ore_ont_14817's classification with counting requested is item
1396. Items 1395 and 1396 then removed both costs, and item 896 turned counting on by
default with ore_ont_6485's cost under the exception that the maintainer granted, as
[Outcome](#outcome) records.

#### Compound qualifiers of number restrictions

This subsection records what item 897 delivers. The qualifier of a maximum `≤n r.F`, and
of item 728's clause for a minimum or an exact cardinality in a negative position, is in
a negative position. A neighbour is counted once it derives the qualifier's negative form
`B` with `F ⊑ B`, through the qualified role `r_B`. For a class, a union, a complement and
the other forms the normalization makes `B` an atom. For an intersection and an
existential restriction it makes an expression, which the rules build only where the left
side of an inclusion or the body of a clause names it. A qualifier is neither. So a
neighbour that held `P` and `Q` never derived `P ⊓ Q`, and the maximum counted no
neighbour unless another axiom happened to name the same expression. `A ⊑ ≥2 r.C`,
`C ⊑ P`, `C ⊑ Q` and `A ⊑ ≤1 r.(P ⊓ Q)` left `A` satisfiable in a run that reported
itself complete, and so did a maximum over `∃s.C`.

The normalization of a counting run now gives a compound qualifier a name, for a maximum
of one or more and for item 728's clause of a minimum or an exact cardinality of two or
more. A maximum of zero is a universal restriction and an exact cardinality of one in a
negative position is an existential restriction, and both keep their forms.
`dl_norm::Norm::qualifier` replaces an intersection by a fresh class `N` with the told
inclusion `P ⊓ Q ⊑ N`. It replaces an existential restriction `∃s.F`, as a qualifier or
within one, by a fresh class `N` with `F ⊑ ∀s⁻.N` in a run without the root. That is
`∃s.F ⊑ N` in the form the calculus gives an existential restriction in a negative
position, and the unfolding of universal restrictions carries it over a role that is not
simple. The expression `∃s.F` itself is not used, because it is also the positive
restriction. A context makes a successor term wherever it derives that expression, so a
neighbour that derived it from a successor of its own would make a copy of that successor
for the at-most rule to count. Registering the expression was tried first, and the
fixture `shq-015` then passed its bound on one thread and not on four. With the name it
derives 16,003 conclusions on one thread. A rooted run has no rule for a universal
restriction over an inverse role beside a nominal and a maximum, so there the name is told
above the expression, `∃s.F ⊑ N`, as an axiom of the ontology would state it.

The names keep the answers of the ontology. Every model of the ontology extends to one of
the normalized axioms by reading each name as the expression it stands for, the inner
names first, and in every model of the
normalized axioms the qualifier is below its name, so the maximum over the name gives the
maximum over the qualifier and item 728's clause over the name gives the clause over the
qualifier. This is the structural transformation of a negative position, which the
normalization applies to every other expression.

Counting the neighbours that were missed costs work on ontologies that have such
qualifiers. Of the 150 counting fixtures, 26 derive a different number of conclusions on
one thread at a bound of 8 million. `shiq-038` derives 815,758 where it derived 246,957,
through a minimum of three over `∃r1.C3` in a negative position, so it now passes the
default bound of 262,144 and classifies again without counting. It finishes with HermiT's
answer at the raised bound of its test. `shiq-013` derives 15,468 against 62,548 and
`shq-015` 16,003 against 12,188. No other fixture moves across the default bound, and
item 729 follows `shiq-038`. Its trace shows the cost in the at-most rule, which makes
493,787 of the conclusions, with 182,774 from paramodulation, spread over six contexts
that each derive more than 50,000. The same work appears on four threads, so the order
in which the contexts run does not cause it. On the ORE 2015 DL development set no
taxonomy changes. Its 205 files that give a taxonomy with counting on four threads on
`atlas` give the same bytes as before the names, with the names alone and with a context
that gives way, and ore_ont_6485, ore_ont_14817 and ore_ont_9663 pass the bound as
before. With the names alone the two versions of the Protein Ontology classified in 375
and 382 ms against 380 and 371 ms in one run each, which is not a benchmark. With a
context that gives way they classify in 363 and 373 ms against 379 and 383 ms with the
names alone, and ore_ont_6485's classification with its failed attempt takes 210 against
715 ms, as medians of three interleaved rounds of five classifications on four threads.

The regressions are in `tests/dl_tier_d.rs` and `tests/dl_nominals.rs`. They cover a
maximum over an intersection, over an existential restriction on a simple, an inverse and
a transitive role, over one within the other, item 728's clauses over an intersection, a
predecessor that is in the qualifier, a qualifier that is also a positive restriction,
the generated ontology that was reported consistent, and a rooted run over individuals.
Each fails without the names. The fuzz of item 894 gives 270 equal and 26 sound answers on
one thread and on four, with no answer that differs from HermiT's. With the names and
without the step in which a context gives way it gave 265 and 31 on one thread and 266
and 30 on four, and the 68 of its ontologies whose work the names change all stayed on
the same side of the bound.

A second fuzz generates 300 ontologies whose maximums, exact cardinalities and
cardinalities in negative positions have compound qualifiers, over simple, inverse and
transitive roles, and judges them against HermiT on the 295 that HermiT finishes in 60 s.
Without the names 25 answers differ from HermiT's and are reported complete, 267 are equal
and 3 are sound. With the names none differs, and 292 are equal and 3 sound on one thread
and on four. `tests/fixtures/dl897` holds the 25 with HermiT's taxonomies, and
`tests/dl_fixtures.rs` requires HermiT's answer on each within the default bound on one,
four and eight threads.

Two ontologies that finished without the names now pass the default bound and classify
again without counting, with a sound answer, and the same test holds them to that on
every schedule. `qz-0202` derives 2,413,688 conclusions on one thread where it derived
217, and `qz-0082` passes a bound of 8 million where it derived 68. Their traces show the
cost in the equality rules of single contexts. In `qz-0202` the context of one class
processes 1,562 clauses and derives 323,051 of the run's 332,529 traced conclusions,
170,078 of them by the rule that derives the stored clauses with an equality of a
successor term again when a new clause puts that term in a class of a disjointness set,
and 129,934 by paramodulation. The work bound also counts the clauses these rules read.
In `qz-0082` four contexts derive about 460,000 traced conclusions each before the bound,
nearly all by the first of the two rules. Both do the same work on
four threads. No qualifier's name arrives late in these runs. The contexts count more
neighbours than before, and the equalities between that many successor terms are the
cost, which item 729 follows with `shiq-038`.

A third ontology, `qz-0048`, whose answer was wrong before, derived 2,122,545 conclusions
on one thread and 4,811 on four with the names alone, so it fell back on one thread and
finished on four. There the order of the contexts was the cause, and a context that
[gives way](#the-disjunctive-rules) to the contexts it woke removes it. The run on one
thread now derives 29,625 conclusions and has HermiT's answer. The difference that
remains between schedules is the subject of item 727.

#### Steps for a bound that every schedule shares

Item 727 introduced deterministic scheduling for the two bounded attempts below. An
eligible unrooted cautious attempt proceeds in steps. Rooted and eager counting
attempts use one saturation thread. The scheduling policy derives the same conclusions
and keeps or passes the work bound in the same way for every requested thread count.
The memory budget, the deadline and a cancellation still stop a run when their checks
see them, and the Horn rules' fallback on
their memory budget is unchanged.

Two runs have such a bound, a run that counts and a rooted run. A run that counts is one
over an ontology with an axiom that needs counting. At the time, `Limits::counting`
selected this attempt. The run
that starts again without counting after a run that counted passed its bound has the bound
of item 990 since items 1395 and 1396 and keeps the driver without steps, so on several
threads its outcome near that bound can depend on the schedule. The counting fixture
`shiq-028`, which passes any bound, shows it. Any other run
of the disjunctive rules has the bound of item 990, past which the Horn rules answer. That
bound keeps the driver without steps, since the steps made the attempts that finish up to
1.9 times slower on eight threads on the laptop, so near it a schedule can decide whether a run on several threads
answers in full, as it can for the memory budget. A run of the disjunctive rules without
any bound finishes with the same answer on every schedule, so
the steps would change only its cost, and it keeps the driver without steps.
Counting and the root were off by default at item 727's delivery, so a classification under
the default limits ran as it did before this item. The former `dl_steps: false` setting
and `el_classify --no-dl-steps` flag selected the driver without steps for a bounded run. Its workers
deliver their messages during the saturation, with no step between them, a run near its
bound can then answer in full on one schedule and fall back on another, and an attempt
on several threads that passed the bound is repeated on one thread before the run falls
back.

A step works on a frontier of contexts. The frontier is a queue that the seeds start and
the roots join while it holds fewer than 4,096 contexts, and a step takes its first
4,096. In the first phase the workers activate those contexts. An activation reads only
its context's state and to-do list, and its messages for other contexts go to a list of
its worker, so that no to-do list changes during the phase. In the second phase the
workers deliver the messages. Each worker takes the destinations of its share and reads
every activation's messages in the order of the frontier, so a to-do list receives its
messages by the place of their sender in the frontier and, for one sender, in the order
it sent them, whatever the number of workers is. Between steps one thread sorts the
contexts that the deliveries woke and appends them to the queue, and compares the count
of derived conclusions with the bound. The count is then a sum over whole activations,
which no schedule changes. A run in steps compares that total with the bound nowhere
else.

An activation of a run in steps has a share of 256 clauses of its store, with the
minimums it released, and a share of 4,096 derived conclusions. The activation reads both
between two clauses, so they are thresholds and not limits. One inference can derive more
than 4,096 conclusions, and one release of minimums can pass 256. A context that used a
share and has clauses left gives way whoever else waits. It goes on in a later step, at
once when it has new messages and otherwise when no other context is active, since what
the others conclude can close it. A context sends the products of its links and
propagations when its to-do list is empty and before it gives way. The driver without
steps also sends them from a long activation when a worker is idle, which a run in steps
does not do, so the order of an activation's messages is the same on every schedule.

An activation also compares its own count of derived conclusions with the run's bound. It
does so between clauses and at each look at the bounds within an inference of many
conclusions, which comes after every 256 choices, whether the inference reserves memory
for its record of them or not. Once that count alone is more than the bound, the
activation ends its inference and marks the run past its bound. It decides this from its
own count, so no schedule changes it. The total is compared between steps only, so a run
can pass its bound by the work of one step before that comparison, which is the same
amount on every schedule.

The steps do not change which workers do the work. A step with two contexts or more is
shared among the workers when it has 128 contexts or when the activations of the last
step took 150 µs, its messages are delivered by all workers from 4,096 messages on, and
otherwise the calling thread does the step alone. The helper threads start with the first
shared step and wait between phases until the calling thread opens the next, so a small
ontology starts none. A worker that panics, in a caller's callback for example, stops the
run and leaves its phase as it unwinds, and the calling thread releases the helpers when
it unwinds, so the panic reaches the caller. The workers of the driver without steps stop
the run in the same way. Until this item the other workers of either driver waited
without end for the one that had panicked.

The argument that an activation is a function of its context's state and its to-do list
rests on three observations about a run without the root that uses the cautious strategy.
The rules read the index, their own context's state, the cores of contexts, which do not
change during a saturation, and clauses of the shared table by id. The ids of that table
follow the order in which the workers push clauses, and a receiver uses an id only to
read the clause, as a member of the set of clauses it has seen from a successor, and in
that successor's list, which is in the order of arrival. Nothing sorts by a table id or
iterates a table keyed by one. The subsumption tests between saturations make their
contexts on one thread in a fixed order. Two kinds of ids are not canonical. A rooted run
interns its literals in the order the workers meet them and compares them, and the eager
strategy interns contexts during the run. With the option a rooted run, and a run with
the eager strategy that has the bound, take one worker of the driver without steps, whose
order is fixed. Their worlds and their taxonomy keep the caller's threads. Item 951 gives
those ids a canonical order, so that these runs share their steps among the workers.
`run_with` does not repeat on one thread an attempt that passed its bound, since the
repeat would derive the same.

The review of the design found a defect of the driver without steps as well. An inference
too wide to make passed the bound by adding a quarter of the count's range, so four of
them between two checks wrapped the count to a small number, and the run ended as
complete without those inferences. The mark is now a flag that stays set.

The tests are in `tests/dl_steps.rs` and in the classifier's unit tests. The 150 counting
fixtures and the 27 generated ontologies of item 897 derive the same conclusions, store
the same clauses and give the same answer on one, two, four and eight threads, with
HermiT's answer where the run finishes. One generated ontology run 36 times on one, four
and eight threads gives one outcome at the default bound, at a bound equal to the
conclusions it derives and at one conclusion less, where every run falls back. A unit
test runs an ontology of more than 8,192 contexts with every step and every delivery
shared among the workers, on one, three and eight threads, and cancels runs at six
points, after which the same classifier gives the outcome of a new one. Eager and rooted
runs give one outcome on one, four and eight threads. Runs without counting on the `alc`
and `shi` fixtures, which have no bound on their conclusions, give HermiT's answer on
one, four and eight threads in both comparison arms. A unit test reads from the
poll of a cancellation which driver calls it. An eligible counting run proceeds in steps
and gives the same answer with steps disabled by the test override. An unrooted run
without counting proceeds without steps in both arms. A rooted counting run falls back
twice past a bound of one conclusion in both arms. One inference that derives
3,600 new conclusions ends within 1,000 at a bound of 300, where its reservations of
memory did not look at the count. A callback that panics in a helper or in the calling
thread ends the run with the panic, with the step driver and with the driver without
steps.

On the 750 ontologies of the counting fixtures and the two fuzz sets, at a bound of 8
million, a run in steps gives the same work, stored clauses and taxonomy on one, three
and eight threads. On one thread it derives 16.16 million conclusions in all on the 722
ontologies that both drivers finish, against 16.24 million for the driver without steps,
and the same 714 ontologies stay within the default bound. One ontology that the driver
without steps does not finish within 8 million conclusions finishes in steps in 1.66
million. The differential runs against HermiT give 270 equal and 26 sound answers of 296
and 292 equal and 3 sound of 295, on one thread and on four, as the driver without steps
does. Of the fixtures that the section on compound qualifiers names, `qz-0048` derives
10,448 conclusions in steps and `shiq-038` 821,347, on every number of threads, where a
run without steps derives 29,625 and 815,758 on one thread and 13,319 and 914,090 in one
run on four.

The cost against the driver without steps was measured on `atlas`, one process at a time
in a 13 GiB scope, while other work kept the load average of the host between 2 and 6.
The times are medians of five classifications in one process, and for the five ORE 2015
DL files that attempt counting the median of three such processes for each driver, run in
turn. They compare the two drivers on one host and are not a published benchmark. The
table is of the classifier of commit 335fb9c7, which has the outbox of item 818, except
the row of ore_ont_14817 on one thread, which is of commit b351050c.

| File | Threads | Without steps | In steps |
|---|---|---|---|
| ore_ont_6952 | 4 | 359.3 ms | 373.8 ms |
| ore_ont_10140 | 4 | 364.2 ms | 382.0 ms |
| ore_ont_6485 | 4 | 203.9 ms, falls back | 77.6 ms, falls back |
| ore_ont_14817 | 4 | 6,090 ms, falls back | 3,401 ms, falls back |
| ore_ont_9663 | 4 | 3,349 ms, falls back | 2,551 ms, falls back |
| ore_ont_6952 | 1 | 1,134.0 ms | 1,134.3 ms |
| ore_ont_10140 | 1 | 1,163.1 ms | 1,165.0 ms |
| ore_ont_6485 | 1 | 157.7 ms, falls back | 213.1 ms, falls back |
| ore_ont_14817 | 1 | 132 s, falls back | 10.1 s, falls back |
| ore_ont_9663 | 1 | 6,910 ms, falls back | 7,118 ms, falls back |

On four threads the two files that finish take 4.0 and 4.9% longer in steps. The three
that fall back take 1.3 to 2.6 times less, since a run in steps does not repeat its failed
attempt on one thread. On one thread the two that finish take the same time within 0.2%,
the fallback of ore_ont_6485 takes 35% longer and that of ore_ont_9663 3% longer. The time
without steps for ore_ont_14817 on one thread is one classification, since five passed
600 s.

The cost on the two finishing files varies with the build by more than its size. The
classifier of commit b351050c measured 3.4 and 3.5% on four threads and 1.1 and 1.3% less
on one, in the same run as the table. A build of commit 451a6b76, whose saturation is
that of b351050c, measured 12 and 13% on four threads and 12% on one. Item 950 times the
files on the benchmark host.

With the steps the classification of ore_ont_6485 with counting requested, the failed
attempt and the run without counting together, takes 213 ms with the order between number
restrictions and 188 ms without it on one thread, 1.14 times as long, and 78 against 68
ms on four.

With the classifier of commit b351050c, the 149 counting fixtures that both drivers
finish at a bound of 8 million take 2,180 ms in steps against 2,046 ms on one thread in
sum, 6.5% longer, and 1,146 against 1,360 ms
on four, 16% less, where `sriq-004` derives 387,617 conclusions in steps against
2,171,241. `shiq-028`, which passes the bound, takes 4,370 against 3,505 ms on one thread
and 1,301 against 3,991 ms on four.

The steps cost most on the smallest inputs. The fixtures that take less than 10 ms
without steps, which are 144 of the 149 on one thread and 143 on four, take 9% longer in
steps on one thread in sum and 4% longer on four. Single fixtures go both ways, up to
0.79 ms against 0.17 ms on one thread and 8.7 ms against 3.6 ms on four. Item 950 follows
this cost.

A sweep of the 207 development files of the ORE 2015 DL sample with counting on four
threads gives the same bytes under the default limits as without steps on each of the
205 files that give a taxonomy. An earlier sweep, of commit b351050c with every
saturation of the disjunctive rules in steps, gave those bytes too, and its times follow. The disjunctive rules answer
92 of them within their bounds, in 22.2 s in steps against 22.7 s in single
classifications. No cardinality restriction on an object property and no functional,
inverse functional, disjoint or asymmetric object property occurs in 23 of the 92, so
they have no bound and keep the driver without steps. The file with the largest ratio of
the sweep is one of them, at 2.3 ms against 0.7 ms. At most the other 69 have the bound.
They take 16.4 s in steps against 17.8 s, and the largest ratio among them is 0.86 ms
against 0.33 ms.

The steps are the default for the determinism, at the cost this subsection states. On
four threads a run that finishes with counting takes 4 to 5% longer in the measured
build, and a run that falls back takes less, since it makes its attempt once. On one
thread the fallback of ore_ont_6485 takes 55 ms longer, and that of ore_ont_14817 takes
10 s against 132 s without steps. The times above are from one host under load, and
none is from the benchmark host.

#### Counting cost on ore_ont_6485

The version combining the counting default of item 896 at `03ec90bc` and the
self-counting rules of item 1450 at `95d9de31` classifies the ORE development file
`ore_ont_6485` in 31.1 ms with counting and 7.7 ms without it on one thread on Boat
worker `bx_her43qgt`. These are medians of seven rotated rounds of five release
classifications per process with Rust 1.99.1 and the standard limits. The paired ratio
is 4.11. The counted run agrees with Konclude on 121 classes and 135 direct
subsumptions, without incomplete classes or fallback.

Counting with steps disabled takes 30.3 ms and gives the same taxonomy. Both counted
runs apply 30,056 conclusions. The run in steps spends 38,429 units of disjunctive work
and stores 15,164 clauses, against 38,380 work and 15,184 clauses with steps disabled.
The elapsed difference includes the different saturation work of the two schedules.

A separate user-cycle profile of the counted run puts 28.5% in building premise unions
and their admission and 4.8% in pruning products. Pred's reaching and partner scans
take 10.1%, with another 8.9% in constructing and replaying its inferences. Forward
and backward subsumption take 8.8% together. The maximum and lazy rules and counting
dispatch take 4.4%. Normalization takes 0.8%, and the step driver's dispatch and delivery
take 0.6%. The cost of the successful run lies chiefly inside the activations.

A separate instrumented run counted 78,179 Pred union candidates and 57,906 distinct
intermediate unions. Its 29 steps delivered 10,313 messages. The serial driver trial
reused the caller's buffers and delivered messages in append order. It kept the same
work and taxonomy, with a paired time of 1.013 times the current driver over twenty
one-thread rounds. Item 950 remains open for the cost of shared steps and small
ontologies.

The product fold now records the positions of buffered unions and compares the
canonical sides at those positions. Equal-size distinct unions need no subset
comparisons. A final stage that may stream keeps its own duplicate record. Pred
reuses premise counts from admission when it builds its first eight lists.
These changes reduce the allocation and scanning work without changing the
derived conclusions or their order.

The approximate Boat screens below use the same baseline on `bx_her43qgt`. It
combines the counting default of item 896 at `03ec90bc` and the self-counting rules
of item 1450 at `95d9de31`. The second binary adds the buffered union and Pred
changes. The SHA-256 digests are
`b7448729615918e9c46e04c5263bc98a6e409e8ee0f4c607b8d8792ce7856c1d` for the baseline and
`14a7d2e8c8b831179c0b5481980d9c170e8d786fd9362311eb5072a36fdeed27` with the changes.

| Interleaved rounds | Threads | Counted median, before and after | Uncounted median, before and after | Paired counted ratio with 95% interval |
|---:|---:|---|---|---|
| 12 | 1 | 33.00 to 30.55 ms | 8.04 to 8.01 ms | 0.925, 0.901 to 0.943 |
| 16 | 1 | 33.86 to 31.85 ms | 10.02 to 10.71 ms | 0.925, 0.885 to 1.018 |
| 16 | 4 | 67.69 to 62.15 ms | 31.68 to 28.18 ms | 0.973, 0.821 to 1.039 |

Both intervals from the 16-round screen include parity. At four threads the
paired ratio of counted time with steps enabled to counted time with steps
disabled was 1.055 on the baseline and 1.073 with the changes. The respective
intervals were 0.905 to 1.199 and 1.017 to 1.184. Counted work and the taxonomy
agreed between the two binaries with steps enabled. In the 12-round screen,
the paired cost of counting fell from 4.04 to 3.81 times the uncounted run.
Item 1606 stays open because the counted run still takes more than twice as
long on one thread.

### The datatype checker

Items 768 and 972 add a datatype checker that every tier of the classifier shares. This
subsection is their design, and its outcome follows as the phases land. The checker
decides, for one context, the data restrictions, data ranges, data cardinalities,
functional data properties and data-property keys that apply there, over the whole OWL 2
datatype map with its facets. The EL and Horn tiers call it for the meets and inclusions
of their data lattice and for the covers that would need a case analysis, and the worlds of the Horn rules with
individuals call it for functional properties. Tier D and the rooted run compile
checker clauses before saturation. It is written from the OWL 2 Structural Specification §4, §5.7,
§9.3.6, §9.4 and §11.2, the Direct Semantics §2.2 and §2.3, and XML Schema 1.1 Part 2,
and the Hyper rule of the clause calculus. No other reasoner's source is read.

**Why it is needed.** On the ORE 2015 DL development files that the census of item 1272
found leaving axioms out for data, the datatypes in use are `xsd:int`, `xsd:string`,
`xsd:anyURI`, `xsd:double`, `xsd:integer`, `xsd:float`, `xsd:boolean`, `xsd:dateTime`,
`xsd:nonNegativeInteger`, `xsd:decimal`, `owl:real` and `xsd:positiveInteger`, in that
order of use. Only two files restrict a datatype with facets, and both use the four
bounds. No file uses `pattern` or a length facet, data unions or complements, keys or
`DisjointDataProperties`. Functional data properties appear in 21 files, exact data
cardinalities in 21 and maximum data cardinalities in 9. Item 972 is mostly `xsd:int`,
which is outside OWL 2 EL because its value space is finite, and the floating-point and
Boolean datatypes. The checker covers the whole map so that the remaining gaps are named
and small, and its first phases favour these datatypes.

**Values and identity.** A data value is compared by identity, as §9.3.6 requires of
cardinality restrictions and functional data properties, and a facet is compared by the
datatype's equality and order. The two differ in three places. The values `+0` and `-0`
of `xsd:float` or `xsd:double` are equal and not identical, so a functional property
with both values is inconsistent, while `minInclusive 0` admits both. NaN is identical to
itself and is excluded by every bound facet, since it is incomparable with every value.
Two date-times that denote the same instant with different offsets are equal and not
identical (§4.7). The checker therefore computes an exact value of each literal as its
identity key, with rationals of any size and date-times with years of any length and
seconds of any precision, and keeps the order that the facets use beside it.

**Families and value spaces.** The checker reads the map as disjoint families. Within a
family the datatypes nest or are intervals, and between families the value spaces are
disjoint. §4.2 states that `xsd:double`, `xsd:float` and `owl:real` are pairwise
disjoint, §4.5 and §4.6 state it of the two binary datatypes and of `xsd:anyURI` and
`xsd:string`, and the families of `xsd:boolean`, `xsd:dateTime` and `rdf:XMLLiteral` are
disjoint from the others, the first two as primitive datatypes of XML Schema. The
disjointness of `rdf:XMLLiteral` rests on its definition in RDF and is verified in phase 1. The families are these.

| Family | Datatypes | Representation |
|---|---|---|
| Real | `owl:real`, `owl:rational`, `xsd:decimal`, `xsd:integer` and its twelve subtypes | Four strata, the integers, the decimals that are not integers, the rationals that are not decimals and the reals that are not rationals. Each stratum holds a finite union of intervals with exact rational ends, each end open or closed. |
| Double, Float | `xsd:double`, `xsd:float` | A finite union of intervals over the values in their total order, with `-0` below `+0` and NaN as a separate point. |
| Plain | `rdf:PlainLiteral`, `xsd:string`, `normalizedString`, `token`, `NMTOKEN`, `Name`, `NCName`, `language` | Untagged strings by a set of lengths for each cell of the string chain. Tagged strings by a set of lengths for each tag, given by the longest basic language range of a finite map that matches the tag or by a default, so that a range minus a narrower range is represented. `rdf:langString` is the tagged strings alone. |
| URI | `xsd:anyURI` | Strings with a set of lengths and finite included and excluded values. |
| Hex, Base64 | `xsd:hexBinary`, `xsd:base64Binary` | Octet sequences with a set of lengths and finite included and excluded values. |
| Boolean | `xsd:boolean` | A subset of the two values. |
| Time | `xsd:dateTime`, `xsd:dateTimeStamp` | Values with an offset by intervals of instants, values without one by intervals of local times, and finite included and excluded identities. |
| XML | `rdf:XMLLiteral` | Opaque values, as today. |

The integer subtypes are intervals of the integer stratum with the bounds of XML Schema
1.1 §3.4, so `xsd:int` is the integers from -2147483648 to 2147483647. The string
datatypes form one chain, `xsd:string ⊃ normalizedString ⊃ token ⊃ NMTOKEN ⊃ Name ⊃
NCName ⊃ language`, since every language tag starts with a letter and holds only
letters, digits and hyphens. A cell of the chain is the strings at one level and not at
the next. A range in normal form is a union over the families of these pieces, with finite sets of
values included beyond them and excluded from them, which is closed under intersection,
union and complement. `rdfs:Literal` is the whole data domain, which the Direct
Semantics §2.2 requires only to contain the value spaces of the map. The normal form
therefore has one more region, the values outside every datatype of the map, which no
literal denotes and which is infinite for the checker, since an interpretation can
always add values there. A complement is taken within the data domain, as Table 3 of the
Direct Semantics defines `DataComplementOf`, so `DataComplementOf(xsd:int)` holds every
string, and the complement of the union of every datatype of the map is not empty.
A datatype definition is replaced by its range, which §11.2 keeps acyclic. Normal forms
are interned, and the meet, inclusion and emptiness of two ids are computed once and
cached. The values that a family's base holds as points are never held among the
included or excluded values. These are the numbers, the floating-point and Boolean
values, the date-times without an offset and the members of the classes of at most
three values, which are the empty string, the space, `:`, the tab, line feed and carriage
return, and the empty values of `xsd:anyURI`, `xsd:hexBinary` and `xsd:base64Binary`.
The tests check that equal ranges of these families have one id. A larger finite class,
such as `xsd:hexBinary` of length 1, can be held whole in the base by one form and value
by value by another, so equal ranges can have two ids. Ids are therefore cache keys, and
whether a range lies within another is decided through sizes, never by comparing ids.

**Facets.** The bound facets of the real, floating-point and time families cut their
intervals. A bound of the time family on a value without an offset follows the partial order of
§4.7, under which a local time and an instant are never equal, a local time is below an
instant only when it is below it with the offset `-14:00`, the latest instant it can
denote, and above it only when it is above it with `+14:00`, the earliest. A bound with
an offset therefore narrows the local times by fourteen hours on that side and becomes
strict there, and a bound without an offset does the same to the instants. Under the
§4.7 example, `minInclusive "1956-01-01T04:00:00-05:00"` holds `1956-01-01T10:00:00Z`
and not `1956-01-01T10:00:00`. The length facets
of the string, URI and binary families cut their sets of lengths, counted in characters
for strings and in octets for binary data, and `rdf:langRange` keeps the tags that a
basic language range matches. The tags are the well-formed language tags of BCP 47, which
RDF requires, so the range `a` matches no tag and keeps nothing, while `en-a` matches
`en-a-bb`. The `pattern` facet needs an automaton for an XML Schema
regular expression, which the first phases do not build. Until a later item builds it, a
range with a pattern, like an unknown datatype, is not passed to the checker, and its
axiom is left out and reported as used in part.

**Sizes.** Every range has a size, the number of its values saturating at 2^63, given as
a lower and an upper bound. The model's cardinalities are 32-bit numbers, so their sums
stay far below the saturation, and the checker declines a problem whose counts reach it.
A size also says whether the range is infinite, which only an unbounded source sets, so a
finite count that saturates stays a lower bound that removing values lowers. A
bounded interval of the integer stratum, every range of the floating-point and Boolean
families and every finite set of values have finite sizes. An interval of a dense stratum of the reals is empty when it holds no value of
the stratum, one value when it is a point of the stratum, such as `xsd:decimal[≥0.5,
≤0.5]`, and infinite otherwise, so `owl:real[≥1/3, ≤1/3]` without `owl:rational` is
empty. The seconds of a date-time are a decimal of unbounded precision, so an interval
of instants is infinite unless it is one instant, which has one value for each of the
1,681 offsets from `-14:00` to `+14:00`. A length of `xsd:anyURI` holds at least the strings of ASCII letters of that
length, which are relative IRIs, and at most every string of it, since XML Schema 1.1
makes every string a value and OWL 2 §4.6 calls the value space the set of IRIs. The cells of the string chain are small at short lengths. The empty string is
the only string of length 0, `normalizedString` without `token` holds only the space at
length 1, `string` without `normalizedString` holds three strings of length 1, and
`language` holds 52 of length 1 and caps each subtag at 8 characters. The checker counts
the cells of bounded length exactly up to a small length and reports an axiom as used in
part when it would compare a cardinality with a string or binary cell it has not
counted. The tagged strings are counted by tag. Each irregular grandfathered tag, such
as `i-klingon`, is a whole tag that nothing extends, so `rdf:PlainLiteral[rdf:langRange
"i-klingon", length 0]` has one value. A range that matches any other tag matches
infinitely many. The other strata, unbounded lengths and the reals are infinite. An
underestimate of a size would be unsound and an overestimate incomplete, so each
family's size function has its own tests at the boundaries.

**Literals.** A literal of a datatype in the map has the value of its lexical form,
which `datatypes::lexical` checks. Date-times are checked by the checker's own parser,
since `datatypes::lexical` refuses fractions of a second past eighteen digits, which
XML Schema 1.1 allows, and item 1289 corrects it for the other readers. The bound facets
of the time family are checked by the same parser. A language-tagged literal has a value
when its string is of XML characters and its tag is well-formed under BCP 47, in either
of its forms, and item 1290 brings the other readers to the same rule. A number or
date-time whose lexical form is longer than 4,096 characters is not passed to the
checker, which bounds the cost of its exact arithmetic, and its axioms are left out and
reported as used in part. A literal whose lexical form is outside the
lexical space of its datatype violates §5.7, so the ontology is not in OWL 2 DL and the
Direct Semantics gives the literal no value. Reading it as the empty range would draw
entailments from an input the semantics does not define, since its complement would hold
every value and a negative assertion with it would say nothing. Such a literal is
therefore never passed to the checker, nor is an XML literal or a literal of a
datatype outside the map, since the checker cannot tell which of them denote the same
value. Their axioms are left out and reported as used in part.

**Data restrictions are atoms.** Every data restriction of the ontology,
`DataSomeValuesFrom`, `DataAllValuesFrom`, `DataHasValue`, `DataMinCardinality` and
`DataMaxCardinality`, is an atom over x in every tier, and `DataExactCardinality` is the
conjunction of its minimum and maximum, since its complement is no atom. A minimum of
zero holds of every element and is replaced by `owl:Thing` before the atoms are formed,
and its complement by `owl:Nothing`, as the object cardinalities already are. A functional
data property is the restriction `≤1 d` on `owl:Thing`. A data value has no successors,
and the data property hierarchy, disjointness, ranges and functionality all apply to one
element, so the data successors of an element exist only inside the checker. The top
data property, which OWL 2 DL allows only as a superproperty, relates every element to
every value and adds no constraint between elements. A restriction over it is never an
atom, since `∃U.R` with R not empty holds of every element and would need a valid clause
with an empty body, so its axiom is left out and reported. A negative data assertion
`NegativeDataPropertyAssertion(d a v)` in a component of the checker is the atom
`∀d.¬{v}` on the constant a, a positive atom. With it, a constant whose values of d are
all ruled out is a conflict and needs no cover, and the negative assertions add no body
atoms. A component that stays with the EL lattice keeps the EL index's form `{a} ⊓
∃d.{v} ⊑ ⊥`. The complement of a data atom is a
data atom, `∀d.¬R` for `∃d.R` and `≤(n-1) d.R` for `≥n d.R`. The normalization keeps
one invariant that the theory rule needs. Every data atom in the body of a clause is of
the at-least kind, an existential, a value or a minimum, since a universal or a maximum
in a negative position becomes its dual in the head, as `∀d.R ⊑ A` becomes `⊤ ⊑ A ⊔
∃d.¬R`. No disjunction of at-least atoms is valid on its own, because an element without
data values satisfies none of them, so no valid clause with an empty body is needed.

**The local problem.** The checker decides whether a set of data atoms can hold of one
element together with the negations of another set. It counts values by type. A type is
a cell of the ranges involved, a nonempty intersection of each range or its complement,
together with an upward-closed set of the data properties involved, which are the
properties that relate the element to a value of the type. The unknowns are one
nonnegative integer for each type, the number of distinct values of that type. A minimum
`≥n d.R` says that the types whose cell is within `R` and whose property set holds `d`
sum to at least n, an existential is a minimum of one, and a maximum is the same sum
bounded above. A universal `∀d.R` and a range of `d` set to zero every type with `d`
whose cell is outside `R`, and `DisjointDataProperties` sets to zero every type whose
property set holds two of its properties. The types of one cell sum to at most the
cell's size. Each cell records, for every range involved, whether it lies within the
range or its complement, which its construction decides, so no test of inclusion rests on
comparing ids. The answer is whether this small integer program has a solution, which
the checker finds exactly by a bounded search over the types that some bound mentions.
The search bounds each count by what the other counts leave to each minimum and maximum,
and prunes a minimum whose counts all lie under a maximum with a smaller bound.
The counts make no assumption about which witnesses are the same value, so two
existentials under a functional property are satisfiable with one value in the meet of
their ranges, and large minimums need no enumeration of witnesses. A search past its
bound answers that the bound was passed, which the callers treat as their work bounds.
The search polls for cancellation and deadline expiry at entry and after at most 1,024
visits, with one interval across nodes and the scans within each node. A stop uses the
classifier's cancellation or deadline handling.

**The theory rule.** A context's clauses hold data atoms like any other atoms over x, and
the context's units held in the EL index count as clauses with an empty body. The rule
fires when a processed clause's maximal literal is a data atom P and when the context
gains a data atom P as a unit, whichever rule derived it. It takes P with the data atoms
that are maximal in the context's other clauses or are its units, and with the body
atoms. The body atoms are the data atoms with a negative occurrence anywhere in the
index. Such an occurrence is in the body of an ontology clause, on the left of a told
subsumer such as the `∃d.rdfs:Literal` of a domain, an operand of a conjunction, the
filler of a negative existential restriction, the qualifier of an at-most restriction, a
member of a disjointness axiom or a key clause. The index registers them where it
registers every negative occurrence, so that no position is missed. The atoms it takes are those
of P's component, the data properties connected by the hierarchy and by disjointness. It
asks the checker for the pairs of a set of maximal atoms containing P and a set of body
atoms whose negations make them unsatisfiable, minimal in both sets at once, so that a
pair with a smaller head set and a larger body set is kept beside one with a smaller
body set and a larger head set. For each pair and each choice of one clause for each
maximal atom, it derives the union of those clauses' other literals and the pair's body
atoms under the union of their bodies. A pair without body atoms is a conflict, such
as a minimum above the size of its range, one body atom is an entailment such as
`≥2 d.xsd:boolean ⊑ ∃d.{true}`, and two or more are a cover, such as `∃d.xsd:boolean
⊑ ∃d.{true} ⊔ ∃d.{false}`. Every body atom of a minimal cover is consistent with the
pair's set of maximal atoms and not entailed by it, so for a set of maximal atoms the
rule asks for covers only when two or more body atoms of the component pass both tests.
The tests are made against that set and not against every atom of the context. With
`Γ1 → ∃d.xsd:boolean` and `Γ2 → ∀d.{true}`, the atom `∃d.{false}` is inconsistent with
the context's atoms taken together, and the cover `Γ1 → ∃d.{true} ⊔ ∃d.{false}` is still
needed, since the universal holds only under Γ2. No filter compares the ranges of the
atoms, since a cover can hold an atom whose range contains the others, as `∃d.xsd:int[1,
2] ⊓ ∃d.xsd:int[2, 3] ⊑ ≥2 d.xsd:integer ⊔ ∃d.{2}` does. In a rooted run, after an
equality rewrites a term, the rule reads the atoms of the term that remains.

**Completeness.** The rule is Hyper over the clauses `P_1(x) ∧ … ∧ P_k(x) → Q_1(x) ∨ … ∨
Q_m(x)` that are valid in the datatype map, with the `P_i` among the ontology's finitely
many data atoms and the `Q_j` among its body atoms. Added to the ontology they give it
the same models, since an element whose data atoms are true cannot be given values with
its other body atoms false only when one of these clauses is violated, and a data atom
that occurs in no body triggers no ontology clause. The calculus with them is complete
by its own theorem, since they are ordinary ontology clauses over x, and the invariant
above, with the replacement of zero minimums and no atoms over the top data property,
makes the clauses with an empty body unnecessary. The theorem needs the run with the rule
to be the calculus on the larger ontology in its other rules too. The valid clauses are
over x alone, so they add no atom over y, no role atom and no qualifier of an at-most
restriction, which are what Pred and the at-most rule read from the ontology, and Succ
sends a successor the marker of every atom over its term whatever the ontology's bodies
hold. A data atom is an atom of the index like a named class, in the cores of
successors, in markers, in the conjunctions of the Horn rules, under the equality rules
and as a qualifier. A data atom over a successor or predecessor term therefore reaches
the context whose x it is, and the rule fires there. The tests take `A ⊑ ∃r.B`, `A ⊑
∀r.∃d.{1}` and `B ⊑ ∃d.{2}` with d functional, which entail `A ⊑ ⊥`, and two successors
of a functional property, one with `∃d.xsd:int[1, 2]` and the other with
`∀d.xsd:int[2, 3]`, whose merged successor has the value 2. The rule computes them lazily
and fires on exactly the premises that Hyper would take with them, since a valid clause
whose body atoms are not all maximal in the context cannot fire there. This makes the
unrooted run complete in the sense of the existing tiers. The rooted run takes the same
rule, and its completeness rests on the rooted calculus, which item 823 records as not
proved. A search or a set of minimal pairs past its bound passes the work bound as the
case analysis of an inference does. An earlier design kept the data successors as terms
of the clauses, with data function symbols, equalities between data terms and a data
at-most rule over every set of n + 1 neighbours. It needs new rules and an argument that
theory literals entailed by later ones do not break the model construction, and it buys
nothing that the atoms do not, since no data term is shared between contexts.

**The EL and Horn tiers.** The data properties fall into components connected by the
hierarchy and by disjointness. A component whose ranges are all in the OWL 2 EL map and
that has no universal restriction, cardinality, enumeration of several values, facet or
`DisjointDataProperties` axiom stays with the EL lattice of `classify/data.rs`, which is convex
there, since every value space of the profile is infinite and no union of its ranges
covers another, and the lattice already meets the ranges under a functional data
property. An ontology whose data is within OWL 2 EL therefore runs the code it runs
today. Every other component is all data atoms. A lattice over the whole map
would not be convex, since `∃d.xsd:boolean` entails a class that both `∃d.{true}` and
`∃d.{false}` imply, and `∃d.xsd:integer` one that `∃d.xsd:integer[≤0]` and
`∃d.xsd:positiveInteger` imply. The Horn tier applies the theory rule to the data atoms
of its contexts. A context of the Horn rules holds only units, so its data atoms in a
component are one set S and the rule needs no minimal pairs. A conflict of S gives
`owl:Nothing`, and each body atom of the component that S entails is given as a unit,
which the Horn rules can take. A remaining body atom, one that the context does not
hold, is free when its only negative occurrences are told subsumptions whose subsumers
the context holds, since its truth then changes no conclusion. A class C is given when S
with the negations of the remaining atoms whose only negative occurrences are told
subsumptions by C or by units of the context is unsatisfiable, as for a Boolean property
whose two values both give C, and those atoms become free. A cover remains when S with
the negations of the remaining atoms that are not free is unsatisfiable. It needs a case
analysis, so the Horn tier reports its axioms as used in part and a run that Tier D takes
decides them there. With these rules the Horn tier is complete when it reports nothing.
Kazakov's canonical model has an element for each context, whose atoms are the
context's units. When no cover remains, each element can be given data values that
satisfy S and falsify every remaining atom that is not free. A data atom in a negative
position of an axiom is then true of the element only when the context holds it or the
subsumers it gives are units already, so the model satisfies the data axioms and has
the subsumers that the rules derived. Several successors and pigeonholes come out as
entailments of one body atom. A data restriction in a negative position whose negation is not Horn, a universal
restriction or a maximum on the left, stays with Tier D. On the 67 ORE 2015 DL files
that the census found leaving axioms out for 768 or 972, all 27 files with data
restrictions outside OWL 2 EL have them only in positive positions, so no negative
universal or cardinality keeps them from the Horn tier. Covers can still arise from
values on the left, such as a Boolean property whose two values define different
classes, and the Horn tier reports such a cover as used in part. A context that the run
finds unsatisfiable reports no cover, since it has every subsumer. A functional object
property joins the atoms of its successors in the context of their conjunction, so a
conflict, an entailment or a cover between atoms that different classes give is found
there. The worlds of the Horn rules with individuals apply the same rule to the copies of
the contexts they change. A world reads the last evaluation of each copy once it reaches
its fixpoint, and it skips unsatisfiable copies and every copy when its class has no
instance, so that what it reports does not depend on the order of its derivations. A
`DisjointDataProperties` axiom over properties of a checker component is a pair of
disjoint properties of the local problem. In a run with a checker component, a
`DatatypeDefinition` outside OWL 2 EL is taken when the checker converts its range,
since every property its datatype is used on is then in a checker component and reads the
definition through its atoms. `Stats::tier` still counts a data union, an enumeration of
several values, a complement on the left or a higher data cardinality as disjunctive, so
it reads `Disjunctive` for a run whose only such axioms are data restrictions. Ordinary
Tier D leaves these restrictions to the Horn tier. A Tier D data attempt can take them
through the checker.

**Tier D.** Unrooted and rooted runs without counting can take checker atoms
and their valid clauses. The clause builder has a separate path for rooted data components
whose positive lower bounds require single values and whose upper bounds forbid values
in a range. Each set of asserted points requires exactly those values on their properties
and superproperties. A range or disjointness violation can exclude one point. An upper
bound, disjoint pair or functional property can exclude two atoms from holding together.
One required edge entails each existential body atom that its value satisfies.
A general existential used only in a body is a query of these edges. The builder checks
positions before applying this rule and uses the general clause enumeration for other
components. Both paths use the component budget and poll for cancellation.

**Keys.** A key constrains only named individuals, as stated in Direct Semantics Table 9.
For each key data property, the reduction follows its subproperties and equivalent
properties. Positive existentials and minima on these properties must have singleton
qualifiers. Negative universals and maxima and nonzero exact restrictions fall outside
the fragment. The data literals of assertions and restrictions are compared by checker
value identity. Positive singleton restrictions can supply a value to any eligible pair.
For a data-only key with one property given by named assertions, the reduction can limit
the pairs to asserted holders of the same value. Keys with multiple properties can receive
different values from different aliases, so they use all eligible subject pairs.

For a pair a and b, a fresh object property E connects a to b. A restriction on a and the
same restriction on b, reached as `∃E.({b} ⊓ K ⊓ ∃d.{v})`, mark the shared data value.
The final inclusion derives equality when a also belongs to K and every object and data
key property has a marker. This uses the original named individuals and preserves the
original domain. Any model of the key extends to the connector and markers. Conversely,
start with a model of the rewrite and retain the data edges needed by asserted values and
positive singleton restrictions along the property hierarchy. This preserves the original
class axioms. Every shared value in that model has a marker, so the model satisfies the
key. Keys that require a value outside this fragment keep the fallback's coverage
report. Item 1550 follows direct ground clauses for keys, and item 1552 follows general
data key witnesses.

**The rooted run.** A data assertion `DataPropertyAssertion(d a v)` adds the inclusion
`{a} ⊑ ∃d.{v}`. Its negative form adds `{a} ⊑ ≤0 d.{v}`. The checker relates these atoms
to the other atoms of the component. The rooted rules apply those clauses where a
constant's asserted or derived facts meet, including after equality.
A converted datatype definition gives its name the same value set as its right-hand
side. Substituting that set in a data atom preserves the atom at the same subject,
including after grounding or equality. The definition itself adds no atom or clause.

A rooted attempt takes a universal, a maximum or an exact data restriction in a negative
position through the same dual as an unrooted one, `⊤ ⊑ A ⊔ ∃d.¬R` for `∀d.R ⊑ A`,
`⊤ ⊑ A ⊔ ≥(n+1) d.R` for `≤n d.R ⊑ A` and `≥n d.R ⊑ A ⊔ ≥(n+1) d.R` for `=n d.R ⊑ A`, and
it takes a `DisjointDataProperties` axiom as the disjoint pairs of the local problem. Four
facts make these encodings hold in the rooted run. First, each dual is equivalent to the
axiom it replaces in every interpretation, at named and anonymous elements alike, since
`DataComplementOf` is taken within the data domain, and its fresh class is a conservative
extension. Second, a clause with an empty body holds at every term of the rooted run,
constants included, as the duals of object universals and maxima already do there, so the
dual applies at a constant without a rule of its own. Third, the duals keep every data
atom in a body of the at-least kind, so the argument of [the theory rule](#the-datatype-checker)
that needs no valid clause with an empty body holds in the rooted run unchanged, and the
valid clauses of a component apply where the rooted rules bring a term's facts together,
after an equality as before. Fourth, a dual's head `∃d.¬R` or `≥(n+1) d.R` is a positive
at-least atom that needs no single value, so the generator for components whose positive
lower bounds require single values declines a component that holds one, unless `¬R` is
itself one value, and the general enumeration gives its clauses. A disjoint pair needs no
new argument, since both generators read the pairs of the local problem. The rooted key
rewrite is unaffected, since it deletes only edges of a key property and its
subproperties and refuses an upper bound over those properties in a negative position,
so a restriction over a superproperty keeps the values it had. The completeness of the
rooted run with these clauses still rests on the rooted calculus, which item 823 records
as not proved. The fixtures of `tests/fixtures/dl1599` carry HermiT 1.4.5's taxonomies,
and every one is classified complete with HermiT's consistency and taxonomy, with
counting and without it, at one thread and at four. They cover each construct at a
constant and between classes, a universal that holds of a constant only after an equality,
disjointness through a subproperty, a functional property whose one value meets the
dual of a universal, which the generator for single values would miss, a data key on a
subproperty of a property restricted in negative positions, and a universal over the
complement of one value, whose dual the generator for single values takes. The runs with
counting add an object axiom that needs counting, so that they count. On the 56 data
fixtures of item 603, the 50 generated ones and the six written by hand, the default
rooted run at one thread and at four now classifies 55 completely with HermiT's
consistency and taxonomy, where 22 were complete before, and no run on them gives a
subsumption or a consistency answer that HermiT does not. The remaining fixture,
`hand-data-finite-cases`, has no axiom that needs case analysis outside its data and stays
with the Horn tier's partial report. The Kepler16b probes keep their answers, since their
attempts decline, before the item and after it, for an axiom outside OWL 2 EL that Tier D
leaves out.

**Representation and incremental checking.** Normalization can intern a range when it
converts an active datatype definition, including in an attempt that emits no data atoms.
Saturation preparation builds checker jobs and clauses for components with data atoms.
The runtime rule uses the ordinary processed-clause indexes for local and ground
Hyper. A held conjunction of atoms from one component can supply its leaves at
the conjunction's own position in the literal order. For each new premise, the
general checker enumerates minimal conflicts and covers over the available atoms.
A bounded per-component cache reuses the last checker answer across subjects
and charges the same work as a fresh check, including for an empty answer.
The premise clauses, branch conditions and choices of disjuncts come from the
current context and subject on every inference. The scalar rule checks distinct
singleton values against functionality or a maximum at the same subject.
Checker calls and Hyper products run under the saturation budget. A required
check that exceeds a bound prevents the attempt from reporting saturation.
An edit builds a fresh descriptor and cache when it starts a new data attempt.

**Cost without data.** A run without data atoms has no checker jobs or clauses in
saturation. The index appends a checker posting only to the premises of a lazy
component. Hyper resolves every ordinary posting through its existing clause-table
bounds check. Phase 3 compares instruction counts of the
disjunctive fixtures with and without the change, and its timing A/B runs on a quiet
Intel host.

**Cost with data.** Item 768's experiment took the EL data restrictions as atoms in Tier
D, which is this design without the checker, and found that sending these files to Tier
D costs far more than leaving their data axioms out, 442 ms against 6 ms on
ore_ont_3231. It also found that ore_ont_8273 did not finish in 120 s and that
ore_ont_13306 left more axioms out, because Tier D leaves out Horn axioms that the Horn
rules took. Where that cost goes is not measured, so phase 3 first profiles `2f8080e5`
on these files with `dl_contexts`, `dl_tests` and `dl_testing`. Phase 2's Horn tier
takes the files whose only case analysis would be in their data. For the rest, phase 3
weighs a hybrid in which the Horn tier records the contexts where a reported cover or
other left-out axiom fired. A class whose Horn saturation reaches no such context would
be complete, and Tier D would test only the classes that reach one, with the union of
the two tiers' subsumptions as the answer, since both are sound. The proof that a class
reaching no such context is complete is that phase's obligation before it is kept.

**What stays out.** The `pattern` facet until its automaton is built, ill-typed literals,
XML literals and datatypes outside the map stay out of the checker and are reported as used in part,
and so do cardinalities compared with string cells the checker has not counted. The top data
property stays with the EL index and declines Tier D, as the top object property does.
Keys outside the forced singleton case are reported as used in part.

**Phases and tests.** Phase 1 builds the checker as a module with unit tests from the
W3C OWL 2 test cases that involve datatypes, among them `Datatype-Float-Discrete-001`,
`Plus and Minus Zero Integer`, `Minus Infinity is not in owl:real`,
`Qualified-cardinality-boolean`, `inconsistent-integer-filler`,
`Contradicting-dateTime-restrictions`, `New-Feature-DataQCR-001`, the
`New-Feature-DisjointDataProperties` and `New-Feature-Keys` cases and
`string-integer-clash`, with tests of the zeros, such as `minExclusive "-0"` excluding
`+0`. A differential test compares the checker's answers on random small sets of atoms
with a brute-force model finder over small finite stand-ins for the value spaces, and a
second one does the same for the theory rule's clauses. Phase 2 is item 972 with the
Horn tier's data atoms, checked against HermiT on the thirteen OML probes and compared
before and after on the 222 non-held-out census files whose default run left out data
axioms, with HermiT checking the consistency changes, as the Outcome above records. Phase 3 is item 768 for data atoms in unrooted Tier D runs
without counting, with the census tool run on the 61 files before and after, item 1385
for the rooted run and item 1386 for runs that count.

#### Reduced automata of the disjunctive rules

The disjunctive rules unfold a universal restriction `∀r.C` on a property that chains or
transitivity reach by the automaton of `r` without its ε-transitions, and a negative
existential restriction `∃r.F ⊑ G` as `F ⊑ ∀r⁻.G`. Each state `s` becomes a fresh class
`X_s`, the holder of the restriction gets `X_start`, each transition by `l` from `p` to `q`
gives `X_p ⊑ ∀l.X_q`, and each final state gives `X_s ⊑ C`. The restriction itself stays,
which is sound on the direct links. Item 712 reduces each automaton before the unfolding
with the first two reductions of [the Horn rules](#the-horn-rules). Disjunctive
normalization applies both reductions.

`X_s` stands for the universal restriction over every word that `s` accepts, in which a
link meets a letter `l` when its property is under `l`. The rules read universals in that
way. A universal on `l` reaches each successor whose property is under `l`, through the
existential restrictions and the stored clauses whose maximal literal is a role under `l`,
each predecessor whose link is under the inverse of `l`, through the propagations over the
backward links, and in a rooted run each constant that a link under `l` reaches. Every one
of these tests reads the index's property hierarchy, which closes the same property
inclusions as the automata, closed under inverses, and in which every property that an
automaton names has its inverse. The tables that let a role reach a successor or a
predecessor at all hold every superproperty of a role they hold. A test that holds under
`l` therefore holds under every superproperty of `l`.

1. **States that accept the same words become one.** The coarsest partition of the states
   whose blocks are final alike and have transitions by the same properties into the same
   blocks puts states with the same language together. Each block accepts what each of its
   states accepted, so every class of the quotient stands for the universal that the class
   of any of its states stood for, and the quotient's axioms have the consequences of the
   axioms they replace. A merge that ignored which states are final would make the start
   final and put the holder under the filler.
2. **A transition that another covers by a superproperty goes.** When a state has
   transitions by `l` and by `l'` into the same state and `l` is under `l'`, the transition
   by `l` goes, and of two transitions by equivalent properties the one with the lower id
   stays. The state accepts fewer words, but each word it no longer accepts differs from
   one it accepts only in letters that are subproperties of the accepted word's letters,
   so the universal it stands for is the same. `X_p ⊑ ∀l.X_q` follows from
   `X_p ⊑ ∀l'.X_q` and `l ⊑ l'`, and the rules derive each of its instances from the kept
   axiom, since they apply the kept universal over every link under `l'` in both
   directions. Dropping the transition by `l'` instead would lose the paths whose link is
   only under `l'`.
3. **Transitions by properties that no link can have stay.** The Horn rules' third
   reduction rests on the list of properties that their links and loops can have, argued
   for their rules R3 and R4. The disjunctive rules make links from the heads of clauses
   and from hypothetical successors as well, and the list is not argued for them, so their
   automata keep these transitions.

The two reductions alternate until neither applies, within the Horn rules' bound of steps.
They read only the property axioms, so the positions of an unfolding's fresh classes, which
a kept run reuses, depend on the property axioms and the level alone, and the level is one
of the options that a kept run must share with the last one.

`tests/dl_automata.rs` checks the reductions. Eight hand-written cases combine transitive
properties under transitive properties, inverses, negative existential restrictions, a
chain, equivalent properties, a nominal and a qualified maximum with unions. In the
counting case two links of a simple subproperty merge under the maximum, and the merged
successor needs the universal that the reduced automaton carries over them. Each is taken whole by the
disjunctive rules at every level on one and four threads with the answer of the reference
reasoners, HermiT 1.4.5 and Konclude 0.7.0, whose union is the reference because each
misses subsumptions that the other finds. The reduced automata derive fewer conclusions on
each case. A merge that ignores which states are final and a covered transition dropped
by the superproperty each fail all eight, the backward cases through a holder that only a
union gives, so that the EL rules cannot answer them. 200 generated cases with transitive
properties, chains and inclusions between properties and between their inverses are taken
whole at levels 0 and 2 on one thread with the reference answer, and the reduction changes
the conclusions of 107 of them. The wrong merge fails 172 of them and the wrong drop none,
so the hand-written cases alone guard the second reduction. Levels 0 and 2 give one answer on every fixture of items
603, 897 and 712 on which neither run falls back, and none of the fixtures of items 603
and 897 has an automaton that the reduction changes. A classifier kept across runs answers
as a fresh one at every level while a universal is added and removed, reuses its contexts
between runs at one level and starts afresh when the level changes, since the fresh
classes of an unfolding are numbered by its automaton's states.

### Nominals in the disjunctive rules

This section is the design of item 603's sixth phase, which extends the disjunctive rules
to nominals. The rules include the keys and universal property of item 805 and run when
the ontology needs them. The completeness proof for item 804's departures remains open
under item 1220. Two of the 50 `shoi` fixtures in the phase's gate exceed the rooted
work bound under the rules now selected. The measurements of the journal's rules and
the departures of item 804 follow.

A run of the disjunctive rules with nominals uses the general rooted calculus of Tena
Cucala, Cuenca Grau and Horrocks in the journal version, *Pay-As-You-Go Consequence-Based
Reasoning for the Description Logic SROIQ* of Artificial Intelligence in 2021. Its Tables 2
and 3 and its Algorithm 1 are the reference, and the conference version of IJCAI 2018
explains the design but is not mixed into the rules. The journal's Horn variant, Algorithm
2, is not used. Its soundness holds for one query body under the eager strategy, so it
cannot answer the conditional clauses that a classification run shares between its
contexts. Algorithm 1 is exponential on ELHO in the worst case, which is why OWL 2 EL runs
with nominals keep the worlds of the EL classifier and Horn runs with individuals stay with
item 692. A rooted run never enters a world, so no run mixes the two mechanisms. The EL
rules still serve as the calculus's inferences on units in every context other than the
root, as they do in the rules above.

The rooted run takes `ObjectOneOf` and `ObjectHasValue` in class axioms and the object
assertions of the ABox, which are class assertions, object property assertions, negative
object property assertions and same and different individuals. A class assertion `C(a)` is
read as `{a} ⊑ C`, `r(a, b)` as `{a} ⊑ ∃r.{b}`, `¬r(a, b)` as `{a} ⊑ ∀r.¬{b}`, and same
and different individuals as equalities and inequalities of constants. The ABox adds little
to the calculus once the root exists, since a nominal in a class axiom already gives the
root ground clauses, such as `⊤ → B(o)` for `{o} ⊑ B`. The run also takes keys over object
properties and the universal property, as below. A run with self restrictions or
reflexive properties uses the same diagonal atoms as a run without a root. Equality
that collapses an edge yields the diagonal at its common endpoint. A mixed `x ≈ u`
and `r(x, u)` can yield the diagonal at either endpoint, with both premises' bodies and
head alternatives preserved. The atom travels through Succ and Pred as a unary marker.
With counting, the at-most rule counts an element, a constant or a successor term of a
constant as its own neighbour through the same diagonals, as
[the disjunctive rules](#the-disjunctive-rules) describe.
The run checks simple irreflexive properties through the diagonal rules when they are
active. Other rooted runs take irreflexivity on simple roles and check loops at
individuals and successor terms, including loops closed by a nominal or an equality.
The restriction applies to inverses and subroles. Items 1385 and 1386 take data
properties in rooted runs, with counting or without it.
Without counting, the run leaves out the functional, inverse-functional,
asymmetric and disjoint properties and the number restrictions that need counting, as the
rules above do. When one of them is Horn, the Horn rules take it in a run without the
option, so a rooted run does not trade that share for its disjunctive axioms. Every axiom
outside OWL 2 EL then goes to the Horn rules, and the disjunctive axioms are left out and
reported instead (roadmap item 1286). A run asked to count that passes its bound starts
again without counting and keeps its disjunctive axioms, as before counting was built. A
rooted run with counting has the journal's Nom rule for its at-most restrictions, as
[the Nom rule](#the-nom-rule) below describes. Nom fires only when a nominal, an inverse
property and an at-most restriction meet, and the run still refuses that interaction
without counting. A
symmetric or inverse functional property counts as an inverse for this test, and so does
the symmetric property that replaces the universal property.

The terms of a rooted run are `x`, `y`, `f(x)`, the constants `u` of the named individuals,
and `f(u)` in the root. Besides the literals over `x`, `y` and successor terms of the rules
above, the run needs the ground atoms `B(u)` and `S(u, v)`, the role atoms `S(x, u)`,
`S(u, x)`, `S(y, u)` and `S(u, y)`, the atoms over `f(u)` in the root, and the equalities
and inequalities `x ≈ u`, `y ≈ u`, `u ≈ v` and `f(x) ≈ u`. Clause bodies may hold ground
atoms and equalities of constants. The packed literal has one free kind, which marks an
interned literal whose record holds the predicate, the terms and the polarity, so that the
seven present kinds keep their encoding and a literal stays eight bytes. Every test of a
literal's kind treats the new kind by its record.

One root context has the empty core. Its clauses hold no `x`, may hold `y`, and are the
place where facts about named individuals meet. A singleton class `{u}` is a proxy class
`N_u` with the clauses `N_u(x) → x ≈ u` and `⊤ → N_u(u)`, so every named individual exists,
including one that only a class axiom names. A clause `⊤ → ⊥` in the root makes the
ontology inconsistent.

Every context of a rooted run uses an order that is admissible in the sense of the
journal's Definition 7, built as its Appendix A builds it from one total order on function
symbols and constants, with one strengthening that item 804's departures below describe.
Two ground literals are compared by one order that every context shares, and otherwise
a function-free atom that mentions `y` or a constant is above only what Definition 7's
fifth condition allows. Named classes over `x` are incomparable with every ground atom.
In the context of a named class, of `owl:Thing` or of a nominal they are also
incomparable with one another. Each context of a named class is then a query
context that meets condition C2 of the journal's Theorem 2, and under the journal's rules
its unit subsumers are complete without the candidate tests of the rules above, whose
model construction ignores ground atoms. Every other context ranks the named classes
over `x` by id below the other atoms over `x`, as
[item 1705's orders](#item-1705-inert-negative-existentials-and-orders-outside-query-contexts)
describe. With item 804's departures below that
completeness is the open obligation they record. A clause can have several incomparable maximal literals, so the clause store
indexes every one of them. A clause keeps a canonical literal order for hashing, apart from
the order that selects its premises.

The rules are those of the journal's Tables 2 and 3, written in Tier D's literals. A
premise is a clause whose selected literal is maximal, which means that no other literal of
its head is greater.

| Rule | In the rooted run |
|---|---|
| Core | A context's core atoms are units, as now. The root's core is empty, and a hypothetical successor's id is not a core atom. |
| Hyper | In every context the ontology clause's `x` is `x` or a constant, so the rule matches ground atoms wherever they are. The journal binds `x` to a constant in the root only, and the departure below says why every context does. In the root `x` is always a constant. |
| Eq, Ineq and Factor | They run whenever the run is rooted, with counting on or off, and rewrite constants as well as successor terms. Eq keeps the journal's conditions on the rewriting equality, on a rewritten `x` and on rewriting every occurrence of a constant in the root. |
| Elim | Subsumption and tautology elimination work as now. A marker `A → A` stays. |
| Join | It resolves a maximal ground atom or equality of constants in one clause's head with the same literal in another clause's body, in any context. It is indexed by ground body literal so that either premise can arrive first. |
| Succ | It creates or reuses a successor for a maximal literal over `f(x)`, or over `f(u)` in any context, where the edge also records the constant. One edge must cover every successor trigger of the journal's Definition 4, the ground atoms and constant equalities included. The ground triggers are every ground atom and equality of constants, a superset of Definition 4's, which only adds markers that no inference asks for. |
| Pred | A successor's clause carries its ground body atoms and its ground head literals to the predecessor unchanged and resolves its other body atoms there. Along an edge that records a constant the predecessor reads `y` as the constant and `x` as `f(u)`, and also resolves the successor's core atoms against its own maximal premises, since such an edge holds only for its constant. |
| r-Succ | Each context reasons about its own ground literals. Under ground selection, the root uses conditional equality markers delivered through `HypL`. |
| r-Pred | The root delivers processed empty-body clauses through `RPred` to contexts registered for one of their constants. Join can resolve ground guards in the root. |

#### The Nom rule

An at-most restriction `B ⊑ ≤n S.C` gives the clause `B(x) ∧ S_C(x, z_1) ∧ … ∧ S_C(x,
z_{n+1}) → ⋁ z_i ≈ z_j` over its qualified role `S_C`, and the ground at-most rule counts
the neighbours of a constant that one context sees. An element in another context that
reaches the constant by `S⁻` is one of those neighbours, which the ground at-most rule does
not count across contexts. The
journal's rule Nom handles it in the context of that element. A premise `Γ₁ → Δ₁ ∨ B(u)`
with `B(u)` maximal and a premise `Γ₂ → Δ₂ ∨ S_C(u, x)` with the role atom maximal give
`Γ₁ ∧ Γ₂ → Δ₁ ∨ Δ₂ ∨ x ≈ u_{S·1} ∨ … ∨ x ≈ u_{S·n}`. Each auxiliary constant `u_{S·i}`
stands for the i-th `S_C`-successor of u, and the clause is sound for that reading, as the
journal's Definition 6 says. When B is `owl:Thing`, as for a functional or inverse
functional property, the rule has the second premise alone. The root has no element x and
takes no Nom inference. Its ground at-most rule counts the auxiliary constants with the
named ones.

The run numbers the auxiliary constants by their nominal labels, the words over the letters
`(S_C, i)` of its at-most restrictions whose bound is at most 12, with i up to the largest
such bound over `S_C`. The
constants of each depth take the ids after those of every shallower depth, so that a deeper
constant is greater in the order of constants, as Definition 7 asks, and a constant's id is
a function of its parent, its role and i alone. Every context thus names one constant with
one id, the run allocates nothing for the constants and every schedule derives the same
clauses. An auxiliary constant has no singleton class, is no individual of the answer and
never takes part in the merge of item 1061 or the split of item 1075. When an auxiliary
constant first reaches the root through a registration, a promoted ground fact or a root
clause, the root seeds the ontology's `owl:Thing` consequences at that constant once so
functional, inverse-functional and global axioms apply to it as they do to original
constants.

The journal bounds the depth of the auxiliary constants by a parameter Λ and proves
completeness when Λ is at least `2^τ_Su · 2^τ_Pr · ω`, which is far too large to use. The
run takes Λ = 4, or less when the ids of four levels pass 2^30. A Nom inference whose
constant has depth Λ is left out, and the run then passes its counting bound and starts
again without counting, as for any other bound of the counting rules, so that its answer
never claims a completeness it may lack. The journal's system Sequoia skips a Nom inference
when the context already holds a clause that equates x with a constant. The run does not
skip it, since that test has no proof. A bound above 12 on one at-most restriction also
passes the counting bound, while the ground at-most rule passes the bound from 12 when
n + 1 neighbours meet. The variable `SPARKLES_ROOTED_NOM_DEPTH` sets Λ for tests up to a
maximum of 32.

The journal's r-Pred sends a root clause without a body to every context. The rooted run
sends it only to the contexts that hold one of its constants in a maximal literal or in a
body, and a context registers with the root for the constants of every maximal literal of
its processed clauses and of every ground literal in their bodies. A context that resolves
such a clause with one of its own clauses has a premise that mentions one of the clause's
constants, so it already holds the clause. Some inferences
are still left out, such as the marker that Succ would pass on to a successor of a context
that never mentions the constant. Their conclusions matter only to a context that mentions
the constant, and that context takes the clause itself once it does. The journal's system
Sequoia holds back asserted ground facts from a context in a similar way.

A minimum restriction above one in a positive position is not weakened to an existential
restriction in a rooted run with counting off, since `A ⊑ ≥2 r.{o}` makes `A`
unsatisfiable. Such an axiom is left out instead. When it is a Horn axiom that the Horn
rules take, a run that was not asked to count gives the ontology to the Horn rules, as
above, while a disjunctive axiom with such a minimum is left out as the run takes the rest.
With counting on, a minimum
restriction gets inequalities between its successor terms, `M(x) → f_i(x) ≉ f_j(x)`, in
place of the globally disjoint fresh fillers of the rules above, which a nominal can make
unsound. Three individuals with `M ⊑ ≥2 r.⊤` and `∀r` over two of three shared constants
each show it, since fillers disjoint everywhere would ask for two colours on a triangle.
`ObjectHasValue(r, u)` is `∃r.{u}`, and an enumeration of several individuals in a
positive position is a disjunction of their proxies.

A key `HasKey(C (r_1 … r_m) ())` over object properties holds only of named individuals, as
the OWL 2 Direct Semantics says. The run reduces it to class axioms in the calculus's
normal forms, so that the journal's theorems cover it. For each named individual b other
than the first and each key property `r_j`, the axiom `{b} ⊓ C ⊑ ∀r_j.V_jb` marks the
values of b when b is a C. For each pair of distinct named individuals a and b, each key
property `r_j` and each named individual c, the axiom `{a} ⊓ ∃r_j.({c} ⊓ V_jb) ⊑ M_jab`
marks that a has a named value of b, and `{a} ⊓ C ⊓ M_1ab ⊓ … ⊓ M_mab ⊑ {b}` makes them
equal. A key whose class is not a name gets a fresh class equivalent to it, so that the
axioms hold the name and not copies of the expression. The fresh classes make this a
conservative extension. A model of the ontology
extends to them, with `V_jb` the `r_j`-values of b when b is a C and empty otherwise, and
`M_jab` the set `{a}` when a has a named `r_j`-value in `V_jb`. A model of the rewritten
axioms satisfies the key, since two named instances of C that share a named value for each
property make every marker hold. The reduction has about m·n³/2 axioms for n named
individuals. The axiom limit is the smaller of 131,072 axioms and one axiom per 2 KiB of
the memory budget, which the pair encoding passes at about 60 individuals for a key with
one property. Every key takes this encoding while the pair encodings of all keys fit the
limit, and keys with data properties always take it. Otherwise [item 1545](#outcome) moves
object keys to the factored encoding of item 1522. The ontology is not rewritten at all
and takes its default answer when no such choice fits the limit or when the memory budget
refuses the rewrite. [The datatype checker](#the-datatype-checker) describes the extension
to keys with data properties.

The first reduction gave each named individual b a fresh property `W_b` with `⊤ ⊑
∃W_b.{b}`, so that any element could see b, and marked shared values through
`∃W_b.({b} ⊓ ∃r_j.{c})`. It is a conservative extension too, but it links every context
to every named individual. On 96 generated ontologies with four individuals and keys or
the universal property, the rooted run passed its bound on 53 with `W_b` and on 21 with
the markers. The five of them with keys and no universal property passed it with `W_b`
and finished with the markers. The markers keep the facts on the
values, which the root shares, and need no inverse property, which would meet the Nom
rule's refusal beside an at-most restriction.

An occurrence of `owl:topObjectProperty` becomes a fresh property U′ that is symmetric and
transitive, with `⊤ ⊑ ∃U′.{h}` for a fresh internal individual h. Every element then
reaches h and back, so U′ relates every pair of elements. An inclusion or chain whose
superproperty is the universal property is a tautology and is dropped before the
replacement, since OWL 2 exempts such axioms from the regularity conditions and U′ would
otherwise make the hierarchy irregular. The replaced hierarchy is then checked for
regularity, and an ontology that fails the check takes its default answer. The transitive
property goes through the automata of the rules above, and h is not a named individual for
keys or for the taxonomy. A domain or range of the universal property becomes `⊤ ⊑ C`, a
minimum of none over it is `⊤` and a minimum of one is an existential restriction over U′,
and a property equivalent to it or its inverse gets U′ as a subproperty. A property above
U′ is not simple, which OWL 2 DL forbids in a number restriction, a functionality, a
disjointness or an irreflexivity, and the run either leaves such an axiom out and reports
it or gives the default answer. A larger minimum, a maximum, an exact cardinality, a
self restriction, functionality, asymmetry, irreflexivity or disjointness of the universal
property itself has no replacement, and the ontology is then not rewritten. Neither is an
ontology that names an entity with the prefix `urn:sparkles:internal:` of the fresh names. A
rewritten run that turns the ontology Horn or OWL 2 EL and takes every rewritten axiom keeps
its lower-tier answer with the original axioms' statistics and fresh-name hiding, while a
rewritten run that does not take the disjunctive rules and either remains disjunctive or
leaves out any rewritten axiom starts again on the original axioms. Both declined cases give the default
answer. The classes and individuals of an axiom that
the rewriting drops stay in the signature, and the statistics count the original axioms
outside OWL 2 EL. The universal property links every context
to h, and on the generated ontologies above every run that passed the bound had the
universal property, whose cost in the contexts other than the root items 1061, 1405 and
1406 follow.

The run relies on the journal's Theorem 1 for soundness, Theorem 2 with condition C2 for
the completeness of each named class's context under the journal's rules, which item
804's departures below leave as an open obligation, and Theorem 5 for termination with an
admissible expansion strategy. The hypothetical successors of the cautious strategy are
admissible under Definitions 5 and 9 once one edge covers every ground trigger as above. A
run that stops at its bound is not saturated. The dependency record of the rules above
follows edges from `owl:Thing` and cannot see work in the root, in the contexts that the
root reaches through its successors, on a propagation to or from the root or on a key.
A stopped rooted run therefore always reports its consistency as unknown and leaves every
class open. Constants that the run creates for its own encoding, such as h, never
reach the answer.

The phase's gate is the `dl-o` stratum of the ORE 2015 DL development set, the nominal
fixtures that need no counting and the hand cases. Of the six development files in `dl-o`,
ore_ont_15803 and ore_ont_14924 have no data properties and both name the top object
property. The other four use data properties and join the gate with item 768. The `dl-oiq`
stratum needs counting, which item 896 made the default, and the Nom rule, which item 1283
builds, and joins the gate with them. The fixtures in
the gate are the 50 `shoi` cases, `sroiq-048` and the hand cases `nominal-disjunction`,
`nominal-ripple`, `nominal-ripple-conditional`, `key-disjunction`, `top-forall` and
`top-forall-conditional`, each on the rules that take it. Those hand cases that are Horn
or EL also get a copy with one disjunctive axiom added, so that the rooted run takes them.
The hand cases `nominal-inverse-max`, `nominal-bounded-count` and
`nominal-predecessor-cases` need the Nom rule and run with counting in the tests of item
1283. Every other case in the gate runs with counting
off, on one and four threads, under both strategies, and must equal HermiT's taxonomy and
consistency. Regressions with one disjunctive axiom added check that an irreflexive
property beside a nominal is left out while the run takes the rest, that a minimum above
one without counting sends the ontology to the Horn rules, and that a stopped rooted run
reports its consistency as unknown.

With the journal's rules as first built, the rooted run finishes 132 of the 200 runs of the 50 `shoi` fixtures,
on one and four threads under both strategies, within 5 s each in a debug build, and each
taxonomy it finishes equals HermiT's. It times out at least once on 19 fixtures. The
smallest case, three axioms reduced from `shoi-000`, gives no answer within 200 s. Two
causes are measured. The first is the fifth condition of Definition 7, which leaves ground
atoms of different predicates incomparable, so the root's resolution over ground
disjunctions is unordered and r-Pred copies those disjunctions into the contexts. The
experiments on the order ran at commit 846dd24e with Eq blocked on `x ≈ u`, as the journal's
Section 7.2.3 describes, in every context but the root. With that blocking, an order of
every ground atom by predicate, which Definition 7 does not admit, classifies the small
case in 0.4 s, and 39 fixtures then finish in every configuration with HermiT's
taxonomies. Ordering only the unary atoms over one constant, which is what the nominal
contexts of the journal's system Sequoia allow, classifies it in 5.2 s. The second cause
remains with the order of every ground atom and that blocking, with one query atom
selected per clause as its Section 7.3.1 describes and without the ground
markers to successors. The root then spends its work on clauses whose bodies join up to
five r-Succ markers, which is the calculus's own conditional reasoning. A read-only
consult found that the growth follows Tables 2 and 3 rather than a wrong inference, and
recommended Sequoia's nominal contexts in place of the single root. Item 804 departs from
the journal's rules instead as the next subsection records, with the rationale, the
argument for soundness and completeness and the measured effect of each departure.

#### Item 804's departures from the journal's rules

The journal's root reasons about markers. A context that derives `Γ → Δ ∨ B(u)` tells the
root only that `B(u)` may hold, as the marker `B(u) → B(u)`, and the root derives what
follows at `u` from every combination of the markers it holds, under those markers as
conditions, so that r-Pred can hand each conditional clause to every context that holds
its conditions as maximal literals. The root therefore computes the consequences of the
ontology at `u` under every subset of the ground atoms that any context has ever found
maximal, which is the second measured cause, and the fifth condition of Definition 7 keeps
every ground atom maximal so that each one can become a marker, which the first cause
needs. The four departures below restrict root markers, order the ground literals, block
the equalities with `x` outside query contexts and select the ground literals of bodies
outside the root. Each is an inference restriction or an
extension by sound instances of the ontology's clauses, so the run stays sound by the
argument of the journal's Theorem 1, and the soundness of each is argued in its place.
The journal's completeness proof does not carry over to the departures as it stands. Each
departure therefore records the argument for its completeness, the obligations of the
journal's proof that the argument leaves open, and its measured effect, and the run keeps
a departure only when the gate needs it. The gate, exact taxonomies and consistency on
every fixture, is regression evidence for completeness and not a proof of it, and a
further check classifies freshly generated ontologies of the gate's families against
HermiT.

**A context reasons about its own ground literals.** Hyper binds the ontology clause's `x`
to a constant in every context, not only in the root, with the other variables bound to
`x`, `y`, a successor term or a constant as the context's literals allow, and it binds the
clause's `x` to the context's `x` with a role atom's other end bound to a constant, so
that a holder of `∀t.C` over `x` and `t(x, u)` give `C(u)` whichever comes first. A maximal
literal over `f(u)` takes Succ in any context. The edge records the predecessor, the
existential restriction, the constant and the successor, and is distinct from the edge
for `f(x)` of the same restriction even when both reach the same successor. Pred along
such an edge reads `y` as `u` and `x` as `f(u)`, resolves the successor's core atoms as
it does for the root and admits the head forms that Table 3 admits for the root, among
them a role atom between the successor's `x` and a constant, and it replays for an edge
or a premise that comes later. The run uses neither r-Succ nor the r-Pred of a root
clause with a body. Under ground selection, the root can hold a conditional marker
`E → E` for an observed equality of distinct constants. It delivers the condition
through `HypL` to holders registered for either endpoint, as described in L14.
The root sends its empty-body ground clauses through `RPred`. These include
the unconditional ground facts, which the assertions, the singleton classes and the clauses
with the body `owl:Thing` give it. The root saturates these facts with Hyper at the
constants, Succ over `f(u)` and the equality rules. Its processed clauses with an
empty body reach the contexts registered for their constants, whether the registration or the
clause comes first, and a context registers for the constants of every maximal literal
of its processed clauses, inside `f(u)` included, for the constants of `x ≈ u` and for
those of the ground literals in its bodies. The empty clause in the root has no constant
to route it by, so the root's bottom is the run's inconsistency and reaches the answer
without registration. A context's own ground literals are conditional on its core and
on its bodies, so the root cannot take them, and the context derives their consequences
at `u` itself from the actual disjunctions it holds, where the root would derive them
under every combination of markers.

The literals of a context other than the root are those over `x`, `y` and `f(x)` of the
rules above, the ground literals, which are `B(u)`, `S(u, v)`, `u ≈ v` and `u ≉ v`, the
role atoms `S(x, u)` and `S(u, x)`, the equalities `x ≈ u` and `f(x) ≈ u`, and the
literals over `f(u)` that the root holds, which are `B(f(u))`, a role atom between `f(u)`
and any constant in either direction, `f(u) ≈ v`, and the inequalities `f_i(u) ≉ f_j(u)`
of a minimum restriction with counting. The set is closed under the rules. Hyper at a
constant `u` makes literals over `u` and `f(u)` only. Pred along an edge for `f(u)` reads
`x` as `f(u)`, `y` as `u` and keeps the constants, so a successor's head over `x`, `y` and
constants becomes one of the forms listed, among them `S(v, f(u))` from `S(v, x)`, which
is a Hyper premise for the universal restrictions of `v`'s holders and no successor
trigger, since Definition 4's `S(y, x)` reads as `S(u, f(u))` along that edge. Eq rewrites
a constant at every occurrence in the selected literal, in every context, as Table 2 has
the root do, so that `S(u, f(u))` rewritten by `u ≈ v` is `S(v, f(v))` and `f(u)` never
appears beside a rewritten form of `u`, and Factor makes inequalities of the a-terms
already present. The order groups every literal over `f(u)` with the literals over
successor terms, which are totally ordered as above by the greatest successor term, the
role, the predicate and the terms.

Successors still take markers. When Succ fires, the successor gets `A → A` for every
ground literal `A` of Definition 4's successor triggers that is maximal in a processed
clause of the predecessor, as the journal's rule K2 says, and a context sends a later
trigger to the successors it already has. A hypothetical successor with the empty core
takes its predecessors' hypotheses as markers and nothing as a core unit, and keeps every
guard when several predecessors share it. The triggers are every ground atom and
equality of constants, a superset of Definition 4's, since a told subsumption puts its
subclass in a body and so nearly every predicate qualifies, and a marker that no
inference asks for costs one clause in the successor's store.

The run also restricts the ground inferences. A ground inference is a Hyper whose body
atoms are all bound to constants, an Eq or Factor whose equality and rewritten literal
hold neither `x` nor `y`, or a Join of two clauses that hold neither `x` nor `y`, and
its conclusion has a body only when a premise carries a hypothesis. Such a conclusion, a
clause that holds neither `x` nor `y` and has a body, is not made in any context. The
restriction keeps a successor from computing the ground closure of the ontology under
the markers of all its predecessors, which would be the root's explosion again, one
successor at a time, and it keeps a hypothesis from creating successors of `u` in a
context that holds it only as a marker. What a marker contributes is what follows for
the successor's own element from the hypothesis, through Hyper with a body atom bound to
`x` or `y`, which may conclude a ground clause with a body, such as `A(u) → B(u)` from
`D(x) ∧ S(x, u)` and a universal restriction, and through the ground inferences whose
conclusions mention `x` or `y`. The ground consequences of a hypothesis alone are left to
the context that holds the marked literal in an actual clause.

The argument does not hold for Join against facts that only the context's core gives, which
no ancestor holds, so a Join whose premise on the side of the head has no ground body
literal is exempt from the restriction, as the Outcome records for item 1220.

The argument for completeness is the one for ordered resolution. A root clause `A_1 ∧ … ∧
A_n → Δ` that r-Pred would hand to a context `v`, where `v` holds each `A_iσ` as a
maximal literal in `Γ_i → Δ_i ∨ A_iσ`, is derived in the root by Hyper at constants, Eq,
Join, Succ over `f(u)` and Pred from the markers and the ontology clauses, and each of
those inferences has a counterpart in `v` with the actual premises in place of the
markers, since `v` has the same rules at constants and the same successor for `f(u)`.
The counterpart's conclusion carries the residual disjunctions `Δ_i`, which can leave an
intermediate ground literal below a greater one, so that the next inference of the chain
is not made in `v` while the root made it. Ordered resolution leaves such an inference
out and stays complete by a model construction, in which a clause whose greatest literal
the construction makes true needs no inference on a smaller one, and whether that
construction carries over to the contexts of the departed run is the open obligation
below, so this is a motivation and not an argument. The restriction leaves
out a ground conclusion under hypotheses, and the argument for it is that the context
which holds a marked literal in an actual clause can derive the ground conclusion from
its actual clause and the other premises, which reach it as root facts by registration or
as ground heads that Pred carries, and sends each literal of the conclusion as a marker
once it is maximal there. The argument is not a proof. The journal's Appendix D builds
its model one term at a time with a ground order chosen from the literals it has already
made false, under its properties O1 to O3, and lifts the ground clauses to context
clauses with its Lemmas 7 and 8, which exclude `f(u)` from a context other than the root.
The departure leaves open the lifting with `f(u)` in every context and the discharge of
hypotheses across a successor that several predecessors share and across chains of
successors, where no one context holds every actual premise of a left-out inference. The
restriction is therefore kept only if the gate needs it, and its effect is measured
with it on and off. Termination holds as in the journal's Theorem 5. The terms of a
context are `x`, `y`, `f(x)`, the constants and `f(u)`, and a successor's `x` stands for
`f(x)` or `f(u)` of its predecessor, so no context holds a nested term and the set of
literals of each context is finite.

**One order of ground literals.** Every context compares two ground literals by one
order that every context shares. The order is on terms first. The constants are ordered
by the one total order on function symbols and constants that Definition 7 starts from,
and the ground atoms, which are terms of the sort of the predicates, by the lexicographic
path order of a precedence that puts every predicate above every constant, the roles
above the classes and then the predicates by their ids. Two ground atoms thus compare by
predicate first and then by their constants from the left. The equalities and
inequalities of constants compare as Definition 7 has them, by the multiset extension of
the order on constants, and a ground atom is above every equality and inequality of
constants, since a predicate is above every constant. Everything else follows Definition
7 and the Sequoia construction as above. A ground atom is above `x`, `y`, the constants
and the equalities `x ≈ u` and `y ≈ u`, and it stays incomparable with every atom over
`x` or `y`, so a clause that holds both a ground atom and an atom over `x` still
resolves on either.

The fifth condition of Definition 7 leaves ground atoms of different predicates
incomparable. The journal explains the condition by the literals that Pred carries to a
predecessor, which must not block a literal that only the context itself can resolve, and
that part of the condition the departure keeps, since a ground atom never blocks an atom
over `x` or `y`. Two ground atoms of one clause both go to the predecessor whatever their
order, and Succ's markers follow the order, so a ground trigger that is not yet maximal
is not yet a hypothesis of its successors, which the departure conjectures to be
dispensable and does not show. A context then resolves its ground literals one at a time
by the order, as ordered resolution does, which is the motivation for the departure and
not an argument. The journal's proof needs more than that. Its Appendix D chooses the ground order of each
model fragment from the literals already made false, under its properties O1 to O3, and
the fifth condition is what lets every such order extend the context order. A context
order that fixes the order of two ground atoms can contradict the order a fragment would
choose, so the proof's construction does not carry over, and whether the departed run is
complete under the shared order is an open obligation. The departure is kept only if the
gate needs it, and its effect is measured against the admissible order with the other
departures in place.

**Equalities with `x` in query contexts.** The rewriting equality `x ≈ u` rewrites `x` to
`u` only in a unit clause whose atom is a core atom of a query context, which is the
context of a named class or, since item 1070, of `owl:Thing`, and rewrites `u` to `x` only
in a named-class atom over `u` and only in a query context. Elsewhere Eq does not rewrite
with `x ≈ u`. Every other rule stays. Factor takes `x ≈ u` and `x ≈ v` in one head as
Table 2 says, and an equality of constants `u ≈ v` rewrites the constant in `x ≈ u` to
give `x ≈ v`, since it is the rewriting equality and `x ≈ u` only the rewritten literal,
and `f(x) ≈ u` rewrites as usual. The journal's Section 7.2.3 reports that its
completeness proof needs `x ≈ u` as the rewriting equality only in query contexts and only
on query atoms, and its Lemmas 21 and 22 use exactly the two forms kept. Lemma 21 rewrites
a unit `Γ_0 → A(x)` with `A(x)` in the query body, which for classification is the
context's core atom, so that the constant's facts include `A(u)` and the consequences at
`u` follow from the ontology's clauses there, and Lemma 22 rewrites `x ≈ u` by `u ≈ v` and
then needs a clause with `x ≈ u` maximal beside named atoms, which the second form
rewrites back to `x`. A successor context that is not the context of a named class has no
query and needs neither form. Its element's equality to a constant reaches the predecessor
as `f(x) ≈ u`, where Eq rewrites `f(x)` to `u` as usual and the predecessor reasons at
`u`. A successor that reuses the context of a named class has that class's query, and
there Eq and Factor in the form of a query leave out a selected premise. Item 1220's
[Outcome proof](#outcome) gives the additional Eq and Factor pivots on retained stage
clauses and the complementary Join case in which no stage premise survives, while item 1220 keeps open multi-context lifting for outside `!no_xy`-residual
heads, outside-origin residual and producer induction, and ordered Eq and
Factor pivot recovery. Sequoia blocks the same
inferences. The journal's observation is about its own calculus, and that it carries over
to the run without the root's markers is part of the open obligation above. Without the
blocking the run rewrites every clause over `x` of a context that holds `x ≈ u`, and in
the earlier experiments the blocking was on in every configuration that finished.

**Selection of the ground literals in bodies.** In a context other than the root, a clause
whose body holds a literal with neither `x` nor `y` is selected, a marker `A(u) → A(u)`
included. A selected clause is a premise only of an inference local to the context, of
Join on its ground body literal as the side with the body, of Pred and of Succ, and it
still sends the hypotheses and markers of its maximal literals. An inference is local when it is on a literal that holds a successor term of the
context, mixes `x` or `y` with a successor term of a constant, is an inequality
mentioning `x` or `y`, is a role atom mentioning `x` or `y` other than `s(y, x)` and
its inverse `s⁻(x, y)`, or is a diagonal `SelfLoop` or `self_atoms` atom over `x`,
since no predecessor sees such a literal and no other context can make the inference.
When a maximal `no_xy` atom or role dominates a non-`pred_ready` literal over `x`, `y`,
or `f_s(x)` under `Rooted::gt`, `has_dominated_local_head` also keeps that premise unblocked
symmetrically across arrival orders in constant Hyper, role Hyper, `dl_eq`, and pure-ground
counting so the clause cannot deadlock. Hyper over
`x` and `y`, Hyper at a constant and Eq or Factor of ground or `x` literals on a selected
clause are left to the predecessor, which receives the clause by Pred, discharges the
ground body by Join against its actual clauses and sends the hypotheses and markers that
let the context go on. One exception stays in the context. A selected clause with a head atom over `x` fails the ordinary Pred test
and takes Hyper over `x` itself. L19 also returns certain mixed heads on rooted
witness edges. Hyper over `x`, and Pred from a successor over a
successor term of a constant, take selected clauses as partners, and the other partner
lookups leave out selected clauses the same way that the rules leave out a selected
premise, so an inference between two clauses fires or not whatever their order of
processing. The rationale is the measured cause of the remaining work after the first
three departures. In shoi-005's dominant context 13,731 of 17,384 distinct clauses held a
ground literal in the body and 9,731 two or more, which is the root's marker explosion
moved into one context, since the context combined the markers of all its predecessors in
bodies. A restriction of inferences is sound. The [Outcome](#outcome) records Lemmas L1
to L22 for the repaired selection and non-root ground-body cut relative to item 804's
stage-of-facts model construction, while multi-context model-fragment lifting,
outside-origin residual and producer induction, and ordered Eq
and Factor pivot recovery remain open in item 1220. A
consult proposed the ontology `Q ⊑ ∃s.D`, `Q ⊑ ∃t.{a}`, `Q ⊑ ∀t.∀r.A`, `D ⊑ ∃r⁻.{a}`,
`A ⊑ ⊥` as a case where the exception is needed, and it is a regression test, which
passes. The selection is measured with it on and off, and the run keeps it only if the
gate needs it.

The argument does not hold when both premises of an inference over `x` are selected, since
no predecessor then holds either premise. That is why those two lookups take selected
partners, which Lemma L6 of the [Outcome](#outcome) covers together with Lemmas L7 to L13.

**The facts of a hypothetical successor go to the root.** A hypothetical successor has the
empty core and no denied class, and its hypotheses and markers are in the bodies of its
clauses, so a clause of its with an empty body holds of every element under no assumption.
Such a clause whose literals hold neither `x` nor `y`, which are over constants and their
successor terms, holds in every model of the ontology, and it goes to the root as a fact,
once per distinct head, instead of staying in the context. The root derives it as its own
clause, with its redundancy, processes it and offers it to the contexts registered for its
constants as it does its other facts, this context included when it is registered. The
root's own facts stay in the context that takes them. The empty clause with an empty body
takes no such path, since it has no constant, and makes the context unsatisfiable, which
reaches its predecessors and the root by Pred as before. The rule is sound by the argument
above. For completeness, the inferences on a clause over constants and their successor
terms are Hyper at the constants, Join, Eq, Factor and Succ over `f(u)`, which the root
makes on the same clause with the same rules, and the context's inferences that need the
clause as a partner, Join on a ground body literal and Hyper or Eq with a mixed clause,
need a clause of the context that mentions one of the fact's constants in a maximal
literal or a body, which registers the context for that constant, so the fact comes back
before the inference is due. The rationale is measured. A hypothetical successor derived
2,956 pure ground clauses with an empty body in one second of shoi-005 after the
selection, two thirds of them over a successor term of a constant, where the root derived
197 distinct clauses in the same second, and the context ran Hyper at the constants, Succ
and Pred over them again. With the rule, shoi-015 answers in 0.5 s where it timed out
before.

**Measured effect.** The measurements are on a debug build on the laptop under load, with
one thread unless noted, and the counts of conclusions come from the derivation trace
(`DLTRACE`), which labels each conclusion by context and rule before normalization and
each processed clause. With the journal's rules, the smallest case gives
no answer in 200 s and 19 of 50 `shoi` fixtures time out. With the first three departures,
the smallest case answers in 2.9 ms, and 44 of 50 `shoi` fixtures give HermiT's taxonomy
in every one of the four configurations, one and four threads under both strategies, in 5
s, with 0 wrong anywhere, and six time out, shoi-005, 015, 022, 027, 032 and 042. With
the selection and the promotion of facts, 45 of 50 pass in every configuration, 180 of
200 runs, with 0 wrong, shoi-015 answers in 0.5 s, and shoi-005, 022, 027, 032 and 042
time out in every configuration at 5 s and at 10 s. The remaining work is attributed. In
one second of shoi-005 the dominant context, a hypothetical successor shared by several
predecessors with the hypotheses `N_a0(x)`, `∃r0⁻.C3(x)` and `∃r3.{a0}(x)`, derives
24,286 distinct conclusions, 21,665 of them mixed, with literals over `x` beside ground
literals in the head, and 18,524 of the mixed conclusions are Eq inferences whose
rewriting equality is `f(x) ≈ u`, for the successor term of `∃r3.{a0}` and the constants
that `{a2} ⊔ {a0}` and `{a3} ⊔ {a2}` make it equal to. 433 processed clauses with such an
equality maximal, each with its own residue of ground literals, hypotheses and markers,
each rewrite about 180 clauses that hold `f(x)` in a maximal literal, each with its own
residue, and the rewritten clauses hold ground atoms over the constant beside the
residue's literals over `x`, so the context then reasons at the constant once per residue.
Every other rule contributes under a thousand conclusions. The product is ordered
paramodulation on `f(x) ≈ u` as Table 2 has it, and the journal's calculus makes the same
inferences in the same context, since the successor's `x ≈ u` reaches the predecessor as
`f(x) ≈ u` there too. Sequoia's nominal contexts of Section 7.2.2 fragment the root by
constant and keep the journal's markers, so they do not touch this context's work. A
restriction that leaves these inferences out needs an argument that the knowledge about
`f(x)` reaches the constant another way, and the run has none yet, so the five fixtures
go to item 822 with this attribution and the candidate restrictions, which are to treat
`f(x) ≈ u` like `x ≈ u` under the third departure with another route for the successor's
knowledge to the constant, to order the literals over `f(x)` below the ground literals of
a mixed clause so that it processes on its ground part first, which changes the lifting of
Pred and Succ, and demodulation where `f(x) ≈ u` is a unit under the hypotheses, which the
disjunctive equalities here do not give.

**The landed run.** Item 804 lands the rooted run as the option `Limits::rooted`, off by
default, under the policy that it becomes the default only after 0 taxonomy differences on
the ORE 2015 DL sample, several thousand generated fixtures against HermiT and the `shoi` and nominal fixtures used for item 823 default activation. Items 1220
and 603 track remaining proof and coverage, and items 1690 and 1691 track timing. A rooted run without counting has a bound of
524,288 derived conclusions, or 32 for each visible named class when that is more, which
`Limits::dl_work` changes, since the 45 fixtures that
finish derive under 190,000 on one and on four threads and the five that do not derive
millions. A run that passes it classifies again without the rooted rules, which leaves the
axioms outside OWL 2 EL out and reports them as a run without the option does, and sets
`Stats::dl_rooted_over` and `dl_over_budget`, so an ontology that the run cannot finish
gets its default answer after the bound's work. A rooted run that counts keeps the
counting bound and its retry without counting, which then has the rooted bound. Over the
50 `shoi` fixtures with the option on, 48 give HermiT's taxonomy in every configuration
with item 822's departure and the other two fall back to their default answer, with 0
wrong, which the `dl_fixtures`
suite checks on one thread under the cautious strategy and four threads under the eager
one. The share of the work that the duplication of ground reasoning across contexts
costs will be measured on ore_ont_15803 with its two top-property axioms removed, since
the file itself waits on item 805.

#### Item 822's departure: the constant of a restriction into a singleton

An existential restriction `∃r.B` whose class B is below a singleton `{v}` through told
subsumers and conjunctions alone gives the role atom `r(t, v)` and the atom `B(v)` in place
of the successor term `f(t)` with `r(t, f(t))` and `B(f(t))`, at x and at a constant t, in
the clauses of a context and in its units. The restriction makes no successor and no edge,
its units take no part in the universal restrictions over successor terms, and a unit's
EL successor sends it no clause by Pred and gets none of its ground markers. The run then reasons about v with the root's
facts and the context's own ground literals, by Hyper at the constant and the universal
restrictions over a role atom to a constant that item 804's first departure describes. A
counting run keeps the successor terms, since an at-most restriction counts its
neighbours over them, and `SPARKLES_ROOTED_NOMINAL_SUCC=0` turns the departure off for
measurement.

The rewriting is an equivalence, since `B ⊑ {v}` makes `∃r.B(t)` hold exactly when
`r(t, v)` and `B(v)` hold, so the run stays sound. For completeness, the departure is
demodulation by a unit. B's told subsumers give `N_v(f(t))` and so `f(t) ≈ v` under the
same body and residue as the restriction itself, and with that equality every clause that
holds `f(t)` rewrites to the clause over v, which is what the journal's Eq makes in the
same context, as the measured effect above describes. The departure replaces the clauses
over `f(t)` with their rewritten forms. A successor's own knowledge about its element,
which Pred would carry back over `f(t)`, is the knowledge about v under the successor's
markers, and the context derives it at v from the same premises, since the markers of
such a successor are the context's own literals. What the argument leaves open is the
same as for the first departure, the lifting of the ground clauses that the context then
holds over v, and it is not a proof. The rationale is the attribution below. In the first
second of shoi-005 with the departure off, 80,589 of 240,993 conclusions are Eq inferences
whose rewriting equality is `f(u) ≈ v`, a successor term of a constant equal to a
constant, and the successor terms are those of restrictions into singletons. With the departure, shoi-005 finishes with 21,485 conclusions
where it passed the bound and finished with 6.4 million under a larger one, and shoi-027
and 032 finish too. The derivation trace now names an Eq conclusion by the kinds of terms
of its rewriting equality, such as `eq:fx>c` for `f(x) ↦ u`.

The two fixtures that still pass the bound have other causes. In shoi-022 most of the work
is Eq on equalities `f(u) ≈ v` of successor terms of constants, with no x in the
conclusion, in 15 contexts besides the root, since `¬{a3, a0} ⊑ {a3}` makes every element
`a0` or `a3`. The contexts derive 143,756 distinct ground conclusions between them in the
first 1.5 million lines of the trace, of which 14,077 are distinct across contexts, which
is the duplication of ground reasoning across contexts that item 1061 follows. In shoi-042 most of the work is Eq on disjunctive equalities of constants into
clauses that hold x, about 380,000 of 866,000 conclusions in four seconds. With a bound of
200 million it finishes after 4.7 million conclusions in 4.4 s on four threads of a build
without link-time optimization. Item 1075 follows these equalities.

#### Item 1229: at-most restrictions at constants

Without ground counting, the context of a singleton can merge two values of its
individual without another context learning the equality. For example, suppose that
`a` has at most one r-value and both `r(a,b)` and `r(a,c)` hold. If every member of a queried
class has `b` as a p-value, each has a p-value in every class that contains `c`. Counting only over
the local element `x` can miss that subsumption.

A rooted run that counts also instantiates the at-most clause at a constant or a
successor term of a constant. It uses maximal premises in the same context and respects
the rooted cut on premises with a ground body literal when every participating term
is ground. In a successor, a ground marker such as `M(a) → M(a)` may meet a local
edge such as `r(a,x)`. The resulting equality keeps the marker in its body. For a holder of
`≤n r.B` at term `u`, it takes one qualified edge from `u` to each of `n+1` syntactically
distinct terms. Its conclusion contains the disjunction of all pairwise equalities of
those terms. In every interpretation at least two of the values coincide. When a
conclusion has several alternative equalities, a unit equality already held in this
context can replace a successor term of a constant by its named value. A pair that
then coincides already satisfies the conclusion. When the restriction has other class
disjuncts, the conclusion keeps those alternatives at `u`.
For example, a maximum of two over three values gives three alternative equalities.
Choosing any one pair unconditionally would change the meaning.

For a maximum at `x`, counting disables the nominal-successor shortcut in
`into_nominal`. An existential into a singleton therefore supplies a successor term
`f(x)` to the ordinary `at_most` rule. The nominal and equality rules then identify the
term with the named value and rewrite the consequences of the merge. This covers
two named existential values and a named value beside an anonymous one.
Counting and qualification also read maximal role atoms from `x` to constants
and their successor terms directly, alongside existential witnesses.

Qualification combines a matching edge, including one on a subrole, with a premise
for the filler at its other end. Either arrival can complete the inference. Likewise
a new holder can enumerate its edges, and a new edge can complete a group for an
existing holder. Each inference retains all premise bodies and all head literals except
the resolved occurrences. A merge obtained under a query assumption therefore remains
in its context. A merge from unconditional root premises is available through the
ordinary root fact delivery and equality rules. These rules already represent and
rewrite equalities between two successor terms of constants.

The rule draws its terms from the premises and creates neither individuals nor nested
successor terms. It uses the existing limits on group width, subset count and product
payload. Scratch space and stored products count against the memory budget. The
diagnostic switch `SPARKLES_ROOTED_ATMOST=0` disables these additional inferences.

##### When Pred replays a restriction

With replay enabled, consider a context that reaches a successor over a term
`f(x)` or `f(u)`.
Take a successor clause accepted by the corresponding Pred rule, with an
available maximal premise for every body atom that the rule resolves. Pred
carries the rest of the body and the residual head through the substitution.
The context processes one given event at a time. Its cache records the received
clause under the successor at the same time as it records that it has seen the
message. Deduplication therefore cannot hide the clause from a replay.

There are three possible last events for this inference.

1. The successor clause arrives last. The receiver takes every explicit
   edge to the successor and, for `f(x)`, every unit restriction whose
   EL successor is that context. For `f(u)` it takes each registered
   pair of restriction and constant. A duplicate message from a second
   registration has the same cache entry.
2. The edge or unit restriction arrives last. A new explicit edge replays
   the cache with every eligible premise. A unit replays both its EL
   successor's cache and that of its earlier explicit edge when their
   targets differ. This includes the role and core premises that become
   available with the unit. The replay of a new edge also includes the
   premise that triggered the edge, so an additional replay with just that
   premise fixed would duplicate it. A new edge over `f(u)` replays the
   cache for that pair independently of other pairs to the same successor.
3. A stored premise for a resolved atom arrives last. Processing the
   maximal literal replays the cached clauses with that premise fixed at
   each position it matches. The ordinary path checks the explicit
   successor and the EL successor of a current unit. The path over
   `f(u)` checks the registered successor of that term.

Taking a unit in place of a stored premise removes its body and residual
head. Removing a premise side that contains another side componentwise
likewise leaves a product whose body and head are subsets of the earlier
product. The full replay therefore subsumes the skipped fixed-premise replay
even when the two enumerate different partner lists. A work or memory stop
leaves the context open and is outside the claim.

An unconditional root unit shared through the fact table has the same clause
under either substitution. A successor can omit sending it to the root that
already holds it. Non-root recipients retain ordinary live delivery and
registration replay. The recipient installs a constants-only clause once
after its first eligible edge, including a clause that arrived before that
edge. A constants-only marker is handled by the marker rules. These cases do
not depend on which restriction supplies the edge. The claim about order
does not require ordinary Pred to accept the role heads that are reserved
for Pred over `f(u)`. The closure tests disable replay as a control and
count missing products from received clauses, including ground promotions
from a hypothetical context.

##### Closure of counting

Under the repaired selection and delivery rules, fix a completed saturation
and a maximal holder and edge product that those rules admit. A qualified role first resolves the
base role with its filler. The later of the two premises sees the earlier
one, through the term or literal index or through the unit premises in
place. Its conclusion keeps both bodies and both residual heads. A
pre-existing unit for that qualified role subsumes a second derivation of
it. For a local edge, one term is `x`, so the ground-body cut does not
exclude the product. In particular, the filler of `r(x,u)` can have a
ground body in either arrival order.

For a ground holder, the constant role index supplies stored role premises
at a constant and the term index supplies those at a constant's successor.
For a local holder, the predecessor marker supplies a conditional `y`
candidate for a carried inverse role, or for an inverse role outside the
estimate once a predecessor has registered. The first backward link or
explicit registration replays the products that include `y` with the
stored premises and units already present. This includes guarded and
unguarded lazy restrictions, with any residual head. Later registrations
take the same clauses through the ordinary predecessor delivery. Pred
discharges the role marker against a premise in the receiving context.
The existential index and stored roles over `f(x)` supply the local
successors. The term index at `x` supplies both forms of ground neighbour. The carried-role
estimate describes implicit existential witnesses. Rooted Eq can rewrite
`r(x,g(u))` with `g(u) ≈ f(x)` when the term order allows it, leaving a role
over `f(x)` outside the estimate. Counting and qualification read these
stored role premises and leave predecessor role checks to Pred. The stores
index processed maximal premises, and the lookups discard dead clauses.
A unit role can replace a stored side for the same term and role requirement.
Role inclusion and canonicalisation can give more than one premise for one
term. The product has one group per distinct term and chooses one premise
from each of `n+1` groups. If the holder arrives last it takes all
groups. If an edge arrives last, its premise supplies its own group and the
product chooses `n` other groups and a holder. The same conclusion therefore
appears in either order, up to subsumption. Its head includes all pairwise
equalities and every residual disjunct. Its body includes every premise
condition. A result with no `x` or `y` in the head still depends on any
condition in the body and follows the usual clause delivery.

Together these arguments establish closure for the represented counting
premises and the successor clauses eligible for delivery. The lifting of counting
premises and conclusions across ground-body selection, successor delivery, and `f_e(u)`
heads is proved in the [Outcome](#outcome) (Lemmas L2 and L7 through L11), relative to
item 804's stage-of-facts model construction and excluding the Nom rule tracked by item
1283.

#### Item 1232: repeated replay and ground counting products

Item 1229's replay made a new unit replay every clause that the successor of its earlier
edge had sent, when that successor is not the unit's EL successor. Pred with the
restriction and each of those clauses was already made when the later of the clause and
the edge came, by Pred on the arriving clause or by the replay of the new edge. Each
premise over `f_e(x)` that came after both took Pred with those clauses as it arrived.
The unit adds premises only for the needs of a clause that now hold of `f_e(x)`, which
are an atom of the restriction's core and a role at or above its own, and the premise
list of each such need becomes the unit alone. A clause with no such need gives the
products it gave before with the same premises, so the replay now leaves it out. The
replay of a new unit over its EL successor and the replay of a new edge are unchanged.
A restriction gets its edge only when the context processes a literal over its
successor term, it keeps that edge, and the replay of the new edge runs before a later
clause arrives. The argument relies on that replay and on the replay of later premises,
which are item 1229's repair, so it is no more proved than the repair. The replay counts
each clause it visits and each literal that its tests of shared constants and of the
unit's needs visit, in spans that end at the meter's checks, and charges nothing for
them. No more than 1,024 such reads pass between two checks of the run's bounds, even
inside one wide clause, and a stop leaves the context open.
`SPARKLES_COUNTING_LATE_EDGED=0` replays every clause, `=2` replays none as a control
that is not sound, and any other value keeps the filter. Only those two spellings, with
surrounding white space allowed, select them, so `02` or `+2` keeps the filter.

On f1-chain c2766 the replay of new units over earlier edges made 53,634 conclusions,
of which 9 were new. With the rule the cautious rooted run derives 482,968 Tier D
conclusions instead of 532,319, against 476,924 with no late replay, and it finishes
within the bound of 524,288 on one and four threads, with and without counting. The eager
runs need 808,468 instead of 859,684, and 801,690 without the replay, so they exceed the
bound either way. f1-card c1495 needs 264,528 with no late replay against the counting
bound of 262,144, and f1-chain c3894 needs 527,764 against 524,288, and the rule takes it
from 535,277 to 531,617. At revision `a599af6a`, the replay therefore
cost only c2766's cautious runs of the three files that passed the bound after item 1229.

No corpus separates the replay that the rule keeps from the replay it leaves out. The
control ran the 23,329 inputs of the generated and fixture gate corpora on the rooted
route with counting, the rooted route without it and the counting route without the root,
on one thread with both strategies. Of those 139,974 attempts, the 4,266 on the 711 inputs
that do not parse gave no answer, and no complete answer of the rest that has a HermiT
reference differs from it. The run record does not keep the control's rows. The closure check
finds no open context with the control on the 60 smallest of those inputs on which a
new unit replays clauses over an earlier edge. A regression test runs one of them, a generated attack of item 1220,
on both strategies with counting on and off. It checks that the rule leaves clauses out,
that every context stays closed under Pred and that the taxonomy equals that of the replay
of every clause. Item 1466 follows a fixture that needs the kept replay.

A ground product takes one premise for each term from its list and makes every choice,
and most choices contain another choice of the same product. Hyper at a constant makes
such products in rooted runs with counting on or off, and the at-most rule at a constant
makes them in rooted runs that count. On
the generated at-most input a1000015, 3,880 such products made 344,827 choices, of which
121,513 passed the restriction on ground inferences and the product's record of
repeats, and 112,117 of those contained another with fewer literals. A ground product now
holds its first 4,096 such choices and derives, in their order, only those that contain
no other. A choice left out contains a conclusion that the context derives in the same
batch. Each test by which `derive` drops that conclusion also drops the larger choice,
whether it is a head literal that holds, a tautology or a stored clause that subsumes it,
and a stored conclusion subsumes the larger choice. When promotion is on, a hypothetical
successor with an empty core that takes no fact and holds no negative assumption sends a
conclusion that simplification leaves with an empty body and constants alone to the root,
so such a context holds no choice and derives each as the product makes it. The test is
made when the product starts, and nothing derives before the waiting choices do. The
waiting choices, the order of the comparison and its flags are charged to the memory
budget before they are built. The comparison's scratch and the choices it leaves out are
given back when it ends, each derived choice when it is derived, and the buffer when the
waiting choices are done. The signatures count each literal as they visit it, and with the
comparisons they check the run's bounds every 1,024 reads, so one wide choice meets the
checks inside it, and a stop leaves the context open. A product with more than 4,096 such choices derives the
least of the first 4,096 and then each later choice as it makes it. The comparisons count
toward no bound, as the pruning of a non-ground product's steps does not.
`SPARKLES_ROOTED_GROUND_PRUNE=0` derives every choice.

The buffer of waiting choices saves DL work against the bound and costs comparisons that
no bound counts. On Boat with one binary at `ae227098`, the 5,263 configurations of the generated
sets that complete on one thread with cautious expansion took 39.35 s with pruning and
39.31 s without in sum, a difference of 0.1% within the 0.7% spread of repeated runs,
and the 233 of them whose DL work fell, by 1.8%, took 6.70 s and 6.71 s. The sum of each
run's maximum resident memory differs by 0.02% over the 5,263 and by 0.07% over the 233.
These timings are approximate and need an Intel host to size an effect of this order.

A constructed worst case shows the other side of the tradeoff. One ground product whose
4,096 waiting choices contain none of each other took a median of 7.05 ms with pruning and
0.40 ms without on Boat when each choice has one literal, and 844 ms against 1.74 ms when
each holds a shared prefix of 64 to 127 literals and a literal of its own, since every
subset test then scans the shorter prefix, with peak admitted memory of 10.5 MB against
6.9 MB. With the context's own derivation the second shape took 770 ms against 7.35 ms,
with peak admitted memory of 13.0 MB against 12.7 MB.
Only the deadline and cancellation limit that cost, since the comparisons count toward no
work bound. The four configurations of the qualified set that the rules gained, q2001157
and q2002027 on one and four threads with eager expansion, finish with HermiT's answers
only with the pruning, and the gains of f1-chain c2766 come from the replay rule, since
its DL work is the same with and without the pruning. Item 1576 follows the cost of the
comparison.

The generated at-most and qualified at-most sets of item 1229 ran with rooted counting
on one and four threads with both strategies, at `a599af6a` and with both rules, against
the same HermiT references. Each set has 12,000 attempts, and 1,508 of the at-most set's
do not parse in either build. The at-most set keeps its 10,144 complete answers and the
qualified set gains 4, to 10,898, and HermiT checked every one. Neither set loses an
answer or gives one that differs from HermiT's, and the DL work of the configurations
that both versions complete fell by 0.46% and 0.41%. Each gate route has 93,316
attempts, of which the same 2,844 do not parse in either build. On the rooted route with
counting the gate corpora gain the answers of f1-chain c2766 and c3138 on one and four
threads, to 34,928, and HermiT checked the 34,704 of them that have a reference. They
lose none, give no checked answer that differs from HermiT's and do 0.36% less DL work.
The rooted route without counting gains the same 4 answers, to 17,926 of which 17,858
were checked, with 0.33% less DL work, and the counting route without the root keeps its
5,992, of which 5,980 were checked. The total conclusions of the whole saturation changed
by less than 0.01% on every set and route.

Against the baseline `05e2278e` of item 1229, 130 formerly correct configurations of
the at-most set and 218 of the qualified set still exceed the bound. At commit
`ae227098`, which gives the same completion, DL work and conclusions on them and on 300
sampled complete configurations, each ran with the switches below on its own
configuration. With the at-most rule at individuals off, all 130 of the at-most set and
214 of the qualified set finish with HermiT's answers, so most of the cost is that
rule's. The other 4 give the same row as with the rule on, a Tier D run over its budget
that leaves axioms out. Most of their conclusions are equality steps on the disjunctive equality
clauses that Pred brings from the root, and in a trace of a1000015 they make 1.49 million
of its 1.68 million conclusions. Shared root facts finish 10 of the at-most
configurations and 80 of the qualified ones with HermiT's answers, and constant merging
and the equality rewrites to known query atoms finish none. Item 1465 follows them.

A hypothetical successor with an empty core derives every choice, as above. The rule
takes a1002392 of the at-most set from 276,226 Tier D conclusions to 266,240 and
q2002589 of the qualified set from 384,826 to 298,584, against the counting bound of
262,144, so both still fall back. A candidate that also took only the least choices in
such a context finished them after 261,882 and 251,350 on one and four threads with
HermiT's answers. Item 1467 follows the proof that such a context can leave a choice
out.

The qualified rule at a term other than a constant reads every clause indexed at that
term through `with_term(d, t)` and tests each clause's maximal literals. On one thread
it ran no such scan on the 6,000 generated at-most inputs. Of the 23,329 gate inputs it
scanned on one, the f1 file c3821, where 18 scans read 1,695 clauses in a run of 87,228
conclusions, so the scan is left as it is.

#### Equality rewrites to known query atoms (item 1284)

A rooted query can obtain the same conclusion many times when a primitive class
is placed below an enumeration. The switch `SPARKLES_ROOTED_EQ_KNOWN=1` skips
products that rewrite `B(u)` to a known `B(x)` using the equality between the
individual `u` and the query variable `x`. The switch is off by default.

In either arrival order, Eq combines the two premise bodies and retains each
unresolved head literal beside the atom `B(x)`. The cut requires that the
same query context already hold `B(x)` as an unconditional unit. It excludes
`owl:Nothing` and any atom denied by that context, since simplification removes
those atoms before testing for known units. The resulting clause is subsumed by
the unit whatever other literals it contains. The unit is already available to
the rules that can use it. If it arrives later, Eq constructs the product as
usual and the ordinary simplifier can discard it. Each context makes the test
against its own units while it processes the premises, so another context's
state and the order of delivery supply no additional assumptions.

This preserves the conclusions of a completed saturation under the implemented
rules. A bounded run can produce a different answer when the reduction in work
changes a fallback or the point at which equality splitting starts. The two
partner scans poll the run's bounds even when every pair is skipped. The
guarded rewrite has one result. An extension to other literal shapes would
have to establish redundancy for each result, including any result in which a
rewrite makes a literal false and removes it from the disjunction.

On the six-axiom enumeration fixture with its 18 primitive subclasses, this cut
the one-thread work count from 3,388,100 to 969,033. That still exceeds the
524,288 default work bound. The two large OBO inputs whose subclass axioms reproduce
the effect normally take the Horn route under item 1286.

On the generated ontology `s2-g2-150`, both switch settings produce four named
subsumptions that HermiT 1.4.5.519 omits. Two explicit assertions of the universal
object property suffice for HermiT to entail all four as well. Those assertions
already hold in every interpretation of the original ontology. The original
discrepancy remains part of the evidence for item 823.

#### Equality partners from the blocked shapes (item 1521)

With item 804's blocking on, Eq uses the equality `x ≈ u` only in the two forms of a
query context. Eq now looks up those partners instead of scanning the store for them.
When the maximal literal of a new premise is `x ≈ u`, Factor runs first as before.
Outside a query context neither direction of the equality can rewrite a literal, so Eq
skips both partner scans. In the query context of a class `A`, `x ↦ u` rewrites only the
unit `A(x)`. Eq tests whether `A` is among the context's subsumers, except when `A` is
`owl:Thing`. It then reads the processed clauses whose maximal literals include `A(x)`
from the store's existing index and keeps those with an empty body and no other head
literal. The lookup applies the same selection and ground-inference tests as the scans
and keeps each stored clause's fact flag. In a query context `u ↦ x` keeps the full scan,
and the stored equalities still rewrite the new equality as a target.

The other premise order uses the same argument. A new literal over x meets the stored
equalities with x on one side. Under the blocking, the only one of these that can
rewrite x in an arbitrary literal is `x ≈ f(u)` for a successor term of a constant. The
store counts the live processed clauses with such a maximal equality, and a clause leaves
the count when backward subsumption or the removal of a head literal retires it. While
the count is zero, Eq skips the stored equalities over x unless the new literal is the unit
of the query's class with an empty body and head. The count adds 8 bytes to each store's
term index, and the flag that marks a counted clause fits in the padding of a stored
clause, which stays at 64 bytes.

Both lookups are partial evaluations of the admission test that the scans apply. They
make the same conclusions in the same order, and neither path read a metered scan
before, so bounded runs also stop at the same points. `SPARKLES_ROOTED_EQ_PRESCAN=0`
restores the full scans, and `SPARKLES_ROOTED_EQ_BLOCK=0` has the same effect, since it
blocks nothing. Debug builds check each skipped scan against the admission test. The
lookups are exact only while the two query forms are the whole test for `x ≈ u`. A rule
that admits another partner of that equality must turn them off for the ontologies where
it applies. Item 1285's diagonal roles and self-restriction atoms are such partners, so an
index with a self restriction in any position takes the full scans. The index's
`self_loops` flag records any self restriction, because the table of diagonal roles holds
only those in negative positions. Item 1326's irreflexive roles also remove a role literal
between x and u in any context, so an index with a declared irreflexive role keeps the
scans as well.

A census on a Boat worker compared `SPARKLES_ROOTED_EQ_PRESCAN=0` and `=1` in one
release build of this change on `dcdf4726`, with partner counters added for the
measurement. That build kept retired clauses in the count of `x ≈ f(u)` equalities, so the
current count skips at least as often. It ran rooted and counting, on one thread,
over 167 inputs. These were five ORE 2015 DL development files, the `shoi`, `sroiq`,
`horn-sroiq` and hand-written nominal fixtures of item 603, and the generated item 1061
fixtures. Every input gave the same tier, completeness, DL work, conclusion count and
taxonomy in both settings. The partner candidates that Eq examined for `x ≈ u` fell from
about 1.65 million to about 181,000, and 61 inputs lost some. The remaining candidates
are those of `u ↦ x` in query contexts, which keeps its full scan, and 793 direct checks
for `x ↦ u`. In the order where the equality arrives after its partner, the partners that
reached a rewrite were the same 655 for `x ↦ u` and 16,138 for `u ↦ x`. User-space
instruction counts of single-thread runs of the base and the change differed by at most
0.0014% across three runs.
They fell by 5.6% on `shoi-042`, by 3.8% on `shoi-017` and by 0.5% to 1.6% on five other
`shoi` fixtures. On `ore_ont_5857` and `s1-g1-002-count`, which make few `x ≈ u` partners,
they changed by less than 0.1%. Timings on the same worker showed no consistent
difference. Four cells whose three first-pass rounds were all slower ran again for ten
rounds beside a second copy of the base binary. The change was slower in three to six of
the ten rounds, and the copy in four or five. An Intel host has to size the effect on
time.

#### The rooted work bound on development files

At `b47b582b`, 25 ORE 2015 DL files from the development and final sets
exceeded the rooted cap of 524,288 conclusions. Their default answers
reported 974 left-out axioms and 7,722 classes whose modules contained a
left-out axiom. On 21 files the bound was the only reason for fallback.
Item 1061 tracks `ore_ont_14924` and `ore_ont_15803` separately. The roughly
11 remaining final-set cases still need measurement.

The census at `ac994f489` rechecks the 12 development files that exceeded
the bound at `b47b582b`. They are `ore_ont_10006`, `ore_ont_1199`,
`ore_ont_12698`, `ore_ont_13928`, `ore_ont_16462`, `ore_ont_16535`,
`ore_ont_1673`, `ore_ont_5184`, `ore_ont_5359`, `ore_ont_7914`,
`ore_ont_8480` and `ore_ont_9540`. It also covers six top-property files from item 1282 and
three controls. Each pair keeps the input, bound, schedule and all other
switches fixed. All 54 pairs on the original files give byte-identical
taxonomies with the equality cut on and off.

The original bound cases and top-property files report zero DL work on
the ordinary route. The bound therefore cannot explain those answers.
Item 1286 retains Horn coverage when rooted saturation would give up
Horn axioms that need counting. A separate diagnostic bypasses its two
routing checks to expose the rooted work on those inputs.

All 12 prior bound cases exhaust the diagnostic work bound with either equality
setting and with or without shared facts and merging. On the six top-property
inputs with data and anonymous-individual axioms removed, four still exhaust
the work bound in every diagnostic configuration and `ore_ont_15993` hits the
DL memory budget. Sharing and merging take the ablated `ore_ont_15516` within
the bound at 60,715 conclusions, with HermiT's exact taxonomy and 17 axioms
left out. Both equality settings produce that result. At the wider bound of
8,388,608 the cut saves 20,119 conclusions on `ore_ont_10006` and
2,495,621 on `ore_ont_16462`, both of which still need more than the
fixed cap. The [development results](../../benchmarks/el-classification/RESULTS.md#rooted-equality-pruning-on-ore-2015-dl-development-files)
give the paired measurements and HermiT comparisons.

The fixed-bound traces with sharing, merging and the cut on show where
other work accumulates. On `ore_ont_1199` and `ore_ont_8480` the root
spends the prefix on individual seeds and Hyper at constants. Deliveries
from the root account for 163,607 trace events on `ore_ont_12698` and
218,775 on `ore_ont_16535`. On `ore_ont_9540` the two most frequent
events are Hyper at constants outside the root and deliveries from the
root. The ablated `ore_ont_13545` spends much of its trace on disjointness
and rewrites from successor terms to constants, outside the shape covered
by the cut. Item 1410 follows the repeated use of root units across contexts.

Item 1284 adds three rooted-only redundancy reductions that preserve derived
entailments and leave unrooted runs unchanged. The first and third elide
conclusions that `derive` would discard or subsume, while the second
intentionally omits stored ground pure top-universal units at constants so
stored clause counts fall while keeping tested taxonomies identical.

1. **Self- and partner-subsumed `Disj` and `Conj` elision.** Under rooted
   Condition C2, named classes over `x` are pairwise incomparable, so a
   covering disjunction over disjoint classes makes every disjunct maximal at
   once and triggers quadratic self- and partner-subsumed `Disj` and `Conj`
   resolutions. Before admitting a resolution conclusion between live stored
   clauses `c` and `p`, `dl_rules::process` checks whether either premise's
   body and head are already subsets of the unsimplified conclusion and every
   literal of that premise survives `derive`'s simplification unchanged. The
   metered stability check rejects any `TOP` or `st.subs` atom in the body, any
   `x.neg` denial or `dx.order` disjointness-stripped `X` literal in the head,
   any `EQ` or `NE` literal under counting, and any `NE` rewrite literal in the
   other premise's head under counting. Any elided conclusion would be
   discarded or subsumed by that live premise inside `derive`.
2. **Pure top-universal indexing for constants.** `Index::build` populates
   `top_pure_univ`, `top_emit` and `top_alls` through
   `DlIx::build_top_universals` under the index's cooperative stop predicate
   and scratch-admission budget, polling every BFS dequeue, told edge, in-place
   sort and deduplication step and re-checking the stop predicate before
   transferring retained vectors to `Index`, while covering temporary `visited`
   and `direct_top` allocations until dropped and committing retained capacity
   once. It collects
   the `Node::Forall` and `Node::Fresh` expressions reachable from `owl:Thing`
   via `told_of` that appear in no `conj_of`, `disjoint_of`, `by_body`,
   `witnesses`, `atmost`, `lazy_by_guard`, `ne_of`, `quals_of`, `self_quals`,
   `self_atoms`, `least`, `low`, `hyp`, `of_hyp` or `root` role and whose
   `exist_of` roles all have inverses (`top_pure_univ`). Their transitive
   non-pure `told_of` targets form `top_emit`, and their deduplicated universal
   pairs `(role, filler)` outside `owl:Thing`'s direct universals form
   `top_alls`, all accounted for in `DlIx::bytes_poll` and
   `DlIx::logical_bytes`. `dl_root::init` emits `top_emit` instead of storing
   every pure top-universal unit at every constant, while `hyper_at`,
   `hyper_roles`, `univ_to_const`, `univ_from_x` and `on_role` skip emitting
   pure top-universals over plain constants (`RTerm::C`). On eligible constant
   role premises where `!(ground && gbody)`, `on_role` walks only the role
   ranges in `dx.top_alls` matching `s` and its superroles in `ix.roles.sup[s]`
   (using `partition_point` on the sorted pairs) under a cooperatively polled
   `Meter::checks()`. Ground `gbody` premises return early as before. Atom
   omission applies strictly to `RTerm::C`, leaving non-constant terms (`x`,
   `y`, `f_e(x)` and `f_e(u)`) and non-pure universals emitted normally, while
   `on_role` on an eligible constant-sourced role atom `s(u, f_e(u))` can
   directly derive `c(f_e(u))` through `dx.top_alls`.
3. **Rooted tautology and held-head elision before admission.** In rooted runs,
   `hyper_clause`, `unfold`, `told`, `conj`, `univ_over`, `all`, `sub` and
   `pred` skip conclusions whose added head literal already holds in `st.subs`
   or `holds_succ` (guarded against `x.neg` denials in test contexts) or also
   appears in the conclusion's body while surviving `derive`'s head filtering.
   All rooted skip paths across `process`, `sub`, `hyper_clause`, `univ_over`,
   `pred` (metering raw posting lists and multi-maxima walks before dead,
   maxima or role filters across Pass 1 and its Pass 2 and Pass 3 replay
   passes), `univ_to_const`, `univ_from_x`, `hyper_at`, `hyper_roles` and
   `on_role` share a cooperative `Meter::checks()` cadence across posting lists
   and count literal reads inside the stability and tautology checks.

On Boat worker `bx_pf8y6tj5` comparing base `99691a71` against change
`53a8692b` (ordinary-route counts and taxonomies re-confirmed at `crates` tree
`c6e0dea3`, and all 81 paired diagnostic runs verified at `crates` tree
`6a1b4338` with the identical `LANE_PRE1286=1` bypass patch), ordinary-route
runs keep identical Horn coverage and
byte-identical taxonomies on all Horn-covered files. `ore_ont_15803` falls from
3,778,885 to 381,444 DL work units (−89.9%, HermiT 0/0 on one thread and four
eager threads), `ore_ont_5857` falls from 510,055 to 328,683 (−35.6%, HermiT
0/0), and `ore_ont_5184` with shared switches falls from 430,437 to 300,452
(−30.2%, HermiT 0/0) while its stored clauses fall from 308,922 to 156,444. On
the uncounted diagnostic route bypassing item 1286's Horn share,
`ore_ont_10006` (432,512 stock and 412,093 shared) and ablated `ore_ont_5502`
(232,574 stock and 210,248 shared) now finish below 524,288 DL work units even
without opt-in switches and match HermiT exactly. `ore_ont_1673` finishes under
the per-class bound in stock one-thread (4,679,658) and shared one- and
four-thread eager runs (2,182,847 and 2,176,928, HermiT 0/0), and
`ore_ont_16462` drops from 4,434,826 to 2,444,024 DL work units (HermiT 0/0).
The [development results](../../benchmarks/el-classification/RESULTS.md#rooted-redundancy-elision-and-pure-top-universals-on-development-files)
record the full table and build provenance. Items 1705, 1410 and 1666 track the remaining development gaps.
The [Phase 8 report](../../benchmarks/el-classification/RESULTS.md#ore-2015-dl-held-out-and-final-set-item-603-phase-8) records the separate held-out and final sets.

#### Item 1705: inert negative existentials and orders outside query contexts

A completed counted run of `ore_ont_5359` at a cap of 33,554,432 needs 11,929,566
conclusions on `d63a01d1`, and 11.76 million of them fall in contexts whose core is a
fresh class or a hypothetical successor. Two mechanisms account for that work, and item
1705 removes both from rooted runs. Neither changes the unrooted rules, the root's rules
or the ground order of item 804.

The first mechanism is an existential restriction that occurs only negatively. The
domain of `participates_in` becomes `∃participates_in.⊤ ⊑ Continuant`, and the inverse
link gives the restriction's atom to every `has_participant` successor. The `unfold`
rule then made a `participates_in` successor of its own for that atom, although the
predecessor already witnesses it. That successor is a hypothetical context with an empty
core, and it took a marker for every class that any process holds over its participants.
The two such contexts of the file derived 2.94 million conclusions each, mostly Pred
conclusions whose bodies join two to four of those markers. `Index::build` now records
in `Head::pos` whether an expression occurs in a positive position of a normalized axiom,
of a disjunctive clause's head or of a role's range, which is the set that
`Builder::positive` visits. The heads of the algebraic cardinality targets and the
existentials of their signed filler cubes count as positive too, together with the
expressions nested in them, since the counting rules conclude them in a context although
no normalized axiom states them. In a rooted run a conditional clause skips successor
creation for an existential restriction without such an occurrence. Unit subsumers still
follow the ordinary existential rules. The atom is a defined name. Its only clauses are the
link `r(x, y) ∧ F(y) → ∃r.F(x)` and clauses that mention it in a body. Any model of
those clauses stays a model when the atom shrinks to the extension of `∃r.F`, which
makes the unfolding true. Both clause sets therefore have the same models over the
ontology's own signature, and the journal's theorems apply to the smaller set unchanged.
A traced audit on stanley ran the 219 matrix inputs that finish within 15 seconds, the
synthetic generators and the cardinality case below on one cautious thread. It found the
skip in 118 of them and traced where each skipped atom first entered a context. Every
such atom came from a link, either by Pred at the predecessor or by the universal
`d ⊑ ∀s⁻.∃s.d` that a negative existential stands for, applied at the successor or
between two individuals of the root.

The same argument applies at a constant. Ground Hyper omits the fresh successor of
a negative-only existential at that constant. A ground marker still propagates by
Succ. Returning it by Pred would put the same ground literal on both sides of the
conclusion. Both forms of Pred also omit a conclusion when the receiving context
already holds a ground head literal as a live unit. Pred leaves that literal intact
under either substitution.

Disjoint singleton classes certify that their two individuals differ in every model.
An equality between them leaves a clause head and an inequality between them
satisfies the clause. Both tests use the normalized disjointness sets. They require
no unique-name assumption.

A change of an expression's polarity alone does not mark it changed for the incremental
index, because incremental reuse never applies to a run with the root and only such runs
read `Head::pos`.

The second mechanism is the frontier of named disjunctions that item 1705 names. Under
each marker of a hypothetical successor, the incomparable named classes of BFO's covering
tree gave one clause for every cut of the tree that the marker's disjointness left open.
The journal's Definition 3 assigns each context its own order, and Theorem 2 asks only
that every context order be admissible for the one order on function symbols and
constants, while condition C2 names only the order of the query context. Definition 7
constrains how atoms that mention `y` or a constant compare, and leaves the order among
function-free atoms over `x` free beyond monotonicity and the subterm property. A rooted
context therefore keeps the named classes incomparable only when it answers a query,
that is the context of a named class, of `owl:Thing` or of a nominal, which realization
reads. Every other context, a hypothetical successor or the context of a fresh class or a
conjunction, ranks the named classes over `x` by id below every other atom over `x`.
Only `flush` builds the order that selects a non-root context's premises, and it sets
`Rooted::total_named` from the context's core. The domination checks compare a ground
literal with the other literals of a head, so they never compare two named classes. The
ground order and the order between groups of atoms are unchanged, so item 804's
departures, the Eq and Factor forms of query contexts and the open obligations of item
1220 apply as before.

A successor term `f(x)` is also greater than any predicate term whose arguments
are all variables. This extends the construction in Appendix A of the journal.
For transitivity, terms above `f(x)` are larger successors of `x` or atoms over a
successor, and both dominate the variable-only atoms. Terms below those atoms are
variables, truth, or other variable-only atoms. Function and predicate arguments
have the individual sort, so the new comparison, whose smaller term has predicate
sort, introduces no new comparison inside an argument position. The individual-term
order and subterm comparisons in Definition 7 are preserved. Condition 5 constrains
comparisons with a function-free predicate on the greater side. This extension
places an individual successor on that side and adds nothing below a named query
atom in Condition C2. The existing obligation for the shared ground order remains
with item 1220.

The algebraic cardinality solver reads unit edges from the local element to named
witnesses on tracked roles. A tracked filler fact or disjointness tag at a constant
can change the problem once the context has a witness there. A unit inequality can
change the distinctness graph once both constants are witnesses. Either a local
unit edge or an existential subsumer with a singleton filler supplies the witness.
Its arrival collects the facts already held about that constant. A self loop on a
tracked role or its inverse also makes the local element a witness, with its unit
filler facts and unconditional disjunctions of tracked atoms.

On `ore_ont_5359` the first change alone takes a counted run to 894,862 conclusions, and
both together finish at the stock cap of 524,288 with 215,674 conclusions and HermiT's
exact taxonomy. The default route finishes with 208,565 conclusions on one cautious
thread and 207,716 on four eager threads, where `d63a01d1` passed both the counted and
the rooted bound and left 135 axioms out. A matrix on stanley ran `d63a01d1` and the
change over the 235 inputs of the rooted bound census, the census files, the controls of
the development and final sets, the 50 `shoi` fixtures and the proof fixtures, on one
cautious thread and four eager threads. Every input that finished on both builds gave a
byte-identical taxonomy, 212 runs in all, and no input lost its complete answer. The
matrix's shared memory limit killed a few runs of the largest controls on either build,
and `ore_ont_7646` on four eager threads, the one such run that finished on `d63a01d1`,
gives the same partial answer with 48 axioms left out when the change runs it alone. The 212
runs need 41,514,763 conclusions in place of 44,314,883. `shoi-000` falls from 313,634 to
119,765 and the proof fixture `pf3` from 68,019 to 6,508 on one thread. No one-thread run
rises. Four four-thread eager runs rise, the largest being `ore_ont_13071` from 51 to 60
conclusions and `ore_ont_16847` from 83,474 to 92,567. The work of four eager threads
varies between runs, and repeated runs of `ore_ont_16847` gave 76,314 to 83,474
conclusions on `d63a01d1` and 77,270 to 92,567 with the change. `ore_ont_1853` now finishes with HermiT's
taxonomy in both configurations at 187,354 and 202,099 conclusions, where `d63a01d1`
passed the counting bound and left 92 axioms out. One-thread `ore_ont_16462` no longer
passes the rooted bound and leaves 2 axioms out in place of 12, and its partial
taxonomy stays sound against HermiT. The wall times of the matrix shared the host with
other work and support no timing claim.

The tests in `rooted_bounds_tests.rs` force each change off for a comparison on one
thread under both strategies. A generator of the participation shape finishes within
two thirds of the old work with the old taxonomy, and the old rules pass that bound. A
generator of 16 markers over the covering tree finishes within 131,072 conclusions with
HermiT's taxonomy, including `K12 ⊑ D0` through `K12 ⊑ D12`, while the old rules pass
33,554,432 on it. A hypothetical successor still splits on every named disjunct, with a
nested covering and a singleton among the disjuncts, and its negative twins keep their
non-subsumptions. A negative-only `∃pi.⊤` still gives its domain at a successor, and a
positive occurrence of the same restriction still makes the successor. The conditional
case of `r3_p1_2_signed_overlap_feedback_direct_and_conditional` in
`crates/sparkles-owl/tests/dl_algebraic_cardinality.rs` concludes `∃r.(B ⊓ C ⊓ ¬D)` from a cardinality target
and finds the ontology inconsistent only when that existential makes its successor.

The ablated `ore_ont_13545` and `ore_ont_9890` keep their partial answers and the same 25
missing HermiT subsumptions, since their remaining work is the counted equality
reasoning over the functional wine properties and their enumerated ranges. Those two reductions alone also leave the five
files of item 1706 at their former bounds. On `ore_ont_8480` at a cap of 4,194,304 the
run stops at the DL memory budget with 1,317,504 conclusions in the query context of
`IAO_0000078`, whose definition enumerates nine individuals. They are 1,088,133
rewrites of facts at those individuals back over `x` and 225,267 further equality
rewrites in that context, the mechanism that the item 1706 equality diagnostic traced.
The marker generator at 32 markers finishes but needs 20,208,396 conclusions, so a
growth beyond the covering cuts remains in that shape.

On each wine ablation a separate lower approximation recovers all of HermiT's
named subsumptions. It uses the subset relations between finite universal
fillers and the value restrictions entailed by functional or locally at-most-one
roles. An empty-signature bottom-locality module proves consistency in 62,351
conclusions on `13545` and 65,472 on `9890`. The native classifiers on the
original ablations still exceed the bound even with the reference hierarchy
added as input. The lower approximation alone cannot certify non-subsumptions.

For an explicit value restriction on a role whose largest indexed at-most
bound is one, the rooted counting rules now use the edge to the named value
directly. Both local and ground at-most inferences can merge that value with
another successor. Existentials with other fillers retain their successor
terms, including witnesses introduced for a minimum cardinality. This change
keeps the query context's order. In the two-blend regression each blend has a
color value distinct from two of the three enumerands. Both blends must
therefore have the remaining color. On one cautious thread the counted run
uses 39,521 units of DL work, down from 106,392. A separate test checks that
an equality forced by a blend affects its other value restrictions and that
requiring the values to differ makes that blend unsatisfiable.

On wally, the five redundancy reductions and the narrower cardinality triggers
preserved the taxonomy bytes for all 1,364 fixtures against `cffbf4713` on one
cautious thread and four eager threads. In each configuration 1,290 fixtures
completed, up from 1,289. The additional completion was `dl603/mixed-048.ofn`.
Summed over all DL attempts, including attempts that hit the bound before fallback,
metered work fell from 13,932,737 to 11,677,856 on one cautious thread and from
14,086,051 to 11,794,039 on four eager threads.

A functional property whose asserted range is a finite enumeration gets two
rewritings in the normalization of a rooted run that counts. `ValueRanges` in
`dl_norm.rs` reads the functional property axioms that the pass over the role axioms
took. It reads the ranges among the axioms outside OWL 2 EL and the ranges that the EL
normalization took. For a range class it reads the enumeration that an equivalence or
an inclusion puts the class below. An unqualified existential restriction over such a
property in a positive position, written as `∃r.⊤`, as `≥1 r` or as the minimum of
`=1 r`, becomes the disjunction of the value restrictions `∃r.{c}` over the
enumeration. The range puts every value of the property among the enumerated
individuals, so the two expressions have the same extension in every model of the range
and the enumeration, and both axioms stay in the run. The rewriting assumes no unique
names and adds no individual. Each value restriction then takes the direct edge to its
constant that the counting rules read, in place of a successor term whose equalities
with the constants the run would derive. A maximum of one or more over a property with
a functional property axiom is `owl:Thing` whatever its filler, because the holder of
that axiom bounds every element. An exact cardinality of one therefore adds no second
holder, and the at-most rule makes each of its products once.

The rewriting keeps three limits. The enumeration has at most eight named individuals.
Of several enumerated ranges of one property the smallest is used whole and never an
intersection, because enumerations with different names can denote the same
individuals. The ranges of super-properties, the domains of inverses and qualified
restrictions are left as they are, which loses rewritings and no entailment. The
tables are charged to the normalization's budget before they are allocated, and their
scans of the axioms answer a stop.

The at-most rule of a rooted context pairs a new edge from `x` with every stored edge
to another term. For a new edge `l` of the premise `l ∨ R` and a stored edge `l'` of
the clause `l' ∨ R'`, a conclusion is `R ∨ R'` with the equality of the two neighbours.
When `R'` holds `l`, the conclusion holds every literal of the new premise. When `R`
holds `l'`, it holds every literal of the stored clause. Both premises are live clauses
of the context, so the store discards such a conclusion after the bound has counted
it. The rule now leaves these stored edges out of its candidates. `derive` can remove
an equality of successor terms from a conclusion before the store reads it, so the
subsuming premise must hold no equality or inequality of successor terms. A context
that sends its ground conclusions to the root keeps every pair. The rule also reads
its edges from `x` to ground terms through the store's index of maximal literals when
that index has fewer entries than the context has processed clauses over `x`. Both
paths visit the same edges, and the charge follows the entries read.

A conditional edge to a constant brings that constant's own facts into the context
under the same condition. The context derives `{c}(c)` and the told types of `c` once
for every residue of every alternative, although they hold in every model. In a run
that counts, `derive` in a context other than the root now reads three things from a
conclusion that is no unit. A conclusion that holds `{c}(c)` becomes that unit, and
Hyper at the constant then gives the context the told types of `c` as units. A ground
intersection that the rules read only through its operands holds when both operands
hold as units, and is replaced by the literal of one operand when the other holds. The
atom of an existential restriction with no positive occurrence, which only a link
derives and which makes no successor at a constant, holds once every told subsumer of
it holds, and is replaced by its one open subsumer. Each replacement is a consequence
of the literal it replaces, and every inference with the replaced literal as a premise
concludes the new literal or one that holds. An intersection or a restriction that is
an operand of a negative intersection, a member of a disjointness set, an atom of a
clause body, the filler of a negative restriction, or a qualifier of a counting rule
is left as it is. A unit keeps its literal, since the algebraic cardinality solver reads
unit atoms. A context that sends its ground conclusions to the root, and a clause that
arrives from the root, are left as they are. A run without counting is unchanged,
because its subsumption checks compare each conclusion with the store as derived.

After the redundancy reductions and the narrower cardinality triggers alone, both wine
ablations exceeded the 524,288 bound under cautious and eager expansion with one and
four threads. At the stock bound the counted attempt traced 7,826 at-most conclusions
on `9890` and 33,330 on `13545`, and ground Hyper added 6,684 and 34,850.

The value cases, the covered edges and the held ground atoms were measured together on
wally against `ab76450d3`, with a release build of each. Two regression ontologies in
`rooted_bounds_tests.rs` show the effect in isolation. One has a single functional
descriptor below a property with a domain and a range of its own. The other has three
functional descriptors with universals over their values. On one cautious thread the
counted run needs 130,376 units of DL work on the first and 146,940 on the second,
where `ab76450d3` needs 5,512,200 and 15,310,706, and the taxonomies are the same
bytes. Both now finish within the counting bound of 262,144. The tests force each
change off in turn and check the taxonomy and the work against the run before it.

Over the 1,364 fixtures no complete answer is lost and three are gained, to 1,293 on
one cautious thread and on four eager threads. The gains are `dl603/sroiq-015`,
`sroiq-023` and `sroiq-024`, whose counted runs passed the bound before, and each
matches its HermiT reference. Every other fixture keeps its taxonomy bytes. Summed over
all DL attempts, metered work falls from 11,677,856 to 10,482,761 on one cautious
thread and from 11,794,039 to 10,599,852 on four eager threads. On one cautious thread
38 fixtures use less work and 9 use more. The largest rise is `dl603/sroiq-037`, from
183,451 to 201,926, whose counted run now derives the told types of its constants as
units in each context. Of the 1,248 fixtures of `dl603`, `el587` and `dl712` with a
HermiT reference, 1,190 complete, up from 1,187. One complete answer,
`dl712/hand-equivalent-roles`, has one extra direct edge against its reference in both
builds.

Both wine ablations still exceed the 524,288 bound under cautious and eager expansion
with one and four threads. The fallback leaves out 61 axioms on `13545` and 87 on
`9890`. Each partial taxonomy misses 25 direct edges and has 11 extra direct edges
against the matching HermiT and Konclude references. The nodes and unsatisfiable
classes agree in all eight comparisons. On one cautious thread the same gaps remain at
2,097,152 and at 8,388,608 work units.

The remaining work is the case frontier itself. A wine class without a told value
keeps three alternatives for each of its four descriptors, and the rooted order leaves
an atom over `x`, an edge from `x` to a constant and a ground atom mutually
incomparable. Each clause of the frontier therefore selects one literal of each kind,
and the consequences of the three alternatives multiply. The held ground atoms remove
the constants' own types from that product. In the ablations the range of
`hasQuality`, a super-property of every descriptor, is a class that no told subsumer
gives the values, so one conditional atom for each value stays. At a bound of
8,388,608 on one cautious thread, the counted attempt traces 2,440,335 conclusions on
`9890` and 4,225,849 on `13545`, and the busiest wine contexts have processed 2,000
to 2,900 clauses each. Of these conclusions, 751,096 and 1,629,086 are equality
rewritings of a successor term into a constant. The term is the successor of the unit
`∃hasWineColor.⊤`, which occurs only on the left of the property's domain and becomes
a unit once every alternative has linked it. The at-most rule then equates it with
each value. A further 620,855 and 1,360,421 are at-most conclusions. The rest of each
context is the chain from a value restriction through its intersection with `Wine` to
the class that the intersection defines, once for each alternative.
The rooted unit rule now uses the link that entailed the negative restriction. Its
atom can still participate in conjunctions, domain rules and disjunctive clauses.
The ordinary existential rule sends no second backward link. The counting and
equality rules also omit the implicit edge and filler facts of that second witness.

On one cautious thread the single-descriptor control fell from 130,376 to 98,343
work units and the three-descriptor control fell from 146,940 to 78,664. Both taxonomies
were byte-identical to their previous results. Across 1,364 runnable fixtures all
taxonomies and completion statuses stayed the same under both expansion strategies
with one and four threads. Both ablations still exceeded 524,288 in all four configurations
and 33,554,432 on one cautious thread. The partial taxonomies retained the same
25 missing and 11 extra direct edges. The remaining equality work includes the
positive grape existential and the existential restrictions in the complements of
descriptor universals. At the same 8,388,608 cutoff, successor-to-constant
equality rewrites fell to 428,975 on `9890` and 704,478 on `13545`.
The at-most rule reached 1,420,733 and 1,328,823 conclusions respectively.
Both counted attempts exhausted the bound.

A separate finite-model experiment recovers the named taxonomy of each ablation.
An EL weakening supplies the lower bound. For the upper bound, each individual in
the wine class chooses one of four successor sets per descriptor, including the empty
set. The grape role has 22 candidate sets. Propositional clauses over the observed
restrictions express which combinations of positive requirements and negative
observations a set can meet. Giving the grape names distinct interpretations is a
strengthening in this construction. The lower bound does not assume that they differ.

For each role, a propositional check finds no assignment satisfying those clauses
that excludes every candidate set. Separate checks cover the source and target
types, role inclusions, inverse roles and the 206 affected inclusions outside the
wine class, where the reconstructed roles are empty. The upper bound adds four
named subsumptions to the lower one. An interpretation of the original axioms with
empty proper roles refutes all four. It assigns a member of each descriptor
enumeration outside the range class of the descriptor's superproperty.

The EL runs take 12,897 and 38,637 Horn conclusions on `9890` and `13545`.
The upper runs take 413,126 and 210,892 units of DL work under cautious expansion
and 429,167 and 210,883 under eager expansion, with the same counts on one and four
threads. The reconstructed taxonomies agree with both references on their full
named signatures. The experiment constructs its inputs outside the classifier.
These counts exclude construction and certificate verification. A production
reduction still needs general eligibility checks, a shared work and memory budget
for the construction and both classifications, and the original input's coverage
and fallback behavior.

##### Checked finite models for counted frontiers

For a counted ontology with an enumerated range or class, the classifier can
prove a named inclusion by forward reasoning or by propositional resolution
over unrestricted ground consequences of the source. The ground table includes
the named denotations and a query witness. Names can coincide. An unrepresented
successor can satisfy an existential or violate a universal unless the filler
or a range axiom proves that every qualifying successor is represented.
The resolution checker builds each learned clause from its parents and its
signed pivot. A separate premise checker binds the ground atoms and replays
each original axiom against its interval of initial clauses. It also checks
the representation constraints and query assumptions. A derivation of the
empty clause settles a positive query after its premises pass replay.

A separate finite search assigns classes, roles and individual denotations.
The model checker evaluates the original class expressions, role axioms,
individual assertions and query on the interpretation. One interpretation
can witness many failed subsumptions. On larger signatures the checker can
also validate isolated points in groups of 64. Every original name must have
a denotation. An anonymous point with empty incident roles can be omitted
when it fails a source axiom. For a remaining query, a finite component may
replace some isolated named points. Unmoved names keep their distinct
denotations and empty incident roles. The checker re-evaluates every source
axiom on the component and checks assertions about the moved names. Memberships
derived solely from choices in a union are used only in a checked countermodel.

The classifier assembles the taxonomy and realization after deciding
consistency and every named row, including top and bottom. Finite search
exhaustion leaves the query open. An unfinished attempt returns to the
ordinary classifier on the original axioms. The optional search shares one
allowance across all bounds and queries. It charges for new clauses, decisions,
resolution steps and each group of 16 elementary visits. The remaining
allowance pays for the original profile diagnostics, the taxonomy built from
the certified rows, native index construction and saturation of the named
results. The classifier orders borrowed source rows before collecting its
signature. The example reports certificate work in `hybridWork` and native
index work and assembly conclusions in `hybridEvidence.assembly`. Both
contribute to the 524,288 acceptance ceiling.
Search scratch and decoded models use the caller's memory admission.

At 524,288 work units the search validated five models for ablated
`ore_ont_9890`. Its first undecided query was satisfiability of `IDO_0000404`,
which requires an `inheres_in` successor with a `located_in` successor of its
own. On ablated `ore_ont_13545` the search validated 16 models. It still needed
a model of `AmericanWine` outside `WhiteWine`. The source definition fixes a
location, while the target definition fixes a color. Both constructors complete
on small controls. Repeated searches for witnesses on the full inputs use the
allowance before the coverage pass finishes. Item 1705 remains open.

#### Item 1706 model projection and universal propagation

`ore_ont_8480`, `ore_ont_1199`, ablated `ore_ont_9654` and `ore_ont_13928`
now finish at the fixed 524,288 DL work limit. Each input has three enumerated
class definitions and nine union domains or ranges that admit the following
model construction. The classifier checks the original axioms before taking the
remaining ontology through the Horn rules. It reports coverage and tier against
the original input and accepts the projection only after a complete lower-tier run.
Requests for partial answers and inputs that may activate the datatype checker
use the original axioms.

For a definition `C ≡ {a₁, …, aₙ}`, every enumerand must already have a
retained assertion of C. The only other allowed logical uses of C are as the
source of a named subclass inclusion. At least one enumerand must occur only in
the definition, its membership assertion and declarations. From a model of the
retained axioms, shrink C to the interpretations of the enumerands. For a
counterexample to a subsumption with source C, assign one private enumerand the
counterexample element before shrinking C. For a counterexample to a named
instance assertion, keep every name fixed. This preserves consistency, named
class subsumption and named class membership in both directions. The construction
declines ontologies with keys.

A union domain or range on a role can be omitted if the role can simultaneously
be given the empty interpretation with every other selected role. The scan
protects roles used in assertions, existential restrictions, reflexivity and other
axioms that can require their edges. It propagates that protection to superroles,
inverses and equivalent properties and through chains whose members are all
protected. It also protects roles inside the domain or range expression. Every
named class in an omitted union remains in the signature through a declaration.

When the rooted rules do run, the static universal index maps each required role
to its holder and filler. A new edge from the context variable to a constant
scans a superrole's rows or probes them by holder when the context has fewer
candidates than the superrole has rows. A newly processed holder joins the stored
role pivots in the other direction. Each conditional join keeps both residual
heads and bodies and skips retired premises. A ground holder posting records its
constant, clause and eligible pivot. The guarded top-universal rule retains its
separate treatment of pure fillers.

The native classifier certifies the named taxonomy of `ore_ont_7914` with
a Horn lower bound and a sequence of Horn countermodel tests. The lower
ontology replaces each positive qualified exact count of two with an
existential. For each nonrecursive definition of a named union it includes
the inclusions from every member to the name and between unions related by
set inclusion. All these inclusions follow from the original axioms.

Each upper ontology uses exact counts of one. It chooses a member at each
positive occurrence of a union, retaining the placeholder in negative
positions. The choices favor each distinct member in IRI order. In a model
of an upper ontology, shrink each placeholder to the union of its members.
The grammar admits intersections and existential restrictions in these
positions. The counted fillers are named classes outside the union definitions.
Duplicate the domain, lift each counted role edge to both copies of each
endpoint, and preserve the copy coordinate for ordinary roles. Every counted
successor now has two copies. The role checks require the doubled roles to
be closed under inverses and inclusions whenever an antecedent can change
coordinates. A functional role must preserve coordinates. The only individual
axioms admitted are positive assertions of named classes. Named subjects share
one asserted type, so any counterexample for that type also witnesses a
non-membership for a name with that assertion.

The classifier checks candidates in the intersection of the upper taxonomies
against the lower taxonomy. An upper counterexample for a union member
refutes the subsumption for the union. An unsatisfiable upper source supplies
no counterexample. The classifier retains at most 4,096 disputed pairs and
uses at most 32 different favorite members. Up to 32 remaining pairs can be
checked together in one bottom-locality module. Every subrun must complete
consistently with full coverage. Only the certified lower classification
supplies retained answers. A change rebuilds the certificate. Partial requests
follow the ordinary classifier path.

On the original input the 13 upper runs leave two pairs. The native module
refutes both in 172,924 DL conclusions. The lower and upper runs use zero DL
conclusions. Konclude agrees on the full signature, equivalences, direct
edges and unsatisfiable classes. The [development measurements](../../benchmarks/el-classification/RESULTS.md#rooted-redundancy-elision-and-pure-top-universals-on-development-files)
record the native replay.

#### Retraction of repeated named individual assertions

On disjunctive inputs with repeated atomic class assertions, the classifier
can classify a subset of the original axioms. A movable individual occurs
only in its declaration, positive atomic class assertions and positive named
role assertions with a fixed endpoint. Its profile records the declaration,
classes, directions, properties and fixed endpoints. Two profiles must agree
entry for entry after duplicate removal. The least IRI represents the group.
An edge between two candidates fixes both. Individuals in enumerations, value
restrictions, equality, differences, negative assertions or complex class
assertions stay fixed. The classifier declines this route for keys, data and
anonymous individuals.

Replacing each omitted subject by its representative sends every omitted
axiom to an axiom in the subset. A model of the subset extends to the original
ontology by assigning the omitted names those denotations. Every model of the
original ontology satisfies the subset. This preserves consistency and the
whole class taxonomy. Swapping either pair of twins also preserves the original
logical axioms, so every named class has the same membership answer for both
subjects. The query layer associates each omitted name with its representative's
completed type row. The equality and counting rules receive only the retained
axioms. Every original role axiom survives.

The classifier admits profile and answer storage alongside the projected run
and any reusable original state. It releases the dirty contexts of a partial
run before planning. It budgets one unit per sixteen entry visits, including
membership lookups and type-row mapping. Each sort charges a bound based on
the length and entry width. The solver reads the retained logical rows in
structural order and admits each inference batch against the remaining work.
If the projection stops or returns an incomplete result, the classifier records
its work and retries the original rows with their ordinary limits. A subsequent
call rebuilds from the original assertions. Partial and saturation-only calls
use the ordinary route.

A release regression with 64 typed individuals gives each one the same
outgoing edge to a value and the same incoming edge from an owner. The original
run on wally used 78,394 DL work units. Retaining one representative used 73
DL units. Discovery and mapping charge 1,351 units in either axiom order.
The taxonomy and realization bytes matched in all four combinations of
cautious or eager expansion and one or four threads.

#### Budgeted work on deterministic rooted runs

A full rooted run without counting can extend its default allowance when the
caller sets a memory limit and uses the deterministic driver. The extension
allows one work unit per 256 configured bytes, capped at 4,194,304 units. It
applies only above the existing allowance of 524,288 units or 32 per visible
named class, whichever is greater. An explicit work limit wins. The byte limit
and the shared reservation callback continue to govern actual allocations.

The fixed-order saturation samples every 65,536 work units. It stops if root
derivations exceed the original allowance. Past that allowance it also stops
if the resident clause queue exceeds 131,072 entries or contains more than
30 percent of all entries ever pushed. The hard work ceiling also limits runs
that repeatedly derive redundant conclusions while keeping their queue small.
A stop takes the ordinary bounded fallback and reports its exclusions.
`ore_ont_14924` completes in 1,907,104 units under 512 MiB and agrees with
HermiT on all 145 classes and 143 direct edges.

#### The shared root atom experiment

Item 1410 tested storing each unconditional root atom `A(u)` once in the run's clause
table. A receiving context kept a reference to the table entry and queued it at the
same priority as the copied unit. Publication used the existing registrations and the
root replayed processed entries when a context registered late. A forwarded copy used
the same table ID, so the receiving context activated it once even when forwarding
arrived before the root's replay. A local exact duplicate kept its queue position and
acquired the root's ID. The context still marked clauses with the unit in their head as
subsumed, and a marker or conditional clause could not acquire root provenance.

The reference denotes the same empty-body singleton as a copied clause. At insertion
it witnesses the same subsumptions, and on activation it populates the same literal,
constant and term indexes. Thus the later of either premise sees the same partner
whether the root atom arrives first or second. Its activation still registers its
constant before testing shared conclusions, forwards to existing and late predecessors,
sends successor markers and participates in marker returns. Given the same sequence
of activations, each implementation makes the same inferences. The prototype keeps
the existing test for omitting an inference whose conclusion the root provides. It
derives private inferences and conclusions that the test does not omit. Role units,
equalities and clauses involving successor terms of constants used the existing
representation, as did all clauses in a run with counting. Tests exercised both orders for private Join, Hyper, equality and
marker returns, along with late registration, predecessor replay and registration
replay stopped by memory or a bounds check.

The development runs used `a599af6a` and the prototype at `f8927843` on Boat worker
`bx_7ghn4kdv`. They enabled root fact sharing, forwarding, constant merging and the
known equality cut. The four-worker runs used eager expansion without deterministic
steps. The ordinary route did no rooted work and preserved Horn coverage. A diagnostic
build bypassed the Horn routing checks and reached 524,288 on both files in both
builds, on one and four workers. Every fixed-bound answer missed 2,152 HermiT
subsumptions on `ore_ont_12698` and 10 on `ore_ont_9540`, with the same named classes
and zero extra subsumptions.

At 8,388,608 on one thread `ore_ont_12698` still exhausted the bound. Before fallback
the baseline charged 7,368,316 work units for the marker repair and the prototype
charged 7,896,379. The base trace also held 212,306 universal and 57,109 Pred
conclusions, including 49,863 conditional Pred conclusions. With the marker repair
disabled as a diagnostic, the baseline finished after 1,735,622 charges and the
prototype after 609,474. Both still missed four HermiT subsumptions. On `ore_ont_9540`,
the wider run stopped at the DL memory budget with either representation, also with
the marker repair disabled. The baseline trace contained 550,827 role-unit deliveries
and 392,769 non-root Hyper conclusions at constants. Of their 5,611 distinct heads,
5,194 also appeared in the root trace.

The [experiment record](../../PERFORMANCE-EXPERIMENTS.md#reasoning) gives the
disposition. Item 1410 keeps the exact-taxonomy gate for both development files.

#### Item 1061: shared ground reasoning across contexts

Item 1061 evaluated sharing ground reasoning between the root and the other contexts.
Shared root facts are disabled in the classifier. In the comparison builds,
`SPARKLES_ROOTED_SHARED_FACTS=1` marked a unit that the root delivers to another context
as the root's. In that arm the receiving context leaves out a ground inference whose
premises are all such units and whose conclusion is a
unit over constants it is registered for, because the root derives the same conclusion and
delivers it. The context also takes a successor's clause over constants alone once for
each successor instead of once for each edge to it. The former settings
`Limits::rooted_merge` and `SPARKLES_ROOTED_MERGE=1` enabled merging of two individuals when the ontology asserts their equality
or the root derives it as a unit, and starts the run again on the merged ontology within
the same work bound. Merging alone, with shared facts off, takes shoi-022 within the bound
with 455,548 derived conclusions on one thread and 479,366 on four eager threads, in one
run each of the build before forwarding. The class-scaled fallback bound for a rooted
run without counting is 32 conclusions for each visible named class when that exceeds
524,288. The comparison setting `SPARKLES_ROOTED_BOUND_PER_CLASS=0` kept the fixed bound.

With shared facts on, a context that holds a root unit and would send it to a predecessor
other than the root by Pred sends it as the root's own delivery instead, under the root's
identifier for the clause. Pred moves such a unit unchanged, because a root unit goes to a
predecessor only when its body is empty and its literals hold constants alone, so the
predecessor receives the same clause by either message and runs the same rules on it.
Only the channel and the provenance change. The root's delivery skips the test by which
Pred admits a clause over the edge it arrives by. The received unit holds in every model
because the root derived it, whatever edge links the predecessor to the sender. The
context's copy takes the root's identifier when the root's delivery arrives, also when the
context derived the unit itself and already sent it by Pred under its own identifier, so
every forwarded copy carries the root's identifier whatever the order of arrival. The
predecessor therefore takes the unit once, however many successors send it, and holds it
as the root's, so the rule for root units applies there too. The predecessor
still makes every inference it made before, except those that the rule for root units
leaves out, so forwarding is complete if that rule is. That rule's completeness is not
proved, as for the rest of the rooted run. The comparison setting
`SPARKLES_ROOTED_FACT_FORWARD=0` turned forwarding off and reproduced the earlier
run's conclusions.

The forwarding work counts below come from the forwarding build measured before the
canonical-ID arrival-order fix. On ore_ont_14924, the rooted run with shared facts and without forwarding needs 5,073,778
conclusions, and 16,693,380 without shared facts. With forwarding it needs 324,029 on one
thread and 321,884 on four eager threads, within the bound, and gives HermiT's taxonomy
with and without merging. On the 393 generated ontologies of item 805 that parse, on one
and on four threads, forwarding derives fewer conclusions in 220 of the 357 runs on one
thread that finish with and without it and more in 7. It finishes the same runs apart
from one four-thread run of s2-g2-115, whose outcome varies between schedules in both
builds, and it changes no answer.
The dl1061 regression family derives 0.55 times the conclusions on one thread, and the 50
`shoi` fixtures all finish with HermiT's taxonomies with merging and item 1075's
splitting, as before. With shared facts and merging, one run of shoi-022 needs 424,376
conclusions on one thread and 430,041 on four eager threads with forwarding, against
425,497 and 470,299 without it. The largest of 20 runs on four eager threads needs 506,938
conclusions with forwarding and 474,314 without it, both within the bound.

The bound scales with the named classes because a rooted run makes a context for each
named class, so its work grows with them, and a fixed bound refuses a large ontology that
is easy for each class. ore_ont_15803 needs 3,779,775 conclusions on one thread, about 9.5
for each of its 398,583 named classes, and no sharing of ground work brings it under
524,288. Under its bound of 12,754,656 it finishes with HermiT's taxonomy of 2,432,194
entailed pairs on one thread and on four eager threads, with and without shared facts and
merging. With the fixed-bound comparison setting it passes the bound and gives its
default answer. An explicit `Limits::dl_work` still wins, item 1284's adaptive bound keeps
its own ceiling of 2^25 on the stepped schedule, a run that counts keeps the counting bound,
and the restarts of merging charge their work against the bound of the first attempt. The
bound counts derived conclusions, so it bounds neither the time nor the memory of a run,
which the memory budget governs as before.

At ac994f48 with shared facts and merging on, shoi-022 finishes within the bound with
HermiT's taxonomy after 431,740 conclusions on one thread and 384,071 to 453,378 on four
eager threads, with item 1231's marker repair on. ore_ont_14924 needs 587,367 conclusions
on one thread with the repair and 323,828 without it, so it passes the bound because of
the repair's charges. Its traced conclusions are the same in both runs. Item 1337 follows
that cost, and item 1284's adaptive bound finishes the file on one thread with HermiT's
taxonomy.

Of the 36 generated ontologies of item 805 that passed the bound after forwarding, 3 now
finish within it and 33 still pass it. Item 1284's adaptive bound finishes 9 of the 33
with HermiT's taxonomies after about 0.53 to 8.2 million conclusions, and the other 24 pass
it as well. In the contexts other than the root most of their work is Pred over the edges
`f_e(u)` to successors and Eq on disjunctive equalities `f_e(u) ≈ v`. A context derives
many conclusions that it already holds, which the bound counts before the store finds them
subsumed. In most of these files Pred makes most of the repeats, and in the three whose
repeats were traced to the products that made them, most repeated Pred conclusions repeat
a clause that another edge and another successor clause made first. No rule that takes a
successor's clause once per successor removes them, and sharing the ground conclusions that the root also derives
removes only part of the work. Item 1405 addresses distinct clause growth through
[cases over the universal property](#item-1405-cases-over-the-universal-property).
Item 1406 follows the repeated conclusions. Sharing disjunctive root facts requires
its own completeness argument.

#### Item 1406: equality rewritings into held units

A rooted run without counting leaves out an Eq rewriting whose rewritten literal `L` a
context already holds as a live unit `→ L` of its store, in the root and in every other
context. A context whose empty-body conclusions over constants go to the root as facts
uses only a unit that the root delivered. The rule is on by default in rooted runs without
counting, and `SPARKLES_ROOTED_EQ_UNITS=0` turns it off, after which the run derives
exactly what it derived before. Each conclusion of such a
rewriting is the union of the rest of its premises with `L` in its head, so the unit
subsumes it, and the bound no longer counts a conclusion that the store would discard.

In a saturation that completes, the rule leaves the stored clauses of every context the
same. A bounded run can finish within its bound where it did not before, or stop at a
different point. The rule takes no class atom on x or y and no atom of owl:Nothing or
owl:Thing. Other literals that involve x, such as a role literal from x to a successor
term, stay eligible, since derive never removes them from a head. A context's derive removes from a head only
atoms of owl:Nothing, atoms over x that a test context denies or that the order between
number restrictions rules out, and it reads owl:Thing as true, so `L` stays in the head of
the clause that reaches the store and the unit subsumes that clause. The other exits of
derive before the store leave its clauses unchanged. A conclusion that holds or is a
tautology is dropped, and the conclusion cannot be a unit over x or the empty clause
because it holds `L`. Two exits act outside the store. A context whose empty-body
conclusions over constants go to the root as facts would send such a conclusion to the
root, so there the rule takes only a unit that the root delivered. The root holds that
unit, or a clause that subsumes it, and its own store discards the fact. While a context
takes a root fact, a discarded copy can change the provenance of the stored one, so the
rule does nothing in that step. Counting runs keep every rewriting, since their derive
can strengthen a clause with an inequality before the store reads it. A unit leaves the
store only for a clause that subsumes it, or when a new subsumer of the context makes its
literal over a successor term hold, and derive then drops any clause with that literal
as one that holds. A rewriting's conclusions are derived in the step that makes them, so
the rule's reading of the unit still decides what the store does with them. The rule
reads each rewriting it leaves out against the run's bounds, as admission would. Its
lookup reads only the newest clause whose head ends in `L`, since a live unit `→ L`
subsumes every later clause with `L` in its head and is therefore always that clause. What
changes is the count of derived conclusions, the copies of facts that the root receives
and discards, and the points at which a bounded run checks its bounds.

With shared facts and merging on, s1-g1-112 needed 531,154 conclusions and passed the
bound of 524,288. With the rule it finishes within the bound after 300,911 conclusions on
one thread and on four eager threads, with HermiT's taxonomy. The rule leaves out 208,579
rewritings there, mostly Eq of `f_e(u) ≈ c` into atoms over successor terms whose
rewritten atom is a fact that the root delivered. The other 32 of the 33 generated
ontologies of item 805 that passed the bound still pass it. Under a bound of 3 million
conclusions on one thread, the eight of the 36 that finish hold the same live clauses and
units in every context with the rule on and off. Three of them finish after 0.96 to 1.10
million conclusions in both arms, and the rule removes at most 592 conclusions from any
of the seven other than s1-g1-112. Item 1284's adaptive bound finishes 8 of the 32 with
HermiT's taxonomies, as before the rule, and s2-g2-121 then needs 4,416,925 conclusions
where it needed 5,678,310.

On one thread within the bound, the 360 generated ontologies of item 805 that finish with
the rule on and off hold the same live clauses and units in every context, and 57 of them
derive fewer conclusions with it, 2.4% fewer over all 360. On one and four eager threads,
the rule finishes s1-g1-112 and changes no other outcome of the generated ontologies, and
s2-g2-150 gives the same extra pairs against HermiT in both arms. The 50 `shoi` fixtures
with merging and item 1075's splitting and the 76 files of the dl1061 family all finish
with HermiT's taxonomies. Without the splitting, the 49 `shoi` fixtures and the 76 files
that finish within the bound on one thread hold the same live clauses and units with the
rule on and off.

In a rooted run without shared facts or merging, no unit is a fact the root delivered, so
the rule fires only in the root and in the contexts that do not send their ground facts
to the root. On one thread within the bound, the 348 generated ontologies that finish
with the rule on and off hold the same live clauses and units in every context, and 230
of them derive fewer conclusions with it, 3.6% fewer over all 348. On one and four eager
threads, the rule also finishes s2-g2-087 on one thread and changes no other outcome, and
s2-g2-150 gives the same extra pairs in both arms. The `shoi` fixtures and the dl1061
family give the same outcomes as before, with HermiT's taxonomies wherever they finish,
and the 48 `shoi` fixtures and 76 files that finish hold the same live clauses and units
with the rule on and off.

The conclusions of s1-g1-112 with the rule on still hold 62,421 exact copies of stored
clauses and 192,022 clauses that a smaller stored clause subsumes, out of 300,061 that
the contexts derive. Pred over the edges `f_e(u)` makes about 47,000 of them and Eq
into constants about 91,000. A rule that left out a product of premise lists whose part
without the premises' sides the store already subsumes would leave out only 611
conclusions of s1-g1-112, so it is not built. Item 1435 below removes those repeats
before derivation, and item 1405 follows the growth of distinct clauses in the other 32
ontologies.

#### Item 1435: pre-derivation subsumption pruning in rooted runs

In a rooted run without counting, each context checks its live clause store before
deriving a single conclusion, a partial union of `fold`, a ground product choice or an
`Eq` rewriting, and leaves the conclusion out when a derivation-stable live non-marker
clause already subsumes it. In `Eqs::into`, when every rewriting of a source term
`s1` into a target term `t1` is stably subsumed for the current premise, the rule also
caches `t1` for that premise so further equalities with the same `t1` are skipped in
constant time. The rule is on by default in rooted runs without counting, and
`SPARKLES_ROOTED_SUBSUMED=0` turns it off so the run restores the earlier derivations.

In a saturation that completes, the rule preserves the live stored clause set and
taxonomic outputs of every context. Let `(body, head)` be a sorted, deduplicated
candidate clause and let `s = (B_s → H_s)` be a live non-marker clause of the context's
store with `B_s ⊆ body` and `H_s ⊆ head`. Leaving `(body, head)` out preserves the live
clauses of every store when `derive` cannot simplify `(body, head)` into a clause that
`s` fails to subsume and cannot trigger an external side effect that `s` does not
already cover. Because omitting subsumed choices happens before a product stage enters
`next`, it can keep a stage at or below the 4,096-choice buffering threshold so pairwise
`prune` drops wider choices before store insertion rather than letting later smaller
clauses retire them. That can change retired slot counts in `dl_stored` without
changing any live clause set or taxonomy.

1. In the root, `dl_root::derive` strips irreflexive role loops via
   `simplify_irreflexive`, removes `XLit::Atom(TOP, _)` body atoms and
   `XLit::Atom(BOTTOM, _)` head atoms, and drops tautologies and `XLit::Atom(TOP, _)`
   heads. Live stored non-marker clauses hold none of those stripped literals, so `B_s`
   and `H_s` survive intact and `s` subsumes the simplified clause before store
   insertion.
2. In a non-root context, `dl_rules::derive` strips irreflexive role loops via
   `simplify_irreflexive`, removes `x.neg` classes from the head, removes `X(⊤)`,
   `XLit::Atom(TOP, _)` and `X(a)` with `a ∈ st.subs` from the body, drops `BOTTOM` and
   `XLit::Atom(BOTTOM, _)` from the head, drops tautologies and `TOP` or
   `XLit::Atom(TOP, _)` heads, and under `dx.order` removes `X(a)` with `a ∉ st.subs`
   from the head when a disjoint class already lies in `st.disj`. Negative assumptions
   in `x.neg` are fixed at context initialization in `init_test` before any clause enters
   `x.store`, so live non-marker stored clauses hold no `x.neg` literal, no irreflexive
   role loop, no `BOTTOM` atom and no `XLit::Atom(TOP, _)` or `XLit::Atom(BOTTOM, _)`
   atom. The stability check also rejects any subsumer `s` whose body holds `X(⊤)` or
   `X(a)` with `a ∈ st.subs`, or whose head holds a disjoint `X(a)` when `dx.order` is
   set. Every literal of `B_s` and `H_s` therefore survives `derive`'s simplifications.
   Because `st.subs` and `st.disj` grow monotonically and every checked conclusion is
   derived in the same step, the stability test holds until the clause would reach the
   store.
3. For exits outside the store, a candidate that simplifies to the empty clause `→ ⊥` or
   a unit over `x` (`→ X(a)`) can be subsumed only by `→ ⊥` or `→ X(a)` itself. Neither
   resides in a live non-bottom store once `derive` records units over `x` in `st.subs`
   and sets `st.bottom` on the empty clause, and pruning is disabled once `st.bottom` or
   `root_empty` is set.
4. In a context that promotes empty-body ground clauses to the root (`promotes(dx, st)`),
   an empty-body all-ground subsumer `s` is accepted only when `s.fact` or `s.from_root`
   holds. For multi-head empty-body clauses, `Stored::from_root` is set or upgraded in
   place on an exact live match only in promoting contexts when `rooted_subsumed` is
   active and `rpred_c` delivers an unmodified clause whose head matches its entry in
   `DlRun::table`. Shared root units still set or upgrade `Stored::from_root` through
   `unit_fact` outside promoting contexts and when pruning is disabled. Because
   the root already holds `s` or a stronger clause that retired it, item 1228's root
   subsumption check discards the promoted fact. Pruning is disabled while `taking_fact`
   or `taking_root_id.is_some()` holds so incoming root facts still reach the store and
   upgrade `fact`, `from_root` and `root_id` in place.
5. Counting runs disable the rule because counting's `derive` can strengthen a clause
   with a witness inequality before store lookup.
6. Across `fold` stages, any live clause `s` that stably subsumes a partial union
   `(B_0, H_0)` also stably subsumes every extension `(B_0 ∪ B', H_0 ∪ H')` formed with
   later premise lists, so dropping `(B_0, H_0)` omits only subsumed conclusions.

Each `Cand` entry packs saturating `u8` body and head lengths into its existing padding
without changing its 16-byte size, and `Stored` packs `from_root` into its existing
padding without changing its 64-byte size. `Store::subsumed_where_with` checks empty-head
clauses through `self.empty` and `self.by_anchor`, tests live units in `O(|head|)` using
the tail entry of `by_last[l]`, skips buckets whose live tail unit already failed `ok`,
and scans the remaining `by_last` buckets in reverse head order bounded by
`head_len <= k + 1` and `body_len <= body.len()`. Every visited bucket entry, `subset_with`
query-side advance and disjoint-set stability lookup debits `Meter` as it runs via
`Meter::read` so cancellation and deadlines stay strictly within the 1,024-read polling
cadence and account for the reads actually performed.
Exact-root provenance upgrades in `Store::add_parts_admitted_covered_with_fact` reuse a
single metered empty-body lookup (`subsumer_empty_body_metered`) that stops on the first
live subsumer, distinguishing the unique live exact duplicate from a strict live subsumer
in constant time via normalized head length (`s.c.head().len() == head.len()`) without a
second pass and propagating any refused check through `Store::interrupted`.
Skipped subsumption checks and `dead_t1` cached equality skips accrue their reads
in per-activation `ActivationMeter::sub_reads`
and bill one unit of counted work per `SUBSUME_WORK_READS = 128` reads (`8 * WORK_READS`),
except that hits on empty-head subsumers in `self.empty` or `self.by_anchor` contribute
a fixed one-read debit independent of `anchor_contradictions` while still metering every
visited entry for cancellation polling. Billing preserves root work accounting and polls
`out.go_on()` on each billed charge so runaway ontologies remain bounded without stalling.

On Boat worker `bx_dc4ft2az` (Rust 1.99.1, Boxington 1.29.1), a census comparing baseline
`99691a71` against commit `e807f626` (`crates` tree `9e0f1b92`) with shared facts and
constant merging enabled on `s1-g1-112` reduced traced conclusions from 291,963 to
24,508 (91.6% fewer), with `rpredc` falling from 63,320 to 2,304, `eq:fc>c` from 47,596
to 447, `eq:fx>c` from 17,040 to 560 and `onrole` from 32,225 to 1,503. Counted work
dropped from 292,638 to 93,569 (-68.0%) on both one thread and four eager threads while
observed `dl_stored` stayed at 21,975, HermiT parity held, and the five-run median
classification time dropped from 256.7 to 222.4 ms on one thread (-13.4%) and from 260.1
to 226.0 ms on four eager threads (-13.1%). Setting `SPARKLES_ROOTED_SUBSUMED=0` restored
292,638 counted work and 21,975 stored clauses. Across the 450 generated inputs of item
805, completions within the 524,288 counted-work bound rose from 416 to 420 (+4:
`s1-g1-016`, `s1-g1-065`, `s2-g2-184`, `s2-g2-266`) under shared facts and merging on
both one thread and four eager threads with 64.1% to 64.4% less counted work, and from
401 to 411 (+10) on one thread and 398 to 410 (+12) on four eager threads without shared
facts or merging with 71.8% to 72.0% less counted work. All 50 `shoi` fixtures (with
merging and splitting) and all 76 `dl1061` family files finished with HermiT's taxonomies
and 11.0% to 46.7% less counted work, with zero observed `dl_stored` differences on one
thread and zero new HermiT differences across all 2,052 displayed cohort runs
(450 × 4 on `gen`, 50 × 2 on `shoi` and 76 × 2 on `dl1061`). On the 206 readable ORE 2015
DL development files, default classification was unchanged (130 complete, identical
counted work and taxonomies), and forced rooted classification with shared facts and
merging kept all 141 completions and zero taxonomy differences while reducing counted
work by 5.0%. On `ore_ont_15421.owl`, every one of the 110,418 processed clauses and
83,686 sent clauses matched baseline identically (with `dl_stored` observed identical at
119,926 without merge restarts and differing only in retired pre-merge slots when merging
restarted). GO and ChEBI lite remained taxonomy-identical.

#### Item 1075: binary splitting over disjunctive equalities of constants

The original implementation used `Limits::rooted_eq_split` or
`SPARKLES_ROOTED_EQ_SPLIT=1` to resolve explosive root disjunctive equalities in a
rooted non-counting run. It used binary semantic case splitting outside the
consequence-based calculus. The switch defaulted to off, and the alternative block-order
restriction on the rooted literal order remains deferred because its global transitivity
and completeness transfer across mixed contexts are unproved.

The soundness and completeness argument rests on two properties. First, for any ontology
`O` and any two distinct named individuals `u` and `v` from the original input signature,
every model of `O` satisfies either `u = v` or `u ≠ v`. Consequently `O` is consistent if
and only if at least one of the two branches `O ∪ {u = v}` and `O ∪ {u ≠ v}` is
consistent, and a class subsumption or individual class assertion holds in `O` if and only
if it holds in every consistent leaf of the binary split tree. Second, before projecting
any consistent leaf into the split accumulator, the classifier closes subsumptions over
all met classes including internal reduction classes and verifies that no real nominal in
the leaf, including anonymous witnesses and any active universal-property hub, reaches an
unsatisfiable class. It then projects subsumptions and public instances onto the original
visible signature, treating unconstrained declared-only individuals as instances of every
class subsuming `owl:Thing`, and intersects the projected relations across all consistent
leaves. If every leaf is inconsistent, the ontology is inconsistent and every visible
class is unsatisfiable.

Candidate discovery inspects empty-body root clauses that contain at least one positive
equality between two distinct original named individuals not already decided in the
current branch partition or disequality set. Pure equality disjunctions take priority over
mixed disjunctions, with deterministic tie-breaking by clause head length and original
individual rank. At depth zero, the root populates the best candidate while saturation
runs, and a branch forks once total rooted work crosses the probe threshold of 16,384
conclusions, or immediately on a pure equality disjunction at depth one and below. The
equality child merges `u` and `v` in its branch partition, remaps all inherited branch
disequalities and closes immediately as inconsistent on a self-disequality collision, and
the disequality child adds `DifferentIndividuals(u, v)`. All prefix work before forks and
restarts is charged in `Stats::dl_rooted_spent` disjointly from terminal leaf work in
`Stats::dl_work`, so the combined total stays within one frozen `attempt_bound` across
every branch, bounded by default depth and leaf caps of 8 and 32. If no fork occurs, the
run preserves its ordinary context index and incremental state. If a fork occurs, the
classifier retains a compact `SplitAnswer` holding the intersected taxonomy and public
instances so `Classifier::describe` and `Saturation::describe` answer without keeping a
branch index, and clears that answer on any edit or strict `Error::Incomplete` refusal.
Every branch partition, disequality list, clause and dynamic conjunction insertion,
leaf closure, taxonomy construction and retained answer is pre-admitted against the
single memory ledger and caller pool before allocation.

On the `shoi-042` fixture, historical comparisons enabled both the equality split and
merging. That combination completed across one and four threads under both cautious and eager expansion and both
stepped and unstepped drivers, with two splits, three consistent leaves, two merge
restarts, 18,103 prefix conclusions and 21,144 leaf conclusions for a total of 39,247
derived conclusions against the 524,288 bound. The arm with merging disabled completed across all configurations with 18,032 prefix conclusions and 30,595 leaf
conclusions for a total of 48,627 conclusions. Every configuration matches the checked-in
HermiT taxonomy oracle and the exact individual instances of `shoi-042` with zero excluded
axioms and no fallback. Across all 50 `shoi` fixtures with both switches on, all 50
complete within the 524,288 bound with zero taxonomy differences against the checked-in
HermiT oracles. Item 823 later selected the rooted route by default. Items 1690 and 1691 track
remaining Intel timing.

#### Item 1405: cases over the universal property

Item 1405 tested case splits over class expressions that use the universal object
property. The former `SPARKLES_ROOTED_TOP_CASES=1` setting enabled the route for full
rooted runs without counting axioms. The classifier began with the hub rewriting and
could replace it with explicit cases at the split probe. Ontologies outside the
supported shape or case limits continued along the usual rooted route.

The expression `∃top.C` denotes the whole domain when `C` has an instance and the
empty class otherwise. The classifier uses the same decision for the dual
`∀top.¬C`. It substitutes the class constants from the innermost expression
outwards. The empty case requires `C ⊑ ⊥`. The nonempty case requires an existential
assertion through a fresh role at an existing named individual, unless the other
axioms of the case already entail that `C` has an instance. An assertion or
inclusion from `owl:Thing` can fix a decision before enumeration. Its condition
is carried into the rewritten case and uses the same entailment check. Each
original model selects a case by these truth values and extends to it by choosing witnesses for the
fresh role. Each case model satisfies the original expressions by the same induction
on nesting. The fresh role leaves the named signature intact.

An object-property key can omit a universal role because its named subjects already
share a named value through that role. When every key role is universal, a fresh role
links each original named individual to one original named anchor. All the key's
candidate subjects share that value. The classifier also removes a key role if a
remaining subproperty supplies its shared named value. It omits a key when another
key over the same class or `owl:Thing` already makes its condition sufficient for
equality. The key reduction uses every name of the original ontology.

Case simplification keeps the equivalence of an original class with `owl:Thing`
when the case proves that equivalence. A universal restriction into `owl:Thing`
simplifies to `owl:Thing`. Repeated operands of disjointness remain repeated. For a
role whose range is contained in `{u, v}`, a case can also decide whether each named
target belongs to a class `C`. Then `∃r.¬C` is equivalent to the disjunction of
has-value restrictions to the targets outside `C`. Its dual universal restriction
uses the complement of that disjunction. The range certificate remains in each
case. These equivalences apply through nested class expressions because they
preserve the extension of each substituted expression.

The probe, case tree, merge restarts and equality splits share one frozen work bound,
deadline and memory ledger. Equalities the probe proves between original names
hold in every case and initialize their partitions. The generated hub remains in
the probe. The classifier intersects closed original-signature
entailments across the consistent leaves. A completed Horn or OWL 2 EL leaf can
contribute. An incomplete leaf prevents a complete split answer. Declarations
preserve names erased from logical axioms by substitution. An individual that has
no remaining occurrence or real nominal context receives the types entailed for
`owl:Thing`. The model partition preserves the original entailments. The completeness proof for the implemented rooted
calculus remains open under item 1220.

With shared facts, merging, named equality splitting and known-atom equality pruning
enabled, all 36 item 805 inputs from the original work-bound cohort complete within
524,288 conclusions on one thread and on four eager threads. They match HermiT's
consistency, unsatisfiable classes and named subsumption pairs. Without the
universal-property cases, 13 of these files complete with the other switches set.
With only shared facts and merging set, three complete. The aggregate work includes
the original probe and every branch and restart.

#### Item 1500: cheaper probes for universal-property cases

The original item 1405 probe ignored named equality split candidates and unconditionally
entered universal-property cases at 16,384 conclusions. Inputs that already finished
cheaply on the existing rooted path, either without splitting or after one cheap named
equality split, paid several times as many conclusions.

Item 1500 changes four parts of the universal-property route while keeping the same model
partition and one shared work, deadline and memory ledger.

First, the planner folds constant universal-property subexpressions (`ObjectHasValue` and
`ObjectHasSelf` over `owl:topObjectProperty` as `owl:Thing`, together with boolean and
quantifier identities) without heap allocation before collecting case goals, and drops
tautological inclusions, class assertions, domains and ranges while still rejecting object
cardinality restrictions in scanned class expressions and excess nesting depth and
preserving repeated operands of `DisjointClasses`. On `s2-g2-153`, the tautological
inclusion whose union holds `ObjectHasValue(owl:topObjectProperty :a1)` no longer creates
a spurious split goal, so the plan collapses to one hub-free case.

Second, before any universal-property case split, when both equality splitting and
universal-property fallback remain within their depth and leaf caps, the root probe
continues to discover named equality split candidates (`SplitMode::ProbeOrTop`). When a
live named equality candidate exists at the equality-split probe (16,384 by default), the
classifier forks on that equality first. When no live equality candidate exists, the root
probe waits until a deeper universal-property threshold. When the configured equality
probe is zero, both the root and child universal-property thresholds are zero. When the
equality probe is positive, the root threshold is five times the equality probe (two times
when the plan has a single case), capped at a quarter of the work bound with a floor of
the configured equality probe so an explicit low work bound cannot drop the universal
threshold below the equality probe. Inputs such as `s2-g2-156` and `s1-g1-049` therefore
finish without branching. When equality splitting is disabled or capped while
universal-property fallback remains eligible, the branch runs in `SplitMode::TopOnProbe`.

Third, when a named equality split fires on an ontology whose universal-property plan
collapses to one hub-free case with no range-membership split, both equality children
inherit that single hub-free case immediately after projecting away the generated hub,
avoiding a second probe. On `s2-g2-153`, `s2-g2-133`, `s2-g2-155` and `s1-g1-065`, this
reuses the equality split directly over the hub-free ontology.

Fourth, when a multi-case plan takes a named equality split first and both equality
splitting and universal-property fallback remain within their depth and leaf caps, an
equality child runs in `SplitMode::EagerPureOrTop` when child eagerness is enabled, taking
eager pure equality splits immediately and falling back to universal-property cases at
twice the equality probe (capped at an eighth of the work bound with a floor of the
configured equality probe when positive) if the child does not finish cheaply. When child
eagerness is disabled or equality splitting is capped while universal-property fallback
remains eligible, the child runs in `SplitMode::TopOnProbe` at that same child threshold.
Sub-branch universal-property expansion debits any retained exclusions before cloning,
projects the branch partition, remaps and clones the branch disequalities against the
shared memory ledger, and permits completed Horn or OWL 2 EL leaves even after a merge
restart in a sibling branch. Forked universal-property leaves still abort through the
split-ineligible path if key reduction declines or cannot be retained, so branch
equalities are never dropped silently. This also resolves a restart guard panic that
previously affected 11 generated inputs (including four of the 36 work-bound targets) when
a Horn or OWL 2 EL universal-property leaf ran after a sibling merge restart.

On Boat `bx_eedvgwb6` comparing candidate `crates` tree `dd11a426` against base `99691a71`
with shared facts, constant merging, named equality splitting and known-atom pruning
enabled (recorded in the
[run record](../../benchmarks/el-classification/runs/2026-11-29-universal-probes-boat/record.json)),
all 36 work-bound inputs complete with exact HermiT taxonomies on one thread and four
eager threads (maximum 448,540 conclusions on one thread and 431,668 on four, including
all four recovered baseline panics), all 447 in-fragment generated inputs out of 450
complete (446 exact HermiT matches, including all 11 recovered baseline panics, plus the
pre-existing `s2-g2-150` difference, which matches the existing `tc=0` path in both
normalized taxonomy and raw taxonomy file bytes `sha256:2547d48c`), and all 50 `shoi` and
76 `dl1061` fixtures match HermiT. On one thread, `s1-g1-049` falls from 311,066 to 72,401
conclusions, `s2-g2-153` from 434,215 to 271,362, `s2-g2-156` from 265,554 to 17,481
(278,562 to 18,153 on four threads), and `s2-g2-209` stays at 16,203 at the default probe
and falls from 90,243 to 18,459 at an 8,192 probe. Across the 426 generated fixtures that
completed on both paths (out of 447 candidate completions), only `s2-g2-089` still uses
more conclusions than the existing path (292,131 against 253,110), and inputs that still
require universal-property cases pay the deeper initial probe; roadmap item 1715 follows
those remaining probe costs.

### Anonymous individuals and top-property inclusions

Items 1281 and 1282 close the two cheapest gaps of item 1272's census of what
classification leaves out. On the ORE 2015 DL development set, 55 files left out
2,827,410 axioms with anonymous individuals, most of them `oboInOwl` reifications such as
`ClassAssertion(oboInOwl:DbXref _:x)`, and for 31 files nothing else. In six files an inclusion
`SubObjectPropertyOf(r owl:topObjectProperty)` was one of the things that kept the
disjunctive rules closed.

**Anonymous individuals.** OWL 2's Direct Semantics satisfies an ontology when some
mapping of its anonymous individuals to elements satisfies every axiom, so each anonymous
individual stands for an element that the whole ontology quantifies existentially. A
fresh constant in its place keeps the ontology's consistency and every entailment that
does not name it, which is how standard reasoners classify such ontologies. The
classifier now interns each anonymous individual as a nominal named `_:label`, which no
IRI can be since the scheme of an IRI starts with a letter. The EL, Horn and disjunctive
normalizations take it in class and property assertions, negative assertions,
`SameIndividual`, `DifferentIndividuals`, `ObjectOneOf` and `ObjectHasValue`, where they
left out the whole axiom before and dropped anonymous members of equalities without a
report. A label names one individual wherever it occurs among a run's axioms, as the
axiom model makes equal axioms one. A key binds named individuals alone, as
`HasKey`'s semantics requires, so the EL rules' key matching skips anonymous nominals as
members and as values, and item 805's rewriting of keys already enumerated named
individuals only. A description never lists an anonymous individual among the
instances of a class, and a change to an axiom with one runs in full. The detection of
individuals that makes a disjunctive run rooted, and that selects the Horn rules with
individuals, counts anonymous ones too.

An anonymous individual is an individual for the choice of tier. The disjunctive rules
without the rooted run take no individuals, so an ontology whose only individuals are
anonymous, and which has axioms that need case analysis, now leaves those axioms out
instead of its assertions. No file of the census is such an ontology, and the default rooted run takes it. Item 1220 tracks the residual proof.

An anonymous individual whose only logical occurrences are positive assertions of named
classes witnesses the intersection of those classes. Individuals with identical sets of
asserted classes can share the least label as a representative. In a model of the
retained axioms, assigning each omitted label the element of its representative
satisfies every omitted assertion. This assignment leaves every named individual fixed.
A role assertion, an inequality, a nominal or any other logical occurrence protects
that label. Every retained representative assertion belongs to OWL 2 EL. The scan
sorts the rows by individual and class and compares the complete sets of classes.
Its scratch of 96 bytes for each assertion and a
pointer for each axiom, which holds the list the run reads, is admitted against
`Limits::max_memory` beside the caller's axioms and against the pool before it is
allocated. A refusal leaves every assertion its own individual. The run draws first on
what the pool granted for the scan and counts it in its peak, every pass of the scan
polls the deadline and cancellation, and a stopped scan leaves the next run to start
again in full, as a stopped run does. Every merged assertion in the census is of a named class.
On `ore_ont_5857`, with 723,805 such assertions, the merge keeps the rooted run within
its bound, which a constant for each assertion passed.

**Top-property inclusions.** `SubObjectPropertyOf(X owl:topObjectProperty)`, for a
property, an inverse or a chain `X`, and `SubDataPropertyOf(d owl:topDataProperty)` hold
of every ontology, and the role table already puts every role below a top property that
another axiom names. The classifier takes them as OWL 2 EL axioms whose normalization
adds nothing and interns no top property, so they no longer close
`Saturation::disj_allowed` or the rooted run's gate. A chain among them meets no range
restriction of OWL 2 EL, and item 805's rewriting neither starts for them alone nor
lets a data property among them keep it from an ontology. The run reports them neither
as left out nor as taken.

**Gate.** The census tool of item 1272, built on the base 0779d666 and on the lane tip,
reran the 59 files that hold anonymous individuals or top-property inclusions on two
threads, in the default and the rooted run. Their left-out axioms fall from 5,659,868 to
5,048 across both runs. Thirty files leave nothing out in the default run and 31 in the
rooted run, where all 59 left something out before, and no file leaves out an axiom
without an anonymous individual that the base took. The anonymous-only files move from
the Horn rules to the EL rules or stay with the Horn rules, and every file keeps its
consistency. The six files with top-property inclusions leave out what they left out
before, since their data properties, datatypes and, in the default run, individuals keep
the disjunctive rules closed too, which items 768, 972 and 823 follow. Item 1272's
ablation without those axioms showed that the inclusions then no longer close the gate
and the files reach the rooted run's bound, which item 1284 follows. The peak
resident memory of a census process, which reads the file and runs both, falls from 752
to 196 MiB on `ore_ont_10073` and `ore_ont_5481`, from 1,674 to 501 MiB on
`ore_ont_5857` and by a sixth to two thirds on the other files above 400 MiB. It rises
by 6 to 7% on `ore_ont_4510` and `ore_ont_9654`, whose anonymous individuals occur in
other axioms and become individuals of the run, and by 4 to 5 MiB on six files of about
22 MiB. On `atlas`
with four threads, in three alternating rounds of three classifications a side of
3c7d0eb0 against 0779d666, 34 of the 118 file and run cells are faster in every
classification and 7 slower. The tip classifies `ore_ont_10073` and `ore_ont_5481` in 105
to 107 ms against 761 to 775 ms, `ore_ont_5857` in 312 against 1,388 ms by default and in
2,045 against 3,398 ms rooted, and the other files above 100 ms in 0.17 to 0.80 times the
base's time. `ore_ont_4510`, `ore_ont_12901`, `ore_ont_14375` and `ore_ont_9654` take 1.21
to 1.27 times as long while they take the 479 to 3,981 axioms that the base left out,
since their anonymous individuals occur in several axioms, which item 1293 follows. The
same rounds at 781da4c8, before the review fixes, classified `ore_ont_10073` and
`ore_ont_5481` in 88 to 90 ms and `ore_ont_5857` in 242 ms by default, so the review fixes
cost 16 to 18 ms and 70 ms there, and item 1293 also follows that cost. HermiT
1.4.5.519 references exist for 29 of the 31 files that anonymous individuals alone kept
from a full answer, and the tip's taxonomy equals HermiT's on all 29 in both runs on four
threads, with the same consistency. The hand cases of `tests/anonymous_individuals.rs`
cover each position of an anonymous individual in each tier, keys with anonymous members
and values, the hiding in descriptions, edits, the shared individual and its budget, and
the reports and counts of a run that starts again. `dl_tier_d` and `dl_nominals` cover
the inclusions in each form, a chain beside a range of the top property and item 805's
rewriting beside a data inclusion. The census and the HermiT comparison above are those
of 781da4c8, and a rerun with the build of 3c7d0eb0, after the review fixes, gives the
same left-out axioms, tiers and consistency in all 118 cells and HermiT's taxonomy in all
58 runs, as its
[record](../../benchmarks/el-classification/runs/2026-11-21-anonymous-individuals-laptop-3c7d0eb0/record.json)
shows. The
[record of 3c7d0eb0's timings](../../benchmarks/el-classification/runs/2026-11-21-anonymous-individuals-atlas-3c7d0eb0/record.json)
and the
[record of 781da4c8](../../benchmarks/el-classification/runs/2026-11-21-anonymous-individuals-atlas-781da4c8/record.json),
which holds the earlier timings, the census and the judgements, are discussed in the
[benchmark report](../../benchmarks/el-classification/RESULTS.md#anonymous-individuals-and-top-property-inclusions).

### ROBOT-compatible commands

**The commands.** `sparkles ontology reason`, `reduce` and `relax` (items 634 and 635)
follow ROBOT 1.9.11's `ReasonOperation`, `ReduceOperation` and `RelaxOperation` as their
source is written, with the inferred axiom generators of OWL API 4.5.29 that ROBOT calls,
so that a release pipeline gets the same axioms. The options take ROBOT's names, short
names, values and defaults. `reason` and `reduce` read a boolean as ROBOT's
`OptionsHelper` does, where `true` or `yes` in any case is true and any other value is
false, and `relax` takes exactly `true` or `false`, as ROBOT's `getBooleanValue` does.
ROBOT's error messages and its exit status 1 are kept. The transformations live in
`sparkles_owl::transform` and work on a `Document` of a header and a set of axioms, with
the classification passed in as a function, so they use the classifier without changing
it. `sparkles::handles::ontology::transform::WorkingOntology` reads a file through
`OntologyFile` or a database with `--loc`, runs the classifier with the caller's
threads, deadline and budgets, and writes functional-style syntax, OWL/XML, Manchester
OWL syntax, OBO 1.4, OBO Graphs JSON, RDF/XML, Turtle and N-Triples, gzipped when the
name ends in `.gz`.

**What each command does.** `reason` validates as ROBOT's `ReasonerHelper.validate` does.
An inconsistent ontology, an unsatisfiable class or an unsatisfiable object property
fails, and the last is found with ROBOT's probe for ELK, a fresh class under
`ObjectSomeValuesFrom(p owl:Thing)` for each property, added to the same classification
and left out of every answer. `--dump-unsatisfiable` writes the syntactic bottom-locality
module of the unsatisfiable classes, which holds every justification, as ROBOT's `BOT`
extraction does. The subclass, equivalence and class assertion generators work over the
classes and individuals of the ontology's signature. `--reasoner ELK`, and `emr`, which
ROBOT builds on ELK, classify by the OWL 2 EL rules alone (`ClassifyRequest::el_only`,
which sets `Limits::el_only`), so that the output is ROBOT's with ELK. `materialize`
takes ELK by default, as ROBOT's does. Without `--reasoner` in `reason` and `reduce`, and
with `hermit`, `jfact`, `whelk` or `structural`, which run it with a
warning, the classifier also takes the Horn axioms outside OWL 2 EL, so on GO `reason`
adds the 14 subsumptions that `InverseObjectProperties(part_of has_part)` entails. A class the taxonomy does not hold,
such as a declared obsolete class, is a direct subclass of `owl:Thing`, as ELK answers,
and class assertions come from a second classification with a fresh class equivalent to
`ObjectOneOf(a)` for each individual. The generators whose queries ELK does not answer
add nothing and log a warning, as in ROBOT. The duplicate, `owl:Thing`, external-entity
and tautology exclusions, the `is_inferred` annotation, the new ontology modes and the
removal of redundant subclass axioms follow ROBOT, which removes only the unannotated
form of an axiom. For the axioms between named entities that the generators write, the
axioms the empty ontology entails are exactly ROBOT's structural tautologies, so
`--exclude-tautologies all` needs no other reasoner. `reduce` by default classifies the
subclass axioms and the property characteristics alone, with each anonymous class
expression of a subclass axiom named by a fresh class equivalent to it, as ROBOT does,
so it removes redundant existential axioms with the classifier's taxonomy of named
classes.
`--named-classes-only` keeps the subclass axioms between named classes that are direct
edges of the whole ontology's taxonomy. `relax` adds the subclass axioms for the
existential restrictions, cardinality restrictions above zero and named conjuncts of
equivalences, and of complex superclasses with `--include-subclass-of`.

**Materialize.** `sparkles ontology materialize` (item 636) follows ROBOT 1.9.11's
`MaterializeOperation` and the expression materializing reasoner 0.1.3 that ROBOT wraps
around ELK. It validates the ontology as `reason` does, then asserts for each class with
a class axiom, owl:Nothing aside, the members of its direct superclass nodes in a
taxonomy that has a class equivalent to `ObjectSomeValuesFrom(p B)` for each chosen
property p and filler B, each such class read back as its restriction. It leaves out a
superclass with owl:Thing or the class itself in its signature and an axiom the ontology
already holds without annotations, as ROBOT does, so it also asserts direct named
superclasses that are not asserted. The properties come from `--term` and
`--term-file`, read as ROBOT reads term lists, with the 282 prefixes of ROBOT's default
JSON-LD context. An expanded term is kept when it is a URN or a URL that OpenJDK 17's
`java.net.URL` parses, which ROBOT checks, so a full IRI with a malformed port or
host is left out with ROBOT's warning. When none is given, or none is an IRI, every object
property of the signature is taken. `--create-new-ontology true` adds nothing, since
ROBOT's operation adds its axioms to a new ontology that the command never saves, and
`-s` and `-a` are accepted and ignored. The saturation derives an existential
superclass as a link to a context whose subsumers hold the filler, but whether the
restriction is direct depends on what the restriction is itself subsumed by, which only
a context of its own derives. So the restrictions are named by fresh classes and
classified together with the ontology and the validation's property probes, as `reduce`
names expressions, and the classifier is unchanged. A filler that occurs only where it
could be given no instances, such as the subclass of a subclass axiom or an operand of a
disjointness, gets no fresh class, since no class can then be below the restriction. An
ontology with individuals, a reflexive property, `ObjectHasSelf` or the top property
names every class, as ROBOT does. A property test checks on random EL ontologies that
the pruning changes no output. It keeps about 41% of GO's classes and 16% of ChEBI
lite's as fillers. Without the pruning, `materialize` with all nine of ChEBI lite's
properties ran out of a 12 GiB memory cap, and with it the run takes 5,084 MiB on the
benchmark host. Each named restriction costs memory, so a run with more properties holds
more than `reason`, about 280 MiB for each further property on ChEBI lite
([materialize results](../../benchmarks/el-classification/RESULTS.md#materialize)).

**Chains.** Each command ends in a hidden list of the arguments that follow it, which is
parsed again as the next command, so that `sparkles ontology reason --input x.owl relax
reduce --output y.owl` runs in one process with the ontology in memory (item 637).
`classify` and `check` can join a chain and end it with status 1 where they would exit
with it alone. A chain can also start from `classify FILE` or `check FILE`, which answer
from the file as they do alone before the rest of the chain reads it. FILE is their
first positional argument and the next command is the second, so the options after the
next command belong to it. A chain from a database starts with `reason`, `reduce`,
`relax` or `materialize` and `--loc`. `--input` on a later command is ROBOT's chained input error, and
`--output` on any command writes the ontology after it. A malformed command line exits
with status 2, as every `sparkles` command does, where ROBOT documents only a non-zero
status.

**Comparison with ROBOT.** `scripts/elk-compare/ofn-axioms.py` compares two
functional-style files after expanding prefixes and sorting the operands of n-ary
constructors. On GO and ChEBI lite the outputs of `reason`, `reduce`, `relax` and the
chain `reason relax reduce` with `--reasoner ELK` equal ROBOT 1.9.11's with ELK 0.6.0 axiom for axiom,
annotations included: 622,357 axioms of GO's reasoned ontology and 1,682,146 of ChEBI
lite's, of which 96,847 and 424,904 are logical. On the benchmark host `reason` took 3.45 s
on GO and 7.74 s on ChEBI lite from the RDF/XML release, against `robot reason`'s 14.04 s
and 30.63 s, and the chain took 3.87 s and 10.27 s. The run record of the
[ROBOT comparison](../../benchmarks/el-classification/RESULTS.md#robot) keeps the
comparison and the timings.

**Output formats.** `sparkles_owl::owx`, `sparkles_owl::manchester`, `sparkles_owl::obo`
and `sparkles_owl::obographs` write OWL/XML (`.owx`), Manchester OWL syntax (`.omn`),
OBO 1.4 (`.obo`) and OBO Graphs JSON (`.json`) documents with proper escaping, W3C
`PN_PREFIX` prefix validation and bounded nesting (item 686). OBO 1.4 and OBO Graphs JSON
sort axioms canonically for order-independent output, while OWL/XML streams in input order
and Manchester groups axioms into sorted entity frames while preserving input order within
frame sections and miscellaneous frames (repeatable for a given input order). OWL/XML
covers all 37 OWL 2 axiom kinds losslessly, encodes non-`NCName` blank-node labels
injectively and duplicates single-operand equivalences to satisfy XSD `minOccurs="2"`. The
Manchester writer retains standard `rdf`, `rdfs`, `xsd` and `owl` prefix bindings, emits
W3C-standard `HasKey:`, parenthesized nested complements aligned with the parser's depth
budget, standard quoted and typed boolean literals, and `BLANK_NODE_LABEL`-validated
anonymous individuals, synthesizes `DataProperty:`/`Datatype:` and colliding entity frames
for referenced undeclared entities, and refuses or reports ambiguous punned object/data
property constructs. OBO 1.4 follows OBO 1.4 URL-as-ID (`http://` and `https://`) and
`idspace` rules, enforces unique stanza IDs across `[Term]`, `[Typedef]` and `[Instance]`
and single-cardinality stanza tags including `[Typedef]` `domain:` and `range:` (routing
eligible extra or boundary-whitespace annotations to `property_value:` and skipping extra
`instance_of:`, `domain:`, `range:` or unrepresentable values), emits `is_asymmetric: true`
and `subsetdef:`/`synonymtypedef:` headers, preserves reserved header metadata without
conflation, and skips or refuses `DataProperty` declarations, `DataPropertyAssertion`
axioms and non-string qualifiers. OBO Graphs JSON emits and reads `propertyType`
(`OBJECT`, `DATA`, `ANNOTATION`), rejects cross-axiom and same-axiom entity-kind punning
collisions, restricts generic `basicPropertyValues` to plain `xsd:string` values, and
reserves `owl:imports` in graph header `basicPropertyValues` for imports. The Manchester,
OBO 1.4 and OBO Graphs JSON writers accept `WriteOptions` so callers can either refuse the
first unrepresentable axiom or header annotation in strict mode or skip it and receive a
bounded `WriteReport` capping each sample list (`skipped` and `skipped_header`) at
`MAX_REPORTED_SKIPPED` entries. File outputs stage beside the resolved destination
(following symlinks, preserving existing file permissions and applying standard umask mode
to new files) and replace it atomically only after serialization and gzip completion
succeed. `sparkles ontology reason`, `reduce`, `relax`, `materialize` and chains select
these writers from the output file extension, including `.gz` variants, and log a concise
warning to stderr whenever a lossy format skips axioms or header annotations. `sparkles
ontology axioms` and `sparkles ontology classify` also accept `--format owx`, `omn`, `obo`
and `obographs`.

**Limits.** The commands read no dataset on a server (item 685) and refuse
`--prevent-invalid-references true` (item 687). `reason --reasoner emr` asserts
named superclasses only, as ELK does, not the class expressions that ROBOT's expression
materializing reasoner adds, which item 691 follows.

### OML and openCAESAR models

Item 967 surveyed what openCAESAR's analysis of Ontological Modeling Language models
needs from Sparkles. The OML v2 specification gives the mapping to OWL 2 and SWRL as a
table of correspondences, so the axiom-level mapping was read from the public source of
openCAESAR's `oml2owl` adapter and its `owl-reason`, `owl-load`, `owl-query` and
`owl-shacl` tools, which are Apache-2.0.

In that mapping, each OML ontology becomes an OWL ontology with `owl:imports` for its
imports. Concepts, aspects and relation entities become classes, with `SubClassOf`,
`EquivalentClasses`, `HasKey` and an `ObjectOneOf` equivalence for an enumeration, and
property restrictions become universal, existential, value, self and qualified
cardinality restrictions as superclasses. A relation entity becomes a class with a
forward object property and an optional inverse, with domains, ranges and the seven
property characteristics, and a DL-safe SWRL rule derives the forward property from each
relation instance's `oml:hasSource` and `oml:hasTarget`. OML rules become SWRL rules with
class, data range, property, same-individual, different-individuals and `swrlb` builtin
atoms. A vocabulary bundle adds a closure over the concepts and relation entities in its
import scope. Their taxonomy is rooted at `owl:Thing` and made a tree by replacing the
parents of every class with several parents with differences, written as
`ObjectIntersectionOf(A ObjectComplementOf(B))`, and every set of siblings becomes a
`DisjointClasses` axiom, or a `DisjointUnion` when asked. Description bundles add no
axioms. `owl-reason` then runs Openllet on a description bundle, checks consistency and
the satisfiability of every class outside the OML backbone, checks that every instance of
a class with a told minimum, exact or existential restriction has enough entailed
values, and writes the chosen entailments as ontologies. `owl-load` puts each ontology
into the named graph of its IRI with Graph Store `PUT`, into a Fuseki dataset whose
default graph is the union of its named graphs, and `owl-query` and `owl-shacl` post
queries and shapes to it.

The survey translated the Kepler16b sample and its metrology library by a
re-implementation of this mapping, since the sample's Gradle build was not run, and
wrote the Jena rules file in the adapter's form the same way. It compared Sparkles with
HermiT 1.4.5.519 running `owl-reason`'s checks in place of Openllet, with Jena 6.2.0's
rule engine on that rules file, and with Jena's `arq` on the sample's five queries over
the asserted data and HermiT's entailments. The closure is 17 ontologies and 2,998
triples, with 644 logical axioms, 42 SWRL rules, two keys and seven `DisjointClasses`
axioms. The classifier's taxonomy equals HermiT's 102 subclass pairs with or without
counting and the rooted option, and both find the sample consistent with no unsatisfiable
class. `ontology reason` gives HermiT's 307 named types of named individuals and 21 more,
the `swrl:Variable` types of the rule variables that the RDF reader takes for
individuals. OWL RL materialization gives the same 307 types, an `rdfs:Resource` type for
each of the 84 individuals, and 125 of HermiT's 159 object property values, missing only
those that follow from SWRL rules. Four of the five queries
equal the reference under OWL RL, materialized or on demand, and the `connections` query
needs the rules. Sparkles' Jena rule engine derives exactly Jena's 337 facts from the
rules file. `sparkles serve --fuseki-config` starts from the sample's own `.fuseki.ttl`.
With the requests that `owl-load`, `owl-query` and `owl-shacl` send, made with `curl`, it
stores the ontologies and HermiT's entailment graphs, answers the five queries as the
reference does over them and answers the SHACL request.

Thirteen probes each added one violation to the sample. After item 972's datatype checker
in the Horn tier, the classifier agrees with HermiT on eleven of the thirteen probes,
covering disjointness from the closure, keys, asymmetry, universal restrictions, the
closure's differences, functional object properties, a functional string property, two
values of a functional `xsd:double` property and a string in an `xsd:boolean` range, as
well as the two closed-world probes that HermiT finds consistent. With items 1385 and 1386 the
Horn fallback still gives these results. With counting, the rooted data attempt now starts
on the closure and declines, because its inverse properties beside functional and inverse
functional properties need the Nom rule of item 1283. The fallback misses a
reflexive fact derived by a SWRL rule and an individual of an enumeration that differs
from all of its members. Items 971 and 1551 track those two probes. The closed-world
cardinality check, SWRL reader, undeclared disjointness members, large disjointness
checks, entailment outputs and OML importer have their own entries in items 970 and
973 to 977.

A later run checked these stand-ins against openCAESAR's own pipeline. The sample's
Gradle build ran with oml2owl 2.13.1, owl-reason 2.15.0 with Openllet 2.6.5 and
metrology-vocabularies 7.4.0. Its OWL is the same theory as the survey's translation. In
each of the 17 ontologies of the closure the two differ only in the declarations of
imported entities, a `swrl:AtomList` type on each atom list of a rule, some annotations,
the lexical forms of `xsd:double` values and a declaration of `owl:sameAs` as an object
property, which the adapter writes for the rules whose heads are `sameAs` atoms. The
translation also wrote seven `rdfs:subPropertyOf` statements between annotation
properties of ISO 1087-1 that the adapter leaves out. The adapter's closure has 3,197
distinct triples without its `owl:imports`. HermiT gives the same results on it as on
the translation, and Openllet's entailments from the sample's `owlReason` task equal
HermiT's. Both find the sample consistent with no unsatisfiable class, and Openllet's
output holds the same 102 subclass pairs beside 85 reflexive ones, the same 307 named
types and the same 268 property values, with no `sameAs` statement beyond the reflexive
ones. These entailment ontologies also declare each entity, give each individual an
`owl:Thing` type and keep the 56 reflexive subproperty statements and the relation
instances' `oml:hasSource` and `oml:hasTarget` values. They leave out the superclasses
that are `owl:Thing`. `owl-reason` finds all thirteen probes inconsistent. It fails
eleven of them as HermiT does, and it fails the two that HermiT finds consistent by its
closed-world cardinality check, which passes them when it is turned off.

On the adapter's closure Sparkles gives the survey's results. The classifier's taxonomy
equals Openllet's with or without counting and the rooted option. `ontology reason`
gives Openllet's 307 types and the 21 `swrl:Variable` types, OWL RL materialization
gives the same types and misses the same 34 object property values, and the five queries
give the same answers. On the probes the classifier finds the nine inconsistencies that
need no rule or enumeration, including the two OWL 2 DL datatype probes after item 972.
It agrees with HermiT, and with Openllet's consistency check alone, that the two
closed-world probes are consistent, and it misses only the rule and enumeration probes.
The `all-disjoint-classes` check still
passes its row limit. The rules file that the adapter writes with `generateRules` holds
the adapter's four default rules and the six bundle rules of the survey's file, but it
gives its prefixes as `@prefix oml: http://opencaesar.io/oml#` without angle brackets
and writes prefixed names. Jena's parser reads it and derives 321 facts. The 16 more
that it derived from the survey's file came from the translation's extra sub-property
statements. Sparkles' rule parser refuses the adapter's file at its first line, and with
the brackets added it derives exactly Jena's 321 facts. Item 1020 takes the bare
namespace IRIs.

### Completeness for the whole ontology

Item 1271 aligns `complete` with complete OWL reasoners. HermiT, Pellet, FaCT++ and
Konclude either answer for the whole ontology or refuse it, and the OWL API's reasoner
interface has no completeness flag, so its callers read every answer as complete. A
profile reasoner such as ELK ignores the axioms outside its fragment and warns. Before
this item `complete` was ELK's weaker statement, true while `outside` listed axioms the run
left out. It now means that every subsumption between named classes and every
unsatisfiable class that the whole input ontology entails is in the taxonomy. It is false
when the run left out or used only in part an axiom, which `excluded` lists, and for the
partial answer of a stopped run. `completeForTaken` in the wire answers and
`Classification::complete_for_taken` in Rust keep the old meaning, false only for a
partial answer. `partial` is its negation, and the dataset retains a run by it.

A class outside `incomplete` keeps its exact answer when axioms are left out. The
classifier extracts the syntactic bottom-locality module of the class, after Cuenca Grau,
Horrocks, Kazakov and Sattler, and the class is complete when the module holds no axiom
the run left out. Let `O` be the ontology, `L` the axioms left out and `T = O \ L`. A model
of the module `M_C` of `{C}` in `O` extends to a model of `O` that agrees with it on the
module's signature and makes every other class empty, so the named superclasses of `C`
that `O` entails are those that `M_C` entails. When `L` misses `M_C`, `M_C` is inside `T`,
and the run, which is complete for `T`, finds them all. Equivalent classes and
unsatisfiability follow. A satisfiable class equivalent to such a class is in its module's
signature, so its own module is inside `M_C`. Every unsatisfiable class shares the node of
`owl:Nothing`, which a missed unsatisfiable class leaves short, so when any class is
incomplete every unsatisfiable class is listed too. The answer is exact for the superclasses,
equivalents and satisfiability of a class outside `incomplete`, and not for its
subclasses. A class can be complete while a subclass of it is missed, since the subclass's
module can hold a left-out axiom. On item 1271's `irl1`, which a plain run classifies
without `K ⊑ Ans`, `Ans` is complete and its children are not.

The consistency verdict needs its own condition, since an inconsistent ontology makes
every class unsatisfiable. A verdict of inconsistent is sound for `O`. When the run finds
`T` consistent, `O` is consistent if `L` misses the bottom module of the empty signature in
`O` or its top module, whose models extend to models of `O` with every class outside the
signature empty or the whole domain. Otherwise `consistency` is `unknown` and every class is
incomplete. A third layer decides more classes. Without nominals or `ObjectHasValue`
outside the assertions and keys, and without the universal object property, a model of
the terminology's module joins a model of `O` in a disjoint union, so the module of a class
in `O` without its assertions and keys is enough. The module documentation of
`transform/module.rs` gives the three arguments in full, and a rule unsure of an axiom's
locality calls it non-local, which only makes a module larger. The test is syntactic and
over-approximates, so it can list a class whose answer is exact, such as `S` in `irl1`, and
never omits a class whose answer can be missed. `dl_fixtures` checks every complete class
against HermiT on the 640 cases of item 603 with and without the EL-only rules. In 1009
runs that left axioms out, the consistency stayed known in 379 and 1486 of 5914 classes
were complete, with no mismatch.

A classification of the terminology alone, which `assertions` false asks for on every
surface, does not read the file's assertions, which are part of its ontology. Any assertion with logical content among them counts as left out,
whether or not it could change an answer. The run reads the assertions up to the first
such one and reports it in `excluded` under the rule `assertion-not-read`, with one entry
for all of them. The answer is then not complete, every class of the taxonomy is
incomplete, and a consistency the run found becomes `unknown`, while an inconsistency
stays, since it holds for the whole ontology too. A class that only an unread assertion
names is in no taxonomy, so `incomplete` cannot list it, and it shows through `complete`
and the `assertion-not-read` entry, and as a class that is not found. An earlier design
let assertions that the module layers proved harmless leave the run complete. Three
review rounds each found a case it missed, all of the kind of a class that only an
assertion names, so it was removed, and roadmap item 1301 records a sound replacement.
`assertions` true gives the complete answer, and item 1279 makes it the default of every
surface, as [classification with the assertions by default](#classification-with-the-assertions-by-default)
describes.

A triple that maps to no axiom, such as an assertion that a strict read cannot map or
the domain of a property that is not declared, may carry any logical
content. Every classification counts such triples, of the terminology and of the
assertions, in `Stats::unmapped`, and with any of them the answer is not complete, every
class is incomplete and a consistency found is `unknown`. No `excluded` entry names them,
since an entry names an axiom, so the wire answers report the count as `stats.unmapped`
and list the first 100 triples in `unmappedTriples`, in the order the input gave them, as
N-Triples terms, with `unmappedTruncated` when there are more. The CLI lists the first
ten, ROBOT's warning the first five and a strict run's refusal the first three. The OWL
API calls such triples unparsed and reports them through its RDF parser's metadata.
Sparkles calls them unmapped, since a read of the store maps stored triples and parses
nothing. A run of the terminology alone reads the assertions only up to the first that
has logical content or maps to no axiom, so it counts and lists at most one unmapped
assertion triple. A file in functional-style syntax
whose entities are all declared reads without the store and has no unmapped triples. One
with an undeclared entity takes the store's reading, in which a domain or range of an
undeclared property is such a triple. A class assertion whose class is a blank node that
no triple of the terminology describes, such as `:x a _:c` alone, is one too. A
classification later in a ROBOT chain, such as `relax` followed by `classify`, counts the
unmapped triples of the input that the chain read, while a `check` there checks the
mapped document, which has lost them, as roadmap item 1311 records. A classification with
unmapped triples still runs the modules' pass for its left-out axioms, whose answer the
unmapped triples then override, and roadmap item 1309 records skipping it. A typing as `rdf:Property` alone, as RDFS
vocabularies type their properties, carries no logical content, so a classification does
not count it, while the read and the profile checks still report it as unmapped. The GO and ChEBI lite releases in RDF/XML, and stores of
OWL2Bench and of LUBM with their assertions, count no unmapped triple. A classification
counts the triples of a SWRL rule as unmapped, as
[the default with the assertions](#classification-with-the-assertions-by-default)
describes. The atom lists of a rule already map to no axiom, and the rule's own SWRL
triples, which the RDF reader maps to assertions about anonymous individuals, now count
too. The transformations of a chained command still read those as assertions, which
roadmap item 1302 records.

The pass costs nothing when nothing is left out and nothing is dropped. A classification of
the terminology alone reads the assertions only up to the first with logical content, and
takes no extraction for them. The pass's extractions share one bound on the
axioms they examine, 1024 for each axiom of the input and at least about a million, past
which the classes not yet decided are incomplete, so an answer depends on the input
alone. `Limits::coverage_work` sets the bound and `Stats::coverage_over` reports it. A
deadline or cancellation during the pass leaves every class incomplete and the
consistency unknown with `coverageStopped` set, rather than discard the saturation, and the
dataset retains the saturation but publishes no such answer. The pass polls the deadline
and the cancellation every 4,096 axioms while it counts and indexes the axioms, marks the
left-out ones, checks the terminology's gates and extracts its modules. On a loaded
laptop with four threads the pass took about 0.4 s on GO and 0.8 s and 107 MiB on ChEBI
lite with the EL-only rules, which leave axioms of both out. These are single
approximate runs. `Limits::coverage` false skips it, which the ROBOT-compatible commands
do since they read only the taxonomy.

The pass's index, its extractions and its lists of axioms and classes count against the
run's memory budget and the pool's grant, as the saturation does, when the pass runs
through the run that classified, as it does inside a classification and on the server.
The pass then admits each growth before it allocates. Its own peak is reported as
`Stats::coverage_memory`, its peak beside what the run holds counts in
`Stats::peak_memory`, and the held estimate grows only by the list of incomplete classes.
`Classification::cover` on its own admits nothing and only reports the pass's peak. When
the budget or the pool refuses the pass, or the merge of the list it answers, the
classification fails with the memory error, which the server reports as
`budget-exceeded`. A run with `partial` answers instead as a pass that its deadline
stopped would, with every class incomplete, the consistency unknown and `coverageStopped`
set, and fails only when the full list of classes does not fit either.

`strict` on the request, `--strict` on `ontology classify` and `--strict true` on ROBOT's
`reason`, `reduce` and `materialize` refuse a run that is not complete for the whole
ontology. The refusal is the component error `classification-incomplete`, HTTP 422, which
names the axioms and the rule each breaks, `UnsupportedError` in Python and Node.js, an
unsupported error in the JVM and the FFI, and ROBOT's `INCOMPLETE REASONING ERROR`. The
default stays non-strict, except that ROBOT's commands are strict when they name HermiT
or JFact as the reasoner, since a caller who asks for those expects a complete answer or
an error. `--strict false` turns that off, and ELK and the other names keep the warning.
`reduce` classifies ROBOT's subset of the subclass axioms and the property
characteristics, so its refusal concerns the axioms of that subset. The JVM binding has
no OWL API reasoner adapter and its `ClassifyQuery` names no reasoner, so its `strict`
stays off by default as the opt-in. The content fingerprint of a retained classification is
version 2, since it now covers both flags. The server computes it in memory and stores it
nowhere, so only a client that kept an older fingerprint sees a new value.

### Horn bounds after a fallback

A run of Tier D that passes one of its bounds falls back, and the run that answers leaves
axioms out. The classifier then tries to settle the whole ontology from Horn ontologies
that bound it, after the lower and upper bounds of PAGOdA by Zhou, Cuenca Grau, Nenov,
Kaminski and Horrocks (JAIR 2015), with the Horn rules in place of a Datalog engine. The
work was built from that paper and the locality results this spec already cites.

Let `O` be the ontology and `D` its axioms that are not Horn. Every bound keeps the
axioms outside `D` and rewrites those of `D` by the polarity of each expression. A
position is positive on the right of an inclusion, in a domain, a range or the class of
an assertion, and it flips under a complement, on the left of an inclusion and in the
qualifier of an at-most restriction.

| Construct | Lower bound | Upper bound |
|---|---|---|
| Union of two or more, positive | `owl:Thing`, or the least named classes that an earlier lower bound proved above every disjunct | One disjunct, chosen by the bound's pick |
| Enumeration of two or more, positive | `owl:Thing`, or the least named classes that an earlier lower bound proved of every member | One individual, chosen by the bound's pick |
| At-most restriction of two or more, positive | `owl:Thing` | The at-most restriction of one |
| Enumeration of data values or union of data ranges, positive | The axiom is left out | One value or one operand, chosen by the bound's pick |
| Data at-most restriction of two or more, positive | The axiom is left out | The data at-most restriction of one |
| Complement, universal restriction or at-most restriction, negative | `owl:Nothing` | `owl:Thing` |
| At-least restriction of two or more, negative | `owl:Nothing` | The existential restriction |

An equivalence is read as its inclusions, so `A ≡ B ⊔ C` keeps `B ⊔ C ⊑ A` in every
bound. A rewritten axiom that the Horn test of the tiers still rejects is left out of a
lower bound and makes an upper bound unusable. The ontology entails every axiom of a
lower bound `L`, and an upper bound `U` entails every axiom of the ontology. A model of
`U` is therefore a model of `O`.

The Horn rules classify `L` and up to four upper bounds, which differ in the disjunct
they pick, each in a saturation of its own that must leave no axiom out. An inconsistent
`L` proves `O` inconsistent. A consistent `U` proves `O` consistent. For a class `C` that
`U` leaves satisfiable, `L(C) ⊆ O(C) ⊆ U(C)`, so `C` has its exact row in `L` when the
intersection of the rows of those upper bounds adds no class to `L(C)`. The named types
of an individual are compared the same way. The lower bound is then refined up to four
times: a union of named classes on the right becomes the least classes that the last
lower bound proved above all its disjuncts, an enumeration on the right becomes the least
classes that the last lower bound proved of all its members, and each refinement keeps
the axioms of the ones before it, so the bounds only grow. Refinement also runs when no upper bound is
consistent, since a refined lower bound can still prove the ontology inconsistent.

A refinement also adds the Horn clauses that the axioms outside Horn are
[read as](#guarded-upper-bounds), which the ontology entails as it entails those axioms,
and lemmas of the clauses that are not Horn. Take a clause `⊓left ⊑ ⊔right` and a named
class `B` that the lower bound states disjoint from a class above some of the disjuncts.
No element of `B` is in those disjuncts, so the ontology entails `⊓left ⊓ B ⊑ E`, where
`E` is `owl:Nothing` when no disjunct is left, the disjunct that is left, or the least
named classes that the lower bound proved above all the disjuncts that are left. The
disjointness is read from a `DisjointClasses` axiom of up to 64 members, an inclusion of
two named classes in `owl:Nothing` and an inclusion of a named class in the complement of
another. The clause of an assertion gives its individual `E` when the lower bound gave
it `B`. Each lemma is weakened to a Horn axiom as the table above weakens an axiom. A
right side of more than 16 disjuncts gets no lemma, and a lower bound of more than 16,384
lemmas takes none. A refinement whose run gives no answer is left out, and the bounds go
on from the lower bound in hand.

A fallback that found its axioms inconsistent already has the ontology's verdict, and no
upper bound of an inconsistent ontology has a model. The bounds then make the first lower
bound's run only. An inconsistent run of that bound, which leaves no axiom out, makes the
answer complete. When the run is consistent, the fallback derived its verdict from a
disjunction, and the bounds run Tier D once on the axioms that the fallback took, with
the classes and individuals of the axioms it left out and without counting. Every model
of the ontology satisfies those axioms, so an inconsistent run of them that leaves no
axiom out makes the answer complete, and the bounds decline when it gives no answer. Only
that run goes without counting, and the saturation that the answer leaves counts in its
next run.

#### Guarded upper bounds

An upper bound picks one disjunct of each axiom for every element. A union
`Person ⊑ Male ⊔ Female` beside one asserted `Male` and one asserted `Female` under a
disjointness, and an enumeration whose members differ, then have no consistent pick.
When no upper bound is consistent, or when the bounds leave the types of an individual
apart, the classifier builds guarded upper bounds, which apply a pick only to the
elements that are not known to satisfy the axiom already.

Each axiom that is not Horn is read as clauses `⊓left ⊑ ⊔right` whose conjunction
entails it. A conjunction on the right gives one clause for each conjunct. A complement,
a universal restriction or an at-most restriction on the left moves to the right as its
negation, so `A ⊓ ¬B ⊑ C` is the clause `A ⊑ B ⊔ C`. A universal restriction on the right
whose filler holds a disjunction moves to the left as the existential restriction over
the inverse property, so `A ⊑ ∀R.(B ⊔ C)` is the clause `∃R⁻.A ⊑ B ⊔ C`, which states the
disjunction of the successor it is about. A clause that is Horn keeps its form, and an
axiom whose reading passes 4,096 steps is strengthened as a plain upper bound
strengthens it.

A right side that is not Horn gets a fresh witness class `W` and the axioms `D' ⊑ W` for
each of its disjuncts `D`, where `D'` is a Horn expression below `D`. `W` occurs nowhere
else, so an interpretation can take it as the union of those expressions, and an element
of `W` then satisfies every clause with that right side. The lower bound with these
axioms and the Horn clauses is classified once. A named individual with the type `W`,
and a named class with `W` above it, is exempt from the clauses of that right side.

The guarded bound `U` holds the Horn axioms of the ontology, the last lower bound, the
witness axioms and the Horn clauses. For each clause that is not Horn it holds
`⊓left ⊓ G ⊑ D`, for the disjunct `D` of the bound's pick and a fresh guard class `G` of
the right side. A profile class stands for a set of right sides that an element is
exempt from and is below the guard of every other right side. Each named individual is
asserted in the profile of its exemptions, and an individual without a name in the
profile of no exemption. Each named class `X` has a probe `X° ⊑ X` below the profile of
its exemptions. Every restriction that makes an element, an existential or an at-least
restriction in a positive position, has its filler replaced by the filler's probe, or by
the filler beside a profile. A Horn axiom with a universal or an at-most restriction in a
negative position is read as its clauses first, which state the restriction in a
positive position, and the bound declines when one remains. A right side that is one
enumeration of data values also gets a hint class above `∃P.{v}` for each value `v`, and
an element with a hint takes the pick of that value in the bound of every pick.

The bound is an upper bound by the following argument. Let `M` be a model of `U`. Choose
a witness for each existential and at-least restriction in a positive position at each
element, and let `M*` be the part of `M` that the individuals, and one given element of a
probe or of the profile of no exemption, reach through chosen witnesses. `U` holds no
universal or at-most restriction in a negative position, so an expression in a positive
position holds in `M*` wherever it holds in `M`, an expression in a negative position
holds in `M` wherever it holds in `M*`, and `M*` is a model of `U`. Taking each witness
class in `M*` as the union of its expressions keeps `M*` a model of `U`. Every element
of `M*` is an individual, a chosen witness or the given element, so for each right side
it is in the guard, where the guarded axiom gives the clause, or it is exempt. The
exemptions were read from axioms that `U` holds, so an exempt element is in the witness
class and satisfies the clause. `M*` is therefore a model of the ontology. A consistent
`U` in which the profile of no exemption is satisfiable proves the ontology consistent,
every named type of an individual in the ontology is one in `U`, and every named class
above `X` in the ontology is above the probe `X°` in `U`. The classes of the sandwich
read a guarded bound through the probes.

A first round of up to four guarded bounds keeps every existential restriction, so the
classes keep what the restrictions prove of them. When that round gives no bound that
settles the types, a second round also guards each clause `⊓left ⊑ ∃R.F` of a Horn axiom
whose filler is a class or a conjunction of classes. Its witness is `∃R.F`, and the
witness run leaves these clauses out, so an individual with a known successor in `F` is
exempt and makes no other successor. Without this, a successor that the restriction
makes takes a pick, and a functional property merges it with a named successor that
took another. A refusal of memory inside a round ends that round and keeps the bounds
it made. `Stats::bounds_guarded` counts the guarded bounds of a certified answer.

The bounds of these two rounds take one pick of each right side for every element that
is not exempt, so they decline when such elements need different picks of one union. The
[assigned picks](#assigned-picks) of a third round answer for them.

#### Assigned picks

A third round runs when the first two leave no consistent bound or leave the types of an
individual apart, and once when the module of the open classes does not settle them. It
guards the existential restrictions as the second round does, with a filler of any form
and in the Horn clauses that the axioms outside Horn were read as. It differs from that
round as follows.

A universal restriction on the right of a clause moves to the left also when its filler
holds a disjunction under an existential restriction, and in a Horn axiom when its
filler holds a restriction that makes an element, so `A ⊑ ∀R.∃S.(B ⊔ C)` is the clause
`∃R⁻.A ⊑ ∃S.(B ⊔ C)` of the successor, which a known successor over `S` exempts. The one
existential restriction on the left whose filler holds a complement, a universal or an
at-most restriction is stated of the successor, so `∃R.(B ⊓ ∀S.C) ⊑ A` is the clause
`B ⊑ ∀R⁻.A ⊔ ∃S.¬C`. A disjunct `∃S.¬C` is not Horn. A pick strengthens it to `∃S.N`
for a fresh class `N` that the bound states disjoint from `C`, so `N` is below `¬C`. An
upper bound that reads the universal restriction on the left as `owl:Thing` makes every
element with a successor in `B` an `A`, and this pick does not.

Each restriction that makes an element, an existential or an at-least restriction or a
restriction to an individual, gets a class `S` in the witness run. `S` is below the
filler, in the form that a lower bound gives it, and below `∃R⁻.⊤`, and it occurs nowhere
else. The run therefore proves `S ⊑ W` only when every element of the filler with a
predecessor over `R` is in `W`. The element that the restriction makes is one, so in the
bound its filler stands beside the profile of `S`, and a range of `R` exempts the
successor as a class of the filler does. The classes `S` stay out of the bound, whose
restrictions each carry a profile already. Up to 65,536 restrictions get a class, and
past that a filler keeps the profile of the first two rounds. An individual without a
name takes the exemptions of the named classes it is asserted in.

A profile also holds the disjuncts that its classes rule out. A told disjointness of two
named classes rules a disjunct out for every element of one of them when the other is
the disjunct, a named conjunct of it, or above one in the witness run. A named individual
that is the value of a restriction `∃R.{a}` takes the disjuncts that the class `S` of
that restriction rules out, and none of its exemptions, since the restriction may have
no element. These readings choose among picks and exempt nothing.

The bound places each profile below the guard of one disjunct of each right side that
the profile is not exempt from, and it holds each guarded clause strengthened to each
disjunct that some profile chose, under the guard of that disjunct. Every element of
`M*` is then in a guard of each right side or exempt from it, so the bound is an upper
bound by the argument above, whatever the picks are. A profile takes the pick that its
hint names. Otherwise its right sides are taken in order. A right side takes a disjunct
that the pick of an earlier right side is below, which an element that took that pick
has already. Else it takes the disjunct that the bound's pick names among those that a
pick can strengthen to a Horn axiom and that the profile's classes do not rule out, so
the bounds of a round take those disjuncts in turn. Every other bound also sets aside
the disjuncts that a class above an earlier pick rules out, which fits two right sides
that apply to one element and misleads where the earlier one does not apply. Up to four
bounds are made this way. Up to eight more each read the classes that the bounds in hand
still add to a row or to the types of an individual, and prefer a disjunct that is below
none of them.

The bounds still decline when only reasoning over a functional property or an individual
rules a disjunct out for an element, when two successors of one at-least restriction
need different picks of one union, when a named individual has two or more successors
under a positive at-most restriction of two or more, and when an individual holds two
values of one enumerated data range. [Roadmap item 1745](../../ROADMAP.md) owns these
cases.

#### Open classes and the answer

Classes whose rows stay apart are settled by Tier D on a module. Let `G` be those
classes, `A` the assertions and keys of `O` with the inclusions of an enumeration in a
class, and `M` the bottom-locality module of `G` in `O \ A`. An inclusion `{a, b} ⊑ C`
states a type of its members as assertions do, and an equivalence `C ≡ {a, b}` keeps the
inclusion `C ⊑ {a, b}` in the terminology. In the disjoint union below the enumeration
is empty on the second part, where the inclusion then holds. The step requires a consistent upper bound, no axiom of `O`
that holds the top object property where a disjoint union can break it, and no individual
in `M`. It is the third layer of
[the coverage](#completeness-for-the-whole-ontology) applied to one module instead of
the whole terminology. In the disjoint union of a model `K` of `O` and a model of `M`
extended by empty names, with the individuals where `K` has them, an expression keeps on
each part the extension it has there, with every nominal empty on the second part. The
axioms of `M` hold no nominal and the axioms outside `M` are bottom-local, which no
locality rule bases on an inhabited nominal, so the union is a model of `O` that keeps
any element of `C` outside `D`. So `O(C) = M(C)` for each `C` of `G`, and a complete run
of Tier D on `M`, which holds no assertion, gives those rows.

The top object property relates every two elements of the union, so a restriction over
it reads across the two parts. An existential or an at-least restriction over it only
gains elements in the union, and a universal or an at-most restriction only loses them.
An axiom therefore still holds in the union when each such restriction stands where that
change is allowed: the first kind in a positive position and the second in a negative
one, counted through complements, the left of an inclusion and the qualifier of an
at-most restriction. An inclusion of a property in the top object property holds
everywhere, and a declaration of the property states nothing of an interpretation. An
axiom that holds the property in any other place, such as an equivalence,
a domain of the property or an inclusion of it in another property, keeps the step from
running. The bottom object property is empty in every interpretation and in their
union, so it sets no condition.

When the module does not settle the open classes, the round of
[assigned picks](#assigned-picks) runs once if it has not, and the module of the classes
that are then left is tried again. The bounds decline when that round closes no row.

The answer is a Horn run over the last lower bound with the named hierarchy of `M`
beside it. Every row and type it derives holds in `O`, the classes and individuals
outside `G` already had their exact rows, and each class of `G` gets the row of `M`. The
saturation keeps that run's state, so class descriptions and the realization read it as
they read any run, and the next classification starts again instead of patching it.

The bounds decline, and the fallback's answer stays, when a Horn run leaves an axiom
out, when no upper bound and no guarded bound is consistent and no lower bound is
inconsistent, when the
types of an individual stay apart, when the module of the open classes holds an
individual, when the module's run passes a bound of Tier D, when the rows read pass
268,435,456 entries, and when the memory limit refuses their state. They run beside the
fallback's state, so they hold no more than the larger of 1 GiB and the peak the run had
already reached, which keeps a run without a memory limit from growing past its attempt
of Tier D. With a deadline they take at most half of the time it leaves, so the modules'
pass of the fallback's answer keeps the rest. Cancellation ends the run. `Limits::bounds`, on by default, turns the step off and
keeps the fallback's answer. `Stats::bounds_runs` counts the component
runs started, `Stats::bounds_settled` the classes that the module's run settled, and
`Stats::bounds_certified` marks an answer that the bounds supplied. Such an answer has
`complete` true and keeps the flags of the fallback that preceded it, such as
`dl_counting_over` and `dl_over_budget`. Every buffer of the bounds, the rewritten
axioms and each component's saturation are admitted against the run's memory limit and
pool grant. The state of a component's saturation stays counted for as long as the
saturation lives, so the types read from it, the buffers beside it and the count of the
axioms outside EL are admitted beside it. The types of a bound are read first and its
rows are closed after its saturation is dropped, so the two are not held at once. The
reads of the common superclasses of a union count against the same bound on rows and
poll the deadline and cancellation as the other reads do.

Unions and enumerations whose disjuncts named individuals are split across, such as
`Person ⊑ Male ⊔ Female` with one asserted `Male` and one asserted `Female` under a
disjointness, have no consistent uniform pick, and the
[guarded upper bounds](#guarded-upper-bounds) answer for them.

### Classification with the assertions by default

Item 1279 makes `assertions` true the default of every surface. `ClassifyRequest::default()`
in Rust, `POST /$/ontology/{ds}/classify`, the `classify` operation of the Python, Node.js,
JVM and FFI bindings, `ontology classify` and a `classify` later in a chain read the
assertions the store or the file holds with the terminology, so an ontology with
individuals answers for the whole ontology by default. `assertions` false classifies the
terminology alone, as the default did before, and the CLI spells it `--no-assertions`,
while `--assertions` stays accepted and contradicts `--no-assertions`. ROBOT's `reason`,
`reduce` and `materialize` classify the document they read, whose assertions they
already took, and are unchanged.

Item 1279 originally used a retention shortcut. A default run first checked that every
assertion mapped to an axiom and that none had logical content. A kept terminology run at
the same commit could answer that check from its `assertion-not-read` entry and unmapped
triple count. Otherwise the run streamed assertions under the request's memory budget
until it found one with logical content or with no mapped axiom. When the check passed,
the run used the terminology-only kept saturation and reported
`classificationSource.producer.assertions` as false. A run with logical assertions
classified them and kept no saturation. [Item 590's outcome](#kept-classification-with-assertions-item-590)
describes the separate kept slots that replaced this shortcut.

A default run that writes its taxonomy refuses
any commit between the classification and the write, as a run with the assertions always
did, since that commit can add an assertion with logical content.

A classification cannot run a SWRL rule, and a lenient read maps a rule in RDF and its
atoms to assertions about anonymous individuals. The `rdf:first` and `rdf:rest` triples of
a rule's atom lists, typed `swrl:AtomList` or not, map to no axiom, so a rule with a body
or a head already left a classification incomplete. SWRL triples without a list, such as a
`swrl:Imp` or `swrl:Variable` typing alone, read as ordinary assertions, and a default run
over them answered complete while it ignored them. Every classification therefore counts
the triples of a rule as triples that map to no axiom, whatever its lists hold. That
includes a triple the read takes with the terminology, as it does when the ontology
declares a predicate in the SWRL namespace an annotation property, whose triples then map
to annotation assertions that a classification would drop as having no logical content.
The store finds those triples once for each kept ontology and keeps their count with the
first hundred of them, as many as a report lists, which the read of the ontology charges.
An ontology read from axioms, such as a functional-style file or the working ontology that
the `classify` step of a chained command reads, holds no triples. Its classification
counts the rule triples that the header's annotations and the axioms would write, from
the terms they hold and without writing them. A triple that several annotated axioms
write is counted once, as a graph holds it once. Each copy that a report keeps is charged
to the classification's memory budget before it is made. A triple
belongs to a rule when its predicate is in the SWRL namespace or it types its subject
with a SWRL class, such as `swrl:Imp`, `swrl:ClassAtom` or `swrl:Variable`. A
classification of an ontology with a rule answers incomplete, with every class
incomplete and a consistent verdict `unknown`, and a strict run refuses it, while an
inconsistency it finds stays `inconsistent`. The transformations of a chained command,
such as `reason` and `materialize`, keep the rule's triples in the document they write
and read its SWRL triples as assertions, and they count the atom lists as unmapped, which
roadmap item 1302 records.

The Ontology Workbench reads the kept classification for its tree, its frames and its
pages of a full taxonomy, so its explicit classification actions ask for `assertions`
false so their kept reads select the terminology-only result.

The cost was measured on an 8-vCPU, 16-GiB Boat worker with a release build of the change
and the server's query memory limits off, so these are approximate single-host numbers
that no benchmark report carries. Each run started a server, classified once cold and
once again at the same commit, and three rounds alternated the order of the two modes.
GO's release of 2026-07-26 holds no assertion with logical content, so a default run
answers as the kept run of the terminology. Its cold run took a median of 5.41 s against
5.50 s for `assertions` false, within the spread of the rounds, the repeat answered from
the kept result in about 2 ms either way, and the peak resident memory stayed at about
1.7 GB. GO with 400,000 individuals, each with one class assertion to a class chosen with
a fixed seed, answers `assertion-not-read` with `consistency` `unknown` for the terminology
alone. The default answers it complete and consistent in a median of 8.92 s cold against
5.86 s, a repeat takes about 3.1 s against 2 ms, since the run with the assertions is not
kept, and the peak resident memory rises from about 1.7 GB to about 2.5 GB. A store of
200,000 individuals with random class assertions and `part_of` links is inconsistent with
GO's axioms, which the default finds in a median of 8.74 s and the terminology alone
leaves `unknown`. The repeat cost and the higher memory of a store with logical
assertions are the price of the complete answer, and item 590 records recovering the
repeat cost by keeping such a run.

### Roadmap follow-ups

#### Incremental native DL classification

Item 753 delivers item 603's affected-module maintenance for axiom insertions and
deletions across both Horn and unrooted disjunctive runs. First, a run with the
Horn rules keeps its contexts both without individuals and with individuals,
keys, universal properties (`owl:topObjectProperty`) and data restrictions
(`HornFull` alongside datatype tables), reusing item 664's EL dependency
tracking (`ElDeps`, conditional worlds, key merges and real-parent chains via
inline `HornSt::real_parent` across static and dynamically created contexts)
and coordinating dataset assertion deltas with item 590's `KeptAssertions` and
item 589's durable and automatic `classify` jobs. This includes a run whose
Horn normalization gives the index no rule that can fire, such as a pair of
inverse properties beside OWL 2 EL axioms in ChEBI, which the EL rules then
saturate. Horn runs that combine both a datatype table and a universal data
property still start again after edits. Second, an unrooted run of the
disjunctive rules keeps its contexts under both `Expansion::Cautious` and
`Expansion::Eager`, with or without counting
and across `tierd_data` data attempts when an edit is tier-neutral and leaves
the counting and data-attempt tables unchanged. Both tiers keep their contexts,
the contexts of conjunctions or tests, and for the disjunctive rules the table
of clauses that contexts sent one another. Runs that still start again after an
edit are rooted runs (`d.root.is_some()`), runs whose counting tables,
data-attempt tables or non-expression-keyed property tables change, runs whose
universal-role broadcast facts lose all grounded supports, and runs that start
again without counting after a passed counting bound (tracked for bound parity
in item 953). The bound of an unrooted disjunctive run is counted across kept
runs as described below.

A run with changes holds the last index until the new one is built and compares
the two by expression. An expression is changed when its successor, its told
superexpressions, its conjunctions, its negative existential restrictions or
its disjointness sets differ, when a Horn flag on it or on a universal's filler
differs, and for the disjunctive rules when a clause with the expression in its
body exists in only one index or its hypothetical successor, its successor's
core or its rank in the order of atoms differs. A context is cleared when it
holds a changed expression. For the Horn rules its subsumers are what it holds,
together with item 664's conditional worlds, nominal and same-individual links,
forward successors into singular or nominal contexts, `HornSt::real_parent`
chains across static and dynamic contexts, and key-merge dependencies; dynamic
context indices in `ElDeps`, `World::build_dep` and `HornSt::real_parent` shift
in place during rebase without per-context atomic allocation. For the
disjunctive rules they are its units, its markers, its pending queue and every
literal of every clause its store took (including equality and inequality terms
and clauses a later one subsumed), since each premise of an inference is one of
these and the rules read the index by the atoms and successor terms of their
premises. The run also clears every source of a backward link into a cleared
context and every predecessor that registered with one, since a predecessor
holds what its successors sent back, and the class of a cleared test that had
held. Kept contexts drop the cleared ones from their predecessors, which
register again and are answered again. The tables that no expression keys—the
property hierarchy, chains, ranges, inverses, Horn backward-counting role sets
(`counts_back`), and Tier D counting tables (`base`, `order`, `quals`,
`atmosts`, `lazy`, `rdis`, `carry`, self-loop and inequality tables, blockers,
witnesses)—must be equal on the properties and rules of the last index, or the
run starts again.

The fresh classes of a normalization are named by scope, so that a later run over the
same interner gives the same axiom, unfolded universal or hypothetical successor the
same classes. The interner keeps a copy of each axiom outside OWL 2 EL as the key of its
scope, which the retained bytes count. The scope of an unfolding is the universal or the
negative existential restriction it unfolds, since two restrictions over different
properties can share a filler. The Horn rules unfold every universal of the interner
over a property that chains reach, and the unfolding makes universals over its fresh
classes that a run does not unfold again. The interner marks those, so that a later run
over it does not unfold them either, and a normalization that names one removes the
mark. Without the mark each run gave them new classes and cleared every context that
held one, which was about half the contexts of the Gene Ontology after any edit.

A kept run of the Horn rules leaves each kept context as a run that starts again would.
A kept run of the disjunctive rules does not. Its fresh classes have other ids and so
another order, and a kept successor holds the markers that cleared predecessors sent,
with the clauses they gave. Its answer is still that of a run that starts again. Each
kept clause follows from the edited ontology with its context's core, by the argument
above, and a marker is a tautology, so the context structure is sound for the edited
ontology in the sense of Definition 6 of Bate and others. The saturation then closes
every context under the rules. Theorem 9 of that paper gives completeness for every
context structure to which no rule applies, and the paper notes that the claim does not
depend on the expansion strategy that built the structure. The tests of candidate
subsumers are refutations in contexts of their own, and each run computes the
candidates of every class again, so a kept test answers at once.

A run starts again with a new interner in these cases, which is the safe full rebuild.
The change is to an axiom other than a class axiom or a domain over classes,
intersections, unions, complements and object restrictions, while axioms outside OWL 2
EL are in play. The rules that the edited ontology needs differ from the last run's, or
the options that select rules do. The tables that no expression keys differ. The run
keeps more than twice the expressions, the conjunctions or tests, or the clauses of the
table that the last full run had, plus 4,096. A kept run that stops on its memory budget
also starts again in full before a lower tier takes over, since the last index and the
contexts that nothing reaches count against the budget of a kept run alone. A run kept
by the OWL 2 EL rules does the same, with or without `Limits::el_only`, and the run in
full draws first on what the pool granted the kept attempt (item 1263). Before the
comparison the run admits both indexes, the kept contexts, the clause table and the
marks and queue of the invalidation against that budget. A run that
its deadline or a cancellation stops leaves a classifier whose next run starts again.

A run of the disjunctive rules that neither counts nor is rooted has a bound on the
conclusions it derives, past which it ends and the Horn rules answer (item 990). A kept
run counts the conclusions of every run since the last one that started again together
with its own, and the conclusions of contexts that removed axioms left behind still
count. A kept run that passes the bound starts again in full, as it does past its memory
budget, and the caller gets the answer of that run, whose count starts from its own
conclusions. The sum stands for what a run that starts again over the edited axioms
would derive, but it does not bound it, since that run derives its redundant conclusions
in another order. On one thread with a bound of 6, a run over five axioms with two unions
derives 4 conclusions and the kept run after three more axioms 2, so it answers in full,
while a run that starts again over the eight axioms derives 13 and the Horn rules answer.
A kept and a fresh run therefore agree on whether the Horn rules answer only when their
counts fall on the same side of the bound, which item 1010 follows. The attempts measured
on real ontologies either finish far within the bound or run far past it, and a schedule
already decides the outcome of a fresh run on several threads near the bound. A run past
the bound costs one run that starts again, so a long sequence of edits that each derive
much starts again once in a while.

Unrooted counting runs apply the same carried-work rule to `Limits::dl_work`, including
the work charged for counting rules. A kept counted run that crosses the bound retries
in full with counting. Only after the full retry crosses the bound does the uncounted
fallback determine the answer and set `Stats::dl_counting_over`. A kept counted run that
finishes within the bound returns the counted result. A fresh run over the same edit
can cross the bound and report excluded counting axioms, lower completeness and a
different taxonomy. Item 953 tracks equal fallback decisions across schedules.

`tests/dl_incremental.rs` uses fresh classification as the oracle for subsumptions,
taxonomy, unsatisfiable classes, consistency, completeness and the axioms left out on
1, 4 and 8 threads. It covers fixed edits that
take away the last support of a subsumption, of a test that held and of a clause that a
successor sent back, Horn runs with individuals, assertion edits, keys, universal
properties and data restrictions, unrooted counting runs under both `Cautious` and
`Eager` expansion, `tierd_data` data attempts under default counting and eager
expansion, clean rooted fallback without stale answers, random and seeded multi-step
oracle sequences across Horn-with-individuals and counting cautious/eager ontologies,
removals and returns of axioms over the 640 fixtures of item 603 and the
generated ontologies of item 897, the ORE files that `SPARKLES_ORE_DIR` names, a memory
budget that only a kept run passes, with and without a large data value, and the bound
on kept state. On one thread it compares counted work around the bound with cautious and
eager expansion. It checks the full retry when the carried count crosses the bound and
the counted answer when the kept run finishes while a fresh run crosses it. It also
checks refusals and recovery after cancellation, an expired deadline and a one-byte
memory cap. Unit tests stop after checking Tier D rule tables, building clause keys and
walking clause differences, and verify that the next run rebuilds with the fresh
answer. In `sparkles`, `handles::ontology::kept::assertions_tests` covers assertion
retention with Horn individuals, keys, universal properties and data restrictions,
and with eager counting. A durable item 589 job test checks Horn reuse and fresh parity
when an assertion edit changes the published taxonomy. `tests/dl_attempt.rs` checks on
one thread, whose order fixes the counts, that a kept run past the bound of item 990 starts again in full and answers
in full when a run that starts again keeps the bound, and that a kept and a fresh run
over the ontology of the test give the same answer, with or without the Horn
rules' fallback, at every bound from one conclusion to past what both derive.
`examples/incremental_classify.rs` times kept runs after single-axiom edits against the
fresh removal median, with options for `--abox`, `--counting` and `--eager`. It compares taxonomies and
excluded axioms after removals against fresh classification and taxonomies after returns
against the initial cold result.

A kept OWL 2 EL run whose edit the normalized axioms cover patches them and its index in
place (items 1254 and 1365). It patches the taxonomy of the last run for the classes whose
subsumers changed and their former direct children, and it keeps and patches the coverage
of a run that leaves axioms out (item 955). Kept Horn and disjunctive runs still normalize
every axiom and build their index and taxonomy again, so their edits save the saturation
of the kept contexts and not those steps. The memory tradeoff is the last index beside the
new one during the comparison, the copies of the axioms outside OWL 2 EL, the retained
`ElDeps` records for Horn-with-individuals runs, the retained taxonomy and coverage
tables, and the expressions, tests and clauses that nothing reaches until the run starts
again.

The coverage of a run that leaves axioms out decides which classes keep their complete
answer from the bottom-locality modules of the classes, and the cold pass stops after
1,024 steps for each axiom of the input, past which every class it has not proved clean
is incomplete. The retained coverage gives the answer of the cold pass only while it
holds a bound on the cold pass's work that the pass stays under in every order of its
lists, since the order of the held axioms is the order of a hash table. A clean class
pops the same entities in every order, so its extension's trigger edges bound it, and
each entity it finds clean holds the same share for its own class, which a later pass
extends once the class that covered it is no longer clean. A dirty class stops at the
first left-out axiom, or the first class that the pass found dirty at an earlier turn,
that its extension meets, which depends on the order. When the class's own trigger list
holds an axiom outside the base module that is not local for the base and the class
alone and is left out or names such a dirty class, the cold extension stops inside the
scan of that list, and the list's length is the share. The retained pass counts each
axiom of that list and each entity that it reads there as a step, which asks the
caller's stop. It reads the alternatives that make an axiom non-local before the
signature, so the operands of a wide conjunction on the left each stop at the first
operand that neither the base nor the class holds. A class among many operands of
`DisjointClasses` or `EquivalentClasses` still reads the alternatives before its own,
as its extension reads the axiom's signature. Any other dirty class extends
past the left-out axioms and earlier dirty classes without taking them, so that it pops
every entity the cold extension can pop before it stops, and those trigger edges are the
share. A dirty class whose turn comes later stops nothing, since the cold pass has not
marked it at the turn of the class it extends. The class order follows the taxonomy, so
an edit can move a dirty class later or take it out of the order, as removing the
declaration of a class that is also a property does. A patch therefore extends again
each dirty class that a dirty class before it in the last order no longer precedes. On
the 48 EL-only Gene Ontology edits of the measurement below, no patch extended a class
again for this reason. Before, each dirty class was charged every
trigger edge of the index, which passed the budget on the Gene Ontology after about 1,250
of its 18,605 dirty classes, so its coverage was never kept and each edit ran the cold
pass after a retained build that failed. An edit takes the shares of the entities it
resets out of the bound before it extends their classes again, so the class shares of
the bound follow the ontology instead of growing with each edit. The part of the bound
for the base passes grows with each added axiom, and a removal takes nothing out of it,
so a long run of additions and removals can pass the budget and fall back to the cold
pass. An edit that cannot keep the clean classes,
as the next paragraph describes, extends every class again in class order on the retained
index once its affected entities pass a quarter of the entities.

Bottom-locality modules only grow with the ontology, so an edit that moves in one
direction keeps every clean class (item 955). An edit that only removes axioms and
toggles no exclusion leaves each clean class clean, and the share of a clean entity still
bounds its cold extension, whose entities and trigger lists only shrink. An edit that only
adds axioms none of whose triggers is in the base or clean, and that toggles no exclusion,
leaves every clean extension as it was. A clean extension holds only base and clean
entities, so each added axiom stays local for it, and the trigger lists it pops do not
grow. Such an edit leaves each dirty class dirty but may lengthen its cold extension, so
the dirty classes are extended again. In both cases the patch walks the whole affected
closure, keeps the status and share of every affected clean entity, and resets and
extends only the affected dirty classes, most of which the seed list decides. The quarter
cap applies only to the other edits, which are mixed edits, edits that toggle an
exclusion, and additions with a base or clean trigger. Those cannot keep the clean classes
by this argument, because a conjunction on the left side of an added axiom can join two
clean extensions into one that reaches a left-out axiom.
`retained_coverage_narrowed_patches_match_cold_passes` checks the bound and the
incomplete classes against cold passes over shuffled lists after hundreds of patches of
random ontologies, of which more than 150 keep the clean classes, and
`coverage_is_kept_past_the_bound_of_every_trigger_edge` counts the steps of its chain that
keep them.

A development measurement repeated the 48 EL-only GO edits on a shared host with one
thread, so its times are approximate. Of the 48 kept runs, 37 kept the clean classes and
11 did not, and only 6 of those 11 reached more than a quarter of the entities and
extended every class again, at 1.1 to 1.6 s each, against 26 of 48 before. The other
coverage passes took 4 to 16 ms for 22 runs, 103 to 140 ms for 17 runs and 207 to 837 ms
for 3. The narrowed passes walk the whole affected closure and extend thousands of dirty
classes again. The medians of the kept runs were 142 ms after a removal and 133 ms after
a return, against 1,832 ms for a fresh run. A second run of the same edits with
`incremental_classify --check` matched a fresh classifier's taxonomy, completeness and
incomplete classes after every kept run. The six that still extend every class are
additions whose triggers are clean, among them `EquivalentClasses` definitions with a
clean genus.

In a development measurement on the Gene Ontology with one thread and EL-only
classification, the seed list decides 17,027 of the 18,605 dirty classes, the bound is
59.3 million of a budget of 138.2 million steps, and the retained build takes 41.7
million steps where the cold pass takes 39.1 million. That count of the retained build
predates the steps for the axioms and entities that the seed list's scan reads. Before the narrowing below, of 48
kept runs after single class-axiom removals and returns, 22 extended a few classes, with a coverage pass of 9 to
39 ms and the whole run near 30 ms. The other 26 reached more than a quarter of the
entities through the dense told and `part_of` structure, including plain `SubClassOf`
edits between named classes, and extended every class again at about the cost of the
cold pass. The retained coverage costs memory. The estimate of a classifier that covers
each run as it ends, the library's default, rose from 122 MB to 209 MB after the cold
run, since the cold run now keeps the coverage that it built and dropped before, together
with 8 bytes for each entity for its share and 4 for its turn, while the cold run's peak
stayed near 208 MB. The server's dataset slots cover a classification after the run and
keep no retained coverage, so their estimates did not change.
`retained_coverage_bound_covers_every_cold_order` checks the bound against cold passes
over shuffled axiom lists and changed class orders after each build and patch of random
ontologies. `coverage_shares_follow_a_dirty_class_that_moves_later` and
`coverage_shares_follow_a_dirty_class_that_leaves_the_class_order` move a dirty class
later in the class order and remove its declaration.
`coverage_is_kept_past_the_bound_of_every_trigger_edge` checks the kept answer after each
edit of a chain whose dirty classes passed the old bound against a fresh classification
whose coverage is the cold pass, and checks the bound against cold passes over shuffled
held axioms in the class order of each run.

Approximate development measurements on Boat worker `bx_z8s55a5v` (`crates` tree
`325f4dfd`, with 120 matching removals and 120 matching returns) are
recorded in the [benchmark report](../../benchmarks/el-classification/RESULTS.md#incremental-native-dl-classification).
On the 11,517-axiom Horn workload with 1,500 individuals, keys, universal
properties and data restrictions, kept single-axiom edits run 24.3× to 26.7×
faster than the fresh removal median on one thread and 9.25× to 10.3× faster
on four threads, with retained classifier memory within 0.02% of cold. On the
unrooted counting ALCHIQ workload, kept edits run 2.16× to 5.74× faster across
cautious and eager expansion on one and four threads. The classifier's peak grows
by 6,995 bytes with cautious expansion and 1,035 bytes with eager expansion. The
`tierd_data` counting workload runs 1.84× to 2.85× faster and rebuilds after the
sampled data-restriction edit.

Item 1725 repeats the generated workloads on Atlas. All 150 removals and 150
returns match their reference classifications, including exact taxonomy,
consistency and coverage. The 12 primary configurations reuse state on 232 of
240 edit operations. The measured removal speedup against fresh classification
is 12.03–39.04× for Horn, 3.24–4.96× for ALCHIQ and 2.45–3.24× for Tier D by
pooled medians. The largest increase in median retained classifier memory is
under 0.34%. The Tier D
edit peak rises from 5.15 MiB to 6.45 MiB during index comparison. Same-tier
ALCHIQ rebuilds spend 10.3–11.4% longer in classification than matched fresh
removals. The [Atlas report](../../benchmarks/el-classification/RESULTS.md#atlas-confirmation)
records first-edit results, process resident memory and observed round ranges.

Item 793 qualifies OWL 2 EL incremental classification against ELK 0.6.0 across
all 300 pinned cases (298 ORE 2015 EL files, GO 2026-07-26 and ChEBI lite 256).
All 5,400 strict comparisons across kept Sparkles, fresh Sparkles, kept ELK and
fresh ELK passed with zero issues, with 600 of 600 Sparkles edit and restore
phases staying incremental and 600 of 600 ELK phases observing incremental
taxonomy cleaning. On Atlas across ten roster cases and ten-edit GO and ChEBI
lite series at one and four P-cores, Sparkles leads ELK on cold and fresh
classification on every ontology (1.9× to 81×), leads on both synthetic
insertion ORE cases (1.9× to 8.6×) and avoids ELK's 20.1 s one-thread removal
spike on `ore_ont_3524`, while ELK leads on warm end-to-end kept edits of large
ontologies (1.53–6.57× on large ORE restores and 1.86–8.07× on `--no-coverage`
GO and ChEBI lite later removals) because Sparkles still pays full index and
taxonomy work and recomputes STAR-module coverage on eligible partial
classifications when `coverage` is enabled (estimated at 798/779 ms on GO and
955/985 ms on ChEBI lite at one and four threads from comparing the separate
coverage-on and coverage-off ten-edit cohorts). The
[ELK incremental report](../../benchmarks/el-classification/RESULTS.md#incremental-classification-against-elk-item-793)
records the full matrix and memory figures, and items 954, 955 and 1365 track
the remaining index, taxonomy, first-edit and coverage costs.

Earlier laptop
development measurements on ORE 2015 DL files, Gene Ontology and ChEBI lite
follow below.

The figures below are earlier development measurements on a laptop that ran other work, with
`examples/incremental_classify.rs`, and are not benchmark-host results. Each file takes
20 removals of one class axiom, each followed by its return, and the time of a kept run
after a removal is compared with a classifier that starts again over the same axioms,
both as medians. The taxonomies are equal after every run.

| Ontology | Rules | Four threads, kept against full | One thread, kept against full |
|---|---|---|---|
| `ore_ont_12141`, 440 contexts | Disjunctive | 6.4 against 42.8 ms | 3.9 against 91.8 ms |
| `ore_ont_6485`, 215 contexts | Disjunctive | 0.67 against 3.5 ms | 0.64 against 8.5 ms |
| Five other ORE 2015 DL files | Disjunctive | 1.2 to 2.4 times faster | 1.1 to 2.0 times faster |
| Eleven ORE 2015 DL files | Horn | 1.1 to 2.0 times faster | 1.1 to 2.3 times faster |
| Gene Ontology, 54,692 contexts | Horn | 143 against 219 ms | 147 against 540 ms |
| ChEBI lite, 238,151 contexts | Horn, no rule fires | 530 against 981 ms | 743 against 1,921 ms |

The median edit clears one to three contexts on the two large files and on most of the
ORE files. On the Gene Ontology a kept run saturates in 0.4 ms where a full run takes
120 ms on four threads, and spends 93 ms on the normalization, the index and the
comparison against 52 ms in a full run, and 30 ms on the taxonomy in both. An edit that
clears most contexts therefore costs more than a run that starts again: the removal
that clears 331 of the 440 contexts of `ore_ont_12141` takes 94 ms on one thread, where
the full runs take 80 to 95 ms. Item 954 follows the cost of the comparison. In that earlier build, a counting
run of `ore_ont_6485` kept nothing and took the time of a full run; item 753's
unrooted counting maintenance now keeps contexts across edits that leave the
counting tables unchanged.

The comparison asks the run's deadline and cancellation after a share of the lists that
it reads, rather than after a number of expressions, so that a few long lists do not
stretch the time between two asks (item 954). It compares a list longer than 4,096
entries in parts of that length with an ask between two parts. It sorts the numbers of an
expression's disjointness sets before it compares them, and that sort of one list runs
between two asks, which matters only for a class in a great many disjointness axioms.
The invalidation asks after each subsumer and link that it reads. A later development measurement on a shared host split the index
stage of a kept Horn run of the Gene Ontology on one thread. The normalization and the
build of the index, which a full run also does, take about 80% of the stage. The steps
between the build and the invalidation, which compare the role tables and the indexes and
measure the new index, take 17 to 24 ms. The invalidation reads 954,000 subsumers in
77,754 contexts in 13 to 16 ms before its closure, and its last pass, which drops the
links of the cleared contexts from the others, takes 8 to 32 ms. No single-axiom edit
cleared more than 11,022 contexts. A run that starts again after the comparison builds
its index a second time, about 130 ms there, to save at most the last pass, so the run
keeps going. A lookup of the changed expressions in each context's subsumers would not
help, since reading each context is the cost.

The retained state after the 20 edits is within 3% of the state after the first run,
151 against 147 MB for the Gene Ontology and 653 against 636 MB for ChEBI lite. The
peak of a kept run on four threads is 1.3 to 1.45 times that of the first run, 212
against 147 MB for the Gene Ontology and 863 against 651 MB for ChEBI lite, since the
run holds the last index and the chunks of the parallel normalization at once.

Item 590 delivered assertion retention, item 664 delivered EL individual, merge, key and
world invalidation, and item 589 delivered durable automatic scheduling after item 339.
Item 753 coordinates all three with native DL incremental reuse across Horn runs with
individuals, keys, universal properties and data restrictions and across unrooted
cautious and eager disjunctive runs.

A completed incremental run must equal a fresh full run at the same revision and
options in subsumptions, equivalence groups, direct taxonomy edges, unsatisfiable
classes, consistency, completeness and excluded-axiom reports. Partial results remain
sound and preserve the existing incomplete-class and unknown-consistency contract.
Retained state, invalidation scratch space and replacement state count against the
applicable memory budgets. Deadlines and cancellation must preserve safe recovery and
truthful completeness. Reuse must match the source history and producer options, and
publication must preserve revision identity and reject stale writes.

Acceptance compares fixed and randomized insertion and deletion histories with fresh
full runs after every edit, plus reference checks on supported fragments. Cover lost
supports, equivalence and unsatisfiability changes, consistency changes, global effects,
tier transitions and full fallback, together with memory stops, cancellation, deadlines,
interrupted-run recovery and concurrent source changes. Bounded runs may stop at
different points but must remain sound and report completeness truthfully.

Measure cold classification, fresh full runs and retained small insertions and deletions
on identified Horn and disjunctive workloads with checked answers. Include normalization,
invalidation and taxonomy costs, fallback edits, retained bytes and peak memory.
Acceptance requires a measured benefit for localized edits and a documented memory
tradeoff. Existing full-classification gates still apply, and accepted slowdowns get a
roadmap follow-up. This does not promise cheap updates for arbitrary OWL 2 DL.

### Partial answers from every tier (item 714)

`Limits::partial` and `ClassifyRequest::partial` now apply to EL (`Plain` and `Full`)
and Horn (`Horn` and `HornFull`) classifications alongside Tier D across the library,
HTTP, CLI and language bindings, while `Saturation::saturate`, DL queries and ROBOT
commands remain non-partial. When a deadline, cancellation or memory budget stops an EL
or Horn run after saturation begins, the classifier records interrupted activations on
`State::interrupted` inside `Run::process`'s existing partial epilogue without adding
branches to the non-partial hot loops, bounds `Run::flush_links` uniformly and stops
`horn_rules::flush` promptly on `sends.stop`. A unified two-pass flat-CSR and compact
bitset dependency recorder (`classify::partial::record`) handles EL, Horn and Tier D
stops with strict pre-allocation admission against `max_memory` and `charge`, a
zero-allocation inconsistency pass over `owl:Thing`, individuals and real contexts, exact
Phase 1 and Phase 2 backward reachability, Phase 3 partial world retention and a
zero-scratch conservative fallback when admission fails. Before admitting retained state
and building a partial EL or Horn taxonomy, the classifier frees conjunction contexts,
pending to-do buffers and non-subsumer tables and sets `partial_over` on memory refusal
so a Horn run preserves its tier rather than silently downgrading to EL.
