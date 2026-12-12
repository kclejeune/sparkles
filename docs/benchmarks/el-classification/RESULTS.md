---
description: Published OWL 2 EL and DL classification results comparing Sparkles taxonomy agreement, coverage, runtime and memory against ELK and peer reasoners.
---

# OWL 2 EL and native DL classification results

This report is a manual import of the retained run records and includes
working measurements where noted. Read the [methodology](README.md) with
each result, and consult [Run environment and provenance](#run-environment-and-provenance)
for host specifications, Boat worker identifiers, commit and tree hashes,
toolchains and input or binary SHA-256 digests. Switch names and comparison
arms before item 1430 describe their recorded builds. The current classifier
selects its execution tier and bounded attempts from the input.

## Result index

- [ELK comparison](#against-elk), [Phase 8 held-out and final DL parity](#ore-2015-dl-held-out-and-final-set-item-603-phase-8) and [Horn bounds 1745](#horn-bounds-on-the-ore-2015-dl-held-out-and-final-set).
- [Rooted default 823](#rooted-classification-by-default), [counting default 896](#counting-by-default-on-ore-2015-dl-development-files), [data attempts 1386](#data-attempts-in-counting-classification) and [recovered bounds 1220](#recovered-bounds-after-repaired-selection).
- [Rooted pruning 1435](#pre-derivation-subsumption-pruning-in-rooted-runs), [universal probes 1500](#universal-property-cases-in-rooted-classification), [redundancy reductions 1284](#rooted-redundancy-elision-and-pure-top-universals-on-development-files) and [Horn subsumers 1620](#subsumers-in-the-horn-rules-with-individuals).
- [Incremental DL 753](#incremental-native-dl-classification), [incremental EL against ELK 793](#incremental-classification-against-elk-item-793), [kept assertions 590](#kept-classification-with-assertions), [restart reload 1495](#kept-classification-reload-after-a-restart) and [incremental EL 1365](#incremental-el-index-and-assertion-edits-item-1365).
- [Layout and timing 722, 1224 and 1288](#page-aligned-hot-sections-and-four-element-list-checks) and [run environment and provenance](#run-environment-and-provenance).

## Checked finite models on the rooted wine ablations

On wally, the release `el_classify` example used an explicit work allowance
of 524,288 on the two item 1705 ablations. One and four threads with cautious
and eager expansion produced the same taxonomy bytes and certificate counts.
The search reached its allowance in every configuration. The ordinary classifier
then returned its partial taxonomy and reported consistency as unknown.

| Ablated input | Checked models | Excluded axioms | Missing direct edges | Extra direct edges |
|---|---:|---:|---:|---:|
| `ore_ont_9890` | 5 | 87 | 25 | 11 |
| `ore_ont_13545` | 16 | 61 | 25 | 11 |

HermiT 1.4.5.519 and Konclude 0.7.0-1138 independently produced the same
reference taxonomy for each input. Reference and native taxonomies agree on
signature, equivalence nodes and unsatisfiable classes. Each partial taxonomy
misses 72 subclass pairs after transitive closure. The release executable had
SHA-256 `92f546cfaaf4b1e2ff4715d697fc491ff4257d66a16bc28119e58e41f3af5e7a`.
The ablated input digests were `5ba013ac17cf83868fcf5efcd214aa71b359a3a0012de3d8f10b6a9c1f2ab349`
for `9890` and `7347c22705ae9d5e8254d84d005ceaa59512f36ef7e26d37442b8cc7df5e3a28`
for `13545`.

Compared with `219887967`, all 1,386 fixture taxonomies kept identical bytes,
coverage counts, consistency and completion status in all four configurations.
The historical 1,364-fixture subset retained its 1,332 completions per
configuration. The [F24 checker outcome](../../specs/F24-owl-classification/SPEC.md#checked-finite-models-for-counted-frontiers)
identifies the outstanding queries.

## ORE 2015 DL held-out and final set (item 603 Phase 8)

The sweep recorded all 384 inputs from `ore2015_sample.zip` on a Boat worker
using a release `el_classify` build. Sparkles used four threads and default
settings. Each reference received the original functional-style input. Konclude
used one worker thread and its converted direct hierarchy was transitively
reduced. The strict comparison checks equivalence and the named-class hierarchy
and treats an absent class as a difference. The sweep records consistency
independently. Boat timings are approximate development-run measurements. Intel
speed acceptance requires a separate run on a quiet benchmark host.

| Split | Inputs | Complete | Partial | Sparkles timeout | Parse rejected | Inconsistent | Konclude exact | HermiT exact | HermiT timeouts | HermiT errors |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Held-out | 197 | 126 | 70 | 1 | 0 | 3 | 126/126 | 120/120 | 4 | 2 |
| Final | 187 | 123 | 62 | 0 | 2 | 4 | 123/123 | 116/116 | 3 | 4 |
| Combined | 384 | 249 | 132 | 1 | 2 | 7 | 249/249 | 236/236 | 7 | 6 |

The reference columns count comparisons on complete Sparkles results. There
were zero soundness mismatches in those comparisons. Both final parse rejects
contain invalid IRIs. Inconsistency is a separate status and can overlap
partial coverage. The EL regression check returned complete results for
298 ORE EL ontologies, GO and ChEBI lite. All 300 taxonomies were byte-identical
to the Batch 87 baseline, and
all compared status fields matched.

| Split | Stratum | Inputs | Parsable | Complete | Partial | Files with open classes | Open classes | Inconsistent | Konclude exact | HermiT exact |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Held-out | `dl` | 5 | 5 | 3 | 2 | 2 | 110,736 | 0 | 3 | 3 |
| Held-out | `dl-i` | 10 | 10 | 6 | 4 | 4 | 40,793 | 0 | 6 | 6 |
| Held-out | `dl-o` | 4 | 4 | 0 | 4 | 4 | 392 | 0 | 0 | 0 |
| Held-out | `dl-oiq` | 43 | 43 | 0 | 43 | 41 | 332,663 | 1 | 0 | 0 |
| Held-out | `dl-q` | 27 | 27 | 11 | 16 | 14 | 83,314 | 2 | 11 | 11 |
| Held-out | `el` | 36 | 36 | 36 | 0 | 0 | 0 | 0 | 36 | 36 |
| Held-out | `horn` | 72 | 71 | 70 | 1 | 1 | 9,311 | 0 | 70 | 64 |
| Final | `dl` | 5 | 5 | 5 | 0 | 0 | 0 | 0 | 5 | 4 |
| Final | `dl-i` | 8 | 8 | 6 | 2 | 2 | 16,257 | 0 | 6 | 6 |
| Final | `dl-o` | 3 | 3 | 0 | 3 | 3 | 353 | 0 | 0 | 0 |
| Final | `dl-oiq` | 41 | 40 | 1 | 39 | 37 | 416,651 | 1 | 1 | 1 |
| Final | `dl-q` | 25 | 25 | 7 | 18 | 15 | 183,756 | 3 | 7 | 6 |
| Final | `el` | 34 | 34 | 34 | 0 | 0 | 0 | 0 | 34 | 33 |
| Final | `horn` | 71 | 70 | 70 | 0 | 0 | 0 | 0 | 70 | 66 |

The `dl-oiq` stratum accounts for 82 partial results and 749,314 open
classes across the two splits. The `dl-q` stratum accounts for 34 partial
results and 267,070 open classes. Open classes are summed per input. Partial
results disclose omitted axioms or unresolved classes, so agreement on the
complete cases establishes the sampled parity result. Item 603 still tracks
the residual coverage, proof obligations and Intel timing requirements.
See the [classification spec](../../specs/F24-owl-classification/SPEC.md#outcome).

## Horn bounds on the ORE 2015 DL held-out and final set

The [Horn bounds](../../specs/F24-owl-classification/SPEC.md#horn-bounds-after-a-fallback)
settle an ontology after a bounded run of Tier D falls back. On `forge` the release
`el_classify` example classified the 384 held-out and final inputs at four threads with
default settings and a 180-second limit, one input at a time. The Phase 8 table above
keeps its own figures, which a sweep with both references replaces.

| Build | Complete | Partial | Timeout | Settled by the bounds | With a module's rows | Inconsistent among them |
|---|---:|---:|---:|---:|---:|---:|
| `dc71e3d44`, without the bounds | 266 | 117 | 1 | 0 | 0 | 0 |
| `d47b5392f` with the bounds | 322 | 61 | 1 | 55 | 21 | 2 |
| `464ea5551` with the guarded bounds | 335 | 48 | 1 | 68 | 25 | 2 |
| `18225ae6e` with the assigned picks and the lemmas | 345 | 38 | 1 | 78 | 27 | 3 |

No input that was complete lost its answer, and the 320 inputs that the first build of
the bounds completed keep their taxonomy and realization bytes. `ore_ont_1853` completes
in Tier D itself. The 49 inputs whose bounds decline take 198 s in total against 150 s
without the bounds.

The [guarded upper bounds](../../specs/F24-owl-classification/SPEC.md#guarded-upper-bounds)
settle 13 more inputs, 12 of them with a guarded bound and `ore_ont_6999` with a pick of
a data restriction and a module's rows. The 322 inputs that were complete keep their
taxonomy and realization bytes, and the 13 give the same bytes at one and four threads
under both expansion strategies. The base of the comparison is the build of `464ea5551`
on the same host in the same session. The 36 inputs whose bounds still decline take
182 s in total against 159 s, and the whole sweep 858 s against 810 s.

The [assigned picks](../../specs/F24-owl-classification/SPEC.md#assigned-picks), the
lemmas of the lower bound and the wider reading of the module step settle 10 more
inputs, one of them inconsistent and three with a module's rows. The 335 inputs that
were complete keep their taxonomy and realization bytes, and the 10 give the same bytes
at one and four threads under both expansion strategies. The base of the comparison is
the sweep of `18225ae6e` on the same host earlier the same day, so the times of the two
are not a timing comparison. The 26 inputs whose bounds still decline take 192 s in
total against 157 s, and the whole sweep 904 s against 858 s, which roadmap item 1745
carries.

Konclude 0.7.0-1138 classified and realized the 55 settled inputs and `ore_ont_1853` on
`atlas` with one worker. The taxonomy check is the strict comparison of the Phase 8 sweep
on Konclude's reduced hierarchy, and the realization check compares the named types of
every individual and requires the same individuals. The second run compares the 13
inputs that the guarded bounds settle and the 10 that the assigned picks settle.

| Check | Inputs | Agree |
|---|---:|---:|
| Taxonomy | 56 | 56 |
| Consistency | 56 | 56 |
| Named types of individuals | 56 | 55 |
| Taxonomy, guarded and assigned bounds | 23 | 23 |
| Consistency, guarded and assigned bounds | 23 | 23 |
| Named types of individuals, guarded and assigned bounds | 23 | 23 |

The 55 settled inputs hold 327,439 classes and 124,284 individuals. Both reasoners find
`ore_ont_12174` and `ore_ont_5753` inconsistent. On `ore_ont_10929` Konclude writes only
`owl:Thing` for 1,817 individuals that have an asserted class. Sparkles answers every
type Konclude gives and 3,633 more, of which 1,817 are asserted and 1,816 follow from an
asserted class and an asserted property value through one definition. The converter of
`konclude.py` rejects an input with anonymous individuals, so the realization of 31
inputs was converted from Konclude's output alone, without the input's declarations.
The 23 inputs of the second run hold 301,499 classes and 34,595 individuals with 263,102
named types, and both reasoners find `ore_ont_13219` inconsistent. Konclude ends with a
segmentation fault on `ore_ont_10860`, which stays partial and is not compared.

### A larger bound for the module's run and two Horn prunings

The run of Tier D on the module of the open classes takes
[four times its default bound](../../specs/F24-owl-classification/SPEC.md#horn-bounds-after-a-fallback),
the Horn rules unfold a minimum of any size with two witnesses, and the datatype rule
leaves a body atom out of a check that cannot entail it. On `forge`, with the settings
of the table above, the sweep gives these counts beside those of the build of
`464ea5551`, which was swept on the same host earlier on the same day.

| Build | Complete | Partial | Timeout | Settled by the bounds | With a module's rows | Inconsistent among them |
|---|---:|---:|---:|---:|---:|---:|
| `464ea5551` | 322 | 61 | 1 | 55 | 21 | 2 |
| `464ea5551` with the three changes | 325 | 58 | 1 | 58 | 23 | 3 |

The 322 inputs that were complete keep their taxonomy and realization bytes.
`ore_ont_12653`, `ore_ont_7712` and `ore_ont_3816` are new, and they give the same bytes
at one and four threads under both expansion strategies. Konclude 0.7.0-1138 on `atlas`
agrees with the three on the taxonomy, the consistency and the named types, and finds
`ore_ont_3816` inconsistent as Sparkles does. The
[run record](runs/2026-12-09-settling-run-konclude-atlas/record.json) holds the
comparison.

| Input | Classes | Result | Time at `464ea5551` | Time with the changes |
|---|---:|---|---:|---:|
| `ore_ont_12653` | 21 | 7 classes from the module, 333,729 conclusions | 1.04 s | 1.19 s |
| `ore_ont_7712` | 5,784 | 2,097 classes from the module, 3.28 million conclusions | 4.85 s | 6.63 s |
| `ore_ont_3816` | 346 | Inconsistent in the first lower bound | 0.75 s | 0.80 s |

The 46 inputs whose bounds decline take 207 s in total against 202 s. The whole sweep
took 836 s against 810 s, and 820 s in an earlier run of the same code, so the host's
variation between sweeps is of the size of the difference. Among the inputs that the
change reaches, `ore_ont_9791`, `ore_ont_11695` and `ore_ont_13229`, whose modules pass
the memory the bounds may hold, take 1.8 to 2.4 s more, and `ore_ont_7712` 1.8 s more.

### Split upper bounds and the SRIQ(D) module tableau

The seven modules that still declined under Tier D's conclusion or memory bounds are
settled by split upper bounds, a fresh synthetic `owl:Thing` individual for modules with
reflexive properties or self restrictions, and the SRIQ(D) module tableau. On `forge`,
the release `el_classify` example classifies all seven inputs completely at four threads
with cautious expansion within default memory.

| Input | Module axioms | Previous Tier D bottleneck | Forge 4-thread cautious time |
|---|---:|---|---:|
| `ore_ont_1603` | 1,086 | More than 100 million conclusions with counting | 2.7 s |
| `ore_ont_11554` | 668 | 20.8 million conclusions with counting | 7.8 s |
| `ore_ont_7532` | 3,228 | Rooted run and 9.8 million conclusions | 13.3 s |
| `ore_ont_11695` | 43,592 to 43,991 | More than 6 GiB with counting | 13.5 s |
| `ore_ont_13229`, `ore_ont_5162`, `ore_ont_9791` | 43,592 to 43,991 | More than 6 GiB with counting | 21.4 to 22.2 s |

All seven inputs give byte-identical taxonomy and realization outputs across one and
four threads under both cautious and eager expansion. Konclude 0.7.0-1138 on `atlas`
matches all seven strictly on consistency, reduced taxonomy across 189,316 classes with
zero unentailed and zero missing direct edges, and individual realization.
[Roadmap item 1748](../../ROADMAP-DETAILS.md#tier-3-big-bets) retains the remaining four inputs whose Horn runs
pass memory before the bounds run.

## Constructs outside the datatype checker and named data values on the ORE 2015 DL set

The [bounds for constructs outside the datatype checker](../../specs/F24-owl-classification/SPEC.md#bounds-for-constructs-outside-the-datatype-checker)
settle an ontology with a datatype that has no definition, a literal of a datatype
outside the OWL 2 datatype map or a `pattern` facet, and the datatype checker decides a
problem whose minimums name their values
[without its search](../../specs/F24-owl-classification/SPEC.md#the-datatype-checker).
On `forge` the release `el_classify` example classified the 384 held-out and final
inputs at four threads with default settings and a 180-second limit, one input at a
time, against the build of `464ea5551` in the same lane.

| Build | Complete | Partial | Timeout | Sweep time |
|---|---:|---:|---:|---:|
| `464ea5551` | 322 | 61 | 1 | 810 s |
| With the bounds and the named values | 328 | 56 | 0 | 642 s |

No input that was complete lost its answer, and the 322 keep their taxonomy and
realization bytes. The six inputs gained give the same bytes at one and four threads
under both expansion strategies, with the sweep's binary and with the binary of the
committed tree. The two sweeps ran in different sessions on a shared host, and 180 s of
the difference is the limit that `ore_ont_16632` no longer reaches, so the sweep times
are no timing comparison. Four inputs run the bounds, and the bounds settle each of
them, so no input of the set pays for bounds that decline.

| Input | Before | After | How it is settled |
|---|---:|---:|---|
| `ore_ont_16632` | Timeout at 180 s | 0.17 s | Named values. Inconsistent, since one individual holds an `xsd:integer` under a range of `xsd:string`. |
| `ore_ont_3816` | 0.75 s, 24,998 axioms used in part | 0.62 s | Named values, then the first Horn lower bound. Inconsistent. |
| `ore_ont_1270` | 1.4 s, 33 axioms used in part | 2.2 s | One bound: 33 undefined datatypes as property ranges. |
| `ore_ont_12955` | 0.03 s, 8 axioms out | 0.36 s | Two bounds for six literals of an unexpanded `xsd:dateTime`, each settled by the Horn bounds. |
| `ore_ont_9600` | 0.01 s, 5 axioms out | 0.02 s | Two bounds for five patterns. |
| `ore_ont_2669` | 0.02 s, 18 axioms out | 0.25 s | A lower bound for one literal of `rdfs:Literal`, which the Horn bounds show inconsistent. |

`ore_ont_2669` and `ore_ont_2526` hold SWRL rules, which the classifier does not read
and the example counts as left out. `ore_ont_2669` is inconsistent without its rules,
so the example reports its answer as complete, and `ore_ont_2526` stays partial for its
three rules alone.

Konclude 0.7.0-1138 classified and realized the inputs on `atlas` with one worker. It
does not parse a document with a `DLSafeRule`, so `ore_ont_2669` and `ore_ont_2526`
were given to it without their rules. The checks are those of the Horn bounds above.

| Check | Inputs | Agree |
|---|---:|---:|
| Taxonomy | 7 | 7 |
| Consistency | 7 | 7 |
| Named types of individuals | 7 | 7 |

Both reasoners find `ore_ont_16632`, `ore_ont_3816` and `ore_ont_2669` inconsistent.
`ore_ont_1270` has 134,316 named types over 40,125 individuals and `ore_ont_12955` 903
over 408, the same for both, and `ore_ont_2526` without its rules has the same 55. Of
the nine inputs the change set out to settle, `ore_ont_2526` waits for SWRL rules
(roadmap item 971), `ore_ont_15526` for a rooted data attempt without individuals (item
1751) and `ore_ont_5107` for a minimum of 300 successors in the Horn bounds (item
1752). Konclude classifies the last two in 0.19 s and 0.03 s.

### DL-safe SWRL rule evaluation (items 970 and 971)

Adding typed `DLSafeRule` parsing (item 970) and sound four-stage DL-safe SWRL
classification (item 971) settles the two remaining SWRL inputs from the ORE 2015 DL
corpus (`ore_ont_2526` and `ore_ont_10860`) alongside `ore_ont_2669`. On `forge`, all
three ontologies produce byte-identical taxonomies and realizations across one and four
threads under both cautious and eager expansion.

| Input | Rules | Outcome | `forge` wall time | Reference comparison |
|---|---:|---|---:|---|
| `ore_ont_2526` | 3 cyclic rules | Consistent, complete (64 classes, 16 individuals, 55 assertions) | 1.77 to 1.99 s | Matches Konclude 0.7.0-1138 on `atlas` strictly on reduced taxonomy (66 nodes, 68 edges) and realization (55 assertions). |
| `ore_ont_10860` | 17 rules (1 with Stanford SWRLTab built-ins) | Inconsistent, complete (176 unsatisfiable classes) | 1.32 to 1.38 s | Built-in-free rule derives an object-property assertion from disjoint department and clinic classes that contradicts `ObjectExactCardinality(0)`; Konclude segfaults on this input. |
| `ore_ont_2669` | 8 rules | Inconsistent, complete (89 unsatisfiable classes) | 0.23 to 0.24 s | Inconsistent from its OWL lower bound and confirmed inconsistent by Konclude without rules. |

## Incremental native DL classification

The item 753 development comparison runs the release `incremental_classify`
example on a Boat worker. Three deterministic functional-style workloads
exercise the regimes that item 753 extends: `horn_indiv_keys_univ_data.ofn`
(11,517 axioms, 3,007 classes, 1,500 named individuals, `HasKey`,
`owl:topObjectProperty`, inverse and functional data properties, and datatype
restrictions), `counting_alchiq.ofn` (3,670 axioms, 1,680 classes, 2,463–2,478
contexts, disjunctions, and qualified at-most and at-least restrictions), and
`tierd_data_disj.ofn` (2,642 axioms, 1,201 classes, 1,881 contexts,
disjunctions, and datatype restrictions under default counting). Each
configuration runs 10 seeded single-axiom removals and matching returns
(`--edits 10 --seed 7 --check`). All 120 removals
matched a fresh classifier's taxonomy and excluded axioms. All 120 returns
matched the initial cold taxonomy. On `tierd_data_disj.ofn`, one
sampled removal touched a data-restriction axiom and triggered a clean full
fallback on removal and return, leaving 18 of 20 runs incremental. Classifier
memory columns report `Stats::memory` and `Stats::peak_memory` in MiB (bytes
divided by 1,048,576) after the cold run and across the kept edits, and
process resident memory reports the first edit's `VmRSS` / `VmHWM` from
`/proc/self/status`. Both timing ratios use the fresh removal median. These are
approximate Boat development measurements.

| Workload and mode | Threads | Incremental | Cold (ms) | Fresh removal median (ms) | Kept removal median (ms) | Kept return median (ms) | Kept / fresh removal saturation (ms) | Cold / kept retained (MiB) | Cold / kept peak (MiB) | First-edit RSS peak (MiB) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Horn + indiv/keys/univ/data, TBox | 1 | 20 / 20 | 2,681.01 | 2,258.80 | 88.16 (25.6×) | 85.83 (26.3×) | 29.88 / 2,226.54 | 147.70 / 147.70 | 294.22 / 294.22 | 296.36 |
| Horn + indiv/keys/univ/data, TBox | 4 | 20 / 20 | 2,110.87 | 1,753.89 | 171.50 (10.2×) | 169.67 (10.3×) | 65.53 / 1,712.76 | 211.70 / 211.73 | 396.00 / 396.00 | 478.47 |
| Horn + indiv/keys/univ/data, ABox | 1 | 20 / 20 | 3,069.11 | 2,393.32 | 98.40 (24.3×) | 89.54 (26.7×) | 33.08 / 2,371.94 | 147.70 / 147.70 | 294.22 / 294.22 | 204.83 |
| Horn + indiv/keys/univ/data, ABox | 4 | 20 / 20 | 1,496.05 | 856.92 | 92.62 (9.25×) | 86.61 (9.89×) | 34.14 / 842.14 | 232.11 / 232.11 | 389.70 / 389.70 | 663.36 |
| Counting ALCHIQ, cautious | 1 | 20 / 20 | 9.12 | 6.05 | 1.97 (3.08×) | 2.54 (2.38×) | 0.19 / 4.44 | 6.82 / 6.84 | 6.84 / 6.84 | 29.38 |
| Counting ALCHIQ, cautious | 4 | 20 / 20 | 15.47 | 15.87 | 2.77 (5.74×) | 3.24 (4.90×) | 0.22 / 13.67 | 6.82 / 6.84 | 6.84 / 6.84 | 31.77 |
| Counting ALCHIQ, eager | 1 | 20 / 20 | 9.92 | 8.03 | 1.90 (4.24×) | 3.02 (2.66×) | 0.22 / 5.87 | 6.86 / 6.88 | 6.88 / 6.88 | 29.42 |
| Counting ALCHIQ, eager | 4 | 20 / 20 | 7.81 | 7.92 | 2.20 (3.60×) | 3.66 (2.16×) | 0.23 / 4.81 | 6.86 / 6.88 | 6.88 / 6.88 | 31.79 |
| Tier D data + counting, cautious | 1 | 18 / 20 | 11.56 | 10.48 | 4.82 (2.18×) | 5.02 (2.09×) | 0.19 / 4.37 | 4.99 / 4.99 | 5.14 / 6.40 | 25.77 |
| Tier D data + counting, cautious | 4 | 18 / 20 | 12.65 | 13.34 | 4.68 (2.85×) | 5.87 (2.27×) | 0.20 / 7.55 | 4.99 / 4.99 | 5.14 / 6.40 | 30.20 |
| Tier D data + counting, eager | 1 | 18 / 20 | 7.31 | 6.61 | 2.94 (2.25×) | 3.59 (1.84×) | 0.11 / 2.89 | 4.99 / 4.99 | 5.14 / 6.40 | 25.66 |
| Tier D data + counting, eager | 4 | 18 / 20 | 15.80 | 12.53 | 4.48 (2.80×) | 4.90 (2.56×) | 0.16 / 6.49 | 4.99 / 4.99 | 5.14 / 6.40 | 29.96 |

The median kept edit clears 4 contexts on TBox edits and 2 contexts on ABox
edits of `horn_indiv_keys_univ_data.ofn`, 6 contexts on `counting_alchiq.ofn`,
and 3 contexts on `tierd_data_disj.ofn`. Retained classifier memory stays
within 0.4% of the cold run across all twelve configurations, and peak
classifier memory matches the cold run on the Horn workload. The counting
workload's peak rises by 6,995 bytes with cautious expansion and 1,035 bytes
with eager expansion at both thread counts. The peak rises from 5.14 MiB to
6.40 MiB (+24.5%) on `tierd_data_disj.ofn` where the old and new indexes overlap
during comparison.

### Atlas confirmation

Item 1725 repeats the same generated workloads and seeded edits on `atlas`
with the release example in the
[run record](runs/2026-11-30-incremental-dl-atlas-65308d5e/record.json). The record pins classifier source,
benchmark overlay, build, workload hashes and the verified raw archive. Each
ABBA position runs in a separate process, pinned to one or four P-cores under
both host locks. The six Horn cells use three rounds each. The sixteen counting
cells use five rounds each. Host load was sampled at the start and end.

All 150 removals matched fresh classification and all 150 returns matched the
initial answer, including consistency, taxonomy, exclusions and coverage. The
primary matrix reused state on 232 of 240 edits. The remaining eight operations
remove or restore the sampled Tier D datatype restriction and rebuild.

The timer covers classification through taxonomy completion. It excludes
parsing, classifier construction and the edit itself. Cold is the first
classification of the unedited ontology in each process. The kept arm reuses
one classifier. The fresh arm creates a classifier for each removal in the
same process. The latency columns give pooled fresh removal, kept removal
and kept return medians in milliseconds. Later edits omit each process's
first edit. The speedup columns show the observed minimum and maximum ratios
across whole ABBA rounds. Each round divides the mean of two fresh process
medians by the mean of two kept process medians. The first-edit ratios use
first removal times in place of process medians.

| Workload | Threads | Cold kept / fresh | All edits | Later edits | First edit | All-edit round speedup | First-edit round speedup |
|---|---:|---:|---:|---:|---:|---:|---:|
| Horn TBox | 1 | 2260.59 / 2269.52 | 2241.88 / 57.43 / 57.22 | 2241.88 / 57.76 / 57.68 | 2238.15 / 56.92 / 56.54 | 38.85–39.14× | 39.15–39.73× |
| Horn TBox | 4 | 1013.23 / 929.38 | 881.98 / 69.72 / 68.85 | 873.91 / 69.72 / 68.61 | 890.92 / 69.72 / 74.23 | 12.30–13.83× | 11.19–15.21× |
| Horn ABox | 1 | 2186.02 / 2186.03 | 2179.25 / 57.53 / 57.06 | 2181.11 / 57.54 / 57.15 | 2175.35 / 56.36 / 56.71 | 37.83–38.33× | 38.44–39.11× |
| Horn ABox | 4 | 927.25 / 944.15 | 837.27 / 69.63 / 67.77 | 833.35 / 69.63 / 67.56 | 915.38 / 69.54 / 72.64 | 11.64–12.39× | 11.42–15.13× |
| ALCHIQ cautious | 1 | 7.31 / 7.29 | 6.65 / 1.92 / 1.89 | 6.65 / 1.88 / 1.89 | 6.82 / 2.10 / 1.90 | 3.46–3.47× | 3.17–3.27× |
| ALCHIQ cautious | 4 | 11.03 / 10.96 | 10.36 / 2.09 / 2.07 | 10.35 / 2.07 / 2.06 | 10.53 / 2.29 / 2.13 | 4.82–5.13× | 4.52–4.93× |
| ALCHIQ eager | 1 | 7.29 / 7.32 | 6.65 / 1.99 / 1.94 | 6.65 / 1.92 / 1.93 | 6.96 / 2.01 / 2.06 | 3.16–3.42× | 2.24–3.49× |
| ALCHIQ eager | 4 | 7.99 / 7.95 | 6.78 / 2.09 / 2.05 | 6.78 / 2.07 / 2.04 | 6.88 / 2.20 / 2.08 | 3.22–3.27× | 2.78–3.18× |
| Tier D cautious | 1 | 7.71 / 7.68 | 7.14 / 2.91 / 2.90 | 7.13 / 2.90 / 2.91 | 7.26 / 2.94 / 2.90 | 2.45–2.47× | 2.45–2.49× |
| Tier D cautious | 4 | 10.33 / 10.45 | 9.91 / 3.05 / 3.06 | 9.89 / 3.03 / 3.04 | 9.96 / 3.33 / 3.11 | 3.22–3.31× | 2.95–3.14× |
| Tier D eager | 1 | 7.71 / 7.71 | 7.12 / 2.91 / 2.90 | 7.12 / 2.91 / 2.91 | 7.26 / 2.94 / 2.90 | 2.44–2.45× | 2.43–2.49× |
| Tier D eager | 4 | 10.07 / 10.07 | 9.64 / 3.03 / 3.04 | 9.63 / 3.02 / 3.03 | 9.67 / 3.30 / 3.12 | 3.10–3.28× | 2.82–3.10× |

The smallest first-edit round speedup was 2.24×. The four-thread Horn cold
samples varied substantially, so the comparisons support the incremental
effect in these fixtures. They provide limited precision for smaller effects.

Classifier memory estimates include retained classifier state and taxonomy.
Process figures use Linux resident memory snapshots and high-water marks
after resetting the high-water mark before each call. Values are medians in
MiB. Each edit peak is the median of the maximum per process after initial
classification. Kept peaks cover both removals and returns, and the final
kept RSS is the snapshot just after the last return. Fresh peaks cover
fresh removals. A reset includes the memory already resident before the call.

| Workload | Threads | Classifier retained cold / max edit / final | Classifier peak cold / max edit / fresh max | Classifier peak first removal / return | Process HWM cold / first removal / first return | Process max edit HWM / final RSS / fresh max HWM |
|---|---:|---:|---:|---:|---:|---:|
| Horn TBox | 1 | 147.79 / 147.79 / 147.79 | 294.22 / 148.58 / 294.22 | 147.77 / 147.79 | 467.24 / 293.38 / 293.38 | 293.75 / 201.26 / 495.67 |
| Horn TBox | 4 | 199.74 / 199.84 / 199.83 | 387.62 / 199.84 / 413.91 | 199.72 / 199.74 | 819.69 / 751.21 / 703.84 | 751.21 / 338.62 / 882.49 |
| Horn ABox | 1 | 147.79 / 147.79 / 147.77 | 294.22 / 147.79 / 294.22 | 147.77 / 147.79 | 483.30 / 260.63 / 260.63 | 260.63 / 203.97 / 510.63 |
| Horn ABox | 4 | 197.46 / 197.46 / 196.97 | 401.70 / 197.46 / 414.94 | 197.44 / 197.46 | 805.66 / 805.44 / 641.17 | 805.44 / 333.16 / 916.80 |
| ALCHIQ cautious | 1 | 6.83 / 6.85 / 6.83 | 6.84 / 6.85 / 6.87 | 6.83 / 6.83 | 27.65 / 29.67 / 29.67 | 29.67 / 29.67 / 33.67 |
| ALCHIQ cautious | 4 | 6.83 / 6.85 / 6.83 | 6.84 / 6.85 / 6.87 | 6.83 / 6.83 | 31.96 / 32.00 / 32.00 | 32.04 / 32.04 / 57.96 |
| ALCHIQ eager | 1 | 6.87 / 6.89 / 6.87 | 6.89 / 6.89 / 6.91 | 6.87 / 6.87 | 27.59 / 27.66 / 29.66 | 29.66 / 29.66 / 33.66 |
| ALCHIQ eager | 4 | 6.87 / 6.89 / 6.87 | 6.89 / 6.89 / 6.91 | 6.87 / 6.87 | 29.92 / 29.97 / 30.02 | 31.95 / 31.95 / 35.92 |
| Tier D cautious | 1 | 5.00 / 5.00 / 5.00 | 5.15 / 6.45 / 5.15 | 6.45 / 6.45 | 25.76 / 25.79 / 25.79 | 25.79 / 25.79 / 35.76 |
| Tier D cautious | 4 | 5.00 / 5.00 / 5.00 | 5.15 / 6.45 / 5.15 | 6.45 / 6.45 | 28.28 / 30.28 / 30.28 | 30.32 / 30.32 / 52.23 |
| Tier D eager | 1 | 5.00 / 5.00 / 5.00 | 5.15 / 6.45 / 5.15 | 6.45 / 6.45 | 25.79 / 25.79 / 25.79 | 25.79 / 25.79 / 35.78 |
| Tier D eager | 4 | 5.00 / 5.00 / 5.00 | 5.15 / 6.45 / 5.15 | 6.45 / 6.45 | 28.29 / 30.28 / 30.28 | 30.36 / 30.36 / 52.35 |

The largest increase in median retained classifier memory was under 0.34%. The Tier D
classifier estimate rose from 5.15 MiB cold to 6.45 MiB on the first edit,
when old and new indexes overlap. Process memory includes parsed axioms and
allocator retention.

The control cells remove and restore axioms that invalidate retained state.
Each removal rebuilds at the original tier. All counting returns and two of
the three Horn returns rebuild. The third Horn return restores the assertion
that supported a universal broadcast and reuses state. The return column
below includes only rebuilds. Edit latency medians are in milliseconds.

| Control and threads | Fresh removal / kept rebuild removal / kept rebuild return (ms) | Kept/fresh removal medians | Observed kept/fresh round range |
|---|---:|---:|---:|
| Horn 1T | 2165.68 / 2188.87 / 2202.41 | 1.011× | 1.004–1.019× |
| Horn 4T | 929.37 / 920.72 / 852.56 | 0.991× | 0.956–1.109× |
| ALCHIQ cautious 1T | 6.65 / 7.41 / 7.35 | 1.114× | 1.111–1.115× |
| ALCHIQ cautious 4T | 10.57 / 11.77 / 11.73 | 1.113× | 1.088–1.127× |
| ALCHIQ eager 1T | 6.63 / 7.34 / 7.35 | 1.107× | 1.105–1.112× |
| ALCHIQ eager 4T | 6.81 / 7.51 / 7.50 | 1.103× | 1.089–1.115× |
| Tier D cautious 1T | 7.10 / 7.08 / 7.09 | 0.997× | 0.996–1.003× |
| Tier D cautious 4T | 9.93 / 9.92 / 10.13 | 0.998× | 0.974–1.019× |
| Tier D eager 1T | 7.08 / 7.10 / 7.11 | 1.003× | 0.999–1.006× |
| Tier D eager 4T | 9.83 / 9.79 / 9.94 | 0.996× | 0.963–1.010× |

The four-thread Horn support removal uses one conditional-world run in both
arms. Its kept-removal median was 1,016.49 ms against 918.65 ms fresh, with
observed round ratios of 1.095–1.121×. The other two four-thread Horn control
ranges reach parity. The counting ALCHIQ rebuilds cost 10.3–11.4% above fresh
removal by pooled medians, and the Tier D rebuild medians stay close to fresh.

## Incremental classification against ELK (item 793)

The OWL 2 EL incremental parity gate compares kept and fresh Sparkles
`--el-only` classification against ELK 0.6.0 (OWL API 5.1.20, Temurin
17.0.20+8, 4 GiB heap) across all 300 cases of the pinned edit roster: 298 ORE
2015 EL ontologies, Gene Ontology and ChEBI lite 256. The
[run record](runs/2026-12-01-incremental-elk-atlas-1c2b1bd0/record.json)
pins source digests, binaries, the 67 ELK jars, the strict taxonomy oracle and
the retained parity and timing archives.

Every roster case runs an initial classification, one forward edit and its
inverse restore across four arms: kept Sparkles, fresh Sparkles, kept ELK and
fresh ELK. The roster spans 222 named subclass removals, 44 existential
subclass removals and 34 synthetic subclass additions. Cases `0` through `79`
ran on `stanley` and cases `80` through `299` ran on `atlas`, all with one
thread, verified by root and per-case SHA-256 manifests. All 5,400 strict
comparisons across the 300 cases passed with zero issues. Sparkles kept state
incrementally on all 600 edit and restore phases with zero rebuilds, clearing a
median of 1 context (90th percentile 29, maximum 8,768). ELK observed its
incremental taxonomy-cleaning path with zero context resets on all 600 edit and
restore phases. Consistency matched across all 900 states, including
`ore_ont_6720`, which is inconsistent in all three phases across all four arms.
Both engines agreed on edit detection in all 300 cases: 250 edits changed the
taxonomy (216 named subclass removals and all 34 synthetic additions) and 50
preserved it through redundancy (6 named and 44 existential removals). Sparkles
reported complete results on all 298 ORE EL files and excluded one
`InverseObjectProperties` axiom on GO (18,605 incomplete classes, complete for
taken axioms) and one on ChEBI lite (122,226 incomplete classes, complete for
taken axioms); ELK emitted completeness warnings on 31 ORE files plus GO and
ChEBI lite.

Matched-host timing ran on `atlas` under both host locks inside 12 GiB
memory-capped systemd scopes, pinned to P-core CPU `2` for one thread and CPUs
`2,4,6,8` for four threads. The run package retains the
verbatim Atlas systemd scope journal and lock and build invocation summaries;
endpoint `/proc/loadavg` samples were not captured in the archived sample logs
(the default runner exited while writing `meta.json` before saving load
readings, and the supplementary `--no-coverage` runner omitted per-sample host,
affinity and load fields). File parsing, taxonomy export and ELK stage tracing
stayed outside the timed boundaries. Each timed boundary covers reasoner
construction and classification for cold and fresh runs, and mutation
(including ELK `flush()`) plus maintained classification for kept runs. GO,
ChEBI lite and the two synthetic ORE cases used three interleaved ABBA rounds
(six kept and six fresh processes per engine and thread count); the six large
ORE files used three alternating forward and reverse rounds (three kept and
three fresh processes per engine and thread count). All 648 Sparkles edits and
all 648 ELK edits in the default timing run stayed incremental. Sparkles resets
Linux `VmHWM` after parsing and before each edit, so its peak RSS column gives
the median of the highest post-parse high-water mark captured across cold, edit
and restore in each kept process, whereas ELK's column gives the median
cumulative `VmHWM` from process start through restore, including parsing.
Medians are in milliseconds and peak resident memory is in MiB.

| Case | Edit kind | Threads | Sparkles cold / fresh | Sparkles first edit / restore | Sparkles warm idx / sat / tax | ELK cold / fresh | ELK first edit / restore | Peak RSS Sp (max captured) / ELK (cumulative) |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| GO 2026-07-26 | Named remove | 1 | 1,107.5 / 1,102.9 | 865.8 / 867.1 | 46.8 / 0.3 / 36.2 | 4,978.7 / 5,545.5 | 74.5 / 48.8 | 227 / 483 |
| GO 2026-07-26 | Named remove | 4 | 907.7 / 908.5 | 832.3 / 831.4 | 37.9 / 0.3 / 17.2 | 1,711.9 / 1,694.6 | 32.5 / 20.3 | 286 / 541 |
| ChEBI lite 256 | Named remove | 1 | 2,199.4 / 2,195.8 | 1,563.2 / 1,570.2 | 244.5 / 2.2 / 324.4 | 12,934.9 / 12,774.7 | 204.7 / 194.7 | 720 / 1,930 |
| ChEBI lite 256 | Named remove | 4 | 1,496.4 / 1,493.7 | 1,309.8 / 1,292.1 | 149.5 / 1.4 / 125.2 | 4,515.1 / 4,376.5 | 89.6 / 61.5 | 820 / 2,307 |
| `ore_ont_13482` | Existential remove | 1 | 2,285.9 / 2,366.4 | 987.8 / 306.8 | 201.3 / 5.0 / 64.8 | 6,593.6 / 6,596.7 | 398.1 / 200.6 | 1,595 / 1,407 |
| `ore_ont_13482` | Existential remove | 4 | 811.0 / 802.6 | 781.9 / 263.6 | 180.4 / 2.7 / 49.6 | 3,425.1 / 3,525.0 | 186.8 / 146.8 | 1,698 / 2,055 |
| `ore_ont_868` | Named remove | 1 | 3,061.9 / 3,089.1 | 2,729.8 / 1,486.7 | 152.0 / 9.9 / 1,253.1 | 23,298.5 / 23,148.3 | 484.9 / 419.5 | 1,970 / 3,392 |
| `ore_ont_868` | Named remove | 4 | 1,374.1 / 1,383.6 | 1,640.5 / 696.7 | 129.3 / 5.9 / 490.3 | 7,882.7 / 7,736.0 | 184.2 / 164.3 | 2,086 / 3,843 |
| `ore_ont_1559` | Named remove | 1 | 2,962.6 / 3,001.9 | 2,190.4 / 492.3 | 196.1 / 5.9 / 207.0 | 15,657.2 / 15,128.3 | 259.8 / 212.9 | 2,601 / 2,164 |
| `ore_ont_1559` | Named remove | 4 | 1,499.7 / 1,482.4 | 1,508.5 / 299.2 | 115.0 / 2.2 / 103.8 | 8,426.7 / 8,075.9 | 135.1 / 93.5 | 2,602 / 3,808 |
| `ore_ont_15059` | Existential remove | 1 | 3,964.0 / 3,824.9 | 2,581.9 / 428.0 | 244.0 / 3.2 / 88.9 | 16,066.8 / 16,552.8 | 179.3 / 108.3 | 3,476 / 3,298 |
| `ore_ont_15059` | Existential remove | 4 | 2,186.5 / 2,192.1 | 1,658.4 / 249.7 | 115.5 / 1.2 / 46.0 | 9,624.1 / 9,436.2 | 83.1 / 51.4 | 3,495 / 3,579 |
| `ore_ont_3524` | Named remove | 1 | 1,612.2 / 1,608.8 | 1,293.4 / 286.2 | 79.4 / 19.8 / 125.2 | 12,590.4 / 12,292.3 | 20,129.5 / 52.0 | 2,053 / 3,365 |
| `ore_ont_3524` | Named remove | 4 | 796.9 / 793.6 | 930.9 / 198.5 | 58.7 / 19.1 / 59.3 | 6,486.9 / 6,346.3 | 1,348.9 / 30.2 | 2,175 / 3,257 |
| `ore_ont_3836` | Named remove | 1 | 1,718.0 / 1,710.9 | 1,337.9 / 204.2 | 119.4 / 0.4 / 27.0 | 8,384.3 / 8,323.1 | 88.4 / 61.4 | 2,368 / 2,645 |
| `ore_ont_3836` | Named remove | 4 | 838.0 / 838.5 | 853.4 / 139.0 | 65.5 / 0.4 / 18.1 | 5,271.1 / 5,131.1 | 30.6 / 24.4 | 2,383 / 3,138 |
| `ore_ont_14499` | Synthetic add | 1 | 10.0 / 10.1 | 5.9 / 3.0 | 0.8 / 0.0 / 1.8 | 771.9 / 772.9 | 31.7 / 20.0 | 55 / 301 |
| `ore_ont_14499` | Synthetic add | 4 | 9.8 / 9.9 | 7.2 / 3.4 | 0.9 / 0.1 / 2.1 | 344.5 / 358.4 | 14.0 / 9.9 | 66 / 326 |
| `ore_ont_2129` | Synthetic add | 1 | 12.5 / 12.5 | 5.2 / 2.2 | 0.8 / 0.0 / 1.2 | 1,011.7 / 1,023.8 | 31.7 / 19.4 | 49 / 301 |
| `ore_ont_2129` | Synthetic add | 4 | 10.8 / 10.9 | 6.6 / 2.8 | 0.8 / 0.1 / 1.7 | 382.0 / 385.1 | 12.7 / 9.1 | 79 / 315 |

Sparkles beats ELK on cold and fresh classification on every ontology and
thread count by 1.9× to 81×, beats ELK on both synthetic-insertion ORE cases
(2.2–7.2 ms against 9.1–31.7 ms, 1.9× to 8.6× faster), and avoids ELK's
incremental removal spike on `ore_ont_3524` (1,293.4 ms against 20,129.5 ms on
one thread, 15.6× faster; 930.9 ms against 1,348.9 ms on four threads). The
highest captured post-parse Sparkles watermark stays below ELK's cumulative
watermark on 17 of 20 cells. Classifier retained memory grows by at most 6.7%
over cold across all 20 cells (peak growth on four-thread `ore_ont_3524`, from
1,033.8 to 1,102.7 MiB, or 6.67%; 113.9 to 113.9 MiB on one-thread GO; 588.3 to
588.3 MiB on one-thread ChEBI lite; 1,617.6 to 1,723.7 MiB on four-thread
`ore_ont_868`).

Two bottlenecks explain where ELK leads on kept edits of large ontologies.
First, when `coverage` is enabled on an eligible partial classification
(consistent and complete for the accepted axioms), Sparkles recomputes the
STAR-module incomplete-class pass from scratch after each edit, whereas ELK
performs no coverage pass. GO and ChEBI lite exercise that eligible partial
path through their single excluded `InverseObjectProperties` axiom. A separate
three-round ABBA confirmation on `atlas` over ten distinct named-subclass
removals and ten returns per process with `--no-coverage` (`coverage: false`;
480 incremental edits per engine) provides the coverage-disabled control for
estimating that cost. Because the timing driver did not export `Stats::coverage`,
comparing the median of the three round medians on later removals (`edit_idx > 0`)
between the separate default (`coverage: true`) and disabled (`coverage: false`)
ten-edit cohorts gives an estimated end-to-end coverage cost of about 798 ms
(one thread) and 779 ms (four threads) on GO, and 955 ms (one thread) and
985 ms (four threads) on ChEBI lite. In the table below, each kept process
summarizes its nine later removals by median, each ABBA round takes the mean
(equal to the median) of its two processes per arm, and the round ranges report
the minimum and maximum ratio across the three rounds.

| Case | Threads | Sparkles `--no-coverage` cold / fresh (ms) | Sparkles later removal / restore (ms) | Sparkles fresh / kept round range | ELK cold / fresh (ms) | ELK later removal / restore (ms) | Sparkles / ELK kept round range |
|---|---:|---:|---:|---:|---:|---:|---:|
| GO 2026-07-26 | 1 | 328.0 / 327.7 | 89.9 / 88.8 | 3.64–3.64× | 4,999.7 / 5,417.5 | 48.0 / 46.1 | 1.86–1.93× |
| GO 2026-07-26 | 4 | 132.5 / 132.8 | 61.3 / 60.0 | 2.15–2.18× | 1,720.6 / 1,766.0 | 18.8 / 17.2 | 3.18–3.56× |
| ChEBI lite 256 | 1 | 1,222.4 / 1,222.9 | 612.4 / 610.2 | 1.99–2.00× | 13,298.7 / 12,957.0 | 119.1 / 113.5 | 4.63–6.01× |
| ChEBI lite 256 | 4 | 496.8 / 499.0 | 308.2 / 306.9 | 1.62–1.64× | 4,462.2 / 4,482.2 | 38.7 / 37.9 | 7.61–8.07× |

Second, even with coverage disabled or absent, Sparkles' saturation takes only
0.2–19.8 ms while first-edit end-to-end latency on the twelve large ORE cells
is 1.84–6.64× the corresponding restore latency (1.86–9.60× for `index_ms +
taxonomy_ms` medians). End-to-end restore latency then settles to
139.0–1,486.7 ms for Sparkles against 24.4–419.5 ms end-to-end restore latency
for ELK (mutation, `flush()` and maintained classification), leaving Sparkles
1.53–6.57× behind ELK on large ORE restores and 1.86–8.07× behind on
`--no-coverage` GO and ChEBI lite later removals. Roadmap items 954, 955 and
1365 track the kept index, taxonomy, first-edit and non-incremental coverage
costs.

## Rooted classification by default

The historical item 823 development corpus measurements use release `el_classify` binaries on a
Boat worker. Boat timings are approximate development measurements
and do not replace a quiet Intel comparison. All ORE runs use only the unsealed ORE 2015 DL
development corpus (207 files, of which `ore_ont_9881` fails to parse in both arms, leaving
206 readable files), the ORE EL corpus (298 files), `go.ofn` and `chebi_lite.ofn`. Raw
sweep records are retained under [ore-dev-hermit-summary.json](runs/item-823-rooted-default/ore-dev-hermit-summary.json),
[gen3000-report.json](runs/item-823-rooted-default/gen3000-report.json) and
[el-parity-boat-timing.json](runs/item-823-rooted-default/el-parity-boat-timing.json).

In a four-thread sweep of all 206 readable ORE 2015 DL development files comparing
`--no-rooted` against default (`Limits::rooted == true`), 120 files name individuals,
nominals, keys or value restrictions. Five files become complete under the default, zero lose
completeness, two change taxonomies (`ore_ont_3250` and `ore_ont_5857`), and all 59 EL-tier
development files produce byte-for-byte identical taxonomies. HermiT 1.4.5.519 completed on
96 of the 120 files with individuals or changed answers within 120 s per file. All 49
complete Sparkles classifications match HermiT exactly (65 of 96 match exactly overall
including 16 of 47 partial runs), and all 96 produce zero unsound extra subsumptions, zero
extra unsatisfiable classes and zero false inconsistencies.

| File | Outside (`--no-rooted` to default) | `--no-rooted` 4t ms | Default 4t ms | HermiT 1.4.5.519 parity |
|---|---:|---:|---:|---|
| `ore_ont_10321` | 1 to 0 | 0.6 | 1.0 | Exact match, complete |
| `ore_ont_10362` | 3 to 0 | 1.0 | 12.6 | Exact match, complete |
| `ore_ont_5857` | 38 to 0 | 770.4 | 1,819.3 | Exact match, complete |
| `ore_ont_9904` | 6 to 0 | 0.9 | 38.6 | Exact match, complete |
| `ore_ont_15803` | 16 to 0 | 941.1 | 3,117.2 | Complete; HermiT timed out at 120 s on Boat (byte-equal to current `--no-rooted`; semantic HermiT-exact taxonomy confirmed on earlier builds in [factored-key report](#factored-object-keys-in-rooted-classification)) |
| `ore_ont_3250` | 19 to 15 | 0.5 | 118.5 | Sound partial (0 extra pairs) |
| `ore_ont_10006` | 12 to 2 | 69.4 | 1,817.9 | Sound partial (byte-equal to unrooted) |

In the same four-thread Boat screen, development files whose rooted attempt hits a bound or
falls back during rooted setup show slowdowns tracked under roadmap item 1691, including
`ore_ont_16462` (622.8 ms to 10,117.0 ms, `dl_counting_over` and `dl_rooted_over`),
`ore_ont_1673` (1,045.4 ms to 8,958.8 ms, `dl_counting_over` and `dl_rooted_over`),
`ore_ont_10754` (21.1 ms to 804.6 ms, peak estimate 15.4 MiB to 690.5 MiB from 16,174,399
to 724,088,029 bytes, fallback without `dl_rooted_over`) and `ore_ont_15288` (74.0 ms to
1,262.3 ms, fallback without `dl_rooted_over`).

Against HermiT 1.4.5.519 on 3,040 fresh generated ontologies (`dl603/generate.py`, 250 per
family across 12 families plus 40 hand cases, seed `8232026`, one thread per file), HermiT
completed on 3,019 cases (21 HermiT timeouts or errors, zero Sparkles errors). All 2,554
complete Sparkles classifications matched HermiT exactly (2,891 of 3,019 exact overall
including 337 of 465 partial runs), and all 3,019 cases produced zero unsound extra
subsumptions, zero extra unsatisfiable classes and zero false inconsistencies.

Across 302 EL parity runs (all 298 `ore-el` files at one thread plus `go.ofn` and
`chebi_lite.ofn` at one and four threads) and all 59 EL-tier ORE 2015 DL development files,
default rooted classification produces zero byte-for-byte taxonomy differences against
`--no-rooted`.

The separate item 1690 partial EL timing qualification ran alone on `atlas` under both host
locks using one release `el_classify` binary built on `wally` with the allocation-free,
cooperatively polled pre-planner EL and rewrite-trigger scan. Each target verified
byte-for-byte identical taxonomy output and identical tier between `--no-rooted` and default
rooted before six interleaved `A,B,B,A` rounds (`--repeat 5` on `go.ofn` and
`chebi_lite.ofn`, `--repeat 3` on the six largest `ore-el` files), pinned to physical
P-cores (`taskset -c 0` for one thread, `taskset -c 0,2,4,6` for four threads). The raw run
record is retained in [intel-el-atlas-r3.json](runs/item-823-rooted-default/intel-el-atlas-r3.json). Seven
of ten benchmark cells stay within the Intel noise floor (both paired and round-level 95%
bootstrap intervals include `1.0`), including `go.ofn` at one and four threads,
`chebi_lite.ofn` at one and four threads, `ore_ont_15059.owl`, `ore_ont_3836.owl` and
`ore_ont_868.owl`. Three single-thread `ore-el` files measure small costs of `+0.67%` to
`+0.72%` (`ore_ont_1559.owl` at `1.0070x`, `+4.46 ms`; `ore_ont_3524.owl` at `1.0067x`,
`+3.54 ms`; and `ore_ont_13482.owl` at `1.0072x`, `+7.37 ms`), which item 1690 tracks
alongside quiet Intel confirmation of the ORE 2015 DL development corpus.

| File | Threads | `--no-rooted` median ms | Default median ms | Paired median ratio | 95% bootstrap interval | Delta ms |
|---|---:|---:|---:|---:|---|---:|
| `go.ofn` | 1 | 308.35 | 307.60 | 0.9977x | `[0.9945, 1.0016]` | -0.74 |
| `go.ofn` | 4 | 108.96 | 108.94 | 1.0004x | `[0.9950, 1.0040]` | -0.01 |
| `chebi_lite.ofn` | 1 | 765.17 | 765.15 | 1.0002x | `[0.9978, 1.0051]` | -0.03 |
| `chebi_lite.ofn` | 4 | 291.94 | 291.09 | 0.9980x | `[0.9937, 1.0051]` | -0.84 |
| `ore_ont_15059.owl` | 1 | 1,016.05 | 1,016.69 | 1.0002x | `[0.9957, 1.0054]` | +0.64 |
| `ore_ont_1559.owl` | 1 | 926.80 | 931.26 | 1.0070x | `[1.0040, 1.0142]` | +4.46 |
| `ore_ont_3836.owl` | 1 | 465.88 | 468.97 | 1.0053x | `[0.9874, 1.0075]` | +3.09 |
| `ore_ont_3524.owl` | 1 | 535.41 | 538.95 | 1.0067x | `[1.0048, 1.0120]` | +3.54 |
| `ore_ont_13482.owl` | 1 | 909.40 | 916.77 | 1.0072x | `[1.0045, 1.0099]` | +7.37 |
| `ore_ont_868.owl` | 1 | 1,459.28 | 1,460.31 | 1.0011x | `[0.9990, 1.0021]` | +1.02 |

## Per-holder witness inequalities beside counted loops

This Boat census is an approximate working development measurement of coverage, derived
work and taxonomy agreement for items 1555 and 1607. Published benchmark-host numbers
keep their own run records. On a Boat worker, the release `el_classify` binary compared
the baseline against the development build across all 640 `dl603` fixtures in six modes
and against HermiT 1.4.5.519.
No mode reported an error, an unentailed subsumption or a complete taxonomy that
disagreed with HermiT.

| Mode | Base whole | Tip whole | Base HermiT-exact | Tip HermiT-exact | Base left out | Tip left out | Base over bound | Tip over bound |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Default (counting off), 1T | 291 | 291 | 579 | 579 | 1,030 | 1,030 | 0 | 0 |
| Counting, 1T | 416 | 440 | 599 | 604 | 607 | 532 | 1 | 2 |
| Counting, 4T | 416 | 440 | 599 | 604 | 607 | 532 | 1 | 2 |
| Counting eager, 4T | 416 | 440 | 599 | 604 | 607 | 532 | 1 | 2 |
| Counting, no number order, 1T | 414 | 438 | 599 | 604 | 620 | 545 | 3 | 4 |
| Counting, no number order, 4T | 414 | 438 | 599 | 604 | 620 | 545 | 3 | 4 |

With counting on one thread, 25 fixtures leave fewer axioms out, 24 of them become whole,
and `sriq-002`, `sriq-023`, `sriq-028`, `sriq-041` and `sriq-044` become HermiT-exact.
Both item 1607 fixtures (`sriq-019` and `sriq-033`) take every axiom, decide consistency
and match HermiT across thread counts and number-order settings. Although the chosen
holder-conditional pass disables number-order rewrites, the discarded first normalization
pass still shifts expression IDs, so `sriq-041` derives 154,753 conclusions with number
order enabled and 194,659 with it disabled while producing the exact taxonomy in both.

`sriq-010` is the only fixture that newly exceeds the default 262,144-conclusion bound.
With a raised bound it takes all nine axioms in 526,240 conclusions. Under the stock
bound it retries with the witness-class encoding and restores the base taxonomy with one
excluded axiom. In two alternating approximate timing rounds on the same Boat worker, base
took 9.83 ms and 10.98 ms while the retry took 395.32 ms and 378.37 ms. Roadmap item 1670
tracks that cost. The five ORE 2015 DL development files with self restrictions or
reflexive properties give the same answers as base.

## Counting by default on ORE 2015 DL development files

Roadmap item 896 turned counting on by default. Release builds of `el_classify` ran on a
Boat worker across three arms. The baseline ran without counting and with `--counting`,
and the item 896 build ran with the default. A screen
classified the 207 development files once each on four threads with a 300 s limit. The
reader refuses `ore_ont_9881` in every arm. On 203 of the other 206 files the default gives
the taxonomy bytes, completeness, consistency and incomplete classes of the baseline
without counting, including all 59 files that the EL rules classify. On `ore_ont_6485`,
`ore_ont_6952` and `ore_ont_10140` it gives complete taxonomies, which agree with those of
Konclude 0.7.0 once both are read as the same subsumptions. The 3,868 classifier fixtures
ran the same arms on one thread. Of them, 3,708 give the answer of the baseline without
counting and 150 answer in full where that baseline does not. Ten have self restrictions or
reflexive properties beside counting, and two of these, `sriq-019` and `sriq-033`, gave a
weaker answer until item 1555 resolved item 1607. The follow-up commit, which reads the
fillers of number restrictions as the normalization does when it decides whether an axiom
needs counting, gives the same answers on all 207 development files in a second screen and
the same answers and conclusion counts on all fixtures on one thread. Its conclusion
counts on four threads vary as much as two runs of one build do.

The 39 files that the screen or earlier measurements flagged then ran on one thread, in
two interleaved rounds of five classifications per arm. The table gives the ratio of the
default's median to the median of the baseline without counting.

| File | Round 1 ratio | Round 2 ratio | Default medians, ms | Medians without counting, ms |
|---|---:|---:|---:|---:|
| `ore_ont_6485` | 4.20 | 3.96 | 49.9 and 48.9 | 11.9 and 12.4 |
| `ore_ont_541` | 1.10 | 1.04 | 2,689.4 and 2,324.8 | 2,446.2 and 2,240.7 |
| `ore_ont_14817` | 1.01 | 1.29 | 4,403.7 and 4,449.5 | 4,367.8 and 3,456.6 |
| `ore_ont_9663` | 1.11 | 0.89 | 7,164.5 and 8,425.0 | 6,483.6 and 9,455.8 |
| `ore_ont_6952` | 0.44 | 0.39 | 1,289.2 and 1,247.7 | 2,960.4 and 3,162.5 |
| `ore_ont_10140` | 0.27 | 0.27 | 1,492.9 and 1,493.5 | 5,614.8 and 5,515.9 |

No other file of the 39 takes more than 1.66 times its run without counting in either
round. Seventeen files that make no counting attempt and derive the same conclusions in
both arms take 1.01 to 1.66 times in both rounds, and roadmap item 1608 holds one line for
each. These Boat timings are approximate and decide no small difference. The other 167
readable files ran only in the four-thread screen. Roadmap item 1605 repeats the
comparison on `atlas`. `ore_ont_6485` stays above item 896's bound of twice the run without
counting under an exception that the maintainer granted for its complete taxonomy, and
item 1606 follows that cost.

## Datatype components above the eager cap

On stanley, release `el_classify` completed ORE 2015 DL file 6446 at the stock
counting bound of 262,144 work units on one and four threads. Three of its 34
datatype components used the local rule. The other components supplied 80
eager clauses. An unconditional assertion on a named individual contradicts
the range of its property. The resulting counting run used two work units,
stored one clause and took all 15 outside-EL axioms. Sparkles and HermiT
1.4.5.519 agreed on inconsistency and the full taxonomy of 35 classes,
including the two built-ins.

Two consistent ontologies each require 370 distinct singleton values on one
property across different classes, with 68,265 possible value pairs. One has a
functional superproperty and the other has an explicit maximum of one on the
class that requires both endpoint values. Each includes a functional object
property to activate counting and a class that can choose either endpoint. At one and four threads both
classifications took every axiom. The general checker used 3,949 work units
and the scalar rule used 951. The class requiring both values was unsatisfiable
in each, and all 375 classes and their subsumptions matched HermiT.

The input for ORE 6446 is `pool_sample/files/ore_ont_6446.owl` in
`ore2015_sample.zip` from Zenodo record 18578. Its SHA-256 is
`5bec1016e6e08740f1c442e2fa06ba47ad532ddd549f851bfd4ff89742faf55d`.
The [run record](runs/2026-12-08-above-cap-stanley/README.md) gives the build settings,
commands and fixture hashes for all three comparisons.

## Data attempts in counting classification

The item 1386 development measurements use release `el_classify` binaries on a Boat worker.
Boat timings are approximate development measurements and do not replace a quiet
Intel comparison. An earlier pre-signing working-tree build (`tip1`) produced
the initial two-mode four-thread sweep, and the signed implementation build produced the
one-thread and four-mode sweeps. All runs use only the ORE 2015 DL development
corpus (207 files, of which `ore_ont_9881` fails to parse in every arm, leaving 206
parsable files) and the Kepler16b closure with its thirteen probes.

On one thread with three classifications per process and arms interleaved per input
and mode, the signed build compares against the baseline on the newly
complete and bound-overrun files as follows. Every newly complete answer matches
HermiT 1.4.5.519 with zero missing pairs, zero extra pairs and zero unsatisfiable
class differences.

| File | Mode | Outside (base to tip) | Base median ms | Tip median ms | HermiT 1.4.5.519 parity |
|---|---|---:|---:|---:|---|
| `ore_ont_1445` | `count` | 1 to 0 | 2.08 | 50.14 | Exact match, complete |
| `ore_ont_3231` | `count` | 5 to 0 | 1.97 | 110.15 | Exact match, complete |
| `ore_ont_7584` | `count` | 3 to 0 | 1.70 | 86.87 | Exact match, complete |
| `ore_ont_7639` | `count` | 2 to 0 | 0.18 | 0.48 | Exact match, complete |
| `ore_ont_13306` | `count` | 3 to 0 | 0.27 | 0.58 | Exact match, 15 missing recovered |
| `ore_ont_15273` | `count` | 63 to 0 | 4.00 | 34.08 | Exact match, 5 missing recovered |
| `ore_ont_11401` | `count` | 15 to 0 | 0.50 | 4.51 | Exact match, 9 missing recovered |
| `ore_ont_12536` | `count` | 7 to 0 | 32.21 | 162.77 | Exact match, 13 missing recovered |
| `ore_ont_7525` | `count` | 12 to 0 | 0.72 | 4.13 | Exact match, complete |
| `ore_ont_10321` | `count-rooted` | 1 to 0 | 0.25 | 0.79 | Exact match, complete |
| `ore_ont_9904` | `count-rooted` | 6 to 0 | 0.50 | 25.00 | Exact match, complete |
| `ore_ont_8273` | `count` | 51 to 51 | 13.69 | 538.91 | Unchanged answer after counting bound |
| `ore_ont_15993` | `count` | 43 to 43 | 0.74 | 199.32 | Unchanged answer after counting bound |

In the same one-thread run, `ore_ont_9904` without counting and with the rooted
option took 25.64 ms on the baseline and 25.68 ms on the signed build, and all 56 Kepler16b
rows across the closure and thirteen probes kept their answers, with rooted counting
attempts declining for item 1283's Nom rule and adding about 1 to 3 ms. With
`--counting --no-number-order` on the signed build at one thread, `ore_ont_7639`,
`ore_ont_13306`, `ore_ont_15273`, `ore_ont_11401` and `ore_ont_7525` still finish
completely with HermiT's taxonomy, while `ore_ont_1445`, `ore_ont_3231`,
`ore_ont_7584` and `ore_ont_12536` pass the counting bound in 364 to 506 ms and fall
back with zero extra pairs.

Two four-thread development sweeps (one classification per process, arms interleaved)
cover all 206 parsable ORE 2015 DL development files. The initial two-mode sweep
compared the baseline against the interim build `tip1` in `nocount` and `count`,
finding 206 byte-identical taxonomies without counting and nine newly complete
HermiT-exact files plus the two counting-bound overruns with counting. The signed
four-mode sweep compared the baseline against the signed build across `nocount`,
`nocount-rooted`, `count` and `count-rooted`:

| Mode (4 threads) | Unchanged (taxonomy and coverage) | Changed taxonomies | Changed to complete | HermiT 1.4.5.519 exact matches (newly complete) | Extra pairs (newly complete) |
|---|---:|---:|---:|---:|---:|
| `nocount` | 206 / 206 | 0 | 0 | Unmeasured (byte-equal to base) | — |
| `nocount-rooted` | 206 / 206 | 0 | 0 | Unmeasured (byte-equal to base) | — |
| `count` | 197 / 206 | 4 | 9 | 9 / 9 | 0 |
| `count-rooted` | 195 / 206 | 4 | 11 | 11 / 11 | 0 |

The HermiT 1.4.5.519 comparison covers the 20 newly complete cells across `count` and
`count-rooted`, where every checked cell matches HermiT with zero extra pairs. All
remaining cells, including both uncounted modes, were verified byte-equal to the
baseline in taxonomy and coverage and were not measured against HermiT. Four
of the newly complete files recover missing subsumptions, so 4 / 206 taxonomies change
and 202 / 206 taxonomies remain byte-equal in both counting modes, while coverage
changes from partial to complete on 9 / 206 files in `count` (197 / 206 unchanged in
both taxonomy and coverage) and 11 / 206 files in `count-rooted` (195 / 206 unchanged in
both taxonomy and coverage). The eleven newly complete files in `count-rooted` are the
nine `count` files plus `ore_ont_10321` and `ore_ont_9904`. Across the four-thread
`count` runs on the signed build, eight data-attempt
files exceed twice their uncounted four-thread time (`ore_ont_1445`, `ore_ont_3231`,
`ore_ont_7584`, `ore_ont_12536`, `ore_ont_13306`, `ore_ont_15273`, `ore_ont_8273` and
`ore_ont_15993`). In `count-rooted`, three files pass the counting bound
(`ore_ont_8273`, `ore_ont_15993` and `ore_ont_11895`), seven pass the rooted bound
(`ore_ont_10594`, `ore_ont_10888`, `ore_ont_14767`, `ore_ont_16289`, `ore_ont_1823`,
`ore_ont_3789` and `ore_ont_9002`), and two of the 39 `count-rooted` declines exceed
twice their baseline time (`ore_ont_10409` and `ore_ont_1685`), all returning
byte-identical taxonomies and unchanged coverage. Roadmap items 1665 and 1666 track
recovery and quiet Intel confirmation for the counting default of item 896.

## Kept classification with assertions

The item 590 development comparison runs the release `kept_assertions_bench`
example on a Boat worker. The input is the 60,668-axiom synthetic EL+ABox
ontology (`bench_abox.ofn`, 52,668
TBox axioms, 5,000 `ClassAssertion` axioms, 3,000 `ObjectPropertyAssertion`
axioms, and 112,665 triples loaded into a persistent `Dataset`). Each
configuration runs 11 rounds of a 2-assertion insert, an EL DL-query instance
retrieval against `:C1`, and the matching 2-assertion delete, checking exact
consistency, completeness, exclusion, reduced-taxonomy axiom, and DL-query
instance parity against a fresh `no_cache: true` run on all 33 checks per
configuration (99 of 99 checks passed). Because each delete immediately
follows a DL query that temporarily inserted query-class and
declared-individual axioms into the saturation, delete times include removing
that DL-query overlay while insert times measure a direct assertion edit.
The classifier estimate column reports each configuration's final insertion
round `classification.stats.memory` in MiB (bytes divided by 1,048,576) for
kept and fresh runs. The maximum kept-insertion `classification.stats.peak_memory`
across the 11 rounds was 27.96 MiB on one thread and 56.18 MiB on four threads.
These figures reflect classifier statistics only and do not include the facade's
retained `KeptAssertions` map, auxiliary slot and publication bytes, whole-request
peak, or process resident memory.
These are approximate Boat development measurements pending confirmation on
the benchmark host.

| Mode | Threads | Kept add (ms) | Fresh add (ms) | Kept del after DL query (ms) | Fresh del (ms) | DL instances kept / fresh (ms) | Kept / fresh classifier estimate (MiB) |
|---|---:|---:|---:|---:|---:|---:|---:|
| Default | 1 | 37.33 (`idx=19.22`, `sat=0.19`, `tax=3.67`) | 355.87 (9.53×) | 106.13 | 326.41 (3.08×) | 138.18 / 368.77 (2.67×) | 26.49 / 22.41 |
| Default | 4 | 24.43 (`idx=14.32`, `sat=0.26`, `tax=3.42`) | 331.49 (13.57×) | 85.04 | 324.01 (3.81×) | 98.16 / 362.23 (3.69×) | 29.82 / 23.64 |
| EL-only | 1 | 36.81 (`idx=15.57`, `sat=0.17`, `tax=3.91`) | 356.87 (9.69×) | 103.60 | 322.01 (3.11×) | 119.31 / 338.71 (2.84×) | 26.49 / 22.41 |

## Rooted maximal literal selection

The item 1524 development comparison uses the release `el_classify` example
on a Boat worker. Both builds use one thread and the same
rooted options per input. A selector diagnostic also compares the two
algorithms in one release binary, pairing the new selector against the
original pairwise loop. It reuses a warmed output vector,
orders successor and ground keys in ascending order, and checks each head's
selected literals before timing. The times are approximate development
measurements.

| Head of 128 atoms | Pairwise median per head | New selector median per head |
|---|---:|---:|
| Named classes over the local variable | 253.8 µs | 1.26 µs |
| Atoms over successors | 166.0 µs | 2.87 µs |
| Function-free ground atoms | 79.2 µs | 2.60 µs |

The selector diagnostic also covers widths 1, 2, 4, 8, 32 and 512, with mixed
and equality heads as controls. The direct two-literal path took 25.4 ns
against 39.6 ns for a pairwise ground head. The whole-classification comparison
uses generated disjunctions over 2 to 256 named classes at a local variable,
an individual, or an existential filler. All 15 generated ontologies and five
checked-in rooted fixtures give identical taxonomies, status and conclusion
counts against the baseline. With 128 alternatives the median classification
time fell from 88.8 to 79.0 ms at the local variable, from 99.6 to 90.7 ms at the
individual, and from 96.0 to 80.6 ms in the existential filler.

## Rooted work on part022 p01 and C4

The release classifier on a Boat worker
ran both generated ontologies with the ground-body cut enabled and a fixed
default bound of 524,288. Each queue order ran with selection on and off,
marker modes 0, 129 and 1, borrowed and owned classification, one cautious
thread and four threads with eager expansion. The measurements below count
derived conclusions from two retained paired runs. Each complete answer agreed
with the named taxonomy from HermiT 1.4.5.

| Ontology | Ordinary queue | Weighted rooted queue |
|---|---:|---:|
| part022 p01 | Completes 7 of 24 cells. The 6 borrowed selection-on cells take 461,454–509,883, one borrowed selection-off cell takes 515,846, and the other 17 cells fall back. | 276,317–515,974 across all 24 cells. |
| C4 | 311,854–384,946 across all 24 cells after the universal-existential rewrite. | 148,862–196,160 across all 24 cells. |

With the weighted rooted queue enabled on part022 p01 and selection off,
borrowed runs take 360,352, 413,846 and 493,620
conclusions in marker modes 0, 129 and 1 on one cautious thread. Four eager
threads take 378,317, 432,853 and 515,974. Owned runs take 276,317, 301,189 and
321,268 on one cautious thread and 289,076, 314,641 and 335,450 on four eager
threads.

## Rooted at-most agreement

The release classifier on a Boat worker classified 3,000 generated ontologies in
each set with rooted counting. Each input ran on one and four threads with cautious
and eager expansion. HermiT 1.4.5.519 checked consistency, unsatisfiable classes and
the subsumptions between named classes for every complete answer. The
[run record](runs/2026-11-28-rooted-atmost-boat/record.json)
identifies the baseline and candidate builds and the
[raw results](runs/2026-11-28-rooted-atmost-boat/agreement.tar.gz)
include the generators and HermiT references.

| Generated set | Baseline complete | Baseline disagreements | Ground counting complete | Ground counting disagreements |
|---|---:|---:|---:|---:|
| At-most | 10,222 | 312 | 10,128 | 0 |
| Qualified at-most | 10,894 | 256 | 10,710 | 0 |

All 568 formerly incorrect answers finished and agreed with HermiT. The existing
work bound excluded 118 formerly correct answers on the first set and 184 on the
second. The first set gained 24 other complete answers. Both versions rejected 377
inputs where duplicate union operands collapse to one. Replacing each such union
with its operand produced 1,448 complete answers in 1,508 runs, all agreeing
with HermiT. Roadmap item 1319 tracks the parser rejections.

On inputs and configurations completed by both versions, total derived conclusions
changed by -9.1% and +2.9% on the two sets. The median ratios were
1.000 and 1.001, the 95th percentiles were 1.24 and 1.19, and the maxima
were 7.58 and 5.52. Of 20,814 jointly completed configurations, 72 more than doubled
their conclusions. Total DL work increased by 7.2% and 17.5%. A maximum of two with
three neighbours can introduce three alternative equalities into subsequent inferences.
The next section measures the rules that item 1232 adds against that cost.

## Repeated counting products

The release classifier on a Boat worker ran the two generated sets of the previous
section and the generated and fixture gate corpora at the baseline and with item
1232's rules. HermiT 1.4.5.519 checked each complete answer that
has a HermiT reference, as before. The
[run record](runs/2026-11-28-counting-products-boat/record.json) identifies both builds,
and the [raw results](runs/2026-11-28-counting-products-boat/results.tar.xz) hold every
row.

| Inputs and route | Attempts | Parsed | Complete before | Complete after | Lost | Checked | Disagreements | DL work after |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| At-most, rooted counting | 12,000 | 10,492 | 10,144 | 10,144 | 0 | 10,144 | 0 | -0.46% |
| Qualified at-most, rooted counting | 12,000 | 12,000 | 10,894 | 10,898 | 0 | 10,898 | 0 | -0.41% |
| Gate corpora, rooted counting | 93,316 | 90,472 | 34,924 | 34,928 | 0 | 34,704 | 0 | -0.36% |
| Gate corpora, rooted | 93,316 | 90,472 | 17,922 | 17,926 | 0 | 17,858 | 0 | -0.33% |
| Gate corpora, counting | 93,316 | 90,472 | 5,992 | 5,992 | 0 | 5,980 | 0 | 0.00% |

An attempt is one input on one configuration, and a parsed attempt is one that the
classifier could read. Both builds reject the same 1,508 attempts of the at-most set and
the same 2,844 attempts of each gate route at parse time. The checked column counts the
complete answers on the candidate build that have a HermiT reference, and the disagreements are
among those answers. The last column compares DL work, the Tier D conclusions that the
work bound counts, over the configurations that both builds complete. The total
conclusions of the whole saturation on those configurations changed by less than 0.01%
on every route.

The gate corpora gain f1-chain c2766 and c3138 on one and four threads with cautious
expansion. With the bound raised, c2766 needs 482,968 Tier D conclusions instead of
532,319 against the rooted bound of 524,288. Against the baseline of the
previous section, 130 formerly correct configurations of the at-most set and 218 of the
qualified set still exceed the bound.

A [second run record](runs/2026-11-28-counting-products-r1-boat/record.json) on a Boat
worker ran exactly those 348 configurations on the follow-up build that polls the
replay filter and the comparison of waiting choices and streams the choices of contexts
that promote to the root. On them and on 150 sampled complete configurations of each set,
it gives the same completion, DL work and conclusions as the initial item 1232 build. With the at-most
rule at individuals off, all 130 configurations of the at-most set and 214 of the
qualified set finish with HermiT's answers. The other 4 give the same row as with the
rule on, a Tier D run over its budget that leaves axioms out. Shared root facts
finish 10 and 80 of them with HermiT's answers, and constant merging and the equality
rewrites to known query atoms finish none. Roadmap item 1465 follows them.

The same record times the pruning with that binary, running each case with
`SPARKLES_ROOTED_GROUND_PRUNE` unset and `=0` in the order A, B, B, A, one run at a time.
Boat timings are approximate. On the 5,263 configurations of the generated sets that
completed on one thread with cautious expansion, both arms complete, and this timing run
checks no taxonomy. Their median times sum to 39.35 s with pruning and 39.31 s without, a
difference of 0.1% against 0.7% between the two runs of the pruning arm. On the 233 of
them whose DL work the pruning lowers, by 1.8% in all, the sums are 6.70 s and 6.71 s.
The sum of each run's maximum resident memory differs by 0.02% over the 5,263 and by
0.07% over the 233. The 12 f1 fixture configurations give the same completion and DL
work in both arms over ten rounds, and their median times sum to within 0.1%.

A [third run record](runs/2026-11-28-counting-products-r2-boat/record.json) on the same
worker measures a constructed worst case and the answers that depend on the pruning, on
the tree of the follow-up that polls inside one wide clause or choice. A unit test drains
one ground product whose 4,096 waiting choices contain none of each other, with pruning
on and off in the order A, B, B, A for five rounds. When the choices have one literal
each, the comparison tells them apart by length, and the product takes a median of
7.05 ms with pruning and 0.40 ms without, with peak admitted memory of 1.09 MB and
0.86 MB. When each choice holds a shared prefix of 64 to 127 literals and a literal of its
own, every subset test scans the shorter prefix, and the product takes 844 ms against
1.74 ms with a deriver that costs nothing and 770 ms against 7.35 ms with the context's
own derivation. Its peak admitted memory is 10.5 MB against 6.9 MB with the first deriver
and 13.0 MB against 12.7 MB with the second. The comparisons count toward no work bound,
so only the deadline and cancellation limit this cost, and the two opt-in modes alone
reach it. The qualified at-most configurations that item 1232 gained, q2001157 and
q2002027 on one and four threads with eager expansion, finish with HermiT's answers with
pruning and stop at the Tier D budget without it. Roadmap item 1576 follows the cost of
the comparison.

## Recovered bounds after repaired selection

On a Boat worker, the rooted classifier ran the original generated
s2-g2-011 and the prepared shoi-022 with its equal individuals already merged.
All rows used eager expansion with `rooted_merge` and equality splitting off.
Baseline work comes from
the same input and settings at a diagnostic cap of 2,000,000 because the
524,288-conclusion cap stops those runs. The recovered runs use 524,288 and
finish with no differences against HermiT in consistency, unsatisfiability
or named-class subsumptions.

| Fixture | Selection | Threads | Baseline conclusions | Recovered conclusions |
|---|---|---:|---:|---:|
| s2-g2-011 | Repaired | 1 and 4 | 789,533 | 43,228 |
| s2-g2-011 | Off | 1 and 4 | 786,388 | 42,114 |
| shoi-022 premerged | Repaired | 1 and 4 | 549,214 | 512,956 |

The raised-bound control with item 1406's equality pruning alone needed
759,341 conclusions for s2-g2-011 and 514,970 for premerged shoi-022 at four
threads. Item 1337's notice deferral alone in its development build left the
two repaired-selection eager inputs over the fixed cap, at 787,135 and
549,147 conclusions at the raised cap. The [F24 argument](../../specs/F24-owl-classification/SPEC.md#recovered-bounds-after-repaired-selection)
describes the key and promotion reductions.

## Pre-derivation subsumption pruning in rooted runs

This Boat census is an approximate working development measurement of counted work,
completion coverage and HermiT agreement for item 1435. Published benchmark-host numbers
keep their own run records. Release builds of `el_classify` ran on a Boat worker,
comparing the baseline against the item 1435 candidate under the default 524,288
counted-work cap against HermiT 1.4.5.519. The raw per-file census logs, five-run timing
samples and taxonomy comparison outputs from this working run were not archived as a
retained run record, so the summary tables below cannot be independently audited from
checked-in raw artifacts.

On `s1-g1-112` with shared facts and constant merging, traced derived conclusions drop
from 291,963 to 24,508 (91.6% fewer), including `rpredc` from 63,320 to 2,304,
`eq:fc>c` from 47,596 to 447, `eq:fx>c` from 17,040 to 560 and `onrole` from 32,225 to
1,503. Classifier outputs match HermiT's taxonomy and were observed to hold 21,975 stored
clauses in both arms. The table reports counted work and five-run median wall times.

| Mode on `s1-g1-112` | Baseline counted work | Candidate counted work | Baseline median, ms | Candidate median, ms | Observed `dl_stored` |
|---|---:|---:|---:|---:|---:|
| Shared facts and merge, 1T | 292,638 | 93,569 | 256.7 | 222.4 | 21,975 in both |
| Shared facts and merge, 4T eager | 292,638 | 93,569 | 260.1 | 226.0 | 21,975 in both |

Across the 2,052 displayed rooted cohort runs (450 × 4 on `gen`, 50 × 2 on `shoi` and
76 × 2 on the `dl1061` family), zero completed runs lose HermiT agreement, zero
one-thread cohort runs were observed to change `dl_stored`, and
`SPARKLES_ROOTED_SUBSUMED=0` restores exact baseline counts.

| Cohort and mode | Completed, base -> candidate | Counted work change | HermiT diffs |
|---|---:|---:|---:|
| `gen` (450 files), shared facts and merge, 1T | 416 -> 420 | -64.1% | 0 new |
| `gen` (450 files), shared facts and merge, 4T eager | 416 -> 420 | -64.4% | 0 new |
| `gen` (450 files), plain rooted, 1T | 401 -> 411 | -71.8% | 0 new |
| `gen` (450 files), plain rooted, 4T eager | 398 -> 410 | -72.0% | 0 new |
| `shoi` (50 files), shared facts, merge and split, 1T | 50 -> 50 | -39.3% | 0 |
| `shoi` (50 files), shared facts, merge and split, 4T eager | 50 -> 50 | -39.8% | 0 |
| `dl1061` family (76 files), shared facts and merge, 1T | 76 -> 76 | -11.0% | 0 |
| `dl1061` family (76 files), plain rooted, 1T | 76 -> 76 | -46.7% | 0 |

On the 206 readable ORE 2015 DL development files, the historical unrooted default kept
all 130 completions with identical counted work (11,014,292) and zero taxonomy differences.
Forced rooted classification with shared facts and merging keeps all 141 completions and
zero taxonomy differences while cutting total counted work from 16,054,421 to 15,259,228
(-5.0%). On GO and ChEBI lite, taxonomies are identical. The [F24 argument](../../specs/F24-owl-classification/SPEC.md#item-1435-pre-derivation-subsumption-pruning-in-rooted-runs)
records the soundness proof and billing rule.

The public fixture comparison ran one cautious thread and four eager threads.
All 76 nominal fixtures and all 50 SHOI fixtures gave exact HermiT taxonomies.
The SHOI comparison enabled shared facts, constant merging and equality splitting.
On the 393 generated key and top-property inputs Sparkles could parse, seven
additional configurations finished and agreed with HermiT. Every previously
exact configuration remained exact. The two recorded differences for
s2-g2-150 were present in both versions.

## Universal-property cases in rooted classification

The release classifier on a Boat worker checked the 36 generated item 805
inputs in the original rooted work-bound cohort. The cap was 524,288 conclusions
per input. HermiT 1.4.5.519 supplied consistency, unsatisfiable classes and the closed
named subsumptions. Both arms enabled shared facts, constant merging, named equality
splitting and known-atom equality pruning.

| Rooted configuration | Exact complete on one thread | Exact complete on four eager threads |
|---|---:|---:|
| Existing hub rewriting | 13 of 36 | 13 of 36 |
| Universal-property cases | 36 of 36 | 36 of 36 |

The case work includes the original probe, the terminal leaves and all merge and
equality-split restarts.

Item 1500 re-measured the universal-property route on a Boat worker, comparing the
item 1500 candidate against the baseline with the same rooted switches and 524,288
conclusion cap, as recorded in the
[run record](runs/2026-11-29-universal-probes-boat/record.json) and its
archived raw rows. Boat timings are approximate working medians over five interleaved runs
per arm and do not replace quiet Intel measurements.

| Fixture | Schedule | Existing path (`tc=0`) | Base (`tc=1`) | Item 1500 (`tc=1`) | HermiT parity |
|---|---|---:|---:|---:|---|
| `s1-g1-049` | 1T | 72,401 (148.35 ms) | 311,066 (357.33 ms) | 72,401 (133.25 ms) | Exact |
| `s1-g1-049` | 4T eager | 76,149 (125.07 ms) | 322,000 (370.45 ms) | 76,149 (124.36 ms) | Exact |
| `s2-g2-153` | 1T | 276,809 (396.36 ms) | 434,215 (574.92 ms) | 271,362 (373.66 ms) | Exact |
| `s2-g2-153` | 4T eager | 277,470 (392.70 ms) | 435,324 (574.22 ms) | 272,112 (391.71 ms) | Exact |
| `s2-g2-156` | 1T | 17,481 (42.00 ms) | 265,554 (371.09 ms) | 17,481 (46.73 ms) | Exact |
| `s2-g2-156` | 4T eager | 18,153 (40.64 ms) | 278,562 (383.01 ms) | 18,153 (32.53 ms) | Exact |
| `s2-g2-209` | 1T | 16,203 (43.08 ms) | 16,203 (36.01 ms) | 16,203 (37.35 ms) | Exact |
| `s2-g2-209` | 4T eager | 16,359 (36.43 ms) | 16,359 (52.10 ms) | 16,359 (37.64 ms) | Exact |
| `s2-g2-209` (`probe=8192`) | 1T | 18,459 (52.17 ms) | 90,243 (108.03 ms) | 18,459 (29.69 ms) | Exact |
| `s2-g2-299` | 1T | 33,507 (52.89 ms) | 79,456 (78.53 ms) | 33,507 (53.94 ms) | Exact |
| `s2-g2-299` | 4T eager | 33,507 (38.88 ms) | 79,541 (79.05 ms) | 33,507 (66.14 ms) | Exact |

Tallied across every file in the full public suites on both one thread and four eager
threads without filtering on baseline exit status, every file carries a HermiT 1.4.5.519
reference (612 of 612). The candidate build completes all 36 work-bound targets with
exact HermiT taxonomies (peak 448,540 conclusions on one thread and 431,668 on four,
recovering all four baseline `tc=1` panics `s2-g2-020`, `s2-g2-030`, `s2-g2-121` and
`s2-g2-187` with exact HermiT parity), all 447 in-fragment generated files out of 450
(446 exact HermiT matches plus the pre-existing `s2-g2-150` difference, which matches
`tc=0` in both normalized taxonomy and raw taxonomy file bytes, while
recovering all 11 baseline `tc=1` panics with exact HermiT parity and leaving only the
three out-of-fragment files `s1-g1-016`, `s1-g1-041` and `s1-g1-080` incomplete), all 50
`shoi` fixtures and all 76 `dl1061` fixtures with exact HermiT parity. Across the 426
generated fixtures that completed on both paths (418 paired completions on baseline
`tc=1`), inputs exceeding `tc=0` conclusions drop from 11 on one thread and 10 on four to
one (`s2-g2-089` at 292,131 against 253,110). Inputs that still require universal-property
splitting pay the
deeper probe (`s2-g2-142` moves from 366,659 to 448,540 on one thread, `s2-g2-127` from
351,005 to 404,789 and `s2-g2-275` from 299,264 to 417,143); roadmap item 1715 follows
those remaining probe costs. The
[classification spec](../../specs/F24-owl-classification/SPEC.md#item-1405-cases-over-the-universal-property)
describes the ontology transformations, probe thresholds and shared cap.

## Universal holder lookup on ORE 2015 DL development files

Release builds ran on a Boat worker with one thread and a 524,288-conclusion bound. The census
selected 22 development files with universal and union syntax or as controls.
Every file ran in ordinary and counting mode, and four also ran in rooted
mode. The counters cover ordinary successor edges with a clause store. They
include work from disjunctive attempts that fell back to a lower tier.

| Mode | Runs that reached the stored-holder lookup | Keys before filtering | Keys after filtering | Non-unit holders matching the edge role | Conditional conclusions emitted |
|---|---:|---:|---:|---:|---:|
| Ordinary | 2 of 22 | 373,949 | 163,256 | 13,219 | 401,691 |
| Counting | 2 of 22 | 730,607 | 341,750 | 27,588 | 953,458 |
| Rooted | 1 of 4 | 380 | 80 | 0 | 0 |

The ordinary runs with activity were `ore_ont_541` and `ore_ont_12141`.
`ore_ont_12698` did no stored-holder work at this call site on the ordinary,
counting or rooted routes in this census.

A prototype indexed holders by required role and probed the applicable postings
when their cost estimate was at most half a local scan. On the 5,526 ordinary
calls where it qualified, it visited 33,871 postings. The bit filter alone
left 158,450 local keys to consider on those calls.

Each timing group used six interleaved rounds of fresh processes. All 54
runs agreed on taxonomy bytes, completion and fallback flags, and work
counters. Both modes of `ore_ont_541` fell back at the work bound. The
classification time includes the disjunctive attempts before fallback.

| Input and mode | Baseline median, ms | Bit median, ms | Reverse index median, ms | Paired reverse index to bit median |
|---|---:|---:|---:|---:|
| `ore_ont_541`, ordinary | 1,593.406 | 1,594.201 | 1,569.306 | 1.004 |
| `ore_ont_541`, counting | 6,134.967 | 5,901.545 | 5,950.612 | 0.998 |
| `ore_ont_12141`, ordinary | 35.224 | 33.735 | 34.375 | 1.046 |

These Boat timings are approximate. The paired ratios varied in direction on
all three groups. The packed bit is the shipped lookup optimization.

## Rooted equality pruning on ORE 2015 DL development files

This Boat census is a working measurement of derived work and taxonomy
agreement. Published benchmark-host results have their own run records.
On a Boat worker, the original-input arm ran the unpatched release
example `el_classify`.
Each pair used the same ontology and the same 524,288-conclusion cap,
once with `SPARKLES_ROOTED_EQ_KNOWN=0` and once with `SPARKLES_ROOTED_EQ_KNOWN=1`.
One-thread cautious runs used both the stock settings and shared facts with
constant merging. The historical bound cases are the 12 development files
that exceeded the cap in the earlier census. These files also ran with shared facts
and merging and four threads requested in eager mode. Item 1061 measures
`ore_ont_14924` and `ore_ont_15803` separately.

| Original input cohort | Files | Switch pairs | Pairs with identical taxonomies |
|---|---:|---:|---:|
| Historical bound cases | 12 | 36 | 36 |
| Top-property cases | 6 | 12 | 12 |
| Controls | 3 | 6 | 6 |

The original historical bound cases and top-property files report zero DL
work with either switch setting. The controls `ore_ont_3250` and
`ore_ont_5857` run within the cap. The first is partial with 15 left-out
axioms. Sharing and merging reduce its work from 6,006 to 2,104 conclusions.
The second is complete at 510,083 conclusions with stock settings
and 510,069 with sharing and merging, and its taxonomy agrees exactly with
HermiT's. The equality switch changes neither control's work.
The [F24 rationale](../../specs/F24-owl-classification/SPEC.md#equality-rewrites-to-known-query-atoms-item-1284)
describes which products the cut can omit.

The diagnostic binary `el_classify_ablated` was built from the same baseline
with the `dl_eq.rs` scan-polling patch applied. It also bypassed
item 1286's two Horn-share routing decisions and applied the data and
anonymous-individual ablation to the top-property files. The diagnostic
runs requested one cautious thread with and without shared facts and merging.

| Cohort with the routing bypass | Files | Switch pairs | Work-bound pairs | DL memory pairs | Pairs with partial DL work |
|---|---:|---:|---:|---:|---:|
| Historical bound cases | 12 | 24 | 24 | 0 | 0 |
| Top-property ablations | 6 | 12 | 9 | 2 | 1 |

All 36 pairs give byte-identical taxonomies across the equality switch.
The ablated `ore_ont_15516` is the only diagnostic file to finish within
the bound. It derives 60,715 conclusions and leaves 17 axioms out with
shared facts and merging, and its taxonomy agrees exactly with HermiT's.
Without those switches it exhausts the bound and misses 7,008 reference
edges.
`ore_ont_15993` reaches the DL memory budget in both configurations.

Four diagnostic files also ran with shared facts and merging at a cap of
8,388,608 conclusions. Each pair produced the same taxonomy.

| Original file | Equality cut off | Equality cut on |
|---|---:|---:|
| `ore_ont_10006` | 646,479 conclusions | 626,360 conclusions |
| `ore_ont_16462` | 6,963,231 conclusions | 4,467,610 conclusions |
| `ore_ont_12698` | Work bound | Work bound |
| `ore_ont_9540` | DL memory budget | DL memory budget |

Both wider-bound finishers agree exactly with HermiT and leave two axioms
out. Each still needs more than 524,288 conclusions with the cut on.
`ore_ont_12698` and `ore_ont_9540` miss 2,152 and 10 reference edges
after fallback.

The taxonomy check compares named signatures and mutual entailment of
subclass and equivalence edges. HermiT 1.4.5.519 takes the original files for the
original-input comparison and the exported filtered axioms for the
ablation comparison.

HermiT references are available for 15 of the 21 original files. Eight
taxonomies match exactly, and seven leave out reference edges. Every
available comparison has the same named signature and zero extra edges
in both switch settings. The other six originals yield three HermiT
timeouts, two heap failures and one refusal of SWRL built-in atoms.
The ablated `ore_ont_9654` also times out in HermiT.

The separate `ore_ont_7192` probe reaches a 120-second external deadline
with either switch setting. It returns no taxonomy or internal-bound
status.

## Rooted redundancy elision and pure top-universals on development files

This Boat census is approximate development evidence for item 1284 and not a
benchmark-host timing result. Release builds of `el_classify` ran on a Boat
worker comparing the baseline against the full ordinary census change arm. After
selective role-hierarchy lookup in `on_role`, index-build budget admission and
shared cooperative polling were added, a follow-up release build re-checked all
ordinary-route rows in the table below together with the `ore_ont_10006` and
`ore_ont_1673` Horn controls and reproduced identical DL work units,
stored-clause counts, left-out axiom counts and byte-identical taxonomies.
Unrooted runs stay unchanged.

The census covers 28 inputs across five cohorts. They are the 12 unsealed ORE
2015 DL development cases from the historical census, item 1282's six ablated
and six original top-property files, three controls (`ore_ont_10362`,
`ore_ont_3250` and `ore_ont_5857`) and `ore_ont_15803`. Each run used a
120-second external timeout. The sealed ORE 2015 DL final set stays untouched
until item 603's Phase 8 gate. HermiT 1.4.5.519 references are available for 16
of the 22 original files and five of the six ablated files, checking the named
signature and mutual entailment of subclass and equivalence edges. The
remaining six original files and ablated `ore_ont_9654` time out, exhaust heap
memory or fail on SWRL built-ins in HermiT.

On the ordinary route with `--rooted` and default counting and assertions
enabled, every Horn-covered file retains identical Horn coverage (`dlWork = 0`),
identical left-out axiom counts and byte-identical taxonomies across one thread
(`--threads 1`) and four eager threads (`--threads 4 --eager`). Shared runs set
`SPARKLES_ROOTED_SHARED_FACTS=1`, `SPARKLES_ROOTED_MERGE=1`,
`SPARKLES_ROOTED_EQ_SPLIT=1` and `SPARKLES_ROOTED_EQ_KNOWN=1`. Every file that
enters rooted Tier D uses fewer DL work units with byte-identical taxonomies
and zero HermiT discrepancies.

| File | Route and configuration | Base DL work units | Change DL work units | Change | Left-out axioms | HermiT missing / extra |
|---|---|---:|---:|---:|---:|---|
| `ore_ont_15803` | Ordinary, 1 thread and 4 eager | 3,778,885 | 381,444 | −89.9% | 0 | 0 / 0 |
| `ore_ont_15803` | Ordinary, shared switches, 1 thread | 3,752,506 | 355,065 | −90.5% | 0 | 0 / 0 |
| `ore_ont_5857` | Ordinary, 1 thread and 4 eager | 510,055 | 328,683 | −35.6% | 0 | 0 / 0 |
| `ore_ont_5184` | Ordinary, shared switches, 1 thread | 430,437 | 300,452 | −30.2% | 1 | 0 / 0 |
| `ore_ont_10362` | Ordinary, 1 thread | 46,460 | 45,278 | −2.5% | 0 | 0 / 0 |

On `ore_ont_15803`, pure top-universal indexing removes the per-constant
seeding of top-level universal restrictions and lowers rooted work from
3,778,885 to 381,444 DL work units, below the fixed 524,288 bound as well as
the per-class bound. On `ore_ont_5184` with shared switches, stored clauses
also fall from 308,922 to 156,444 because stored ground pure top-universal
units are omitted. Sixteen of the 18 development and ablated files still
decline counting rooted saturation at the Nom rule of item 1283 and keep their
Horn answers on the ordinary route.

A separate pair of diagnostic release binaries built on the same Boat worker
applies an identical unified patch to `crates/sparkles-owl/src/classify/mod.rs`
that bypasses item 1286's two Horn-share routing checks (`horn_keeps_share` in
`Saturation::build` and `share` in `Saturation::run`) when `LANE_PRE1286=1` is
set. Both diagnostic arms run with `LANE_PRE1286=1` and `--rooted --no-counting`, a 120-second external timeout,
either `--dl-work 524288` or the default per-class work bound, and
`--threads 1` or `--threads 4 --eager` across 81 paired runs. Shared runs
enable the same four environment switches as above. Every "Work bound" entry in
the table below records a rooted work-bound fallback (`dlRootedOver = true` and
`dlOverBudget = true`) in the archived diagnostic record.

| File | Bound and configuration | Base DL work units | Change DL work units | Left-out axioms | HermiT missing / extra |
|---|---|---:|---:|---:|---|
| `ore_ont_10006` | 524,288, stock, 1 thread | Work bound | 432,512 | 2 | 0 / 0 |
| `ore_ont_10006` | 524,288, shared, 1 thread | Work bound | 412,093 | 2 | 0 / 0 |
| `ore_ont_10006` | 524,288, shared, 4 eager | Work bound | 412,118 | 2 | 0 / 0 |
| `ore_ont_5502` (ablated) | 524,288, stock, 1 thread | Work bound | 232,574 | 1 | 0 / 0 |
| `ore_ont_5502` (ablated) | 524,288, shared, 1 thread | Work bound | 210,248 | 1 | 0 / 0 |
| `ore_ont_5502` (ablated) | 524,288, shared, 4 eager | Work bound | 222,162 | 1 | 0 / 0 |
| `ore_ont_1673` | Per-class, stock, 1 thread | Work bound | 4,679,658 | 2 | 0 / 0 |
| `ore_ont_1673` | Per-class, shared, 1 thread | 4,205,252 | 2,182,847 | 2 | 0 / 0 |
| `ore_ont_1673` | Per-class, shared, 4 eager | Work bound | 2,176,928 | 2 | 0 / 0 |
| `ore_ont_16462` | Per-class, shared, 1 thread | 4,434,826 | 2,444,024 | 2 | 0 / 0 |
| `ore_ont_16535` | 524,288, shared, 1 thread | 518,679 | 450,511 | 4 | 1 / 0 |
| `ore_ont_5184` | 524,288, shared, 1 thread | 430,437 | 300,452 | 1 | 0 / 0 |
| `ore_ont_15516` (ablated) | 524,288, shared, 1 thread | 53,342 | 48,907 | 15 | 0 / 0 |
| `ore_ont_10362` | 524,288, stock, 1 thread | 3,273 | 2,532 | 1 | 0 / 0 |
| `ore_ont_3250` | 524,288, shared, 1 thread | 1,546 | 1,344 | 15 | 17 / 0 |

`ore_ont_10006` and ablated `ore_ont_5502` now finish below 524,288 DL work
units even with all opt-in rooted switches off and match HermiT's exact
taxonomies. `ore_ont_1673` now finishes under the per-class bound in stock
one-thread and shared four-thread eager runs as well as shared one-thread runs,
matching HermiT in each. Every checked HermiT comparison across all modes
records zero extra edges. On `ore_ont_16535` and `ore_ont_3250`, the remaining
missing edges come from the uncounted counting axioms left out on the uncounted
diagnostic route.

The remaining diagnostic failures divide into tracked follow-ups. Item 1410
tracks `ore_ont_12698` and `ore_ont_9540`, and item 1666 tracks unrooted
`ore_ont_15993`, which has no individuals after ablation. With
[item 1705's orders](../../specs/F24-owl-classification/SPEC.md#item-1705-inert-negative-existentials-and-orders-outside-query-contexts),
`ore_ont_5359` finishes on one cautious thread at 208,565 DL conclusions
under the fixed cap of 524,288. It matches HermiT's taxonomy. A strict
comparison with Konclude 0.7.0-1138 also agreed on all 361 classes including
top and bottom, all 445 direct edges, equivalences and unsatisfiable classes.
Item 1705 tracks the counted equality work on ablated `ore_ont_13545` and
`ore_ont_9890`.

On wally, reusing the existing witness for a negative-only existential unit reduced
counted work on the single-descriptor control from 130,376 to 98,343 and on the
three-descriptor control from 146,940 to 78,664. Both comparisons used one cautious
thread against `3e2a34597` and returned identical taxonomy bytes. Both wine ablations
still exhausted the default limit in every combination of one or four threads and
cautious or eager expansion.

The finite role-state experiment gave the exact named taxonomies against HermiT and
Konclude for both inputs. Its upper classifications took at most 429,167 DL work units.
Its lower classifications used only EL rules. Construction and verification took
place outside those runs. The [work counts and taxonomy comparisons](runs/2026-12-08-rooted-wine-witness/record.json)
give the eight native configurations, the experimental bounds and the fixture controls.
The [paired rule counts](runs/2026-12-08-rooted-wine-witness/trace.json) cover the
counted attempt up to 8,388,608 work units on one cautious thread.
The [reproduction archive](runs/2026-12-08-rooted-wine-witness/finite-role-experiment.tar.gz)
contains the input generator, model checks and expected results. Its `projection.md`
describes the required inputs and the reconstruction.

With item 1706's projection, the original `ore_ont_1199`, `ore_ont_8480`,
`ore_ont_13928` and the pinned `ore_ont_9654` ablation each finish with
zero excluded axioms, a consistent ontology and zero DL work. The Horn
consequences are counted separately. The one-thread cautious runs on stanley
used a fixed limit of 524,288 and the standard classifier memory settings.
Each taxonomy matches both the separate run on the explicitly reduced ontology
and Konclude 0.7.0-1138 on the original input. The strict comparison agreed on
the full named signature, equivalences, direct edges and unsatisfiable classes.
HermiT timed out or exhausted its heap on the original inputs.

| Input | Peak estimated classifier bytes |
|---|---:|
| `ore_ont_1199` | 357,912,181 |
| `ore_ont_8480` | 87,056,577 |
| Ablated `ore_ont_9654` | 327,903,609 |
| `ore_ont_13928` | 136,199,713 |

The release build of `el_classify` from the source committed as
`dad06c509eb9e4697af544d1861f931cf2e782f8` used cautious expansion and a
512 MiB classifier limit on wally for both ORE inputs.
[Build and input hashes](runs/2026-12-08-ore-dl-wally-dad06c509/record.json)

The finite-cover certificate classified `ore_ont_7914` on one thread with
a fixed limit of 524,288 DL conclusions. The locality module accounted for
all DL work. Both entry points matched Konclude on all 17,682 classes,
17,679 equivalence nodes, 23,366 direct edges and three unsatisfiable classes.
Both ran in a 512 MiB process group with swap disabled. The borrowed run
recorded a group peak of 456,105,984 bytes. [Process-group log](runs/2026-12-08-ore-dl-wally-dad06c509/replay-final.log)

| Input ownership | DL conclusions | Peak classifier estimate (bytes) | Peak process RSS (KiB) | Run and strict comparison |
|---|---:|---:|---:|---|
| Borrowed | 172,924 | 335,992,625 | 434,772 | [Classifier](runs/2026-12-08-ore-dl-wally-dad06c509/native.json) · [Konclude](runs/2026-12-08-ore-dl-wally-dad06c509/native-final-compare.json) |
| Owned | 171,404 | 391,005,101 | 484,888 | [Classifier](runs/2026-12-08-ore-dl-wally-dad06c509/owned-final.json) · [Konclude](runs/2026-12-08-ore-dl-wally-dad06c509/owned-final-compare.json) |

With the adaptive default of 2,097,152 conclusions, the borrowed
`ore_ont_14924` runs at one and four requested threads each finished with
1,907,104 DL conclusions and a peak classifier estimate of 406,737,453 bytes.
Peak process RSS was 339,460 KiB at one thread and 351,184 KiB at four.
Both taxonomies matched HermiT on all 145 classes and 143 direct edges.
[One-thread record](runs/2026-12-08-ore-dl-wally-dad06c509/14924-final-t1.json) ·
[Four-thread record](runs/2026-12-08-ore-dl-wally-dad06c509/14924-final-t4.json) ·
[Strict HermiT comparisons](runs/2026-12-08-ore-dl-wally-dad06c509/adaptive-final.log)

Explicit limits of 524,288 and 1,048,576 left out two axioms each.
At the adaptive default the counted wine ablations `ore_ont_13545` and
`ore_ont_9890` still reached the work bounds, leaving out 61 and 87 axioms.

The preceding Horn projection release replayed the 384 hash-verified Phase 8 DL inputs on stanley
with four threads, default classifier settings and a 180-second timeout. It
completed 131 of 197 held-out inputs and 126 of 187 final inputs. All 257
complete taxonomies and consistency answers agreed with the archived Konclude
references. HermiT had complete references for 236 and agreed on all 236.
The 247 cases complete in both native sweeps retained identical taxonomies.
Across those 384 archived inputs, two previously complete cases contained
both a union and a qualified exact count of two. The finite-union release
replayed both with the same four-thread settings. The serialized taxonomies
of `ore_ont_10019` and `ore_ont_9054` retained their archived SHA-256 digests.

Ten historical partial results became complete. Two historical complete
results fell outside the replay. The unmodified development baseline and the
current classifier both leave 20 axioms out on `ore_ont_15167`. The default
replay timed out on `ore_ont_13912`. With a 512 MiB classifier memory limit
both builds finish and reproduce its historical taxonomy. Two historically
partial inputs, `ore_ont_2749` and `ore_ont_7052`, hit the 9 GiB process-group
limit on both the Part 1 and final builds.

## Factored object keys in rooted classification

The pair arm used the baseline and the factored arm used a prototype build
whose emitter matches the opt-in factored path. Both release builds ran on a
Boat worker with one and four workers and the same rooted limits. Generated ontologies vary the number of original names and
key properties. In the sparse family two individuals belong to the key
class. In the paired family all individuals belong to it and nearby pairs
share their key values. HermiT 1.4.5.519 checked the named signature,
consistency, bottom classes, equivalences and subsumptions in both directions.

Both encodings returned HermiT's exact taxonomy on every completed generated
run. In two Boat rounds per configuration, sparse timings crossed over
around 19–20 names. This band is approximate. The small sparse keys took
longer with factoring, and the timing advantage for larger sparse keys was
clearer at 24 names. The paired family had higher saturation costs with
factoring in the cases that both encodings finished. Derived conclusions
and completion at the work bound determine the default.

The following approximate timings span two one-worker rounds on Boat. The work column
counts every derived conclusion, including conclusions the store discards.
The stored column counts clauses the store accepted, including later
deletions. Peak RSS includes the input and process baseline.

| Case | Generated inclusions, pair and factored | Derived conclusions, pair and factored | Stored clauses, pair and factored | Classification time, pair and factored | Peak RSS, pair and factored |
| --- | ---: | ---: | ---: | --- | --- |
| Sparse, 2 names and 1 property | 4 and 6 | 1,198 and 4,909 | 276 and 721 | 0.48–0.74 ms and 1.57 ms | 13.8 MiB and 13.7–13.9 MiB |
| Sparse, 32 names and 2 properties | 32,302 and 128 | 1,843 and 28,276 | 507 and 3,153 | 65–121 ms and 9.7–11.5 ms | 140 MiB and 17.8 MiB |
| Paired, 8 names and 2 properties | 490 and 32 | 53,008 and 501,052 | 11,009 and 24,134 | 28–31 ms and 139–145 ms | 41.9 MiB and 81.7–81.9 MiB |

The factored sparse case with 64 names and two properties generates 256
inclusions and finishes with HermiT's taxonomy after 41,364 conclusions in
16–18 ms, at 23.7–23.8 MiB peak RSS. The pair encoding would generate 260,190
inclusions and is refused by its size gate. The paired case with 64 names also
passes the factored size gate and reaches the saturation work bound. In all
measured paired cases from nine through 16 names, the pair encoding finishes
within the work bound while the factored encoding starts again without the
rooted rules. Fallback times are outside the completed-run comparison.

The two builds return the same complete or fallback outcome on every
unmodified control. With merging and equality splitting enabled for
`shoi-022` and `shoi-042`, the 50 `shoi` and nine `dl1061` fixtures all give
HermiT's exact taxonomies on both worker counts. The ORE 2015 DL development
sample contains no object-key axioms. Both builds classify
`ore_ont_15803` with HermiT's exact taxonomy after 3,779,775 conclusions and
303,372 stored clauses on each worker count. The 12 smaller files with
nominals or named individual declarations used as controls give the same
incomplete outcomes in both builds.

## Rooted equality partner lookup

This Boat census is an approximate working measurement of item 1521. It
is not a benchmark-host result. Release builds of the example `el_classify`
ran on a Boat worker, comparing the baseline against the pre-rebase item 1521
change build. That build counted every indexed `x ≈ f(u)` equality and kept
clauses that later died in the count. The current count drops retired clauses,
so it is never larger and skips the stored equalities at least as often. Every
run used `--rooted --counting` with the default bounds. The inputs were
five ORE 2015 DL development files, `ore_ont_5857`, `ore_ont_3250`,
`ore_ont_10362`, `ore_ont_12698` and `ore_ont_9540`. They also included the
`shoi`, `sroiq`, `horn-sroiq` and hand-written nominal fixtures of item 603
and the item 1061 forward fixtures.

A build of the change with partner counters ran every input on one thread,
once with `SPARKLES_ROOTED_EQ_PRESCAN=0` and once with the lookup on.

| Measure | Full scans | Lookup |
|---|---:|---:|
| Inputs with identical tier, completeness, DL work, conclusions and taxonomy | 167 | 167 |
| Partner candidates examined for `x ≈ u` | 1,650,335 | 181,448 |
| Partners that reached a rewrite, `x ↦ u` and `u ↦ x` | 655 and 16,138 | 655 and 16,138 |

With the full scans, 976,456 candidates come from the scans that run when the
equality arrives after its partner, and 673,879 are stored clauses that `into`
visits when the equality was stored first. With the lookup, 180,655 candidates
come from the scan for `u ↦ x` in query contexts, which the lookup keeps, and
793 are direct checks for `x ↦ u`. The rewrite counts are those of the order
in which the equality arrives after its partner. 61 inputs examined fewer
candidates.

User-space instruction counts compare the base and change binaries on one
thread with `perf stat -e instructions:u`. Each binary ran three times,
and the runs of one binary differed by at most 0.0014%.

| Input | Base instructions | Change | Difference |
|---|---:|---:|---:|
| shoi-042 | 4,920.5 M | 4,642.9 M | −5.64% |
| shoi-017 | 61.5 M | 59.2 M | −3.78% |
| shoi-013 | 96.2 M | 94.7 M | −1.56% |
| shoi-032 | 200.6 M | 198.3 M | −1.11% |
| shoi-022 | 3,488.0 M | 3,465.5 M | −0.64% |
| shoi-000 | 4,212.9 M | 4,187.2 M | −0.61% |
| shoi-015 | 363.1 M | 361.2 M | −0.53% |
| s1-g1-002-count | 139.1 M | 139.0 M | −0.07% |
| ore_ont_5857 | 31,602.1 M | 31,598.2 M | −0.01% |

Classification times on the same worker showed no consistent difference.
Four cells whose three first-pass rounds were all slower ran again for ten
rounds beside a second copy of the base binary. The change was slower in
three to six of the ten rounds, and the copy in four or five. Counts do not
size an effect on time, which needs an Intel host.

The change adds one counter to the store's term index and one flag to each
stored clause. The flag fits in existing padding, so a stored clause stays
at 64 bytes and the term index grows by 8 bytes per store.

## Anchored conditional contradictions on ORE 2015 DL development files

This Boat census and timing are development evidence for item 1525, not
published benchmark-host results. Runs executed on a Boat worker on one thread
with the 524,288-conclusion cap. The census ran a release test build of the
lane's source under both settings of `SPARKLES_DL_ANCHOR_CONTRADICTIONS` with
a 20-second deadline. A run
counts as finished when both settings answered within 18 seconds. The
census sums the whole length of each empty-head list or bucket that a
forward search reaches, which bounds the clauses inspected from above.

| Pass | Finished runs | Index entries | List entries | Backward pass clauses |
|---|---|---|---|---|
| Ordinary, then counting and rooted on 18 files | 43 of 54 | 46,926 | 134,858 | 37,996 |
| Rooted option on every file | 201 of 206 | 450,002 | 2,061,190 | 135,870 |

Every finished run gave the same answer and work counts under both settings.
In the deadline-stopped rooted run of ore_ont_9663 the index reached 979,422
entries, the list 5,427,694, and the backward pass read 10,003,593 clauses.

The release `el_classify` timings rotated the baseline and one
build of the same source under both settings, the index and the list,
twelve times, with the switch set to a one-byte value in every
arm so that the environment had the same size.

| File | Configuration | Base ms | Index ms | List ms | Index to list median |
|---|---|---|---|---|---|
| ore_ont_12141 | ordinary | 64.7 | 66.4 | 67.9 | 0.99 |
| ore_ont_6485 | counting | 51.2 | 52.4 | 53.4 | 0.97 |
| ore_ont_541 | rooted option | 2,599.4 | 2,755.5 | 2,700.7 | 1.02 |
| ore_ont_6952 | counting | 1,493.7 | 1,620.0 | 1,597.0 | 0.97 |

Each file had rounds on both sides of 1, so the comparison leaves the
difference unresolved. The taxonomies and answer fields were the same in
every round. The tip's peak estimate on ore_ont_6952 is about 183 KB higher
than the base's under both settings, 32 bytes for each of its 5,728 context
stores.

## Object-key encoding per key

The comparison ran on a Boat worker with release builds of the baseline and
of the item 1545 tip, on one and four workers with the same rooted limits. The base arm uses the pair encoding. The tip runs with
`SPARKLES_ROOTED_FACTORED_KEYS` unset, which chooses the encoding per key, and with the
switch forcing the pair or the factored encoding. HermiT 1.4.5.519 checked the named
signature, consistency, bottom classes, equivalences and subsumptions in both directions,
and every incomplete answer was checked for subsumptions that HermiT does not derive.

The 95 generated ontologies with keys extend item 1522's sparse and paired families to
96 names and fill the paired family from 17 to 32 names. They add keys bounded by a named
enumeration and ontologies with two keys. In the `mixed3` family a key whose class is
bounded to three or four of its instances sits beside an unbounded sparse key over 64 or
96 names.

| Arm | Runs with HermiT's exact taxonomy of 190 |
| --- | ---: |
| Pair encoding at the base | 110 |
| Per-key choice | 124 |
| Pair encoding forced | 110 |
| Factored encoding forced | 94 |

The per-key choice finishes every run that the base finishes, with the same derived
conclusions, because every one of those ontologies fits the pair limit. It adds the
sparse keys with 64 and 96 names, which the pair limit refuses, and the three `mixed3`
ontologies. There the bounded key keeps the pair encoding and the wide key is factored,
and the runs derive 44,182 to 135,707 conclusions against 130,320 to 315,806 with both
keys factored. The forced pair arm matches the base on every run. No incomplete answer in
any arm holds a subsumption that HermiT does not derive.

The paired family finishes with pairs through 21 names, at 465,789 derived conclusions,
and reaches the rooted work bound from 22 through 48 names in every arm. At 64 names the
pair limit refuses the key, so the base and forced pair arms take the default answer
while the per-key and forced factored arms reach the work bound. Bounded keys over
enumerations of six or more names, and the two-property key over four, give no exact
taxonomy in any arm. Each such run either reaches the work bound or, when the pair limit
refuses the key, takes the default answer. Controls with the same enumerations and no key
reach the work bound alone from eight names.

The following approximate timings come from one Boat run per configuration with one
worker. They are not a published measurement.

| Case | Derived conclusions, base and per-key | Classification time, base and per-key | Peak RSS, base and per-key |
| --- | ---: | --- | --- |
| Sparse, 48 names and 2 properties | 1,383 and 1,383 | 292 ms and 310 ms | 394 MiB and 394 MiB |
| Sparse, 96 names and 2 properties | refused and 49,361 | 0.4 ms and 24 ms | 13.6 MiB and 26.3 MiB |
| Paired, 64 names and 2 properties | refused and work bound | 1.3 ms and 244 ms | 13.7 MiB and 136 MiB |

Both arms use pairs for the sparse case with 48 names, and one run per configuration
does not separate their times.
The forced factored encoding finishes that case in 14 to 18 ms at 22 MiB, with HermiT's
taxonomy. Item 1625 follows such keys, which keep the pair encoding
because it fits. When the pair limit refuses a dense key, the factored attempt reaches the
work bound before the same taxonomy and report as the base. On the generated cases it
adds 0.2 to 1.3 s and up to 130 MiB, and item 1626 follows it.

The 50 `shoi`, nine `dl1061` and 12 smaller ORE 2015 DL development files with
nominals or individual declarations give the same outcome and derived conclusions in the
base and per-key arms on both worker counts, with merging and equality splitting for
`shoi-022` and `shoi-042`. The ORE development files contain no keys. `ore_ont_15803`
gives HermiT's taxonomy after 3,778,885 conclusions and 303,372 stored clauses in the
base, per-key and forced factored arms on both worker counts.

## Kept classification reload after a restart

<a id="kept-classification-reload"></a>

A persistent dataset saves its kept classification to `<store-root>/kept-classification/`
under version 1 of the binary `SPKCLSF` format so a restart reloads the kept taxonomy,
provenance, excluded-axiom records and unmapped sample instead of classifying again.
`crates/sparkles/examples/kept_restart_bench.rs` measured five rounds of cold
classification against reload after reopening the dataset on `atlas`, running
on eight classifier threads under a 13 GiB memory scope with no swap and host
load 0.06 before the first run. SNOMED CT is not available to the project, so
the run measured the Gene Ontology, ChEBI lite release 256 and a deterministic
370,001-class OWL 2 EL ontology matching SNOMED CT's class count.

| Ontology | Classes | Quads | File size | Cold `classify` median | Cold classifier stages median | Reload kept read median | Reload `classify` median | Speedup vs cold `classify` | Speedup vs cold stages |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Gene Ontology (`go.ofn`) | 51,986 | 267,499 | 3.11 MB | 789.50 ms | 215.74 ms | 15.71 ms | 517.35 ms | 50.3x | 13.7x |
| ChEBI lite (`chebi_lite.ofn`) | 238,150 | 975,615 | 14.83 MB | 2,862.81 ms | 625.61 ms | 78.99 ms | 2,057.41 ms | 36.2x | 7.9x |
| Synthetic SNOMED-scale EL | 370,001 | 1,405,968 | 18.05 MB | 4,526.21 ms | 1,030.27 ms | 110.62 ms | 3,140.41 ms | 40.9x | 9.3x |

Every round of all three ontologies checked exact parity of the result identifier,
content fingerprint, inferred-axiom count and complete taxonomy between the cold run and
the reloaded dataset, and all checks passed. Reloading a kept read skips RDF graph
extraction and saturation and completes in 15.7 ms to 110.6 ms across 52k to 370k classes,
including full SHA-256 integrity verification, local memory-budget admission checks and
structural taxonomy validation (the benchmark opens each dataset with default unpooled
options rather than a shared `QueryPool`). A direct `classify` call after a restart still opens the ontology to populate
`Classified`, then reuses the reloaded taxonomy without running saturation, coverage or
disk persistence. The [kept-classification restart record](runs/2026-11-29-kept-restart-atlas-1900f74c/record.json)
holds the host metadata, binary and input hashes and every round's timings.

## Agreement

<a id="agreement"></a>

The classifier's taxonomies equal ELK 0.6.0's on the Gene Ontology, ChEBI lite and all
298 ontologies of the ORE 2015 EL classification sample. `scripts/el-oracle.py`
compared each pair over the same classes and found no class whose node differs, no
difference in the unsatisfiable classes and no missing or extra direct edge. The ORE
ontologies hold 11,183,153 classes and 13,144,288 direct edges in all, and the largest
has 981,153 classes. ELK and the classifier both find `ore_ont_6720` inconsistent, and
both find the same 13, 1 and 18 unsatisfiable classes in `ore_ont_1325`, `ore_ont_2497`
and `ore_ont_7868`.

No difference needed an explanation, including on the ontologies that use axioms
outside the calculus. The classifier reported axioms used in part in 18 ORE ontologies,
and ELK reported possible incompleteness in 31, from object property ranges, nominals,
`ObjectHasValue`, property assertions and data property axioms. Thirteen ontologies are
in both groups. The taxonomies agree on these ontologies too, so the axioms that each
reasoner leaves out or uses in part do not separate the two on this sample. GO and ChEBI
lite each have one `InverseObjectProperties` axiom, which both reasoners leave out and
report. The classifier's taxonomy is the same on one and eight threads. The EL speed
build gives taxonomies byte for byte equal to the earlier ELK comparison build on GO,
ChEBI lite and the 298 ORE ontologies on four threads, and the same ones on one thread.
The parallel-normalization scaling build gives taxonomies byte for byte equal to the
pre-scaling baseline on GO, ChEBI lite and the 298 ORE ontologies on one and eight
threads, in two sweeps on `atlas`.

<a id="complete-reasoner"></a>

HermiT 1.4.5.519, a complete OWL 2 DL reasoner, checked the 36 ORE ontologies where
either EL reasoner reports axioms it uses in part or possible incompleteness. Its
taxonomy equals the classifier's and ELK's on all 36, so neither EL reasoner misses a
subsumption or an unsatisfiable class there. Four small test ontologies show the
entailments that ELK misses when a property's range meets an individual. HermiT derives
a subsumption through a range on an asserted property and one through a range reached
by `ObjectHasValue`, and it finds an individual in two disjoint ranges inconsistent.
ELK misses all three, and the classifier derives them. A fourth ontology, where one
range clashes with a class assertion, is inconsistent for all of them. The tests in
`crates/sparkles-owl/tests/integration/classify.rs` hold the four cases with HermiT's answers.

<a id="complete-el"></a>

The classifier covers OWL 2 EL apart from literals it cannot compare and property chains
through the top object property, which it uses in part and reports, and it reports no
axiom of the 298 ORE ontologies as used in part. Its taxonomies of GO, ChEBI lite and
the 298 ORE ontologies are byte for byte those of the build the item started from,
whose classifier matches the EL speed build up to two lines without
effect, and those taxonomies equal ELK's. They equal Konclude's on all but GO, whose
difference the next section explains. Before, it used axioms with
individuals, data ranges or literals in part on 18 ORE ontologies, and HermiT's
taxonomy of those ontologies had already shown that nothing it left out changed a
subsumption there.

A suite of 400 random OWL 2 EL ontologies, which
`crates/sparkles-owl/tests/fixtures/el587/generate.py` writes with seed 587, exercises
what the ORE sample does not. Each has six classes, four object properties, three data
properties, four individuals and 8 to 22 axioms. The axioms draw on class and property
assertions, negative assertions, same and different individuals, `ObjectOneOf` and
`ObjectHasValue`, domains and ranges, regular chains, transitive and reflexive
properties, functional data properties, the top object property, data ranges,
numeric, string and date-time literals, and keys. HermiT finds 76 of them
inconsistent. The classifier entails exactly HermiT's subsumptions between named
classes on all 400, reports no axiom as used in part, and agrees with HermiT on which
ontologies are inconsistent. Konclude stopped with a segmentation fault on 10 of them
and differs from HermiT on 4 of the other 390. On `case-074` it misses a subsumption
from a range of `xsd:token` under `rdfs:Literal`, on `case-124` one from the top
object property, and on `case-075` and `case-261` it takes the `owl:rational` value
3/2 for an integer. HermiT's answer follows from the axioms in each case, and the
fixture test keeps the four cases with these reasons. `tests/el_fixtures.rs` checks
the suite on every test run.

The classifier's direct hierarchy of the Gene Ontology release is also the
hierarchy that the release asserts, which GO's pipeline computes with ELK. Both sides
have 57,456 direct subsumptions between named classes, and none is missing or extra.
For the ChEBI lite release 256, every one of the 300,224 asserted subsumptions between
named classes is entailed, and every one of the classifier's 296,173 direct
subsumptions is asserted. ChEBI asserts some edges that other edges imply, so the
classifier's direct hierarchy is the transitive reduction of the asserted one.
`scripts/el-oracle.py --asserted` made both of these comparisons.

SNOMED CT is not available to the project and was not used.

<a id="whelk-and-konclude"></a>

Konclude 0.7.0-1138, a complete OWL 2 DL reasoner, gives the classifier's taxonomy on all
298 ORE ontologies and on ChEBI lite, and finds `ore_ont_6720` inconsistent as the
classifier does. On the Gene Ontology its taxonomy has 7 direct edges that the
classifier's and ELK's do not, such as filopodium membrane `GO_0031527` under organelle
membrane `GO_0031090`, and it entails 14 subsumptions between named classes that they do
not. All 14 follow from `InverseObjectProperties(part_of has_part)`, the one GO
axiom outside OWL 2 EL, which both EL reasoners leave out and report. Part of is
transitive, and a membrane-bounded organelle is defined as an organelle that has a
membrane as a part. A filopodium membrane is part of a filopodium, which is part of the
actin cytoskeleton, an organelle. The inverse then makes that cytoskeleton a
membrane-bounded organelle and the membrane an organelle membrane. These subsumptions
are entailed, so they are evidence for the inverse properties that roadmap item 603
covers. Konclude and Whelk 1.2.1 both agree with HermiT on the four range test
ontologies, including the two subsumptions and the inconsistency that ELK misses.

Whelk, a second OWL 2 EL reasoner, gives the classifier's taxonomy on GO, ChEBI lite and
296 of the ORE ontologies. On `ore_ont_412`, a BioTop ontology with 18 two-property chains
and no axiom outside OWL 2 EL, Whelk entails 20,401 subsumptions between named classes
where the classifier, ELK and Konclude entail 20,802, and none that they do not, so Whelk
misses 401 there. Whelk
exceeded the 12 GiB memory cap of the laptop run on `ore_ont_3524`. The
[agreement record](runs/2026-11-02-reasoners-agreement-91a7b160/record.json) keeps every
comparison, the trace of the GO subsumptions and the script that counts entailed
subsumptions.

## ROBOT workflows

<a id="robot"></a>

OBO release pipelines classify with ROBOT's `reason`, `reduce`, `relax` and `materialize`
commands. `sparkles ontology reason`, `reduce`, `relax` and `materialize` take ROBOT
1.9.11's options and defaults and chain in one process. ROBOT 1.9.11
ran each command with its bundled ELK 0.6.0 on GO and ChEBI lite, from the release's
RDF/XML file to a written functional-style file, and the Sparkles commands ran on the
same files with their default options. `scripts/elk-compare/ofn-axioms.py --all`
compared each pair of outputs after expanding prefixed names and sorting the operands of
n-ary axioms. The outputs are equal axiom for axiom, annotations included, for every
command and for the chain `reason relax reduce`.

| Output | GO axioms | GO logical axioms | ChEBI lite axioms | ChEBI lite logical axioms |
|---|---:|---:|---:|---:|
| `reason` | 622,357 | 96,847 | 1,682,146 | 424,904 |
| `reduce` | 608,460 | 82,950 | 1,658,143 | 400,901 |
| `relax` | 617,214 | 91,704 | 1,666,767 | 409,525 |
| `reason relax reduce` | 622,357 | 96,847 | 1,677,573 | 420,331 |

The logical axioms are every axiom but the declarations and the annotation axioms. In
every output, each asserted subsumption between named classes is entailed by the
classifier's taxonomy, and each direct edge of the taxonomy is asserted. `reduce` leaves
exactly the 57,456 direct subsumptions of GO and the 296,173 of ChEBI lite between named
classes, which `scripts/el-oracle.py --asserted` compared.

On forge, the benchmark host, each command ran three times end to end from the release's
RDF/XML file to the written functional-style file. The table gives the median time in
seconds and the median peak resident memory in MiB. ROBOT's `reason` figures come from
the [reference reasoners run](runs/2026-11-03-reasoners-forge-ea96e8f5/record.json) on
the same host and files, with an 8 GiB heap.

| Run | GO time | GO peak RSS | ChEBI lite time | ChEBI lite peak RSS |
|---|---:|---:|---:|---:|
| `robot reason` | 14.04 | 3,597 | 30.63 | 8,287 |
| `sparkles ontology reason` | 3.45 | 1,525 | 7.74 | 2,516 |
| `sparkles ontology reduce` | 3.49 | 1,521 | 8.30 | 2,508 |
| `sparkles ontology relax` | 3.04 | 1,492 | 5.70 | 2,499 |
| `sparkles ontology reason relax reduce` | 3.87 | 1,527 | 10.27 | 2,516 |
| `sparkles ontology classify` | 2.77 | 1,374 | 5.61 | 2,563 |

`sparkles ontology reason` writes the same ontology as `robot reason` 4.1 times as fast
on GO and 4.0 times on ChEBI lite, in 42% and 30% of its peak resident memory. The
chain `reason relax reduce` takes 12% more time than `reason` alone on GO and 33% more
on ChEBI lite. `reduce` classifies the relaxed ontology again in memory, and no file is
read or written between the commands. `classify` writes the taxonomy only. The
[run record](runs/2026-11-03-robot-commands-forge-71fcf893/record.json) keeps every
round, the host, the binary's checksum and the axiom comparison.

ROBOT's other commands ran once each on a loaded laptop, so their times only show the
scale and are not measurements. Each is one end-to-end run in seconds, with the peak
resident memory in MiB. Roadmap item 688 takes them on the benchmark host.

| Run | GO time | GO peak RSS | ChEBI lite time | ChEBI lite peak RSS |
|---|---:|---:|---:|---:|
| `robot reason` | 21.2 | 3,743 | 40.3 | 7,361 |
| `robot reason` from the functional-style file | 7.1 | 1,255 | 21.1 | 4,549 |
| `robot reduce` | 12.5 | 2,080 | 44.0 | 7,570 |
| `robot relax` | 9.0 | 1,491 | 14.8 | 2,279 |
| `robot materialize` | 14.4 | 2,106 | 37.7 | 7,509 |
| `robot reason relax reduce` | 23.2 | 7,088 | 68.4 | 8,612 |

ROBOT ran with an 8 GiB heap. The materialized property was part of, `BFO:0000050`, for
GO and has role, `RO:0000087`, for ChEBI lite.

### Materialize

`sparkles ontology materialize` with part of on GO and has role on ChEBI lite writes the
same ontology as `robot materialize` with ELK, axiom for axiom. The outputs hold 608,460
axioms on GO and 1,666,767 on ChEBI lite, and neither command adds an axiom, since both
releases already assert every direct existential superclass for those properties. Other
choices of properties add axioms. Regulates, `RO:0002211`, adds 310 on GO through its
sub-properties, and every object property of ChEBI lite adds 13, all with
`RO:0018036`. Every object property of GO adds none. Roadmap item 688 compares these
runs with ROBOT's outputs and times `robot materialize` on the benchmark host.

On forge each run went three times end to end from the release's RDF/XML file to the
written functional-style file. The table gives the median time in seconds and the
median peak resident memory in MiB.

| Run | GO time | GO peak RSS | ChEBI lite time | ChEBI lite peak RSS |
|---|---:|---:|---:|---:|
| `sparkles ontology reason` | 3.47 | 1,520 | 8.77 | 2,506 |
| `sparkles ontology materialize` with one property | 3.31 | 1,522 | 8.32 | 2,824 |
| `sparkles ontology materialize` with every property | 4.20 | 1,681 | 14.89 | 5,084 |
| `sparkles ontology materialize --term RO:0002211` | 3.42 | 1,519 | | |
| `sparkles ontology reason materialize reduce` | 4.14 | 1,530 | | |

One property takes about as long as `reason`, because the classifier runs once with a
class named for each restriction of that property. Each named restriction holds
memory, so one property on ChEBI lite adds 318 MiB of peak resident memory to
`reason`'s, and each of its other eight properties adds about 280 MiB more. On GO, which
also has nine properties, all of them together add 161 MiB. The
[run record](runs/2026-11-03-materialize-forge-81851812/record.json) keeps every round,
the host, the binary's checksum and the axiom comparison.

## File classification

<a id="file-classification"></a>

`sparkles ontology classify FILE` reads a file of one graph into memory without a store,
and the taxonomy sorts its classes, builds its nodes and looks up a class's node on
several threads. On forge, five interleaved rounds of the file-path build and of
the store-path baseline, which loads the file into a store first, classified GO and
ChEBI lite from the release's RDF/XML file and from the functional-style file to a
written taxonomy, on every core and on one thread. The table gives the median time in
seconds from the start of the process to its end, and the median peak resident set in
MiB. In the last round the two builds wrote byte-identical taxonomies of every file on
every thread count.

| File | Threads | Store path | File path | Store path peak RSS | File path peak RSS |
|---|---:|---:|---:|---:|---:|
| GO, functional-style | all | 0.91 | 0.25 | 657 | 286 |
| | 1 | 1.09 | 0.40 | 600 | 281 |
| GO, RDF/XML | all | 4.15 | 2.76 | 1,659 | 1,395 |
| | 1 | 4.34 | 2.92 | 1,667 | 1,382 |
| ChEBI lite, functional-style | all | 3.36 | 1.13 | 1,863 | 931 |
| | 1 | 3.85 | 1.57 | 1,790 | 901 |
| ChEBI lite, RDF/XML | all | 8.19 | 5.93 | 2,860 | 2,503 |
| | 1 | 8.54 | 6.59 | 2,765 | 2,482 |

ChEBI lite classifies from its functional-style file in 1.13 s, three times as fast as
before. The read parses the document on several threads and keeps its axioms, so it maps
nothing to triples and back. From RDF/XML the parse runs on several threads, and the
reverse mapping of the triples, which runs on one, takes most of what remains. A
phase-timed run on `atlas` gives 0.57 s for GO's parse and 1.4 s for its reverse
mapping in a run of 2.9 s, and 0.81 s and 2.9 s in ChEBI lite's 5.7 s, which roadmap
item 668 follows. The file path holds no store, so its peak resident set is
lower on every file, by half from the functional-style files.

`robot reason` took 14.0 s on GO and 30.6 s on ChEBI lite on the same host from the
RDF/XML file, as [above](#robot), so the file path classifies the same files 5.1 and
5.2 times as fast. ROBOT writes the whole ontology with the inferred axioms, while
`sparkles ontology classify` writes only the taxonomy.

`el_classify` measured the classification alone in the same rounds, with the axioms read,
as the median of three classifications in each of five rounds, in ms. The rows give the
classification and its taxonomy stage before and after the taxonomy's sort, nodes and
lookup ran on several threads.

| Ontology | Threads | Before | After | Taxonomy before | Taxonomy after |
|---|---:|---:|---:|---:|---:|
| GO | 8 | 85 | 82 | 14 | 11 |
| ChEBI lite | 8 | 962 | 888 | 91 | 71 |
| `ore_ont_868` | 8 | 992 | 878 | 372 | 249 |
| `ore_ont_9674` | 8 | 989 | 883 | 369 | 252 |
| `ore_ont_1559` | 8 | 778 | 744 | 88 | 60 |
| `ore_ont_13482` | 8 | 517 | 511 | 17 | 14 |
| `ore_ont_868` | 1 | 1,855 | 1,835 | 751 | 714 |

On one thread every classification and its peak resident set are within 3% of before.
On eight threads the peak resident set of `el_classify` is within 2% of before on every
ontology but GO, where it rises from 242 to 256 MiB. An interleaved run of three rounds
on `atlas` gives the same picture, with `ore_ont_868` at 990 and 861 ms and its taxonomy
at 391 and 246 ms on eight threads.

The taxonomies that `el_classify` writes were byte for byte the same in the
store-path baseline and the parallel-taxonomy build, whose taxonomy stage matches
the file-path build, on GO, ChEBI lite and the 298 ORE ontologies on one and eight threads. The
command line's taxonomies on one and eight threads, its JSON answers without the times
and its `check --format json` answers were compared between the file-path build and
the store-path baseline on 904 files. These are GO, ChEBI lite and the 298 ORE ontologies, each in
functional-style, RDF/XML and Turtle syntax, and four cut or malformed files, whose
errors and exit codes must match. All 3,616 comparisons gave the same bytes. A file that
ran out of memory with five comparisons at once on `atlas` was compared again alone with
12 GiB. The
[run record](runs/2026-11-03-file-classification-forge-62704d5b/record.json) holds every
time, the binaries' hashes, the environment, the outputs' comparison and these checks.

## The reference reasoners on the benchmark host

<a id="reference-reasoners"></a>

The classifier, ELK 0.6.0, Konclude 0.7.0-1138, Whelk 1.2.1 and HermiT 1.4.5.519 ran on
forge, one process at a time under the bench lock. Times are the median classification
in seconds, of five runs in one process on GO and ChEBI lite and three on the ORE
ontologies, and HermiT ran three times on GO and ChEBI lite and once on each ORE
ontology. The times exclude reading the file. Konclude starts one process per run, and
its time is the total processing time of its log less its parse, so it includes writing
the class hierarchy. Whelk and HermiT classify on one thread. The scaling-build classifier,
ELK and Konclude ran in the [run of the classifier's speed
work](runs/2026-11-03-el-scaling-forge-65a7591d/record.json), and Whelk and HermiT in the
[earlier run](runs/2026-11-03-reasoners-forge-ea96e8f5/record.json). Every taxonomy equals
the classifier's, except that Konclude and HermiT both give the 7 GO edges that come
from GO's inverse property, as [above](#whelk-and-konclude).

| Ontology | Threads | Classifier | ELK | Konclude | Whelk | HermiT |
|---|---:|---:|---:|---:|---:|---:|
| GO | 1 | 0.28 | 1.18 | 1.32 | 3.37 | 28.97 |
|  | 8 | 0.08 | 0.58 | 1.32 |  |  |
| ChEBI lite | 1 | 1.05 | 6.61 | 4.24 | 16.47 | 111.55 |
|  | 8 | 0.39 | 2.59 | 4.16 |  |  |

The ORE columns give the thread count after each tool's name.

| Ontology | Classes | Classifier 1 | Classifier 8 | ELK 1 | ELK 8 | Konclude 1 | Konclude 8 | Whelk | HermiT |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ore_ont_868` | 981,151 | 1.41 | 0.60 | 11.77 | 5.53 | 12.39 | 12.23 | 28.46 | 39.31 |
| `ore_ont_10689` | 981,148 | 1.38 | 0.59 | 11.26 | 5.15 | 12.10 | 11.94 | 26.97 | 38.85 |
| `ore_ont_9674` | 981,148 | 1.40 | 0.57 | 11.53 | 5.14 | 12.19 | 12.32 | 26.26 | 40.22 |
| `ore_ont_8486` | 903,617 | 1.24 | 0.55 | 10.86 | 4.63 | 10.89 | 11.07 | 24.27 | 37.03 |
| `ore_ont_14459` | 847,760 | 1.16 | 0.46 | 9.75 | 4.29 | 10.36 | 10.55 | 23.26 | 33.77 |
| `ore_ont_16008` | 733,100 | 1.07 | 0.43 | 8.41 | 3.63 | 8.81 | 8.93 | 19.89 | 29.75 |
| `ore_ont_14042` | 517,023 | 1.10 | 0.47 | 6.96 | 8.09 | 7.11 | 7.02 | 14.63 | 513.47 |
| `ore_ont_11395` | 517,023 | 1.09 | 0.49 | 6.96 | 7.03 | 7.09 | 7.09 | 15.14 | 525.19 |

Konclude's time is the target that roadmap item 603 sets. On these OWL 2 EL inputs it
classifies GO in 1.3 s, ChEBI lite in 4.2 s and the largest ORE ontology in 12.4 s, on
one thread or eight. The classifier is ahead of ELK and Konclude on every ontology and
thread count, with ELK taking 4.2 to 8.8 times its time on one thread and 6.6 to 17 times on
eight on these ontologies, and Konclude 4.0 to 23 times. On `ore_ont_14042` and
`ore_ont_11395` ELK is slower on eight threads than on one. HermiT takes 29 s on GO,
112 s on ChEBI lite and up to 525 s on the ORE ontologies.

Peak memory is each process's peak resident set in MiB, on eight threads where the tool
uses them. The JVMs ran with fixed heaps of 4 GiB for ELK on GO and ChEBI lite and
10 GiB on ORE, and 8 to 10 GiB for Whelk and HermiT, so their resident sets follow the
heap more than their live data.

| Ontology | Classifier | ELK | Konclude | Whelk | HermiT |
|---|---:|---:|---:|---:|---:|
| GO | 295 | 2,398 | 713 | 5,167 | 6,011 |
| ChEBI lite | 988 | 4,452 | 2,233 | 8,372 | 7,351 |

The ORE ontologies' peak memory follows.

| Ontology | Classifier | ELK | Konclude | Whelk | HermiT |
|---|---:|---:|---:|---:|---:|
| `ore_ont_868` | 1,688 | 9,185 | 5,952 | 11,015 | 10,146 |
| `ore_ont_10689` | 1,721 | 9,478 | 5,811 | 10,952 | 10,141 |
| `ore_ont_9674` | 1,656 | 9,700 | 5,809 | 11,011 | 10,638 |
| `ore_ont_8486` | 1,526 | 8,977 | 5,373 | 10,938 | 10,468 |
| `ore_ont_14459` | 1,488 | 8,183 | 5,060 | 10,975 | 9,648 |
| `ore_ont_16008` | 1,296 | 7,659 | 4,413 | 10,770 | 9,895 |
| `ore_ont_14042` | 1,383 | 7,225 | 4,212 | 9,873 | 8,271 |
| `ore_ont_11395` | 1,406 | 6,645 | 4,283 | 9,918 | 8,242 |

The run records hold every output line, the oracle's reports, the taxonomy hashes and
the scripts that ran.

## Against ELK

<a id="against-elk"></a>

ELK 0.6.0 and the scaling-build classifier ran on forge, the benchmark host, which
the script held under the bench lock for the whole run, so nothing else ran beside it.
Each process classified GO and ChEBI lite five times and each ORE ontology three times.
Times are the median classification time in ms. The classifier's time starts with the
axioms read and ends with the taxonomy built. ELK's starts at the creation of the
reasoner over the OWL API ontology and ends with its class hierarchy, so it leaves out
the OWL API's load of the file, as the classifier's leaves out its parse. Peak memory is
each process's peak resident set in MiB, which for the classifier includes the axioms
read and for ELK the OWL API ontology. ELK ran with a fixed heap of 4 GiB for GO and
ChEBI lite and 10 GiB for the ORE ontologies. The ORE ontologies are the largest of the
ORE 2015 EL sample by classification time, and `ore_ont_868`, `ore_ont_9674` and
`ore_ont_10689` are versions of one ontology.

| Ontology | Classes | Threads | Classifier | Peak RSS | ELK | ELK peak RSS | ELK time over the classifier's |
|---|---:|---:|---:|---:|---:|---:|---:|
| GO 2026-07-26 | 51,986 | 1 | 279 | 196 | 1,182 | 2,402 | 4.2 |
| | | 8 | 77 | 295 | 579 | 2,398 | 7.6 |
| ChEBI lite 256 | 238,150 | 1 | 1,049 | 650 | 6,611 | 4,457 | 6.3 |
| | | 8 | 393 | 988 | 2,591 | 4,452 | 6.6 |
| `ore_ont_13482` | 58,376 | 1 | 897 | 1,294 | 2,766 | 5,260 | 3.1 |
| | | 8 | 368 | 1,491 | 3,244 | 7,985 | 8.8 |
| `ore_ont_868` | 981,151 | 1 | 1,405 | 1,535 | 11,772 | 9,627 | 8.4 |
| | | 8 | 599 | 1,688 | 5,532 | 9,185 | 9.2 |
| `ore_ont_9674` | 981,148 | 1 | 1,397 | 1,535 | 11,530 | 9,347 | 8.3 |
| | | 8 | 574 | 1,656 | 5,142 | 9,700 | 9.0 |
| `ore_ont_10689` | 981,148 | 1 | 1,379 | 1,537 | 11,259 | 9,700 | 8.2 |
| | | 8 | 587 | 1,721 | 5,147 | 9,478 | 8.8 |
| `ore_ont_1559` | 264,022 | 1 | 993 | 1,776 | 8,166 | 10,171 | 8.2 |
| | | 8 | 425 | 1,853 | 6,873 | 10,465 | 16.2 |
| `ore_ont_15059` | 142,884 | 1 | 1,132 | 2,039 | 9,336 | 6,684 | 8.2 |
| | | 8 | 467 | 2,217 | 8,162 | 8,866 | 17.5 |
| `ore_ont_3524` | 123,311 | 1 | 563 | 1,422 | 7,563 | 6,784 | 13.4 |
| | | 8 | 250 | 1,539 | 5,073 | 6,104 | 20.3 |
| `ore_ont_3836` | 58,887 | 1 | 569 | 1,182 | 4,829 | 5,545 | 8.5 |
| | | 8 | 225 | 1,202 | 4,621 | 5,847 | 20.5 |

The classifier is at least 3.1 times as fast as ELK on every ontology and thread count,
and the closest case is `ore_ont_13482` on one thread, an ontology of 58,376 classes
whose 689,540 axioms give 659,619 small contexts. On eight threads it is 6.6 times as
fast on ChEBI lite and 8.8 to 20.5 times as fast on the ORE ontologies. Its peak
resident set is below ELK's on every run. The taxonomies of both reasoners agree on
every ontology and thread count, and each reasoner gives the same taxonomy on one and
eight threads.

ELK's resident memory follows its heap setting more than its live data, as the
[earlier ELK record](runs/2026-11-02-elk-forge-aa0a41a6/record.json) shows with smaller
heaps. Its live heap after a full collection is 150 MiB for GO and 688 MiB for ChEBI
lite there.

<a id="scaling"></a>

The same run timed the pre-scaling baseline, before roadmap items 644, 645, 648 and
665, each in its own process just before the newer build's. The newer build is faster on every
ontology and thread count, most on eight threads, where chunks of the axioms normalize
in parallel and the saturation's workers deliver messages in batches. Both builds give
the same taxonomy, byte for byte, of every ontology on one and eight threads. On eight
threads the peak resident set rises on some ontologies, by up to 13% on `ore_ont_14042`
and `ore_ont_11395` and by 8% on ChEBI lite, since each chunk holds the names it meets
until the merge and each worker's outbox holds up to 4,096 messages, and it falls on the
largest ones. Times are medians in ms and peak memory in MiB.

| Ontology | Threads | Before | After | Ratio | Peak RSS before | Peak RSS after |
|---|---:|---:|---:|---:|---:|---:|
| GO | 1 | 288 | 279 | 0.97 | 199 | 196 |
| | 8 | 88 | 77 | 0.87 | 279 | 295 |
| ChEBI lite | 1 | 1,139 | 1,049 | 0.92 | 669 | 650 |
| | 8 | 912 | 393 | 0.43 | 911 | 988 |
| `ore_ont_13482` | 1 | 1,086 | 897 | 0.83 | 1,352 | 1,294 |
| | 8 | 588 | 368 | 0.63 | 1,518 | 1,491 |
| `ore_ont_868` | 1 | 1,772 | 1,405 | 0.79 | 1,735 | 1,535 |
| | 8 | 862 | 599 | 0.69 | 1,739 | 1,688 |
| `ore_ont_1559` | 1 | 1,207 | 993 | 0.82 | 1,776 | 1,776 |
| | 8 | 750 | 425 | 0.57 | 1,786 | 1,853 |
| `ore_ont_15059` | 1 | 1,340 | 1,132 | 0.84 | 2,039 | 2,039 |
| | 8 | 871 | 467 | 0.54 | 2,071 | 2,217 |
| `ore_ont_3524` | 1 | 611 | 563 | 0.92 | 1,422 | 1,422 |
| | 8 | 340 | 250 | 0.73 | 1,522 | 1,539 |
| `ore_ont_14042` | 1 | 1,301 | 1,096 | 0.84 | 1,135 | 1,034 |
| | 8 | 799 | 468 | 0.59 | 1,228 | 1,383 |

The [run record](runs/2026-11-03-el-scaling-forge-65a7591d/record.json) has the other
ORE ontologies, which follow the same pattern. ChEBI lite's saturation on eight threads
fell from 737 to 273 ms, and the index stage of `ore_ont_868` on eight threads from 495
to 263 ms. ChEBI lite's axioms in the order of its RDF/XML file saturate about 40%
slower on eight threads than in the order of its functional-style file, with the same
conclusions, in a Namespace A/B of both builds, which roadmap item 683 follows.

## Classification time and memory

The stages of the last classification in the same forge run, in ms, are the
normalization and indexing, the saturation and the taxonomy. The memory estimate is the
classifier's own peak estimate in MiB, and the counted heap is the most that a
classification held at once beyond the axioms read, measured with `el_classify --heap`
on a Namespace instance on four threads with the heap-counted build.

| Ontology | Threads | Index | Saturation | Taxonomy | Estimate | Counted heap |
|---|---:|---:|---:|---:|---:|---:|
| GO | 1 | 28 | 225 | 25 | 64 | 66 |
| | 8 | 22 | 36 | 9 | | |
| ChEBI lite | 1 | 116 | 741 | 237 | 430 | 385 |
| | 8 | 72 | 273 | 68 | | |
| `ore_ont_13482` | 1 | 328 | 544 | 19 | 564 | 565 |
| | 8 | 202 | 139 | 20 | | |
| `ore_ont_868` | 1 | 356 | 375 | 662 | 1,132 | 990 |
| | 8 | 263 | 54 | 267 | | |
| `ore_ont_1559` | 1 | 629 | 227 | 113 | 390 | 370 |
| | 8 | 307 | 48 | 50 | | |

On eight threads the index stage is now the largest on the ORE ontologies. Its chunks
normalize in parallel, and the merge of their names and expressions and `Index::build`
run on one thread, which roadmap item 684 follows. The taxonomy's IRI
comparisons are item 647. `ore_ont_13482` pays for 659,619 small contexts, item 648. The
estimate comes within 15% of the counted heap on each ontology, so a memory budget
bounds what it states. The build before items 644 and 645 estimated 67, 443, 566, 1,187
and 367 MiB on the same ontologies against counted heaps of 69, 404, 620, 1,085 and
397 MiB. The classifier reads the axioms in place, as the server's kept classification
reads those of the open ontology, so the peak resident set above holds one copy of the
axioms.

<a id="complete-el-cost"></a>

The rules of item 587 cost little where they have nothing to do. An interleaved A/B on
forge ran the build the item started from and the item's build, five rounds each on one and eight threads with the bench and heavy locks held
for the whole run. On the eight largest ORE 2015 EL ontologies the item's build takes
0.97 to 1.03 times the time of the base, and on ChEBI lite 1.03 times on one thread and
the same on eight. GO takes 287 ms instead of 281 on one thread and 81 ms instead of 79
on eight, 2 to 3% more, almost all of it in the saturation, which roadmap item 665
removed, as [above](#scaling) shows. Both builds give the same taxonomy of every ontology in the run, and the
peak resident set of the large ontologies changes by under 3%. On seven small ORE
ontologies with individuals the item's build uses every axiom in full where the base
used some in part, derives up to 28% more conclusions and takes 2 to 14 ms, within a few
milliseconds of the base.

| Ontology | Threads | Base ms | Item 587 ms | Ratio |
|---|---:|---:|---:|---:|
| GO | 1 | 281 | 287 | 1.02 |
| | 8 | 79 | 81 | 1.03 |
| ChEBI lite | 1 | 1,106 | 1,136 | 1.03 |
| | 8 | 910 | 907 | 1.00 |
| `ore_ont_13482` | 1 | 1,027 | 1,036 | 1.01 |
| | 8 | 507 | 521 | 1.03 |
| `ore_ont_868` | 1 | 1,858 | 1,831 | 0.99 |
| | 8 | 990 | 980 | 0.99 |
| `ore_ont_1559` | 1 | 1,195 | 1,202 | 1.01 |
| | 8 | 764 | 754 | 0.99 |

<a id="horn-cost"></a>

GO's `InverseObjectProperties(part_of has_part)` takes the Horn rules of roadmap item
603, which give GO's taxonomy the 14 subsumptions that Konclude entails. An interleaved
A/B on forge ran three sides, each three rounds of five classifications on one and eight
threads with the bench and heavy locks held. The base runs the Horn
rules as item 603 left them, the EL side is the same build with `--el-only`, and the
current rules come from the item 693 build. The table gives the median over the rounds.

| Ontology | Threads | Base Horn ms | EL rules ms | Current ms | Current / base |
|---|---:|---:|---:|---:|---:|
| GO | 1 | 320 | 274 | 306 | 0.96 |
| | 8 | 87 | 92 | 91 | 1.05 |
| ChEBI lite | 1 | 1,040 | 1,044 | 1,052 | 1.01 |
| | 8 | 440 | 421 | 468 | 1.06 |
| `ore_ont_9663` | 1 | 20,360 | 771 | 3,958 | 0.19 |
| | 8 | 1,475 | 172 | 894 | 0.61 |
| `ore_ont_14817` | 1 | 9,795 | 677 | 2,159 | 0.22 |
| | 8 | 1,185 | 187 | 463 | 0.39 |
| `ore_ont_9855` | 1 | 4,370 | 66 | 1,521 | 0.35 |
| | 8 | 919 | 36 | 324 | 0.35 |
| `ore_ont_3836` | 1 | 558 | 560 | 596 | 1.07 |
| | 8 | 216 | 221 | 218 | 1.01 |
| `ore_ont_13482` | 1 | 905 | 899 | 922 | 1.02 |
| | 8 | 311 | 308 | 307 | 0.99 |

GO classifies 4% faster than with the base's Horn rules on one thread and 12% slower
than with the EL rules alone. It derives 2.9 million conclusions against 3.5 million for
the base's Horn rules and 2.8 million for the EL rules, and its peak resident set on one
thread is 223 MiB against 248 and 196 MiB. On eight threads the three sides differ by
less than the spread of their rounds, which ran from 84 to 108 ms. GO's taxonomy is the
base's with the Horn rules on both thread counts. The remaining cost on GO is accepted
as the tradeoff for its complete taxonomy, and roadmap item 693 follows it.
`--reasoner ELK` and `Limits::el_only` classify by the EL rules alone, with the EL
side's time and taxonomy.

The base's Horn rules pass their memory budget on `ore_ont_9663` and `ore_ont_14817`,
two Uberon-based files of the ORE 2015 DL sample, and classify again by the EL rules.
The current rules finish both with the Horn rules. `ore_ont_9663` takes 4.0 s with a
peak resident set of 1.0 GiB on one thread and 0.89 s with 1.4 GiB on eight, and
`ore_ont_14817` takes 2.2 s with 0.7 GiB and 0.46 s with 1.0 GiB. Konclude 0.7.0 took
8.9 to 9.7 s and 3.5 to 4.2 GB on them on four threads on the laptop in the development
set comparison of [F24](../../specs/F24-owl-classification/SPEC.md#the-horn-rules). The
current taxonomies miss 33 and 27 of Konclude's subsumptions, which follow from axioms
that are not Horn and stay left out, and give none that Konclude does not entail. Both
files still cost several times the EL rules' time. On one thread the Horn rules derive
52.0 million conclusions on `ore_ont_9663` and 29.4 million on `ore_ont_14817`, where
the EL rules derive 18.5 and 20.8 million, and item 693 follows this too.
`ore_ont_9855`, the slowest Horn file of the development set, classifies 2.9 times as
fast as with the base's rules on one and eight threads, with the same taxonomy.

The OWL 2 EL files and ChEBI lite take the EL rules on every side and give the same
taxonomies. `ore_ont_3836`'s index stage takes 434 ms against 398 ms on one thread,
which makes the classification 7% slower, and `ore_ont_13482` is 2% slower. The EL
rules' code did not change, and the builds without and with chain selection, which EL
runs never reach, execute the same number of instructions on `ore_ont_3836` on `atlas`,
within 0.2%. A build of `sparkles-owl` with one codegen unit classifies `ore_ont_3836`
on `atlas` in 543 ms with the current rules and 531 ms without chain selection, against
600 and 559 ms for the same commits built by default, so the difference comes from how
the compiler partitions the crate. Release builds now compile the crate as one unit, as
the [next section](#code-layout) describes. ChEBI lite's eight-thread rounds spread from
411 to 538 ms on every side, which roadmap item 683 follows.

<a id="horn-individuals"></a>

### The Horn rules with individuals

Roadmap item 692 runs the Horn rules on ontologies with individuals, functional data
properties and top properties, which the rules of item 603 left out, as
[F24](../../specs/F24-owl-classification/SPEC.md#the-horn-rules-with-individuals)
describes. Its gate is the Horn stratum of the ORE 2015 DL development set, 73 files, of
which HermiT 1.4.5.519 classifies 68 within 1200 s on the laptop, and the 47 files among
them with individuals, functional data properties or top properties, 44 of which have a
reference, since `ore_ont_11311`, `ore_ont_16744` and `ore_ont_8737` are among the five
without one. On four threads the
classifier's taxonomy equals HermiT's on 34 files and is sound on 33, with no taxonomy
difference against HermiT on any file, where the build before the item was equal on 23
and sound on 44. The 33 files that stay sound leave out only axioms outside the Horn
rules' scope, anonymous individuals in 29 files and datatypes outside OWL 2 EL or data
cardinalities in 4, and the record lists them by file. The reader refuses `ore_ont_9881`
for an invalid IRI in both builds. The 25 Horn files without individuals keep their
taxonomies byte for byte, and so do the 298 ORE 2015 EL files on one and eight threads.
A differential run of 300 generated Horn ontologies with nominals, inverse roles,
functionality, universals, self restrictions and disjoint and asymmetric roles, written
by the dl603 fixture generator with a family of its own and seed 692, equals HermiT's
taxonomy on every file on one and eight threads, where the build before the item left
axioms out on 290 of them.

An interleaved A/B on `atlas` timed the 47 files with individuals, functional data
properties or top properties on four threads: three rounds, the build before the item and
the item's build in turn with the order alternating by round, one process of three
classifications each, under the host's heavy lock in a 13 GiB scope, with the load average
at 5.7 when the run started and 5.4 when it ended. The build before the item left every
Horn axiom of these files out, so the comparison sets the Horn rules' work against the EL
rules alone on the same files, as the comparison of item 603 did, except on
`ore_ont_2775`, whose one inverse property axiom the build before the item took. The table gives the
median over the rounds of each process's median classification for the files above 40 ms
and the two assertion-heavy files below, and the
[record](runs/2026-11-10-horn-individuals-atlas-0f944b5c/record.json) holds every file
and round. Over the 47 files the geometric mean of the ratios is 1.40 and the median 1.24.
Thirty-three files take 0.9 to 1.6 times the base's time, six classify faster by 10% or
more, and eight take more than 1.6 times. Three of the eight finish under 6 ms, among them
`ore_ont_6855`, whose 14 functional data properties take the rules of individuals in 5.8 ms
against 0.5. Four files with 7,856 to 114,957 property assertions, `ore_ont_4510`,
`ore_ont_12901`, `ore_ont_14375` and `ore_ont_10951`, take 2.5 to 3.6 times the base and
stay under half a second: the rules create 3,147 to 42,249 conjunction contexts and derive
6.6 to 9.6 times the conclusions, most of which item 869 removed, as
[conjunctions that hold an individual](#conjunctions-with-an-individual) describes. The eighth,
`ore_ont_16744`, has 3.3 million axioms with RO relations and names the top property in two
tautological property inclusions, which made the build before the item refuse its two Horn
axioms. The item's build takes them, and the Horn rules derive 3.8 billion conclusions in
43 s with a peak resident set of 11.0 GiB, against 546 million in 5.9 s with 3.7 GiB for
the EL rules. On `ore_ont_8737`, 2.7 million axioms of the same kind, the Horn rules pass
their budget and the run finishes by the EL rules in 34 s against 25 s. The build before
the item classifies `ore_ont_16744` without the two inclusions in 51 s on the laptop, so
this cost is the Horn rules' on large OBO files and not the rules of individuals. Both
files keep their taxonomies. Their symmetric transitive property composed each link twice,
which item 962 removed, as [symmetric transitive properties](#symmetric-transitive-properties-with-the-horn-rules)
describes. The files whose axioms with anonymous
individuals the reader leaves out, such as `ore_ont_5481` with 457,662 of them, spend 0.12
to 0.27 s more in the index stage, where the Horn normalization now reads each of them
before it refuses it, which item 869 removed too.

| Ontology | EL rules ms | Item 692 ms | Ratio | Conclusions before | Conclusions after |
|---|---:|---:|---:|---:|---:|
| `ore_ont_16744` | 5,908 | 43,374 | 7.34 | 545,674,901 | 3,771,668,749 |
| `ore_ont_8737` | 25,545 | 34,378 | 1.35 | 2,101,403,004 | 2,118,579,266 |
| `ore_ont_5481` | 642 | 894 | 1.39 | 1,704,715 | 1,704,715 |
| `ore_ont_10073` | 641 | 887 | 1.38 | 1,704,715 | 1,704,715 |
| `ore_ont_3914` | 551 | 863 | 1.57 | 27,651,599 | 30,713,108 |
| `ore_ont_1370` | 334 | 500 | 1.49 | 2,074,571 | 2,074,571 |
| `ore_ont_4755` | 322 | 443 | 1.38 | 1,316,196 | 1,316,196 |
| `ore_ont_4572` | 239 | 324 | 1.36 | 2,206,719 | 4,650,214 |
| `ore_ont_12414` | 196 | 271 | 1.38 | 727,386 | 727,386 |
| `ore_ont_4510` | 120 | 434 | 3.60 | 2,427,529 | 19,150,344 |
| `ore_ont_12448` | 119 | 153 | 1.28 | 822,520 | 822,520 |
| `ore_ont_12901` | 96.8 | 307 | 3.17 | 1,925,362 | 12,716,523 |
| `ore_ont_11110` | 86.4 | 103 | 1.19 | 543,694 | 543,694 |
| `ore_ont_6478` | 71.5 | 86.6 | 1.21 | 82,182 | 82,182 |
| `ore_ont_11311` | 68.2 | 71.0 | 1.04 | 2,598,381 | 1,217,021 |
| `ore_ont_15733` | 45.4 | 35.3 | 0.78 | 2,181,081 | 407,361 |
| `ore_ont_14375` | 20.2 | 59.9 | 2.97 | 364,763 | 2,467,444 |
| `ore_ont_10951` | 13.6 | 33.5 | 2.47 | 176,238 | 1,689,814 |

### The Horn rules with individuals against Konclude

Roadmap item 885 times the 47 files of [the Horn rules with individuals](#horn-individuals)
against Konclude 0.7.0-1138 on `atlas`, since the build before item 692 left Horn axioms
out and classified the sample incompletely, so it is no measure of the target. The Sparkles classifier and Konclude
ran in three rounds on one and four threads, each tool in turn with the order alternating
by round, one process per tool, file and thread count, in 13 GiB scopes under the host's
benchmark and heavy locks with nothing else running. The classifier's value for a round is
its process's median of three classifications, or of one for `ore_ont_8737` and
`ore_ont_16744`, and leaves out reading the file. Konclude's value is the processing time
that its log reports minus its parse, which covers the classification and the written
hierarchy, as in the [reference reasoner comparison](#reference-reasoners). The table gives
the median over the rounds in ms for the files above 40 ms on one thread and the two
assertion-heavy files below, and the
[record](runs/2026-11-28-horn-konclude-atlas-a599af6a/record.json) holds every file and
round.

The classifier's taxonomy equals HermiT 1.4.5.519's on the 44 files with a reference and
Konclude's on `ore_ont_11311`, `ore_ont_8737` and `ore_ont_16744`, on both thread counts,
and no run leaves an axiom out. Konclude's taxonomy equals HermiT's on all 44 files. The
classifier is faster than Konclude on every file in every round on both thread counts. The
geometric mean of the ratios is 0.087 on one thread and 0.084 on four, and the largest
ratio is 0.43, for `ore_ont_8737` on one thread. Setting the classifier's internal read
and first-classification timers against Konclude's process wall time from start to exit
gives a geometric mean ratio of 0.18 on one thread and 0.15 on four, and at most 0.67 on
`ore_ont_13762`, where both measurements finish within 20 ms. The two large OBO files took 34 and
43 s on four threads at item 692 and now take 1.5 and 1.8 s, with peak resident sets of 2.2
and 2.5 GiB against Konclude's 6.7 and 7.8 GiB. Konclude's log gives whole milliseconds,
which limits the precision on the ten files that it classifies within 20 ms. No file is
slower than Konclude, so the item gives none a roadmap item of its own or a place in items
693 and 1025, which measure the Horn rules against the EL rules.

| Ontology | Classifier 1 | Konclude 1 | Ratio 1 | Classifier 4 | Konclude 4 | Ratio 4 | HermiT 1 |
|---|---:|---:|---:|---:|---:|---:|---:|
| `ore_ont_16744` | 4,352 | 10,811 | 0.40 | 1,790 | 10,920 | 0.16 | timeout (>180 s) |
| `ore_ont_8737` | 4,100 | 9,557 | 0.43 | 1,529 | 9,400 | 0.16 | OOM / error |
| `ore_ont_3914` | 880 | 5,117 | 0.17 | 501 | 3,642 | 0.14 | 50,890 |
| `ore_ont_10073` | 154 | 2,326 | 0.07 | 106 | 1,857 | 0.06 | 3,500 |
| `ore_ont_5481` | 138 | 2,253 | 0.06 | 107 | 1,836 | 0.06 | 3,230 |
| `ore_ont_4755` | 135 | 1,484 | 0.09 | 83.0 | 1,268 | 0.07 | 4,117 |
| `ore_ont_4510` | 197 | 1,323 | 0.15 | 133 | 871 | 0.15 | 64,417 |
| `ore_ont_1370` | 101 | 1,319 | 0.08 | 72.3 | 2,125 | 0.03 | 3,577 |
| `ore_ont_4572` | 289 | 1,138 | 0.25 | 277 | 771 | 0.36 | 1,569 |
| `ore_ont_12414` | 69.8 | 1,079 | 0.06 | 56.5 | 924 | 0.06 | 2,024 |
| `ore_ont_12901` | 144 | 971 | 0.15 | 102 | 647 | 0.16 | 20,224 |
| `ore_ont_12448` | 58.6 | 733 | 0.08 | 42.0 | 671 | 0.06 | 1,802 |
| `ore_ont_11110` | 42.5 | 568 | 0.07 | 30.2 | 512 | 0.06 | 1,410 |
| `ore_ont_11311` | 48.2 | 437 | 0.11 | 28.9 | 411 | 0.07 | timeout (>180 s) |
| `ore_ont_14375` | 26.9 | 362 | 0.07 | 24.3 | 320 | 0.08 | 1,176 |
| `ore_ont_10951` | 12.0 | 251 | 0.05 | 12.1 | 245 | 0.05 | 515 |

A separate matched-host run on `atlas` timed HermiT 1.4.5.519 on one thread (`-Xms1g -Xmx10g`,
13 GiB scope, 180 s timeout per invocation, under the same benchmark and heavy locks) across
all 47 files in [record.json](runs/2026-12-07-horn-hermit-atlas/record.json). HermiT completed
44 files (the same 44 files that carry HermiT taxonomy references), timed out at 180 s on
`ore_ont_11311` and `ore_ont_16744`, and failed in tableau satisfiability under the 10 GiB
heap on `ore_ont_8737`. Across the 44 completed files, the geometric mean classification
latency on `atlas` is 9.48 ms for Sparkles (4T), 9.61 ms for Sparkles (1T), 116.6 ms for
Konclude (4T), 119.5 ms for Konclude (1T), and 390.6 ms for HermiT (1T) — 40.6× faster than
HermiT on one thread and 41.2× faster on four threads.

<a id="code-layout"></a>

### Code layout

Release builds compile `sparkles-owl` as one codegen unit, and each rule set of the
saturation has a worker of its own that inlines that set's activation of a context. With
four units, the time of the classifier's stages moved by several percent with changes to
code they never run. The chain selection of item 693 made `ore_ont_3836` 7% slower on one
thread, and the hooks of the disjunctive rules made GO 0.9% and ChEBI lite 1.4% slower,
with the same work. One worker held the activations of all four rule sets, and whether
the compiler inlined each into it changed with their size.

An A/B on forge ran the four-unit base and the single-unit candidate five rounds each,
with three rounds of two reference builds and of the base with one unit beside them in a
screen of the same files. Times are the median over the rounds
of each process's median classification in ms.

| Ontology | Threads | Base | Candidate | Candidate / base | Before chain selection | Before the disjunctive rules |
|---|---:|---:|---:|---:|---:|---:|
| GO | 1 | 303.5 | 301.5 | 0.99 | 359.5 | 303.3 |
| | 8 | 89.5 | 85.9 | 0.96 | 96.9 | 95.7 |
| ChEBI lite | 1 | 1,041 | 1,022 | 0.98 | 1,041 | 1,047 |
| | 8 | 427 | 451 | 1.06 | 443 | 468 |
| `ore_ont_3836` | 1 | 558.5 | 542.7 | 0.97 | 562.1 | 561.1 |
| | 8 | 219.2 | 217.0 | 0.99 | 212.6 | 218.8 |
| `ore_ont_13482` | 1 | 902.1 | 867.8 | 0.96 | 907.4 | 911.6 |
| | 8 | 307.5 | 303.5 | 0.99 | 306.4 | 311.3 |

The reference columns come from the screen, comparing the pre-chain-selection build
(whose Horn rules derive more on GO) and the pre-disjunctive-rules build.
At the base the slowdowns of items 711 and 715 no longer show against either reference
on one thread, since the merge of the disjunctive rules moved the layout again, and the
candidate is faster than all three builds on one thread on every file, by under 1% on GO. The
index stage gives most of the gain, 378 against 397 ms on `ore_ont_3836`
and 299 against 317 ms on `ore_ont_13482`, and on `atlas` the candidate runs 3.8% fewer
user-space instructions than the base on `ore_ont_3836` and 2.0% fewer on GO, so one unit
lets the compiler inline across the crate as well as place its code.

ChEBI lite's eight-thread rounds spread by 15% on both sides of the gate. Six more rounds
with each process pinned to the performance cores 0 to 11 took ChEBI lite in 393 ms on
the candidate against 418 ms on the base, with an 11 to 14% spread, and GO in 79.3 against
79.1 ms, so the eight-thread difference is within the noise that roadmap item 683 follows.
The 12 small ORE 2015 DL files of roadmap item 709 take 0.2 to 25 ms on both builds. The
candidate is within 0.3 ms of the base on each on one thread, and from 1.5 ms faster to 0.2 ms
slower on eight. Every build gives
the same taxonomy of each file on one and eight threads.

One codegen unit for the base without the workers per rule set made GO about 1% slower
on one thread, since the Horn rules' activation then stayed out of line, and the workers
per rule set alone left the index stage as it was. Two codegen units recovered about half
of one unit's gain, and PERFORMANCE-EXPERIMENTS.md records it.

| Ontology, one thread pinned | Base | Two units | One unit |
|---|---:|---:|---:|
| GO | 301.7 | 304.6 | 301.7 |
| ChEBI lite | 1,042 | 1,031 | 1,021 |
| `ore_ont_3836` | 564.5 | 549.5 | 540.7 |
| `ore_ont_13482` | 899.1 | 881.9 | 867.4 |

On `atlas` the crate takes 25 to 27 s to compile in a release build with one unit, 15 s
with two and 9 to 12 s with four. A release build of `sparkles-server` after a change to
the crate took 713.5 s with one unit against 711.7 s with four, since the crates that
depend on it start from its metadata and its code generation runs beside theirs. A build
of the `el_classify` example after such a change takes about 46 s against 21 s. The
debug and test builds of `scripts/ci.sh` are unchanged.

<a id="small-files"></a>

### Cold runs of small files

A classification on several threads starts its helper threads only once it needs them.
The calling thread runs the saturation first. The others start at once when the run has
4,096 roots or more, and otherwise once the first thread has worked for 0.5 ms, so that a
saturation shorter than the threads' start runs on one thread. The parallel steps of the
normalization split the axioms into chunks of at least 4,096, against 1,024 before, so a
small ontology's index stage runs on one thread. The steps of the taxonomy keep chunks of
at least 1,024 classes, since a class costs more than an axiom. Before these
changes a cold run of `ore_ont_6855` on four threads spent 1.2 of its 1.4 ms in a
saturation that takes 0.1 ms on one thread.

An A/B on forge ran the base and the initial candidate, whose
taxonomy also took chunks of 4,096, on the 12
small ORE 2015 DL files of roadmap item 709 in seven rounds of rotating order, one thread
pinned to CPU 4 and four and eight threads pinned to the performance cores 0 to 11. Each
round ran one process with one classification, whose time is the cold one, and one with
ten, whose last nine give the warm time. The table gives the median over the rounds in ms.

| File | Rules | 1 thread, base and candidate | 4 threads, base | 4 threads, candidate | 8 threads, base | 8 threads, candidate | Warm, 8 threads, base | Warm, 8 threads, candidate |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| `ore_ont_1445` | disjunctive | 2.7 and 2.7 | 3.2 | 3.0 | 3.5 | 3.7 | 2.0 | 2.5 |
| `ore_ont_2775` | Horn | 0.6 and 0.6 | 1.1 | 0.6 | 1.5 | 0.6 | 0.3 | 0.2 |
| `ore_ont_3231` | disjunctive | 4.5 and 4.6 | 3.9 | 3.8 | 4.8 | 4.7 | 2.6 | 3.0 |
| `ore_ont_5564` | disjunctive | 0.8 and 0.8 | 1.6 | 0.9 | 1.8 | 1.0 | 0.7 | 0.6 |
| `ore_ont_5940` | disjunctive | 1.0 and 1.1 | 1.6 | 1.1 | 1.9 | 1.2 | 0.9 | 0.7 |
| `ore_ont_6855` | Horn | 0.3 and 0.4 | 1.4 | 0.3 | 2.0 | 0.3 | 0.4 | 0.2 |
| `ore_ont_7584` | disjunctive | 3.8 and 3.9 | 3.4 | 3.3 | 4.0 | 4.0 | 2.2 | 2.7 |
| `ore_ont_7663` | Horn | 0.7 and 0.7 | 1.0 | 0.8 | 1.1 | 0.8 | 0.5 | 0.4 |
| `ore_ont_8203` | Horn | 6.2 and 6.2 | 6.8 | 6.3 | 8.0 | 7.3 | 3.3 | 3.7 |
| `ore_ont_8273` | disjunctive | 25.7 and 25.5 | 21.6 | 16.9 | 17.2 | 17.5 | 14.1 | 14.4 |
| `ore_ont_9096` | disjunctive | 1.7 and 1.7 | 2.1 | 1.8 | 2.7 | 1.8 | 1.1 | 1.2 |
| `ore_ont_13581` | Horn | 2.7 and 2.7 | 2.9 | 3.0 | 3.6 | 3.5 | 1.9 | 2.5 |

The cold runs take 0.74 of the base's time in geometric mean on four threads and 0.68 on
eight, from 0.25 to 1.07 times per file on four threads and from 0.17 to 1.05 on eight.
The 12 files take 41.9 ms on four threads against 50.6 ms. A whole process, which reads the file and starts and ends the runtime,
takes 0.86 of the base's time on four and eight threads. On one thread the times are the
base's within 0.1 ms. Five files whose saturation takes 1.8 to 4 ms on one thread became
0.4 to 0.6 ms slower in warm runs on eight threads, since their helper threads start 0.5 ms later.
The [helper starts](#helper-starts) section gives their times since item 720. On four threads the warm runs take 0.86 of the
base's time. Seven more rounds of the base, the initial candidate and the final build
gave the cold runs of the final build 0.74 of the base's time on four threads and 0.67
on eight, against 0.75 and 0.67 for the initial candidate in the same rounds.

A whole cold process of the candidate on four threads takes less time on forge than Konclude
0.7.0 took on the same file on the laptop in the comparison of item 709, from 1.9 ms for
`ore_ont_6855` to 21.8 ms for `ore_ont_8273` against Konclude's 11 and 82 ms, and so does
the base's. The hosts differ, so this is not a published comparison. The item's estimates
of cold runs came from the laptop while other work ran on it, and they were 2.4 to 14
times the base's whole processes on forge.

On GO, ChEBI lite, `ore_ont_3836` and `ore_ont_13482`, five rounds of the same sides gave
the following times, in ms, with the same taxonomies.

| Ontology | Threads | Base | Candidate | Candidate / base |
|---|---:|---:|---:|---:|
| GO | 1 | 303.3 | 302.1 | 1.00 |
| | 8 | 79.6 | 79.6 | 1.00 |
| ChEBI lite | 1 | 1,023 | 1,035 | 1.01 |
| | 8 | 412 | 401 | 0.97 |
| `ore_ont_3836` | 1 | 541.9 | 531.8 | 0.98 |
| | 8 | 205.2 | 201.9 | 0.98 |
| `ore_ont_13482` | 1 | 862.4 | 871.3 | 1.01 |
| | 8 | 302.6 | 298.7 | 0.99 |

On one thread ChEBI lite's saturation is 1.1% slower than the base's, beyond the 0.5%
spread of its rounds, and a second run of five rounds put ChEBI lite 1.5% and
`ore_ont_13482` 1.6% above the base. One thread runs none of the new code. A build whose
one-thread worker leaves out the lazy start's check left them 0.9 and 1.4% slower and
made `ore_ont_3836` 0.5% slower, so the difference comes from code layout, which the
[helper starts](#helper-starts) section measures again on `atlas`. [PERFORMANCE-EXPERIMENTS.md](../../PERFORMANCE-EXPERIMENTS.md)
records that build.

A screen of the 161 development files under 20 MB on a Namespace instance, three rounds
on eight threads, flagged files of 7,646 to 53,085 classes, and five rounds of six of
them on forge on four and eight threads found one difference beyond the spread of the
rounds. With chunks of 4,096 classes the taxonomy of `ore_ont_9151`, which has 7,646
classes, ran in two chunks instead of eight and took 5.5 ms on eight threads against
2.9 ms, and the whole classification 32.2 against 30.0 ms. The final build took 2.9 and 29.8 ms, which is why the taxonomy keeps
chunks of 1,024 classes. `ore_ont_16680`, the longest of the six, takes 2.6 s on eight
threads on every build.

<a id="saturation-memory"></a>

### Saturation memory

`ore_ont_8737` of the ORE 2015 DL sample has 136,612 classes and 2.5 million existential
restrictions. Its saturation holds about 420 MiB of conclusions at the end, and its peak
memory is the messages waiting in the contexts' to-do lists. Most of them repeat
conclusions that their context already holds, since many classes send the same links to
the same fillers. When the waiting messages take more memory than the stored conclusions
and 256 MiB, a worker that delivers a batch to a context whose state is free checks each
subsumption and backward link against that state and drops those the context holds. The
check stays off while the waiting messages are fewer, so other runs deliver as before.

One classification of each side on `atlas` in a scope with a 13 GiB cap gave the
following times and memory. The peak resident set is that of the process, and the peak
estimate is the classifier's own estimate of its memory. The conclusions are those the
rules took from the to-do lists, repeats included.

| Side | Threads | Time, s | Peak resident set, GiB | Peak estimate, GiB | Conclusions taken, billions |
|---|---:|---:|---:|---:|---:|
| Base | 4 | 32.3 | 10.5 | 5.7 | 3.00 |
| Candidate | 4 | 29.0 | 7.5 | 3.8 | 2.10 |
| Base | 1 | 90.5 | 9.4 | 5.8 | 3.00 |
| Candidate | 1 | 90.2 | 9.4 | 5.8 | 3.00 |

On four threads the peak resident set falls by 29%, and the run fits the 10 GiB cap of
the development set comparison, which it passed before. A run on one thread delivers no
batches, since its activations put their messages in the to-do lists directly, so its
peak is the base's. On four threads the peak estimate is still nine times the stored
conclusions, and the run takes 29 s, where Konclude 0.7.0 took 11 s with 7 GB on the
laptop. The [helper starts](#helper-starts) section gives the run on one thread since
item 721. Three other ways to bound the waiting
messages measured no better and are in
[PERFORMANCE-EXPERIMENTS.md](../../PERFORMANCE-EXPERIMENTS.md).

<a id="helper-starts"></a>

### Helper starts, one-thread congestion and layout

A process's first helper threads take much longer to start than later ones, whose stacks
it keeps. A saturation of fewer than 4,096 roots on several threads therefore waits 0.5
ms before its first start of the helpers in a process, and after that as long as its
first worker took to start them in the process's last start, between 20 and 500 us.
The first worker looks at the clock after each activation until the helpers start. A
run on one thread sends through its outbox once it is congested, so that its deliveries
drop the subsumptions and backward links that their contexts hold, as those of several
threads do.

These measurements ran on `atlas`, which has the benchmark host's hardware, with no other
benchmark or gate on the host and no swap in use. The "before" arm is the base without
the lazy start of item 709 and the delivery filter of item 695, compared against the base
and the item 720/721 candidate. The table gives the median over nine rounds of rotating order,
in ms, with four and eight threads pinned to the performance cores 0 to 11, as in the
section above.

| File | Cold, 8 threads, before | Cold, 8 threads, base | Cold, 8 threads, candidate | Warm, 8 threads, before | Warm, 8 threads, base | Warm, 8 threads, candidate | Warm, 4 threads, before | Warm, 4 threads, base | Warm, 4 threads, candidate |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ore_ont_1445` | 3.47 | 3.78 | 3.73 | 2.04 | 2.60 | 2.25 | 2.50 | 2.46 | 2.01 |
| `ore_ont_2775` | 1.55 | 0.69 | 0.64 | 0.29 | 0.20 | 0.21 | 0.23 | 0.19 | 0.20 |
| `ore_ont_3231` | 4.65 | 4.34 | 4.49 | 2.63 | 3.07 | 2.67 | 3.86 | 2.88 | 2.62 |
| `ore_ont_5564` | 1.83 | 0.96 | 0.95 | 0.76 | 0.64 | 0.67 | 0.68 | 0.64 | 0.66 |
| `ore_ont_5940` | 2.31 | 1.21 | 1.21 | 0.92 | 0.74 | 0.75 | 0.85 | 0.74 | 0.79 |
| `ore_ont_6855` | 1.94 | 0.40 | 0.37 | 0.41 | 0.22 | 0.23 | 0.37 | 0.22 | 0.23 |
| `ore_ont_7584` | 4.05 | 3.90 | 3.74 | 2.17 | 2.73 | 2.30 | 3.58 | 2.58 | 2.21 |
| `ore_ont_7663` | 1.19 | 0.80 | 0.80 | 0.51 | 0.37 | 0.38 | 0.45 | 0.37 | 0.39 |
| `ore_ont_8203` | 8.23 | 7.79 | 7.60 | 3.68 | 3.86 | 3.78 | 4.98 | 4.25 | 3.79 |
| `ore_ont_8273` | 17.23 | 17.39 | 17.20 | 14.22 | 14.56 | 14.15 | 15.94 | 14.60 | 14.31 |
| `ore_ont_9096` | 2.93 | 1.92 | 1.91 | 1.27 | 1.27 | 1.28 | 1.29 | 1.25 | 1.27 |
| `ore_ont_13581` | 3.49 | 3.65 | 3.57 | 2.00 | 2.53 | 2.14 | 2.67 | 2.40 | 2.04 |

Warm runs of the five files whose saturation takes 1.8 to 4 ms on one thread take 0.04 to
0.21 ms longer on eight threads than before, against 0.18 to 0.56 ms for the base, and
on four threads they are faster than both. Cold runs take 0.67 of the time before in
geometric mean on eight threads and 0.77 on four, against 0.69 and 0.78 for the base.
Warm runs of the smallest files, which never start the helpers, take 0.01 to 0.05 ms
longer than the base's, within the spread of their rounds on eight threads, and roadmap
item 819 follows them with the rest of the five files.

On one thread six rounds of the same sides gave the following times in ms, with one
thread pinned to CPU 4.

| Ontology | Before | Base | Candidate | Candidate / base |
|---|---:|---:|---:|---:|
| GO | 304.0 | 309.0 | 311.8 | 1.009 |
| ChEBI lite | 1,068 | 1,058 | 1,058 | 1.000 |
| `ore_ont_3836` | 581.8 | 588.4 | 585.0 | 0.994 |
| `ore_ont_13482` | 910.4 | 910.9 | 915.9 | 1.006 |
| `ore_ont_7914` | 316.5 | 315.5 | 314.8 | 0.998 |

The rounds spread by 0.5 to 2%. A run on one thread that is not congested reads the batching
flag at each message it sends to another context, as it did before, and adds a comparison
of the waiting messages with the stored conclusions to each check of the bounds. The times
also move with the code's layout. An earlier candidate build, whose run on one thread is the candidate's
and which differs from it only in code that runs on several threads, gave in ten rounds of an earlier run 0.998 of the time before
on GO, 0.998 on ChEBI lite, 1.000 on `ore_ont_3836`, 1.005 on `ore_ont_13482` and 1.003 on
`ore_ont_7914`, with the same user-space cycle counts as before within 0.3%. The base
spent 1.3% more cycles than before on GO and 2.2% more on `ore_ont_3836`. Item 722 later addressed code layout. See the
[matched layout comparison](#page-aligned-hot-sections-and-four-element-list-checks). On four and eight threads the candidate is within the spread of the
base's rounds on all five files, and ChEBI lite's eight-thread rounds spread by 9 to 13%.

One run of `ore_ont_8737` of each side in a scope with a 13 GiB cap gave the following
times and memory. The candidate's runs come from that earlier candidate build, whose saturation on one
thread and congested runs are the candidate's.

| Side | Threads | Time, s | Peak resident set, GiB | Peak estimate, GiB | Conclusions taken, billions |
|---|---:|---:|---:|---:|---:|
| Base | 1 | 95.8 | 9.34 | 5.84 | 3.00 |
| Candidate | 1 | 90.7 | 5.88 | 3.21 | 2.24 |
| Base | 4 | 28.5 | 6.77 | 3.51 | 2.13 |
| Candidate | 4 | 28.2 | 7.92 | 4.07 | 2.10 |

On one thread the peak resident set falls by 37% and the conclusions the rules take by
25%. A run on four threads does the same work on both builds, and its peak varies from
6.8 to 7.9 GiB between runs of the same code, as the threads' timing decides which
contexts are free when their messages arrive. Konclude 0.7.0 took 11 s with 7 GB on the
laptop, and roadmap item 818 follows the time on several threads. The base's one-thread
run comes from the reproduction before the candidate's changes, in the same session on the
same host. Every side gave the same taxonomies in every round. On the laptop the 298 ORE
2015 EL files, GO and ChEBI lite gave the base's taxonomies on one and eight threads, and
`ore_ont_8737` gave the base's taxonomy on one and four threads.

### Link products in runs

Roadmap item 818 measured where the time of `ore_ont_8737` on several threads goes before
it changed anything. The ontology is 2,544,786 axioms `C ⊑ ∃r.D` over one transitive
symmetric role, with no class hierarchy, so its saturation composes a transitive closure
through backward and forward links and derives each link of a component of k classes about
k times. On four threads the base sends 2.98 billion messages, 1.49 billion backward links
and 1.49 billion forward links, for about 32 million stored conclusions, in 738,588
deliveries of about 13 messages per destination. Only 20 million of them, 0.7%, reach a
context that another worker holds, and 61 million reach a context not yet started. The
congested filter of item 695 checked 2.81 billion and dropped 877 million backward links,
and no forward links, since it looked only at subsumptions and backward links. A profile of
the base on four threads on the laptop put 26% of the user cycles in `Run::deliver`, almost
all of it the radix sort of the outbox's messages by destination, 18% in the filter of
`Run::deliver_new`, 12% in `Out::send`, 11% in the hash lookups of the filter and about 30%
in the rules.

Item 818 makes two changes. A congested delivery drops every kind of conclusion that
`State::holds` answers, forward links and loops included. And the rules of `Back`, `Fwd` and
the existential subsumers store their link and leave its products, the subsumer each
propagation gives each source and the links the chains compose from each pair, to the
activation, which sends them once its to-do list is empty, or when idle workers wait,
pairing what is new since its last flush with everything and what is old with what is new.
The products for one source or target leave the context together, the outbox records these
runs and sorts the run headers rather than the messages, and a delivery checks a long run
against one context's state. In the profile of the landed `b3` build on four threads `Run::deliver` takes 2%,
the sends 22%, the filter's lookups 29% and the rules about 15%.

These measurements ran on `atlas`, which has the benchmark host's hardware, with no other
benchmark or gate on the host and no swap in use. The arms compare the base, `a` (the
filter alone), `b` (adding the runs), and `b3` (adding a flush that returns at once when
the activation stored nothing and builds its run in chunks, which is the saturation code
that landed). A first slot ran the base, `a` and `b`, and
a second slot the base and b3. One run of each side and thread count classified
`ore_ont_8737` in a scope with a 13 GiB cap.

| Side | Threads | Saturation, s | Peak resident set, GiB | Peak estimate, GiB | Conclusions taken, billions |
|---|---:|---:|---:|---:|---:|
| Base | 1 | 83.1 | 5.91 | 3.21 | 2.24 |
| a | 1 | 73.9 | 3.61 | 1.69 | 1.62 |
| b | 1 | 44.0 | 3.76 | 1.70 | 1.62 |
| Base | 4 | 28.6 | 7.58 | 4.20 | 2.10 |
| a | 4 | 22.0 | 5.54 | 2.65 | 1.31 |
| b | 4 | 13.2 | 4.66 | 2.06 | 1.27 |
| Base | 12 | 16.9 | 8.44 | 4.36 | 2.14 |
| a | 12 | 12.4 | 6.44 | 2.75 | 1.30 |
| b | 12 | 8.8 | 7.36 | 3.30 | 1.30 |
| Base, second slot | 1 | 83.0 | 5.91 | 3.21 | 2.24 |
| b3 | 1 | 45.0 | 3.76 | 1.70 | 1.62 |
| Base, second slot | 4 | 25.2 | 6.87 | 3.46 | 2.12 |
| b3 | 4 | 13.5 | 5.07 | 2.15 | 1.26 |
| Base, second slot | 12 | 18.5 | 9.91 | 5.39 | 2.16 |
| b3 | 12 | 9.0 | 7.86 | 3.48 | 1.32 |

The base's run on four threads took 28.6 s in the first slot and 25.2 s in the second, with
peaks of 7.6 and 6.9 GiB, as the threads' timing decides which contexts are free when their
messages arrive, and the runs of b and b3 vary less.

Every run gave the taxonomy of the base. Konclude 0.7.0-1138 classified the same file on
`atlas` in 9.49 s with one worker, 9.65 s with four and 9.73 s with twelve, after 13.7 to
14.2 s of parsing, at 6.7 GiB of resident memory, so its classification does not use the
workers. The run of b3 on twelve threads is faster than Konclude's classification, and its
run on four threads takes 1.4 times Konclude's time in three quarters of its memory.

The same slot ran six interleaved rounds of GO, ChEBI lite, `ore_ont_3836` and
`ore_ont_13482` on one, four and twelve threads, five classifications per process, the
one-thread runs pinned to one CPU and the others to twelve. The table gives the median of
the rounds in milliseconds and the ratio of b3 to the base.

| File | Threads | Base, ms | b3, ms | b3 / base |
|---|---:|---:|---:|---:|
| GO | 1 | 308.8 | 308.9 | 1.001 |
| GO | 4 | 106.7 | 105.3 | 0.987 |
| GO | 12 | 78.1 | 78.1 | 1.000 |
| ChEBI lite | 1 | 1057.2 | 1077.2 | 1.019 |
| ChEBI lite | 4 | 436.0 | 439.6 | 1.008 |
| ChEBI lite | 12 | 404.9 | 444.9 | 1.099 |
| `ore_ont_3836` | 1 | 588.7 | 587.2 | 0.998 |
| `ore_ont_3836` | 4 | 250.3 | 248.6 | 0.993 |
| `ore_ont_3836` | 12 | 194.2 | 192.2 | 0.990 |
| `ore_ont_13482` | 1 | 910.6 | 941.7 | 1.034 |
| `ore_ont_13482` | 4 | 391.2 | 403.3 | 1.031 |
| `ore_ont_13482` | 12 | 295.9 | 297.5 | 1.005 |

ChEBI lite's twelve-thread rounds of b3 were 406, 404, 522, 412, 478 and 540 ms against
401 to 414 ms for the base, so three of six rounds are slower, and its one-thread run is
1.9% slower. `ore_ont_13482` is 3.1 to 3.4% slower on one and four threads. Roadmap item
890 follows both files. In the first slot, before the flush
returned at once when nothing is pending, b had been 2.9% slower than the base on ChEBI
lite on one thread and 5.0% on four, and 3.0 and 3.8% slower on `ore_ont_13482`.

Every side gave the same taxonomy on every file and thread count. On the laptop the 298 ORE
2015 EL files, GO and ChEBI lite gave the base's taxonomies with arm `b` on one and eight
threads, and `ore_ont_8737` gave it on one, four, eight and twelve threads.

### One copy of each run

After item 818 a profile of `ore_ont_8737` on four threads put 28% of the user cycles on
`atlas` in `Out::send`, which wrote each of a flush's products into the outbox once for
every destination, 34% in the congested filter of `Run::deliver_new`, `State::holds` and
`Small::contains`, and 8% in copies of to-do lists. Roadmap item 889 makes three changes.
A flush writes each chunk of a group's products into the outbox once, and each
destination's run header points at that copy. A congested delivery checks a run against
the destination's tables in one inlined loop that looks up the sources of a backward
link's role once for each change of role. An activation applies the batch it takes from
its to-do list from the list's buffer instead of copying it reversed onto its own
conclusions. Each destination receives the same messages in the same order as before.

These measurements ran on `atlas` with no other benchmark or gate on the host and no swap
in use. The arms compare the base, the candidate, and a candidate variant with an
open-addressing table for sets of more than 16 members, which was reverted. Three rounds of rotating order classified `ore_ont_8737` once per side
and thread count in a scope with a 13 GiB cap. On every side the file's Horn attempt passes
its memory budget and the classifier classifies again by the EL rules alone, which roadmap
item 962 follows. The saturation is that second run's, while the classification, the CPU
time and the peak resident set include the attempt. The table gives the medians of the
rounds, and the largest peak.

| Side | Threads | Saturation, s | Classification, s | CPU time, s | Peak resident set, GiB | Conclusions taken, billions |
|---|---:|---:|---:|---:|---:|---:|
| Base | 1 | 45.0 | 67.6 | 71 | 8.50 | 1.62 |
| Candidate | 1 | 24.6 | 40.2 | 43 | 8.52 | 1.62 |
| Candidate with the table | 1 | 24.5 | 40.9 | 44 | 8.49 | 1.62 |
| Base | 4 | 13.7 | 22.2 | 88 | 10.29 | 1.28 |
| Candidate | 4 | 8.9 | 15.6 | 60 | 10.11 | 1.28 |
| Candidate with the table | 4 | 8.7 | 15.9 | 62 | 10.83 | 1.31 |
| Base | 12 | 9.3 | 15.5 | 157 | 12.20 | 1.33 |
| Candidate | 12 | 7.4 | 13.4 | 127 | 12.19 | 1.33 |
| Candidate with the table | 12 | 7.6 | 13.4 | 123 | 12.29 | 1.31 |

Every run gave the taxonomy of the base. The saturation takes 45% less time on one thread,
35% less on four and 20% less on twelve, and on four and twelve threads it takes less time
than Konclude 0.7.0's classification of the file on the same host, 9.5 to 9.7 s. In the
profile of the candidate on four threads on the laptop the sends take under 1% of the cycles,
the filter 45%, the rules' inserts into the hash sets 13% and the copies 8%. The filter's
cost is the three billion messages the saturation sends for 32 million conclusions, which
roadmap item 956 follows.

The same slot ran six interleaved rounds of GO, ChEBI lite, `ore_ont_3836` and
`ore_ont_13482` on one, four and twelve threads, five classifications per process, the
one-thread runs pinned to one CPU and the others to twelve. The table gives the median of
the rounds in milliseconds and the ratios to the base.

| File | Threads | Base, ms | Candidate, ms | Candidate / base | Candidate with the table / base |
|---|---:|---:|---:|---:|---:|
| GO | 1 | 312.2 | 303.9 | 0.973 | 0.970 |
| GO | 4 | 107.3 | 105.7 | 0.985 | 0.989 |
| GO | 12 | 78.1 | 77.3 | 0.991 | 1.001 |
| ChEBI lite | 1 | 1079.3 | 926.4 | 0.858 | 0.922 |
| ChEBI lite | 4 | 452.4 | 415.6 | 0.919 | 0.962 |
| ChEBI lite | 12 | 447.0 | 407.9 | 0.913 | 0.980 |
| `ore_ont_3836` | 1 | 597.0 | 586.3 | 0.982 | 1.005 |
| `ore_ont_3836` | 4 | 249.7 | 250.5 | 1.003 | 1.014 |
| `ore_ont_3836` | 12 | 193.3 | 193.9 | 1.004 | 1.014 |
| `ore_ont_13482` | 1 | 949.2 | 943.1 | 0.994 | 1.040 |
| `ore_ont_13482` | 4 | 418.1 | 408.4 | 0.977 | 1.010 |
| `ore_ont_13482` | 12 | 295.6 | 291.9 | 0.988 | 0.997 |

The table measured no faster on `ore_ont_8737` and slower on ChEBI lite, `ore_ont_3836` and
`ore_ont_13482`, so it was reverted, and
[PERFORMANCE-EXPERIMENTS](../../PERFORMANCE-EXPERIMENTS.md) records it. `ore_ont_3836`
classifies 0.3 and 0.4% slower on four and twelve threads, within its spread, which item
890 rechecks. The taxonomies of the last round equal the base's. On the laptop the 298 ORE 2015 EL files, GO, ChEBI lite and
`ore_ont_8737` gave the base's taxonomies on one and eight threads.

### Symmetric transitive properties with the Horn rules

Roadmap item 962 measured `ore_ont_8737` and `ore_ont_16744`, which item 692 let the Horn
rules take. Each has one symmetric transitive property, which is its own inverse, and the
Horn rules add the mirror image of each chain, so the transitivity of the property also
held for its inverse, and each composed link was derived by the property and again by its
inverse. The item's build composes each pair of links into the least properties of a
chain's result. On `atlas` on four threads, three rounds of alternating order with three
classifications per process gave the times below, each the median of the nine
classifications. The conclusions are the median of the three processes' reports and the
peak resident sets the largest. `ore_ont_8737` passed its budget of 7.05 GB on the base
and classified again by the EL rules alone, leaving its symmetric and inverse property
axioms out, and the item's build classifies it with the Horn rules and every axiom. Its
conclusions before are those of the EL rules' second run, and its peak resident set before
is the failed Horn attempt's.

| Ontology | Base ms | Item 962 ms | Ratio | Conclusions before | Conclusions after | Peak RSS before | Peak RSS after |
|---|---:|---:|---:|---:|---:|---:|---:|
| `ore_ont_8737` | 21,876 | 13,911 | 0.64 | 1,257,475,084 | 1,284,400,422 | 10.4 GiB | 6.0 GiB |
| `ore_ont_16744` | 26,204 | 3,857 | 0.15 | 2,228,811,518 | 445,855,316 | 9.6 GiB | 3.0 GiB |

In three further rounds of alternating order the item's build takes 13.4 s on
`ore_ont_8737` with the Horn rules against 13.6 s with the EL rules alone, and 3.80 s on
`ore_ont_16744` against 3.71 s. The eight smaller files of the same family derive the same
conclusions on both builds and classify in 10 to 39 ms by median.

GO and ChEBI lite ran six rounds of rotating order with five classifications per process
on one and four threads, against the reviewed build, whose reduction
gives the same properties. The ratio is the median of the rounds' ratios. The three rounds
of the first set had put ChEBI lite 4% slower on four threads with the same conclusions,
which the six rounds did not reproduce. ChEBI lite's median on four threads is still 1.9%
above the base's, within the spread of the rounds, and roadmap item 968 follows it.

| Ontology | Threads | Base ms | Item 962 ms | Ratio | Range of the rounds |
|---|---:|---:|---:|---:|---|
| GO | 1 | 313.5 | 307.6 | 0.981 | 0.972 to 0.986 |
| GO | 4 | 119.3 | 116.6 | 0.988 | 0.935 to 1.045 |
| ChEBI lite | 1 | 1,080.8 | 1,084.9 | 1.006 | 0.992 to 1.016 |
| ChEBI lite | 4 | 470.5 | 484.4 | 1.019 | 0.952 to 1.073 |

GO and ChEBI lite give the same taxonomies on both builds. Every file of the ORE 2015 DL
development set classified once by each build with its taxonomy. The 210 files that
classify gave the same bytes on both, the reader refuses `ore_ont_9881`, and
`ore_ont_7192` passed the comparison's 13 GiB cap on both builds. `ore_ont_9663` and
`ore_ont_14817` take the disjunctive rules, whose attempt fails before the Horn rules
answer. Their completed classifications took 10 to 229 s on both builds, the Horn rules'
run included, and one process of the base on `ore_ont_14817` passed the 900 s timeout, so
their times are not compared here. Roadmap item 969 follows them.

### Dominated successors and least unions

Roadmap item 710 lets the Horn rules pass over a successor that another dominates, and item
969 makes a product of the disjunctive rules keep only the least unions of each step of up
to 4,096 unions. On `atlas` four
rounds of alternating order with five classifications per process compared the base
with the items' build. Each time below is the median of
the 20 classifications of a side, and each ratio the median of the four rounds' ratios. The
conclusions are the median of the four processes' reports. The two generated ontologies come from the
item's generator of Horn ontologies with inverse properties, at-most restrictions and
nested existential restrictions.

| Ontology | Threads | Base ms | Items 710 and 969 ms | Ratio | Conclusions before | Conclusions after |
|---|---:|---:|---:|---:|---:|---:|
| `g04281` | 1 | 5,062.5 | 69.4 | 0.014 | 209,787,104 | 1,959,164 |
| `g04281` | 4 | 1,716.0 | 33.6 | 0.019 | 193,434,969 | 3,377,311 |
| `g15813` | 1 | 2,980.4 | 49.0 | 0.016 | 115,478,502 | 1,791,747 |
| `g15813` | 4 | 1,001.9 | 25.1 | 0.025 | 147,788,674 | 2,907,862 |

The same rounds on the Horn files that the sort of successors does not prune, or prunes
little, give the times below. The round ratios show the spread.

| Ontology | Threads | Base ms | Items 710 and 969 ms | Ratio | Range of the rounds |
|---|---:|---:|---:|---:|---|
| GO | 1 | 301.2 | 305.0 | 1.012 | 1.011 to 1.013 |
| GO | 4 | 117.4 | 120.0 | 1.025 | 1.016 to 1.048 |
| ChEBI lite | 1 | 917.8 | 943.8 | 1.027 | 1.009 to 1.032 |
| ChEBI lite | 4 | 426.4 | 425.1 | 0.998 | 0.980 to 1.040 |
| `ore_ont_9855` | 1 | 1,408.2 | 1,478.6 | 1.050 | 1.046 to 1.051 |
| `ore_ont_9855` | 4 | 492.3 | 527.6 | 1.062 | 1.040 to 1.097 |
| `ore_ont_8737` | 1 | 24,477.5 | 25,162.8 | 1.030 | 1.021 to 1.033 |
| `ore_ont_8737` | 4 | 8,221.8 | 8,558.3 | 1.031 | 1.022 to 1.071 |
| `ore_ont_16744` | 1 | 8,235.9 | 8,308.6 | 1.009 | 1.008 to 1.010 |
| `ore_ont_16744` | 4 | 2,762.4 | 2,720.7 | 0.997 | 0.986 to 1.004 |
| `ore_ont_4510` | 1 | 925.4 | 944.3 | 1.021 | 1.013 to 1.023 |
| `ore_ont_12901` | 1 | 609.2 | 625.5 | 1.029 | 1.019 to 1.030 |

`ore_ont_9855` derives 21.2 million conclusions against 22.0 million on one thread, and the
sort costs more than the conclusions it saves. GO derives 2,946,303 conclusions against
2,948,787, and the other files the same conclusions on one thread. ChEBI lite runs none of the Horn rules that the items change, and on
`ore_ont_8737` a pinned run on the laptop spends the extra instructions in the worker's
loop, which the items do not change, so code layout accounts for part of these
differences. Roadmap item 991 follows them. On four threads `ore_ont_4510` and
`ore_ont_12901` vary from 0.83 to 1.29 between rounds and are left out of the table.

The disjunctive attempts of `ore_ont_14817` and `ore_ont_9663` pass their budget before the
Horn rules answer. Three processes of each build on four threads gave the classification
times below, the attempt included.

| Ontology | Base s | Items 710 and 969 s |
|---|---|---|
| `ore_ont_14817` | 59.7, 61.9, 79.5 | 19.9, 37.8, 38.9 |
| `ore_ont_9663` | 14.7, 33.9, 44.6 | 12.5, 13.1, 13.3 |

The attempt's length on `ore_ont_14817` still depends on the run, and Konclude 0.7.0
classified the two files in 8.9 to 9.7 s on four threads on the laptop. Roadmap item 990
follows the attempt.

A sweep on the laptop classified GO, ChEBI lite, the 298 ORE 2015 EL files and the 207
files of the DL development set, 499 distinct files, once per build on one and eight
threads with its taxonomy, against an earlier baseline whose later commits change only the
accounting of memory and the inlining of one function. The 993 pairs that both builds
classified gave the same bytes. On one thread the base passed the 900 s timeout on
`ore_ont_14817`, whose answer from the items' build equals both builds' answer on eight
threads, and both builds passed it on `ore_ont_9663`. Both builds passed the 12 GiB cap on
`ore_ont_7192` on eight threads, and the reader refuses `ore_ont_9881`.

### A bound on the disjunctive attempt

Roadmap item 990 ends a run of the disjunctive rules without counting or the rooted rules
once it has derived 384 conclusions per class of the signature, at least 2,097,152, and
the Horn rules then answer. On `atlas` three rounds of alternating order with five
classifications per process compared the base with the item's build on
the 12 files of the ORE 2015 DL development set whose attempt finishes. Each time below is
the median of the 15 classifications of a side, each ratio the ratio of the medians, and
the range that of the three rounds' ratios.

| Ontology | Threads | Base ms | Item 990 ms | Ratio | Range of the rounds |
|---|---:|---:|---:|---:|---|
| `ore_ont_12141` | 1 | 58.6 | 57.8 | 0.987 | 0.981 to 1.011 |
| `ore_ont_12141` | 4 | 24.5 | 24.2 | 0.987 | 0.970 to 1.084 |
| `ore_ont_15491` | 1 | 28.9 | 29.1 | 1.005 | 0.999 to 1.006 |
| `ore_ont_15491` | 4 | 16.7 | 16.6 | 0.992 | 0.944 to 1.117 |
| `ore_ont_5438` | 1 | 618.2 | 614.8 | 0.994 | 0.983 to 1.001 |
| `ore_ont_5438` | 4 | 195.8 | 193.1 | 0.986 | 0.959 to 1.007 |
| `ore_ont_13103` | 1 | 1,957.8 | 1,950.7 | 0.996 | 0.996 to 1.000 |
| `ore_ont_13103` | 4 | 512.4 | 514.6 | 1.004 | 0.981 to 1.039 |
| `ore_ont_16680` | 1 | 5,908.9 | 5,912.9 | 1.001 | 0.999 to 1.003 |
| `ore_ont_16680` | 4 | 1,618.3 | 1,569.2 | 0.970 | 0.965 to 1.031 |
| `ore_ont_6952` | 1 | 876.8 | 1,007.9 | 1.150 | 1.118 to 1.167 |
| `ore_ont_6952` | 4 | 291.5 | 315.6 | 1.083 | 1.075 to 1.096 |
| `ore_ont_10140` | 1 | 904.5 | 1,039.4 | 1.149 | 1.135 to 1.150 |
| `ore_ont_10140` | 4 | 294.3 | 324.7 | 1.103 | 1.095 to 1.114 |
| `ore_ont_11460` | 1 | 1,475.6 | 1,618.4 | 1.097 | 1.091 to 1.106 |
| `ore_ont_11460` | 4 | 443.8 | 469.4 | 1.058 | 1.050 to 1.069 |

`ore_ont_4897`, `ore_ont_5940`, `ore_ont_6423` and `ore_ont_6485` classify in under 10 ms,
and their rounds' ratios range from 0.60 to 2.46, so they are left out of the table. The
files derive the same conclusions on both builds on one thread, and on four the counts of
both builds vary by schedule within the same range. On `ore_ont_6952`, `ore_ont_10140` and
`ore_ont_11460` the extra time is in the saturation outside the attempt's tests, which take
under 10 ms by the reports' `dlTestingMs`, and the attempts derive under 20,000
conclusions. On one thread on `wally`, an Intel Core
i7-12800H, three rounds of the base, the item's build and that build with
`--dl-attempt-work 0` gave the ratios below, each the ratio of the medians of 15
classifications. The build is as slow without the bound, so the check of the bound is not
the cost. Roadmap item 1012 follows it.

| Ontology | Item 990 | Item 990 without the bound |
|---|---:|---:|
| `ore_ont_6952` | 1.092 | 1.148 |
| `ore_ont_10140` | 1.101 | 1.115 |
| `ore_ont_11460` | 1.081 | 1.075 |

Three rounds of alternating order on four threads and one round on one thread classified
the files whose attempt passes its memory budget on the base, one process per side and
round. The times below are the classification times, the attempt included, and the
taxonomies of both builds are the same.

| Ontology | Threads | Base s | Item 990 s |
|---|---:|---|---|
| `ore_ont_9663` | 4 | 12.3, 16.2, 20.6 | 8.8, 8.8, 7.5 |
| `ore_ont_14817` | 4 | 30.3, 10.1, 29.6 | 8.7, 11.3, 7.9 |
| `ore_ont_3215` | 4 | 126.9, 137.9, 110.0 | 4.5, 4.6, 4.4 |
| `ore_ont_9663` | 1 | past the 900 s timeout | 74.5 |
| `ore_ont_14817` | 1 | 345.3 | 57.7 |
| `ore_ont_3215` | 1 | 628.4 | 13.6 |

The peak resident set of `ore_ont_3215` on four threads falls from 7.6 to 7.7 GiB to 1.8
to 2.1 GiB, and that of `ore_ont_14817` from 3.0 to 3.2 GiB to 2.1 to 2.3 GiB. The
bound's time depends on the run, as the memory budget's did, since the attempt keeps the
driver without steps.

A sweep on the laptop classified GO, ChEBI lite, the 298 ORE 2015 EL files and the 207
files of the DL development set once per build on one and eight threads with its taxonomy.
The 993 pairs that both builds classified gave the same bytes, and no file changed its
tier. On one thread the base passed the 900 s timeout on `ore_ont_9663`, whose answer from
the item's build equals both builds' answer on eight threads. Neither build answered on
`ore_ont_7192` within the sweep's limits, and the reader refuses `ore_ont_9881`.

<a id="conjunctions-with-an-individual"></a>

### Conjunctions that hold an individual

Roadmap item 869 makes R3 and R5 of the Horn rules at a context with an instance send an
individual what the conjunction of its successor holds, where they made a context for the
conjunction, as
[F24](../../specs/F24-owl-classification/SPEC.md#the-horn-rules-with-individuals)
argues. On `atlas` four rounds of alternating order compared the base
with the item's build, one process per side, file and thread count with
five classifications each. Each time below is the median of the 20 classifications of a
side, each ratio the median of the four rounds' ratios, and the conjunction contexts and
conclusions are the medians of the four processes' reports. The four files are those with
7,856 to 114,957 property assertions of [the Horn rules with individuals](#horn-individuals).

| Ontology | Threads | Base ms | Item 869 ms | Ratio | Range of the rounds | Conjunctions before | Conjunctions after | Conclusions before | Conclusions after |
|---|---:|---:|---:|---:|---|---:|---:|---:|---:|
| `ore_ont_4510` | 1 | 944.8 | 405.7 | 0.430 | 0.421 to 0.431 | 42,249 | 116 | 19,150,095 | 6,076,004 |
| `ore_ont_4510` | 4 | 432.6 | 215.1 | 0.529 | 0.451 to 0.567 | 42,249 | 116 | 19,150,563 | 6,092,183 |
| `ore_ont_12901` | 1 | 616.3 | 300.8 | 0.490 | 0.469 to 0.498 | 29,993 | 44 | 12,716,227 | 4,822,498 |
| `ore_ont_12901` | 4 | 283.4 | 172.8 | 0.625 | 0.538 to 0.666 | 29,993 | 44 | 12,716,343 | 4,834,237 |
| `ore_ont_14375` | 1 | 111.4 | 50.4 | 0.454 | 0.449 to 0.458 | 5,678 | 109 | 2,467,393 | 881,264 |
| `ore_ont_14375` | 4 | 56.3 | 32.6 | 0.555 | 0.493 to 0.687 | 5,678 | 109 | 2,467,436 | 886,393 |
| `ore_ont_10951` | 1 | 66.8 | 25.4 | 0.378 | 0.378 to 0.380 | 3,098 | 74 | 1,587,086 | 444,256 |
| `ore_ont_10951` | 4 | 35.9 | 17.5 | 0.468 | 0.454 to 0.615 | 3,116 | 71 | 1,619,795 | 445,703 |

The peak resident set of a process falls with the contexts, from 476 to 385 MiB on
`ore_ont_4510` on one thread and from 373 to 307 MiB on `ore_ont_12901`. Each round also
ran the item's build with the EL rules alone on the four files, which leave the Horn
axioms out. The ratio before is the base's time against the same runs.

| Ontology | Threads | EL rules ms | Item 869 ms | Ratio | Range of the rounds | Ratio before | Conclusions of the EL rules | Conclusions after |
|---|---:|---:|---:|---:|---|---:|---:|---:|
| `ore_ont_4510` | 1 | 185.9 | 405.7 | 2.18 | 2.16 to 2.25 | 5.10 | 2,427,529 | 6,076,004 |
| `ore_ont_4510` | 4 | 121.3 | 215.1 | 1.81 | 1.59 to 2.05 | 3.57 | 2,427,529 | 6,092,183 |
| `ore_ont_12901` | 1 | 144.6 | 300.8 | 2.08 | 2.01 to 2.09 | 4.25 | 1,925,362 | 4,822,498 |
| `ore_ont_12901` | 4 | 99.2 | 172.8 | 1.77 | 1.72 to 1.87 | 2.87 | 1,925,362 | 4,834,237 |
| `ore_ont_14375` | 1 | 25.3 | 50.4 | 2.00 | 1.98 to 2.02 | 4.39 | 364,763 | 881,264 |
| `ore_ont_14375` | 4 | 18.9 | 32.6 | 1.72 | 1.42 to 1.83 | 3.00 | 364,763 | 886,393 |
| `ore_ont_10951` | 1 | 11.9 | 25.4 | 2.12 | 2.11 to 2.13 | 5.60 | 176,238 | 444,256 |
| `ore_ont_10951` | 4 | 10.3 | 17.5 | 1.68 | 1.47 to 1.87 | 3.36 | 176,238 | 445,703 |

At the build of item 869 the Horn rules took 2.0 to 2.2 times the EL rules' time on one
thread and 1.7 to 1.8 times on four, and derived 2.4 to 2.5 times the conclusions, where
the base derived 6.6 to 9.2 times as many. [Assertions under a range](#assertions-under-a-range)
gives the times since item 1025, which follows what remains.

The item also makes the Horn normalization pass over an assertion about an anonymous
individual before it opens a scope for it. The reader leaves such axioms out, and the
four files below hold 243,972 to 457,662 of them.

| Ontology | Threads | Index before ms | Index after ms | Classification before ms | Classification after ms | Ratio | Range of the rounds |
|---|---:|---:|---:|---:|---:|---:|---|
| `ore_ont_5481` | 1 | 989.4 | 744.4 | 1,050.8 | 808.0 | 0.774 | 0.767 to 0.806 |
| `ore_ont_5481` | 4 | 973.5 | 723.4 | 1,004.7 | 752.9 | 0.752 | 0.745 to 0.754 |
| `ore_ont_10073` | 1 | 988.4 | 741.8 | 1,050.3 | 807.1 | 0.770 | 0.767 to 0.771 |
| `ore_ont_10073` | 4 | 969.7 | 718.9 | 1,005.2 | 749.8 | 0.746 | 0.743 to 0.748 |
| `ore_ont_1370` | 1 | 572.3 | 409.4 | 637.7 | 474.6 | 0.743 | 0.736 to 0.748 |
| `ore_ont_1370` | 4 | 544.3 | 405.8 | 587.8 | 429.0 | 0.730 | 0.718 to 0.745 |
| `ore_ont_4755` | 1 | 506.8 | 370.7 | 600.4 | 448.4 | 0.748 | 0.747 to 0.758 |
| `ore_ont_4755` | 4 | 486.4 | 340.3 | 531.2 | 375.6 | 0.711 | 0.701 to 0.716 |

The index stage takes 136 to 251 ms less, and the processes peak at 356 to 586 MiB on
one thread against 472 to 702 MiB. The conclusions do not change.

The same rounds ran two files of the development set with witnesses, whose worlds take up to
15 and 17 ms and which take the disjunctive rules, and four files in which no conjunction
holds an individual. `ore_ont_8737` had two classifications per process.

| Ontology | Threads | Base ms | Item 869 ms | Ratio | Range of the rounds |
|---|---:|---:|---:|---:|---|
| `ore_ont_11378` | 1 | 146.3 | 142.7 | 0.974 | 0.972 to 0.978 |
| `ore_ont_11378` | 4 | 104.1 | 94.1 | 0.912 | 0.799 to 0.945 |
| `ore_ont_9151` | 1 | 266.2 | 254.9 | 0.958 | 0.953 to 0.959 |
| `ore_ont_9151` | 4 | 214.8 | 204.1 | 0.966 | 0.754 to 1.041 |
| GO | 1 | 302.9 | 306.6 | 1.009 | 1.005 to 1.023 |
| GO | 4 | 122.3 | 122.4 | 0.993 | 0.954 to 1.041 |
| ChEBI lite | 1 | 936.7 | 926.3 | 0.989 | 0.988 to 0.993 |
| ChEBI lite | 4 | 432.7 | 423.2 | 0.957 | 0.921 to 1.047 |
| `ore_ont_9855` | 1 | 1,470.6 | 1,479.5 | 1.006 | 1.005 to 1.009 |
| `ore_ont_9855` | 4 | 510.8 | 521.3 | 1.021 | 0.971 to 1.036 |
| `ore_ont_8737` | 1 | 30,981.6 | 31,157.7 | 1.001 | 0.989 to 1.074 |
| `ore_ont_8737` | 4 | 9,695.2 | 9,589.9 | 0.992 | 0.952 to 1.032 |

`ore_ont_11378` and `ore_ont_9151` make 112 and 195 conjunction contexts against 211 and
356. GO, ChEBI lite and `ore_ont_8737` derive the same conclusions as the base on one
thread, and `ore_ont_9855` derives 21,081,967 against 21,156,356. GO and `ore_ont_9855`
are 0.5 to 2.3% and 0.5 to 0.9% slower on one thread in every round, which roadmap item
991 follows with the other costs of the Horn rules on files they do not prune. On four
threads the peak resident set of `ore_ont_8737` follows the order of delivery. It is 5.2
to 5.9 GiB over the base's four processes and 5.4 to 7.0 GiB over the item's, with 1.23 to
1.35 billion conclusions, and on one thread both builds derive 1,619,753,615 conclusions
and peak at 3.8 GiB. A process that classifies `ore_ont_11378` five times on one thread
peaks at 195 MiB against 141 MiB, while its estimate falls from 90.1 to 89.4 MB. A process
that classifies it once peaks at 127 MiB on both builds on the laptop, and on four threads
the peaks are 166 to 184 MiB against 167 to 195 MiB.

`ore_ont_14817` and `ore_ont_9663` have no individuals and take the disjunctive rules
first, whose attempt passes its budget before the Horn rules answer. The item does not
change the disjunctive rules, and the attempt's length follows the order of delivery.
Sixteen processes of each build on four threads, the four rounds above and twelve more of
alternating order, gave the classification times below, the attempt included. The Horn
rules' saturation takes 0.7 to 0.9 s of them on `ore_ont_14817` and 1.2 to 1.6 s on
`ore_ont_9663` on both builds.

| Ontology | Base s, median | Base s, range | Item 869 s, median | Item 869 s, range | Median of the rounds' ratios | Rounds in which the item's build is faster |
|---|---:|---|---:|---|---:|---|
| `ore_ont_14817` | 29.8 | 20.1 to 46.9 | 32.6 | 12.9 to 64.9 | 0.971 | 8 of 16 |
| `ore_ont_9663` | 13.5 | 11.6 to 21.0 | 14.8 | 12.5 to 24.9 | 1.097 | 5 of 16 |

On one thread, which fixes the order, both builds classify `ore_ont_14817` with the same
29,062,079 conclusions, 70,702 conjunction contexts and peak estimate, the item's build in
347.5 s and the base in 340.8 s, one process each. The spreads on four threads overlap on
both files and do not separate the builds. Roadmap item 990 follows the attempt, and its
row keeps these times.

A sweep on the laptop classified GO, ChEBI lite, the 298 ORE 2015 EL files and the 207
files of the DL development set, 499 distinct files, with both builds on one and eight
threads with its taxonomy, in a 10 GiB scope with a timeout of 300 s. Eight files are in
both sets and ran twice. The 991 pairs of a
file and a thread count that both builds classified gave the same bytes. The reader
refuses `ore_ont_9881`. `ore_ont_14817`, `ore_ont_9663` and `ore_ont_3215` pass the timeout
on one thread on both builds. With a timeout of 900 s on `atlas` both builds classify
`ore_ont_14817` and `ore_ont_3215` on one thread with the taxonomies they give on eight,
`ore_ont_3215` in 628.8 s for the item's build and 633.5 s for the base. `ore_ont_7192`
passes the 10 GiB scope on eight threads on both builds, and on one thread the base passes
the timeout and the item's build the scope. In larger scopes on the laptop both builds
classify it on one thread with the same taxonomy and 80,580,920 conclusions, after the
Horn rules pass their budget. The item's build took 405 s with a peak resident set of
11.3 GiB and the base 875 s with 13.0 GiB, one process each at different loads of the
laptop, so the two times are not a comparison.

### Assertions under a range

Roadmap item 1025 gives the restriction of a property assertion over a property with a
range the individual's own context as its successor, where the index made a context of
the individual with the range. Item 1026 makes a flush of the Horn rules merge the
successors of one at-most restriction at a time.
[F24](../../specs/F24-owl-classification/SPEC.md#outcome) records both. On `atlas` four
rounds of alternating order compared the base with the build of both
items, one process per side, file and thread count with five
classifications each. Each time below is the median of the 20 classifications of a side
and each ratio the median of the four rounds' ratios. The contexts and conclusions are
those of one thread, where the four processes of a side report the same counts, since on
four threads the counts follow the order of delivery. The four files are those with 7,856
to 114,957 property assertions of [the Horn rules with individuals](#horn-individuals).

| Ontology | Threads | Base ms | Items 1025 and 1026 ms | Ratio | Range of the rounds | Contexts before | Contexts after | Conclusions before | Conclusions after |
|---|---:|---:|---:|---:|---|---:|---:|---:|---:|
| `ore_ont_4510` | 1 | 401.1 | 239.7 | 0.600 | 0.591 to 0.602 | 73,910 | 60,363 | 6,076,004 | 2,477,970 |
| `ore_ont_4510` | 4 | 212.9 | 148.4 | 0.723 | 0.643 to 0.755 | | | | |
| `ore_ont_12901` | 1 | 302.1 | 180.6 | 0.599 | 0.595 to 0.600 | 60,816 | 49,359 | 4,822,498 | 1,914,884 |
| `ore_ont_12901` | 4 | 168.0 | 122.0 | 0.719 | 0.654 to 0.783 | | | | |
| `ore_ont_14375` | 1 | 50.3 | 31.8 | 0.632 | 0.631 to 0.635 | 11,135 | 9,260 | 881,264 | 382,067 |
| `ore_ont_14375` | 4 | 27.4 | 25.2 | 0.916 | 0.798 to 0.948 | | | | |
| `ore_ont_10951` | 1 | 25.3 | 15.4 | 0.607 | 0.602 to 0.610 | 5,845 | 4,867 | 444,256 | 190,519 |
| `ore_ont_10951` | 4 | 16.7 | 13.4 | 0.845 | 0.717 to 1.001 | | | | |

The saturation of `ore_ont_4510` takes 152.0 against 329.2 ms on one thread and its
index stage 75.9 against 76.7 ms. The processes of the four files peak at 353, 309, 87
and 49 MiB on one thread against 385, 307, 93 and 79 MiB.

The same rounds ran the EL rules alone on the four files with both builds, with
`--el-only`. The last columns divide the time of a build's Horn rules by the time of its
EL rules in each round.

| Ontology | Threads | Base EL ms | EL ms | Ratio | Range of the rounds | Horn over EL, base | Horn over EL | Range of the rounds | EL conclusions before | EL conclusions after |
|---|---:|---:|---:|---:|---|---:|---:|---|---:|---:|
| `ore_ont_4510` | 1 | 187.3 | 123.0 | 0.657 | 0.631 to 0.659 | 2.15 | 1.96 | 1.93 to 1.96 | 2,427,529 | 1,145,939 |
| `ore_ont_4510` | 4 | 123.1 | 78.3 | 0.630 | 0.618 to 0.674 | 1.72 | 1.88 | 1.69 to 2.10 |  |  |
| `ore_ont_12901` | 1 | 144.9 | 94.0 | 0.646 | 0.644 to 0.652 | 2.08 | 1.93 | 1.91 to 1.94 | 1,925,362 | 889,182 |
| `ore_ont_12901` | 4 | 100.2 | 62.0 | 0.625 | 0.591 to 0.637 | 1.69 | 2.00 | 1.66 to 2.02 |  |  |
| `ore_ont_14375` | 1 | 25.3 | 17.8 | 0.707 | 0.696 to 0.714 | 1.99 | 1.79 | 1.78 to 1.79 | 364,763 | 186,103 |
| `ore_ont_14375` | 4 | 19.9 | 13.4 | 0.677 | 0.662 to 0.713 | 1.37 | 1.88 | 1.70 to 2.02 |  |  |
| `ore_ont_10951` | 1 | 12.0 | 8.0 | 0.672 | 0.668 to 0.674 | 2.12 | 1.92 | 1.90 to 1.92 | 176,238 | 85,225 |
| `ore_ont_10951` | 4 | 10.2 | 8.2 | 0.853 | 0.716 to 0.932 | 1.55 | 1.50 | 1.40 to 1.89 |  |  |

On one thread the Horn rules take 1.79 to 1.96 times the EL rules' time, against 1.99 to
2.15 times on the base, and derive 2.05 to 2.24 times the EL rules' conclusions, against
2.42 to 2.52 times. On four threads the EL rules gain more than the Horn rules on three
of the four files, whose ratio of the Horn rules to the EL rules rises from 1.37 to 1.72
to 1.88 to 2.00, and `ore_ont_10951` goes from 1.55 to 1.50. On `ore_ont_4510` on one
thread the Horn rules derive 2,477,970 conclusions against 1,145,939 for the EL rules. A
diagnostic build on the laptop counted the difference as five subsumers that every
context takes from `owl:Thing`, 300 thousand conclusions, the two conclusions that tell
a successor it is real, 548 thousand, the states of the automata, 103 thousand, 218
thousand further repeats of existential restrictions and 40 thousand successors. Roadmap
item 1025 follows them.

The rounds also ran seven files of the development set whose conclusions the sweep below
found changed. `ore_ont_9654` had two classifications per process.

| Ontology | Threads | Base ms | Items 1025 and 1026 ms | Ratio | Range of the rounds | Contexts before | Contexts after | Conclusions before | Conclusions after |
|---|---:|---:|---:|---:|---|---:|---:|---:|---:|
| `ore_ont_9654` | 1 | 5,401.2 | 3,072.9 | 0.569 | 0.563 to 0.639 | 145,464 | 120,170 | 101,000,254 | 45,903,674 |
| `ore_ont_9654` | 4 | 1,677.9 | 1,046.0 | 0.629 | 0.550 to 0.668 | | | | |
| `ore_ont_4572` | 1 | 369.4 | 248.7 | 0.673 | 0.671 to 0.676 | 57,347 | 33,028 | 3,728,211 | 1,517,836 |
| `ore_ont_4572` | 4 | 302.5 | 243.5 | 0.809 | 0.751 to 0.913 | | | | |
| `ore_ont_6132` | 1 | 48.0 | 21.6 | 0.449 | 0.447 to 0.450 | 5,820 | 3,841 | 894,166 | 308,111 |
| `ore_ont_6132` | 4 | 29.2 | 15.0 | 0.517 | 0.503 to 0.584 | | | | |
| `ore_ont_10754` | 1 | 23.5 | 12.0 | 0.510 | 0.507 to 0.525 | 5,895 | 3,271 | 411,497 | 135,584 |
| `ore_ont_10754` | 4 | 14.1 | 9.7 | 0.686 | 0.632 to 0.769 | | | | |
| `ore_ont_11378` | 1 | 142.9 | 115.9 | 0.811 | 0.805 to 0.814 | 12,442 | 11,699 | 1,485,418 | 1,217,922 |
| `ore_ont_11378` | 4 | 101.2 | 80.8 | 0.805 | 0.681 to 0.818 | | | | |
| `ore_ont_9151` | 1 | 255.6 | 214.7 | 0.840 | 0.840 to 0.841 | 17,040 | 16,019 | 2,342,780 | 1,946,893 |
| `ore_ont_9151` | 4 | 197.0 | 154.9 | 0.820 | 0.664 to 0.874 | | | | |
| `ore_ont_9855` | 1 | 1,479.3 | 1,459.2 | 0.987 | 0.975 to 0.988 | 22,739 | 22,647 | 21,081,967 | 20,811,316 |
| `ore_ont_9855` | 4 | 526.1 | 521.5 | 0.986 | 0.966 to 1.008 | | | | |

On the laptop a build of item 1025 alone reports the counts of the
build of both items on the first six files and the base's counts on `ore_ont_9855`, so
the six change with the successor of an assertion and `ore_ont_9855`, which makes 15,774
conjunction contexts against 15,866, with the flush.

The files below derive the same conclusions on one thread on both builds. `ore_ont_16744`
had one classification per process and `ore_ont_8737` two.

| Ontology | Threads | Base ms | Items 1025 and 1026 ms | Ratio | Range of the rounds |
|---|---:|---:|---:|---:|---|
| GO | 1 | 302.4 | 309.4 | 1.023 | 1.020 to 1.023 |
| GO | 4 | 121.2 | 122.8 | 1.007 | 0.953 to 1.059 |
| ChEBI lite | 1 | 925.3 | 938.6 | 1.009 | 1.006 to 1.022 |
| ChEBI lite | 4 | 424.5 | 438.3 | 1.021 | 0.991 to 1.057 |
| `ore_ont_16744` | 1 | 9,066.1 | 9,206.0 | 1.015 | 1.002 to 1.023 |
| `ore_ont_16744` | 4 | 3,185.4 | 3,144.3 | 0.992 | 0.960 to 1.014 |
| `ore_ont_8737` | 1 | 30,591.2 | 30,772.7 | 1.007 | 0.999 to 1.011 |
| `ore_ont_8737` | 4 | 9,817.3 | 9,723.2 | 0.959 | 0.951 to 1.023 |
| `ore_ont_1370` | 1 | 472.3 | 480.0 | 1.016 | 1.007 to 1.065 |
| `ore_ont_1370` | 4 | 431.9 | 437.2 | 1.016 | 0.998 to 1.023 |
| `ore_ont_4755` | 1 | 446.3 | 447.8 | 1.003 | 0.993 to 1.012 |
| `ore_ont_4755` | 4 | 378.3 | 380.1 | 0.996 | 0.981 to 1.018 |
| `ore_ont_5481` | 1 | 808.9 | 811.6 | 1.001 | 1.000 to 1.071 |
| `ore_ont_5481` | 4 | 756.7 | 761.2 | 1.009 | 0.998 to 1.016 |
| `ore_ont_10073` | 1 | 811.0 | 810.1 | 0.999 | 0.995 to 1.007 |
| `ore_ont_10073` | 4 | 754.1 | 758.4 | 1.005 | 1.004 to 1.014 |

On one thread GO is slower in every round, by 2.0 to 2.3%, and so are `ore_ont_1370`,
`ore_ont_16744` and ChEBI lite, by 0.7 to 6.5%, 0.2 to 2.3% and 0.6 to 2.2%. On four
threads `ore_ont_10073` is slower in every round, by 0.4 to 1.4%. Every other row has
rounds on both sides of 1. On one thread GO's saturation takes 247.4 against 240.7 ms,
`ore_ont_16744`'s 8.18 against 8.02 s and ChEBI lite's 569.8 against 560.4 ms. On
`ore_ont_1370` the index stage takes most of the difference, 414.2 against 408.1 ms,
beside a saturation of 43.9 against 43.2 ms. A run on the laptop pinned to one
performance core counted the instructions of a whole process that reads the file and
classifies it five times on one thread. On GO the build of item 1025 alone and the build
of both items ran 27.55 billion against 27.93 billion on the base, and on ChEBI lite
56.61 billion against 55.92 billion, two processes of each build within 0.01% of each
other. The flush of item 1026 therefore adds no instructions on these files. The counts
move in both directions from the commit of item 1025, which adds no rule to the
saturation, so its build may generate other code for the rules it leaves alone. The
rounds on `atlas` do not time the two commits apart, so the cause of the slowdown there
is not shown. Roadmap item 1028 follows it.

Item 1025 also timed `ore_ont_9663` and `ore_ont_14817` on the build before item 869
against the base, which adds item 869 to it, now that the bound of item
990 ends their disjunctive attempt. Sixteen rounds of alternating order ran one process a
side with one classification on four threads, and four more rounds ran `ore_ont_9663` on
one thread.

| Ontology | Threads | Before item 869 s, median | Before item 869 s, range | With item 869 s, median | With item 869 s, range | Median of the rounds' ratios | Rounds in which the build with item 869 is slower |
|---|---:|---:|---|---:|---|---:|---|
| `ore_ont_9663` | 4 | 8.17 | 7.43 to 9.45 | 8.75 | 7.84 to 10.72 | 1.071 | 12 of 16 |
| `ore_ont_9663` | 1 | 75.76 | 75.70 to 75.83 | 76.27 | 76.09 to 76.40 | 1.007 | 4 of 4 |
| `ore_ont_14817` | 4 | 7.99 | 6.70 to 13.10 | 8.08 | 7.05 to 10.26 | 1.013 | 8 of 16 |

Every process gave the taxonomy of its file that the other build gave. On one thread
both builds derive 50,878,012 conclusions on `ore_ont_9663`. On four threads the Horn
rules' final saturation takes a median of 1.26 against 1.21 s on `ore_ont_9663`, and the
time outside it 7.52 against 6.92 s, with 60.1 against 59.1 million conclusions that
follow the order of delivery. That time holds the attempt of the disjunctive rules up to
the bound and the index and taxonomy stages, which take about 0.1 s of it, and the
record does not time the attempt apart. Item 869 does not change the disjunctive rules,
so most of the slowdown of `ore_ont_9663` is in code that the item leaves alone, and
roadmap item 1027 follows it. The rounds of
`ore_ont_14817` do not separate the builds.

A sweep on the laptop classified GO, ChEBI lite, the 298 ORE 2015 EL files and the 207
files of the DL development set, 499 distinct files, with the base and the build of both
items on one and eight threads with its taxonomy, in an 8 GiB scope with a timeout of
300 s. The 994 pairs of a file and a thread count that both builds classified gave the
same bytes, and no file changed its tier. The reader refuses `ore_ont_9881`, and
`ore_ont_7192` passes the scope on both builds on one and on eight threads.
In a 14 GiB scope both builds classify `ore_ont_7192` on one thread with the same
taxonomy and 80,580,920 conclusions, with the Horn rules past their budget on both,
the outcome that another order of merges could move. The base took 184 s and the build
of both items 140 s, one process each at different loads of the laptop, so the two times
are not a comparison.
On one thread 57 files of the development set change their conclusions. Of them 52
derive fewer, `ore_ont_8941` 34,142 against 180,033, and 5 derive up to 0.6% more. GO,
ChEBI lite and the EL files derive the same.

<a id="reduced-automata"></a>

### Reduced automata of the Horn rules

Roadmap item 693 reduces each automaton before a run with the Horn rules unfolds a
universal or a negative existential restriction by it, as
[F24](../../specs/F24-owl-classification/SPEC.md#the-horn-rules) describes.
`SPARKLES_HORN_AUTOMATA` selects the reductions. Level 0 applies none, level 2 merges the
states that accept the same words and drops the transitions that a superproperty covers,
and level 3, the default, also drops the transitions by properties that no link can have.
On forge six rounds of alternating order compared the base with the
build of the reductions at levels 0, 2 and 3, one process per side, file
and thread count. A process classified five times, twice on `ore_ont_8737` and
`ore_ont_9654` and once on `ore_ont_16744`. Each time below is the median over the six
processes of a side of the process's median classification, each ratio divides level 3's
time by the base's, and the range is that of the six rounds' own ratios. The memory is the
median peak resident set of a side's processes. The conclusions are those of one thread,
where the six processes of a side report the same count. Every taxonomy has the same hash
on the four sides in every round.

| Ontology | Threads | Base ms | Level 0 ms | Level 2 ms | Level 3 ms | Level 3 / base | Range of the rounds | Base MiB | Level 3 MiB | Conclusions, base | Conclusions, level 3 |
|---|---:|---:|---:|---:|---:|---:|---|---:|---:|---:|---:|
| GO | 1 | 309 | 312 | 312 | 311 | 1.01 | 1.00 to 1.02 | 247 | 247 | 2,946,303 | 2,947,343 |
| | 4 | 124 | 121 | 123 | 123 | 0.99 | 0.94 to 1.04 | 272 | 276 | | |
| ChEBI lite | 1 | 933 | 932 | 931 | 932 | 1.00 | 0.99 to 1.02 | 671 | 671 | 26,995,717 | 26,995,717 |
| | 4 | 428 | 428 | 425 | 437 | 1.02 | 0.93 to 1.08 | 765 | 788 | | |
| `ore_ont_14817` | 1 | 58,433 | | | 59,904 | 1.03 | 1.01 to 1.03 | 1,695 | 1,694 | 29,062,079 | 22,090,247 |
| | 4 | 7,687 | | | 8,274 | 1.08 | 0.91 to 1.46 | 2,111 | 2,198 | | |
| `ore_ont_9663` | 1 | 75,337 | | | 76,682 | 1.02 | 1.01 to 1.02 | 1,385 | 1,380 | 50,878,012 | 35,611,566 |
| | 4 | 8,576 | | | 8,188 | 0.95 | 0.93 to 1.05 | 3,117 | 3,115 | | |
| `ore_ont_9654` | 1 | 3,088 | 3,064 | 1,431 | 762 | 0.25 | 0.21 to 0.25 | 1,359 | 665 | 45,903,674 | 9,576,942 |
| | 4 | 1,096 | 1,070 | 625 | 449 | 0.41 | 0.33 to 0.46 | 1,417 | 689 | | |
| `ore_ont_9855` | 1 | 1,460 | 1,458 | 931 | 930 | 0.64 | 0.63 to 0.64 | 371 | 247 | 20,811,316 | 10,859,414 |
| | 4 | 517 | 525 | 348 | 347 | 0.67 | 0.64 to 0.72 | 500 | 370 | | |
| `ore_ont_6132` | 1 | 21.6 | 21.7 | 21.9 | 20.3 | 0.94 | 0.93 to 0.96 | 75 | 77 | 308,111 | 277,366 |
| | 4 | 14.9 | 15.3 | 15.1 | 14.9 | 1.00 | 0.94 to 1.04 | 109 | 111 | | |
| `ore_ont_4510` | 1 | 240 | 241 | 241 | 237 | 0.98 | 0.97 to 1.02 | 353 | 353 | 2,477,970 | 2,357,244 |
| | 4 | 157 | 157 | 154 | 155 | 0.99 | 0.82 to 1.00 | 376 | 376 | | |
| `ore_ont_12901` | 1 | 180 | 182 | 182 | 177 | 0.98 | 0.97 to 1.02 | 309 | 309 | 1,914,884 | 1,816,166 |
| | 4 | 124 | 123 | 124 | 118 | 0.96 | 0.83 to 0.98 | 337 | 339 | | |
| `ore_ont_14375` | 1 | 32.0 | 32.3 | 32.3 | 31.2 | 0.97 | 0.97 to 0.98 | 87 | 95 | 382,067 | 363,547 |
| | 4 | 25.5 | 25.1 | 25.3 | 25.0 | 0.98 | 0.82 to 1.17 | 143 | 143 | | |
| `ore_ont_10951` | 1 | 15.3 | 15.5 | 15.6 | 15.0 | 0.98 | 0.97 to 0.99 | 49 | 49 | 190,519 | 180,785 |
| | 4 | 14.1 | 12.9 | 13.2 | 13.2 | 0.94 | 0.83 to 1.35 | 107 | 95 | | |
| `ore_ont_8737` | 1 | 30,594 | 30,706 | 30,640 | 30,839 | 1.01 | 1.00 to 1.12 | 3,877 | 3,885 | 1,619,753,615 | 1,619,753,615 |
| | 4 | 9,652 | 10,004 | 9,910 | 10,048 | 1.04 | 0.95 to 1.08 | 5,955 | 5,760 | | |
| `ore_ont_16744` | 1 | 9,191 | 9,168 | 9,092 | 9,126 | 0.99 | 0.99 to 1.02 | 2,505 | 2,496 | 592,208,319 | 592,208,319 |
| | 4 | 3,199 | 3,105 | 3,144 | 3,115 | 0.97 | 0.92 to 1.03 | 2,874 | 2,878 | | |
| `ore_ont_10073` | 1 | 807 | 806 | 805 | 808 | 1.00 | 0.98 to 1.05 | 585 | 585 | 1,704,715 | 1,704,715 |
| | 4 | 755 | 754 | 751 | 753 | 1.00 | 0.99 to 1.02 | 596 | 590 | | |
| `ore_ont_1370` | 1 | 478 | 473 | 472 | 472 | 0.99 | 0.98 to 1.03 | 359 | 359 | 2,074,571 | 2,074,571 |
| | 4 | 436 | 427 | 429 | 427 | 0.98 | 0.93 to 0.99 | 397 | 407 | | |
| `ore_ont_4572` | 1 | 248 | 250 | 250 | 249 | 1.00 | 0.98 to 1.03 | 365 | 365 | 1,517,836 | 1,517,836 |
| | 4 | 245 | 243 | 244 | 242 | 0.99 | 0.92 to 1.05 | 427 | 418 | | |
| `ore_ont_10754` | 1 | 12.0 | 12.0 | 12.0 | 12.1 | 1.00 | 0.99 to 1.02 | 53 | 53 | 135,584 | 135,584 |
| | 4 | 9.8 | 10.2 | 9.3 | 9.8 | 0.99 | 0.92 to 1.18 | 88 | 88 | | |

`ore_ont_14817` and `ore_ont_9663`, the two Uberon files, ran their default pipeline on
the base and at level 3 only, with one classification per process. Nearly all of that
time is the bounded attempt of the disjunctive rules, which ends past its bound before
the Horn rules answer. The same rounds ran the two files on all four sides with
`--dl-attempt-work 1`, which ends the attempt at once and so times the Horn rules alone,
with three classifications per process.

| Ontology | Threads | Base ms | Level 0 ms | Level 2 ms | Level 3 ms | Level 3 / base | Range of the rounds | Base MiB | Level 3 MiB | Conclusions, base | Conclusions, level 3 |
|---|---:|---:|---:|---:|---:|---:|---|---:|---:|---:|---:|
| `ore_ont_9663` | 1 | 3,663 | 3,671 | 3,189 | 2,742 | 0.75 | 0.69 to 0.75 | 1,215 | 951 | 50,878,012 | 35,611,566 |
| | 4 | 1,420 | 1,366 | 1,235 | 1,070 | 0.75 | 0.68 to 0.77 | 1,462 | 1,157 | | |
| `ore_ont_14817` | 1 | 2,495 | 2,487 | 2,186 | 1,995 | 0.80 | 0.75 to 0.81 | 808 | 713 | 29,062,079 | 22,090,247 |
| | 4 | 920 | 928 | 836 | 779 | 0.85 | 0.81 to 0.94 | 991 | 832 | | |

Without the attempt the Horn rules classify `ore_ont_14817` in 0.80 times the base's time
on one thread and 0.85 times on four, and `ore_ont_9663` in 0.75 times on both, with peak
resident sets of 713 against 808 MiB and 951 against 1,215 MiB on one thread. Level 2
gives 0.88 and 0.87 on one thread, so the dead properties account for about two fifths
of the gain on the first file and half on the second. `ore_ont_9654` classifies in 0.25 times
the base's time on one thread and 0.41 times on four, with 9.6 against 45.9 million
conclusions and a peak resident set of 665 against 1,359 MiB, and level 2 alone gives
0.46 and 0.57. `ore_ont_9855` classifies in 0.64 and 0.67 times the base's time with
10.9 against 20.8 million conclusions and 247 against 371 MiB, all of it at level 2.
`ore_ont_6132` and the four files of [assertions under a range](#assertions-under-a-range)
derive 5 to 10% fewer conclusions and take 0.94 and 0.97 to 0.98 times the base's time on
one thread. GO derives 1,040 conclusions more at levels 2 and 3 than its 2,946,303 on the
base, in the same time. On one thread level 0 is within 1.2% of the base on every file.

The default run of the two Uberon files shows neither gain. On one thread it takes 59.9
against 58.4 s on `ore_ont_14817` and 76.7 against 75.3 s on `ore_ont_9663`, slower in
each of the six rounds, while the Horn rules' final saturation takes 1.53 against 2.02 s
and 2.57 against 3.51 s. The time outside that saturation, which holds the attempt, is
therefore about 2.0 and 2.3 s longer, 3.5 and 3.2% of it. The attempt sets the peak
resident set, which stays at 1,694 and 1,380 MiB. The rounds have no level 0 side of the
default run, so they do not tell the reductions from the build. A pinned
process on the laptop executes the same instructions outside the Horn rules on the base
and at levels 0 and 3, 705.18, 705.22 and 705.20 billion on `ore_ont_14817`, and 21.4
against 26.9 billion for the Horn rules alone at level 3. On that file the counts suggest
that the attempt does the same work, and they do not explain the longer time on forge.
`ore_ont_9663` has no such count.
On four threads the two files' rounds range from 0.91 to 1.46 and from 0.93 to 1.05 of
the base, so the medians of 1.08 and 0.95 are not effects.

The files whose conclusions the reductions leave alone take 0.99 to 1.01 times the base's
time on one thread. On `ore_ont_8737` on one thread the first round ran 9 to 22% longer than
the later ones on every side and the second 6 and 9% longer on the base and level 3, and
rounds three to six put level 3 within 1.2% of the base. On
four threads its three levels take 1.03 to 1.04 times the base's time, and level 0 is
slower than the base in each of the six rounds, so the difference belongs to the build
and not to the reductions. It lies within the base's own rounds, which range from 9.47
to 10.17 s. Roadmap item 1090 follows it with the Uberon files' time outside the
saturation. The peak resident set of `ore_ont_14375` on one thread is 95 against 87 MiB.

### Guarded Horn rules with individuals

Six Atlas rounds compare the baseline with the item's candidate build. Stanley
built both release binaries from clean source, and Atlas ran them under
its shared benchmark lock. Each round ran one process per file, thread count
and arm and reversed arm order from the preceding round. The default of
`SPARKLES_HORN_RULES` is level 2. Level 0 runs the previous Horn rule bodies
in the new binary. Level 1 adds the guarded R7 search and reads the at-most
restrictions without copying the list. The four assertion-heavy files also ran
with `--el-only` on each binary. The two Uberon files used `--dl-attempt-work 1`.
All 912 processes finished and each file and mode gave the same sorted taxonomy
hash across every arm, thread count and round.

Each process contributes its median classification time. The ratios below
use the median of the six paired round ratios. Horn/EL divides the median
Horn time by the median EL-only time for the same build.

| Ontology | Threads | Base ms | Level 2 ms | Level 2 / base | Range of round ratios | Base Horn/EL | New Horn/EL |
|---|---:|---:|---:|---:|---:|---:|---:|
| `ore_ont_10951` | 1 | 14.89 | 13.49 | 0.907 | 0.900–0.909 | 1.865 | 1.678 |
| `ore_ont_10951` | 4 | 13.22 | 11.08 | 0.819 | 0.750–0.996 | 1.853 | 1.522 |
| `ore_ont_12901` | 1 | 175.14 | 154.79 | 0.887 | 0.837–0.912 | 1.881 | 1.654 |
| `ore_ont_12901` | 4 | 122.45 | 94.05 | 0.769 | 0.736–0.906 | 2.007 | 1.537 |
| `ore_ont_14375` | 1 | 30.82 | 28.20 | 0.914 | 0.910–0.919 | 1.793 | 1.628 |
| `ore_ont_14375` | 4 | 24.31 | 19.67 | 0.797 | 0.693–0.983 | 1.861 | 1.524 |
| `ore_ont_4510` | 1 | 235.33 | 207.50 | 0.883 | 0.877–0.888 | 1.914 | 1.682 |
| `ore_ont_4510` | 4 | 151.60 | 120.49 | 0.797 | 0.760–0.949 | 1.948 | 1.544 |

Level 2 against the same binary at level 0 takes 0.876 to 0.904 times the time
on one thread and 0.769 to 0.875 times on four for the four files. On one
thread `ore_ont_4510` derives 2,357,244 conclusions at levels 0 and 1 and
2,214,952 at level 2. `ore_ont_9654` also gains, with paired ratios of 0.892
on one thread and 0.755 on four. The two capped Uberon runs at level 2 have
paired medians of 0.997 and 0.991 on one thread and 0.993 and 1.000 on four.

Two shipped-mode comparisons take longer in all six rounds. Both also meet
the Intel significance rule. Their percentile interval excludes 1 and their
median paired time increase exceeds 0.5 µs. The two-sided 95% percentile
interval resamples the six paired ratios with replacement and enumerates
all 46,656 resamples.

| Ontology and mode | Threads | Median ratio | Round ratios in order | 95% interval | Added ms |
|---|---:|---:|---|---:|---:|
| GO, default Horn | 1 | 1.01473 | 1.01000, 1.01678, 1.01409, 1.00710, 1.01863, 1.01536 | 1.00855–1.01770 | 4.612 |
| `ore_ont_10951`, EL only | 1 | 1.00706 | 1.00901, 1.01517, 1.00103, 1.00301, 1.00554, 1.00859 | 1.00202–1.01209 | 0.056 |

GO derives 2,947,343 conclusions on both builds and its saturation accounts
for a paired median increase of 2.747 ms. Level 2 is slower than level 0 in
five of six GO rounds. The same-binary result leaves the contribution of the
rule changes unresolved. The EL-only file adds a paired median 0.032 ms in
the index and 0.021 ms in saturation and still derives 85,225 conclusions.
[Roadmap item 1028](../../ROADMAP-DETAILS.md#classification-costs-in-item-1028) follows
both costs.

The within-candidate comparisons below measure the cost of level 2 against
level 1. The three ORE rows still improve over the old binary by their
median paired ratio. GO's cost against the old binary is recorded above.

| Ontology | Threads | Level 2 / level 1 | Slower rounds | Range of round ratios | 95% interval | Added ms | Level 2 / base |
|---|---:|---:|---:|---:|---:|---:|---:|
| GO | 1 | 1.00153 | 5 of 6 | 0.99984–1.00814 | 1.00053–1.00576 | 0.485 | 1.01473 |
| `ore_ont_10951` | 4 | 1.13814 | 6 of 6 | 1.05769–1.27575 | 1.06925–1.22361 | 1.339 | 0.81871 |
| `ore_ont_14817`, capped | 1 | 1.00150 | 5 of 6 | 0.99981–1.02215 | 1.00018–1.01270 | 2.986 | 0.99697 |
| `ore_ont_14817`, capped | 4 | 1.02115 | 6 of 6 | 1.01366–1.13407 | 1.01391–1.08731 | 16.508 | 0.99301 |

A separate correctness run compiled the same Horn rule changes on a later
snapshot. HermiT agrees on the named-class taxonomy of 906 ontologies
tested at levels 0, 1 and 2 on one thread and level 2 on eight, and of 369
witness cases tested at all three levels on one and eight threads.

A same-snapshot diagnostic built on Stanley runs the witness
predicate with and without covered-successor recognition, then compares the
IRIs of the named classes that reach each result before running any world.
Each comparison uses one saturated state. All 2,674 processes succeeded.

| Corpus | Inputs per thread count | Threads | Changed witness sets | Changed named-class sets |
|---|---:|---:|---:|---:|
| HermiT-checked hand and generated cases | 369 | 1 | 39 | 0 |
| HermiT-checked hand and generated cases | 369 | 8 | 36 | 0 |
| Full generated corpus | 968 | 1 | 18 | 0 |
| Full generated corpus | 968 | 8 | 16 | 0 |

The full corpus includes 348 of the HermiT-checked cases. The
`covered_successor_witness.ofn` integration fixture preserves the exact input
of a checked hand case. With the clause it has one witness and without it
two, and the world for the same named class is selected in both paths on
both thread counts. The [witness record](runs/sha256-5573f8d9ac3c19caf3a624027fa9dfa37fa574fe58ddb0f6aa7134e7f6b37859/record.json) retains
the class sets and the diagnostic patch.

### Realness in the Horn rules with individuals

Roadmap item 1025 measured where the Horn rules with individuals derive more conclusions
than the EL rules on the four assertion-heavy ORE 2015 DL development files, and removed
the realness notifications that no rule reads, as
[F24](../../specs/F24-owl-classification/SPEC.md#the-horn-rules-with-individuals)
describes. All measurements below come from a Boat worker. Its timings are
approximate, and roadmap item 1621 repeats them on `atlas`. The baseline, the
pre-fix candidate and the final build were compiled on the worker from clean
source (`mbx build --release -p sparkles-owl --example el_classify`). The
diagnostic build and the build of the uncommitted levels were built the same
way from the baseline with their changes.

A diagnostic build of the baseline counted every conclusion that the
saturation applies by kind and by whether it was new. It was never committed. On
`ore_ont_4510` on one thread the Horn rules apply 2,043,911 conclusions and the EL rules
1,146,258.

| Kind of conclusion | Horn new | Horn repeated | EL new | EL repeated |
|---|---:|---:|---:|---:|
| Subsumer | 644,533 | 693,666 | 455,146 | 445,301 |
| Backward link | 201,747 | 0 | 175,508 | 5,321 |
| Successor | 12,117 | 14,631 | 0 | 0 |
| Forward link | 0 | 0 | 64,982 | 0 |
| A predecessor is real | 60,663 | 201,628 | 0 | 0 |
| The source of a link is real | 187,666 | 13,713 | 0 | 0 |
| The context is singular | 13,547 | 0 | 0 | 0 |

Realness accounts for 463 thousand of the 898 thousand extra conclusions. The rule of an
existential restriction sent 188,694 `Real` and as many `RealBack` notifications. Of the
`Real`, 142,275 went to `owl:Thing` or an individual, which the saturation makes real when
it initializes their contexts. Of the `RealBack`, 130,853 went along a role whose inverse
is under the role of no at-most restriction, so R7 never reads them. The other files show
the same shape, with 114 thousand and 100 thousand such notifications on `ore_ont_12901`,
20 and 19 thousand on `ore_ont_14375`, and 10 and 9 thousand on `ore_ont_10951`.

Singular propagation from a new predecessor costs little. A backward link reached a
singular context 114,957 times, once per property assertion, and the propagation ran
175,300 times, read 167,926 groups of backward links and sent 13,547 `Singular`
conclusions. The one fact that every context reads from `owl:Thing` is an at-most
restriction, which adds 60,990 subsumers, one per context. The Horn rules apply 438
thousand more subsumers than the EL rules in all. Besides that restriction they include
87 thousand universal restrictions, which the EL rules do not have, and 248 thousand more
repeats of a known subsumer on this earlier build. Item 1620 later reduced that
work in the [Horn subsumer comparison](#subsumers-in-the-horn-rules-with-individuals).

Level 3 of `SPARKLES_HORN_RULES` sends `RealBack` only along links that an at-most
restriction can count, and level 4, the default, also sends `owl:Thing` and the
individuals no `Real` from the rule of an existential restriction. The table gives the
conclusions on one thread and the instructions of one classification on one thread at each
level of the final binary. The instructions come from
`perf stat -e instructions:u` over one process with one classification and one with six.

| Ontology | Conclusions at level 2 | Level 3 | Level 4 | Instructions at level 2 | Level 3 | Level 4 |
|---|---:|---:|---:|---:|---:|---:|
| `ore_ont_4510` | 2,043,911 | 1,900,663 | 1,758,388 | 1,962.6M | 1,892.2M | 1,872.1M |
| `ore_ont_12901` | 1,553,184 | 1,448,473 | 1,334,139 | 1,522.4M | 1,470.1M | 1,454.4M |
| `ore_ont_14375` | 319,084 | 298,393 | 277,984 | 297.8M | 287.4M | 284.6M |
| `ore_ont_10951` | 156,262 | 146,180 | 136,176 | 141.6M | 136.6M | 135.2M |

The final build was counted the same way against the base, over
the four files, the five further development files whose conclusions changed the most and
seven files whose conclusions do not change. The first process of each pair, which also
reads the file, is given beside the classification.

| Ontology | Conclusions change | Base per classification | Final | Final / base | Final at level 2 / base | First process, final / base |
|---|---|---:|---:|---:|---:|---:|
| `ore_ont_4510` | Yes | 1,963.7M | 1,872.1M | 0.953 | 0.999 | 0.992 |
| `ore_ont_12901` | Yes | 1,523.0M | 1,454.4M | 0.955 | 1.000 | 0.993 |
| `ore_ont_14375` | Yes | 297.8M | 284.6M | 0.955 | 1.000 | 0.993 |
| `ore_ont_10951` | Yes | 141.5M | 135.2M | 0.955 | 1.000 | 0.993 |
| `ore_ont_3914` | Yes | 8,316.1M | 7,637.6M | 0.918 | 0.989 | 0.971 |
| `ore_ont_4572` | Yes | 2,729.9M | 2,661.4M | 0.975 | 1.004 | 0.996 |
| `ore_ont_9654` | Yes | 7,516.1M | 7,298.5M | 0.971 | 1.000 | 0.992 |
| `ore_ont_9151` | Yes | 1,656.2M | 1,589.6M | 0.960 | 1.012 | 0.968 |
| `ore_ont_11378` | Yes | 922.1M | 878.4M | 0.953 | 1.016 | 0.964 |
| `ore_ont_16444` | No | 1,922.5M | 1,932.4M | 1.005 | 1.005 | 1.008 |
| `ore_ont_10016` | No | 1,661.5M | 1,661.3M | 1.000 | 1.000 | 1.007 |
| `ore_ont_5566` | No | 1,270.1M | 1,272.4M | 1.002 | 1.002 | 1.008 |
| `ore_ont_9855` | No | 10,974.4M | 10,951.2M | 0.998 | 0.998 | 0.998 |
| `ore_ont_12414` | No | 690.5M | 684.0M | 0.991 | 0.991 | 1.005 |
| `ore_ont_10073` | No | 1,334.3M | 1,318.0M | 0.988 | 0.988 | 1.004 |
| `ore_ont_4755` | No | 1,900.1M | 1,902.2M | 1.001 | 1.001 | 1.006 |

On the files whose conclusions do not change, levels 2, 3 and 4 of the final binary count
within 0.003% of each other per classification and per process, so their differences
from the base, from 1.2% fewer to 0.5% more instructions per classification and up to
0.8% more in the first process, do not come from the work of the rules. They come from the
build of the base binary. Release builds on this worker depend on the state of the build
directory. The base binary was its first release build, 59.2 MB, and a rebuild of the same
commit after the others is 57.4 MB with another digest, as are the later builds. The
rebuilt base counts within 0.03% of the final build per classification on `ore_ont_16444`
and the same on `ore_ont_10073`, and the final build takes 0.955 times its instructions on
`ore_ont_4510`. The comparisons of the base with the final build below therefore include
the difference of the two build states, while the comparisons of the levels of one binary
do not. Level 2 of the final binary, which sends the notifications that the base
sends, differs from the base by the same kind of amount on the changed files, from 1.1%
fewer to 1.6% more instructions per classification.

In ten rounds of the levels of the pre-fix candidate binary, with the order of the arms reversed in every
other round and eleven classifications a process, level 4 against level 2 on one thread
took a median paired ratio of 0.906 on `ore_ont_4510`, 0.959 on `ore_ont_12901`, 0.953 on
`ore_ont_14375` and 0.942 on `ore_ont_10951`. It was faster in all ten rounds on the first
and last of these and in eight or nine on the others. On four threads the ratios were
0.975 to 0.992 with rounds on both sides of 1.

The final build ran eight such rounds against the base binary of the
first build state, with a run of the EL rules alone and a run at level 2 of the final
binary beside them. Each time is the
median over all classifications of a side, the ratio is the median of the rounds' paired
ratios, and the saturation ratio divides a build's median Horn saturation of the last
classification of a process by the median EL-only saturation of the final binary, whose
EL rules the change leaves as they are.

| Ontology | Threads | Base ms | Final ms | Final / base | Faster rounds | Base Horn/EL saturation | Final Horn/EL saturation |
|---|---:|---:|---:|---:|---:|---:|---:|
| `ore_ont_10951` | 1 | 9.91 | 9.48 | 0.961 | 6 of 8 | 2.50 | 2.28 |
| `ore_ont_10951` | 4 | 6.87 | 7.18 | 1.056 | 4 of 8 | 2.38 | 2.25 |
| `ore_ont_12901` | 1 | 159.66 | 150.21 | 0.967 | 5 of 8 | 2.63 | 2.39 |
| `ore_ont_12901` | 4 | 100.52 | 99.80 | 0.974 | 5 of 8 | 2.63 | 2.49 |
| `ore_ont_14375` | 1 | 23.63 | 22.74 | 0.952 | 6 of 8 | 2.84 | 2.35 |
| `ore_ont_14375` | 4 | 16.37 | 17.03 | 0.988 | 5 of 8 | 2.20 | 2.61 |
| `ore_ont_4510` | 1 | 213.87 | 203.46 | 0.949 | 6 of 8 | 2.38 | 2.18 |
| `ore_ont_4510` | 4 | 130.23 | 127.67 | 0.996 | 5 of 8 | 2.40 | 2.25 |

On this worker most of an EL-only classification lies outside the saturation, in the
index and the taxonomy, so the ratio of classification times stays near 1 and the
saturation ratio is the one that shows the Horn rules' extra work. The five further
development files whose conclusions changed the most ran six rounds of the base and the
final build.

| Ontology | Conclusions, base | Final | One thread, final / base | Faster rounds | Four threads, final / base | Faster rounds |
|---|---:|---:|---:|---:|---:|---:|
| `ore_ont_11378` | 566,108 | 553,538 | 0.921 | 6 of 6 | 0.886 | 6 of 6 |
| `ore_ont_9151` | 1,042,576 | 1,018,241 | 0.939 | 6 of 6 | 0.887 | 6 of 6 |
| `ore_ont_3914` | 9,328,224 | 7,733,754 | 0.916 | 4 of 6 | 0.968 | 6 of 6 |
| `ore_ont_9654` | 7,679,551 | 7,087,591 | 0.980 | 3 of 6 | 0.998 | 4 of 6 |
| `ore_ont_4572` | 1,300,486 | 1,055,672 | 1.025 | 3 of 6 | 0.998 | 3 of 6 |

Seven development files whose conclusions do not change ran six rounds of the base and the
final build with five classifications a process. On these files the times of a round
spread widely on this worker, with single rounds from 0.59 to 1.63 times the base.

| Ontology | One thread, final / base | Range of round ratios | Four threads, final / base | Range of round ratios |
|---|---:|---:|---:|---:|
| `ore_ont_16444` | 0.998 | 0.768–1.057 | 0.996 | 0.958–1.022 |
| `ore_ont_10016` | 0.996 | 0.743–1.292 | 0.988 | 0.736–1.083 |
| `ore_ont_5566` | 1.003 | 0.932–1.155 | 0.974 | 0.808–1.167 |
| `ore_ont_9855` | 1.086 | 1.026–1.344 | 0.981 | 0.969–1.005 |
| `ore_ont_12414` | 1.093 | 0.890–1.419 | 0.960 | 0.726–1.027 |
| `ore_ont_10073` | 0.971 | 0.622–1.008 | 0.908 | 0.591–1.261 |
| `ore_ont_4755` | 1.015 | 0.595–1.174 | 1.108 | 1.031–1.628 |

`ore_ont_9855` on one thread and `ore_ont_4755` on four were slower in all six rounds. A
rerun of both files with ten rounds and eleven classifications a process gave 1.006 with
rounds from 0.929 to 1.184 for `ore_ont_9855` on one thread and 0.934 with rounds from
0.667 to 1.193 for `ore_ont_4755` on four, so neither stayed above 1 in every round. Both
files apply the same conclusions and count within 0.3% of the base's instructions per
classification. Item 1621 times them on `atlas`.

The base and the final build classified each of the 207 development files on one and
four threads in a 5 GiB scope. The 410 pairs that both builds finished have the same
sorted taxonomy hash, tier and completeness. The reader rejects an invalid IRI in
`ore_ont_9881` in both builds, and `ore_ont_7192` passes the 5 GiB cap in both.
In a 13 GiB scope `ore_ont_7192` gives the same taxonomy and 80,566,604 conclusions on
one and four threads in both builds. 51 files derive fewer conclusions on one thread with
the final build, with 0.72 to 1.00 times the base's conclusions, and none derives more. Two generated sets of
300 Horn ontologies with nominals and property assertions ran on one and eight threads.
The first comes from the item 692 generator with seed 692, and the second from a
generator of R7 cases with roles that an at-most restriction counts beside roles that none
counts, with seed 1025. All 1,200 pairs give the same taxonomies, and 160 and 258 of the
ontologies derive fewer conclusions. A build of the final commit with debug assertions,
which check the `RealBack` roles in R7 and that every initialized `owl:Thing` or
individual context is real or unsatisfiable at the end of a global Horn run, ran both
generated sets and the 51 changed development files. None of its assertions failed, and
it gave the taxonomies and conclusions of the release build on all 1,302 pairs. The base
and the final build also classified the 1,350 input ontologies among the fixtures of
`crates/sparkles-owl/tests/fixtures` on one and eight threads, and all 2,700 pairs give the
same taxonomies. 153 of them derive fewer conclusions, with 0.825 to 0.998 times the base's,
and none derives more. The other 2,518 files there are the HermiT and Konclude reference
taxonomies of generated cases, which hold no ontology header, and both builds reject them.

On the initial candidate build, each of four mutations fails the unit tests of the delivery or the
integration tests of the Horn rules with individuals. Sending no `RealBack` along any role
fails 2 unit and 10 integration tests, and sending no `Real` to any successor in the global
saturation fails 3 integration tests. A table of counted roles that ignores the roles above
a link's inverse fails 5 unit tests and 1 integration test, and one that reads the role in
place of its inverse fails 5 unit and 10 integration tests. Before level 5 was reverted,
making its propagation tell no predecessor that a context is singular failed 7 tests.

Level 5 told only the new predecessor of a singular context that it is singular. On a
build of the uncommitted levels 2 to 5, whose level 5 counts match those of the pre-fix
candidate within 0.01%, it took 0.7 to 0.8% fewer instructions per classification than
level 4 with the same conclusions. In the ten rounds of that candidate its paired
ratios against level 4 had medians of 0.957 to 1.019, with rounds on both sides of 1 on
every file and thread count, so it was reverted, as
[the performance experiments](../../PERFORMANCE-EXPERIMENTS.md) record.

A review of the initial candidate found that a link a chain composes carries no realness of its
source, while R7 keeps the realness of a predecessor by the predecessor alone. When a
chain's result is a role that an at-most restriction counts, the realness of the source
can reach the context only along another link, and level 3 dropped it when that link's
role was uncounted. A chain reaches a counted role through an inclusion of the top
property under the restriction's role. On the regression case of
`crates/sparkles-owl/tests/horn_individuals.rs`, level 2 found the ontology inconsistent and
levels 3 and 4 did not, all on the Horn tier. The index now keeps no table of uncounted
roles when a result of the composition table is counted, so every link of such an
ontology carries `RealBack` as at level 2. A generated family of 300 such ontologies varies
the chain, the carrier of the source's realness, the second predecessor and the
observation. On the initial candidate, level 2 and the default gave different taxonomies on 51
of them, and with the fix level 2 and the default, and the base and the default, give the
same taxonomies on all 600 pairs of one and eight threads. A build of the fix with debug
assertions agrees with its release build on the family. The base and the fix give the same
taxonomies on the 410 development pairs, `ore_ont_7192` in a 13 GiB scope, both earlier
generated sets and the 2,700 fixture pairs, with the same conclusions as the initial
candidate on the changed development files. A classification of `ore_ont_4510` takes
the same instructions within 0.05%. The
[review record](runs/2026-11-29-horn-realness-review-boat/record.json) holds these runs,
the raw rounds of the level comparison and the generator.

### Subsumers in the Horn rules with individuals

Roadmap item 1620 diagnosed the extra subsumers that the Horn rules with individuals still
derived beyond the EL rules on the four assertion-heavy ORE 2015 DL development files after
items 1025 and 693, and added levels 5 to 8 of `SPARKLES_HORN_RULES` (default 8), as
[F24](../../specs/F24-owl-classification/SPEC.md#the-horn-rules-with-individuals)
describes. All measurements below come from a Boat worker. Its timings are
approximate, and roadmap item 1720 repeats them on `atlas`. Both the baseline
and the candidate build were compiled on the worker (`mbx build --release -p
sparkles-owl --example el_classify`).

On the baseline at one thread, the Horn rules apply 1,690,752 conclusions on
`ore_ont_4510` against 1,146,258 for the EL rules, a gap of 544,494 conclusions (of which
370,116 are subsumers: 644,533 new and 626,030 repeated against 455,146 new and 445,301
repeated). Four mechanisms explain most of that excess across all four Phenoscape files:
`FunctionalObjectProperty(BFO_0000052)` inserts an at-most restriction into `owl:Thing`'s
told list that every context copies (60,990 subsumers on `ore_ont_4510`, removed at
level 5); `ObjectPropertyRange(BFO_0000052, BFO_0000004)` created a second negative
existential on `owl:Thing` beside the equivalent inverse `ObjectPropertyDomain(BFO_0000053,
BFO_0000004)` (113,421 conclusions, removed at level 6); non-automaton negative
existentials kept their direct `b.exist` entries beside the equivalent direct universal
`∀r⁻.e` (37,616 repeated sends, removed at level 7); and R3 sent non-nominal universal
fillers to nominal successors that R4 had already sent over `st.back`, and resent old
universal prefixes on later dirty flushes (47,652 conclusions, removed at level 8).

The table gives one-thread conclusions and `perf stat -e instructions:u` per classification
(from `--repeat 1` and `--repeat 6`) across levels 4 to 8 of the single candidate binary.

| Ontology | Level 4 concl | Level 5 | Level 6 | Level 7 | Level 8 | Level 4 insn | Level 5 | Level 6 | Level 7 | Level 8 | Level 8 / 4 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ore_ont_4510` | 1,690,752 | 1,629,762 | 1,516,341 | 1,478,725 | 1,431,073 | 1,855.1M | 1,787.5M | 1,759.7M | 1,749.9M | 1,701.4M | 0.917 |
| `ore_ont_12901` | 1,295,992 | 1,246,389 | 1,151,555 | 1,121,846 | 1,090,710 | 1,442.2M | 1,388.2M | 1,364.4M | 1,357.2M | 1,321.4M | 0.916 |
| `ore_ont_14375` | 267,367 | 257,987 | 241,310 | 236,775 | 231,259 | 281.7M | 271.2M | 267.2M | 266.0M | 260.4M | 0.924 |
| `ore_ont_10951` | 131,162 | 126,295 | 116,747 | 113,511 | 109,797 | 133.8M | 128.3M | 125.8M | 125.1M | 121.4M | 0.908 |

Each individual lever ran ten alternating two-arm interleaved rounds on one thread
(`--repeat 11`, single candidate binary). Across the four files, median paired ratios were
0.902 to 1.133 for level 5 against level 4 (with 6, 8 and 5 of 10 faster on `10951`,
`14375` and `4510`), 0.929 to 1.085 for level 6 against level 5 (7, 7 and 6 of 10 faster on
`10951`, `12901` and `4510`), 0.962 to 1.012 for level 7 against level 6 (5, 6 and 6 of 10
faster on `10951`, `12901` and `4510`), and 0.944 to 0.991 for level 8 against level 7
(faster in 6 to 8 of 10 rounds on all four files). Together, level 8 against level 4 of the
same binary on one thread gave median paired ratios of 0.872 (10 of 10 faster) on
`ore_ont_10951`, 0.911 (9 of 10) on `ore_ont_14375`, 0.913 (9 of 10) on `ore_ont_4510` and
0.986 (6 of 10) on `ore_ont_12901`.

Ten alternating rounds of the base binary, the candidate binary (level 8) and the candidate
binary with `--el-only` ran on one and four threads (`--repeat 11`).

| Ontology | Threads | Base ms | Candidate ms | Cand / base | Faster rounds | Base Horn/EL saturation | Candidate Horn/EL saturation |
|---|---:|---:|---:|---:|---:|---:|---:|
| `ore_ont_10951` | 1 | 11.01 | 9.92 | 0.924 | 7 of 10 | 2.46 | 2.15 |
| `ore_ont_10951` | 4 | 10.02 | 8.65 | 0.924 | 9 of 10 | 2.14 | 1.76 |
| `ore_ont_12901` | 1 | 181.94 | 167.96 | 0.885 | 7 of 10 | 2.44 | 2.02 |
| `ore_ont_12901` | 4 | 123.50 | 116.75 | 0.963 | 7 of 10 | 2.45 | 1.97 |
| `ore_ont_14375` | 1 | 25.27 | 23.85 | 0.917 | 8 of 10 | 2.66 | 2.23 |
| `ore_ont_14375` | 4 | 21.87 | 20.21 | 0.955 | 6 of 10 | 2.27 | 1.74 |
| `ore_ont_4510` | 1 | 256.06 | 230.12 | 0.888 | 9 of 10 | 2.19 | 1.99 |
| `ore_ont_4510` | 4 | 167.06 | 148.15 | 0.911 | 10 of 10 | 3.26 | 2.62 |

Six further ORE 2015 DL development files with large conclusion drops ran six alternating
rounds (`--repeat 5`) and one-thread instruction counts. Every one was faster in all six
one-thread rounds.

| Ontology | Conclusions, base | Candidate | Insn cand / base | One thread, cand / base | Faster rounds | Four threads, cand / base | Faster rounds |
|---|---:|---:|---:|---:|---:|---:|---:|
| `ore_ont_10621` | 10,730,361 | 7,149,056 | 0.652 | 0.764 | 6 of 6 | 0.941 | 4 of 6 |
| `ore_ont_9855` | 9,502,228 | 7,487,843 | 0.799 | 0.845 | 6 of 6 | 0.861 | 6 of 6 |
| `ore_ont_9654` | 6,918,571 | 5,948,177 | 0.915 | 0.921 | 6 of 6 | 0.992 | 3 of 6 |
| `ore_ont_786` | 2,148,814 | 1,552,796 | 0.740 | 0.832 | 6 of 6 | 0.885 | 6 of 6 |
| `ore_ont_9151` | 1,018,237 | 671,784 | 0.754 | 0.800 | 6 of 6 | 0.926 | 5 of 6 |
| `ore_ont_11378` | 553,536 | 394,261 | 0.789 | 0.806 | 6 of 6 | 0.841 | 6 of 6 |

On six unchanged development control files (`ore_ont_16444`, `ore_ont_10016`,
`ore_ont_5566`, `ore_ont_12414`, `ore_ont_10073`, `ore_ont_4755`) and on `go.ofn` and
`chebi_lite.ofn`, level 8 executes within 0.01% of level 4's instructions per
classification (0.31% on `ore_ont_16444`), and no unchanged control file stayed slower than
the base in every round of six alternating rounds. Against the separate base binary,
`go.ofn` counted 1.022 times the base's instructions at both level 4 and level 8 (0.005%
difference between levels), reflecting build-state codegen sensitivity rather than the new
rules; item 1720 checks it on `atlas`.

Full parity sweeps compared the base and candidate binaries on one and four threads across
all 207 ORE 2015 DL development files in a 5 GiB scope (`ore_ont_9881` rejected for an
invalid IRI in both, `ore_ont_7192` hitting 5 GiB in both and matching at 13 GiB in
sorted taxonomy hash and 80,566,604 conclusions on 1 and 4 threads). All 410 passing 5 GiB
pairs matched byte for byte in sorted taxonomy hash, tier, completeness and consistency; 74
files derived fewer conclusions on one thread and none derived more. `go.ofn` and
`chebi_lite.ofn` matched in taxonomy and one-thread conclusions on one and four threads.
All 1,800 pairs across the 900 generated Horn ontologies (`gen692`, `gen1025`, `genchain`,
one and eight threads) and all 2,714 valid input pairs across the 3,875 files in
`crates/sparkles-owl/tests/fixtures` matched in taxonomy (with 5,036 reference-file pairs
rejected by both). A release build with `CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true`
matched the release build on all 74 changed development files (one and four threads) and
all 900 generated ontologies (one and eight threads), 1,948 runs with zero failures. The
[Horn subsumers record](runs/2026-11-29-horn-subsumers-boat/record.json) holds the raw
summaries, instruction counts, parity logs and binary digests.

### The default Uberon attempt with unchanged automata

A separate four-round Atlas comparison of the base against the candidate
ran both binaries with the default disjunctive attempt. The release binaries
were built on Wally. The candidate also ran at level 0 of
`SPARKLES_HORN_AUTOMATA`, which keeps the previous automata.

| Ontology | Threads | Base s | Level 0 s | Level 0 / base | Range of round ratios | Level 3 s |
|---|---:|---:|---:|---:|---:|---:|
| `ore_ont_14817` | 1 | 59.11 | 60.20 | 1.016 | 0.988–1.022 | 59.60 |
| `ore_ont_9663` | 1 | 75.63 | 77.51 | 1.024 | 1.022–1.032 | 76.51 |

Level 0 keeps the base's one-thread conclusion counts. On
`ore_ont_9663`, the full classification takes longer in all four level 0
rounds while the median final saturation takes 3.51 against 3.55 s. This build
incurs the extra time outside the final saturation even with unchanged
automata. Item 1090 follows the disjunctive attempt. The four Atlas rounds
qualify this build separately from the six forge rounds of the reduced
automata.

<a id="products-of-the-disjunctive-attempt"></a>

### Products of the disjunctive attempt

Roadmap items 990 and 1011 made the products of the disjunctive rules cheaper and end a
one-thread attempt at a product of more than 1,048,576 choices. The counts below are user
instructions of one classification on one thread on the laptop, pinned to one core, of the
base and of the item's build with and without the width
limit. The laptop ran other work beside them, so they compare instructions and not time.

| Ontology | Base G | Without the limit G | With the limit G | Without the limit / base |
|---|---:|---:|---:|---:|
| `ore_ont_14817` | 727.6 | 583.6 | 25.6 | 0.802 |
| `ore_ont_9663` | 857.3 | 700.4 | 51.1 | 0.817 |
| `ore_ont_3215` | 183.1 | 158.8 | 158.9 | 0.867 |
| `ore_ont_16680` | 66.4 | 57.4 | 57.4 | 0.865 |
| `ore_ont_13103` | 22.1 | 20.0 | 20.0 | 0.903 |
| `ore_ont_5438` | 7.18 | 6.53 | 6.53 | 0.909 |

All three give the same taxonomy on each file. The attempts of `ore_ont_14817` and
`ore_ont_9663` fail on every build, and the limit ends them after 0.5 and 4 million
conclusions instead of 22.4 million. The attempt of `ore_ont_3215` fails by its count, and
the other three finish. A sweep classified GO, ChEBI lite, the 298 ORE 2015 EL files and
the 207 DL development files once per build on one and four threads, and the 1,010 pairs
that both builds classified gave the same tier, flags, classes outside the rules, count of unsatisfiable classes,
consistency and taxonomy bytes. On one thread the 96 disjunctive development files derive the same
conclusions with the pruning change, and the counters of products and clauses of the 15
that attempt the rules agree at every doubling of the work.

### The disjunctive attempt and the universals on the benchmark host

Forge ran five rounds of four builds on one and four threads, one process per build, file
and thread count, in an order that rotates with the round. The base is the pre-pruning
build, and the tip runs with the pruning of items 990 and 1011 and the one-thread
width limit, and tip0 is the same binary with the limit off. The fourth build is the tip
without the check for a repeated universal in the rule for a new universal (item 693),
which the next section describes. Each cell is the median over the rounds of each
process's median classification time, and the range is that of the five rounds' ratios.

| Ontology | Base ms | Tip ms | Tip / base | Tip0 / base | Without the check / tip | Range of that ratio |
|---|---:|---:|---:|---:|---:|---|
| GO | 307.0 | 303.5 | 0.989 | 0.989 | 1.004 | 1.002 to 1.007 |
| `ore_ont_13103` | 1,928.7 | 1,743.6 | 0.904 | 0.903 | 1.000 | 0.996 to 1.002 |
| `ore_ont_14817` | 57,350.4 | 2,325.9 | 0.041 | 0.831 | 0.979 | 0.978 to 0.987 |
| `ore_ont_16680` | 5,866.2 | 5,140.5 | 0.876 | 0.875 | 0.997 | 0.997 to 1.004 |
| `ore_ont_3215` | 13,616.4 | 11,652.6 | 0.856 | 0.858 | 1.006 | 0.997 to 1.012 |
| `ore_ont_5438` | 609.0 | 553.7 | 0.909 | 0.909 | 0.998 | 0.996 to 1.000 |
| `ore_ont_9663` | 74,250.1 | 4,939.5 | 0.067 | 0.788 | 0.976 | 0.973 to 0.983 |

The table gives the one-thread runs. Every run of every build exited normally and gave the
same taxonomy on each file. On one thread the pruning alone makes the six ORE files 9% to
21% faster, and the width limit ends the failing attempts of `ore_ont_14817` and
`ore_ont_9663` 25 and 15 times sooner. GO has no disjunctive attempt and moves by about 1%.

On four threads the rounds of one binary spread too widely to decide these changes. Tip
and tip0 are one binary doing the same work above one thread, and their ratio ranges from
1.02 to 1.17 on `ore_ont_14817` and from 0.76 to 1.07 on `ore_ont_9663`. Against the base,
the tip's medians are 0.89 and 1.12 on those two files, with ranges of 0.77 to 0.94 and
0.87 to 1.21, so neither is a speedup or a slowdown. On the other four ORE files the tip
on four threads is 4% to 12% faster than the base, below 1 in every round.

### The bound on the disjunctive attempt beyond the development set

Roadmap item 1011 ran the attempts of item 990's bound on a Boat worker
beyond the development set. The runs cover the 82 files of the ORE 2015 DL
final set with an axiom outside the Horn fragment, the development set and disjoint copies
of item 969's generated ontologies. The held-out set was not read. The other 105 files of
the final set classify with the EL or the Horn rules and reach no attempt, and the reader
refuses `ore_ont_16542`. Of the 32 files whose classification reaches an attempt, the
bound or the width limit ends nine on one thread with the default limits. `ore_ont_7192`
passed the 6 GiB cap of its run and is not among them. In one run each on eight threads
with the bound and the width limit off, the nine end as follows. A diagnostic build
logged the work at 65,536 conclusions and at every power of two and every point halfway
between two powers after it, so a memory budget falls between the last logged checkpoint
and the next one.

| Ontology | Set | Classes | Default bound | Eight threads with the bound off |
|---|---|---:|---:|---|
| `ore_ont_2738` | final | 45,619 | 17,517,696 | Finishes after 39,437,397 conclusions |
| `ore_ont_1603` | final | 349 | 2,097,152 | Finishes after 9,003,225 conclusions |
| `ore_ont_11695` | final | 11,786 | 4,525,824 | Passes its memory budget between 6.3 and 8.4 million |
| `ore_ont_9663` | development | 58,192 | 22,345,728 | Passes its memory budget between 8.4 and 12.6 million |
| `ore_ont_14817` | development | 58,364 | 22,411,776 | Passes its memory budget between 12.6 and 16.8 million |
| `ore_ont_5162` | final | 58,389 | 22,421,376 | Passes its memory budget between 12.6 and 16.8 million |
| `ore_ont_3215` | development | 54,973 | 21,109,632 | Passes its memory budget after more than 50.3 million |
| `ore_ont_541` | development | 59 | 2,097,152 | Passes its memory budget after more than 268 million |
| `ore_ont_11554` | final | 95 | 2,097,152 | Last checkpoint at 201,326,592 about 644 s after its first, then the 900 s timeout |

`ore_ont_4669` passes its memory budget before its bound in the one-thread default run and
in the eight-thread run. Across every run with the bound off, `ore_ont_2738` finishes after
39.4 to 40.2 million conclusions and `ore_ont_1603` after 9.0 to 12.1 million. The base
also ran both on one and four threads by default and with the work bound off and the
default width limit kept. Both give the same taxonomy in every arm, and finishing takes
the axioms left out from 13 to none and from 86 to 14. In one classification each, whose
wall times on the Boat worker are approximate, `ore_ont_2738` took 40.9 s on one thread
and 16.7 s on four with the work bound off against 17.2 and 18.0 s by default, and
`ore_ont_1603` took 37.3 and 34.2 s against 1.5 and 1.4 s. The generated ontology
`g02304`, with 11 classes, finishes after 535,722 conclusions on one thread, and its
attempt on four disjoint copies finishes after 2,142,888 with the bound off but passes the
floor of 2,097,152 with it. On four threads three copies already pass it, and copies of
`g00740` and `g01228` behave alike.

The diagnostic build also counted how many conclusions the clause stores kept and how many
they found subsumed. The comparison below takes the files whose default bound is above the
floor, labels each by the outcome of its attempt in the eight-thread run above, and reads
each run at its first checkpoint at or past 2,097,152 conclusions. The matrix ran each such
file three times per number of threads. The files that finish ran with the bound off. The
others ran with a bound of 8,388,608, at which 52 of their 54 runs ended, and the other two
ended at their memory budget. `ore_ont_2738` ran ten more times per number of threads with a
bound of 2,400,000. The share that the stores drop as subsumed separates the two groups
within one, four and eight threads, the numbers of threads that measured both, but no one
share separates them on every number.

| Threads | Runs | Files that finish | Files that pass their memory budget |
|---:|---|---:|---:|
| 1 | 3 per file | 0.638 to 0.709 | 0.000 to 0.469 |
| 2 | 10 of `ore_ont_2738` | 0.524 to 0.724 | Not run |
| 4 | 3 per file and 10 more of `ore_ont_2738` | 0.409 to 0.696 | 0.000 to 0.319 |
| 8 | 3 per file and 10 more of `ore_ont_2738` | 0.390 to 0.678 | 0.000 to 0.287 |

On four and eight threads only `ore_ont_2738` sets the lower end for the files that
finish. On the same two groups the largest clause store, the work per store and the growth
of the live clauses from two to four million conclusions overlap, as the
[F24 outcome](../../specs/F24-owl-classification/SPEC.md#outcome) details, so the bound
keeps its form and item 1011 stays open. The
[record](runs/2026-11-28-disjunctive-bound-form-boat-e45808db/record.json) holds every
summary.

### The check for a repeated universal

The rule for a new universal searched the context's list of universals for the same role
and filler before it added one. A context derives each universal once, since each pair of a
role and a filler has one node, so the build in the table above drops the search and keeps
it as a debug assertion. A duplicate would only repeat work, because the successor rule
deduplicates the fillers it collects. The assertion held in the whole test suite, in debug
classifications of GO, `ore_ont_14817` and `ore_ont_9663` on one and four threads, and the
corpus sweep of GO, ChEBI lite, the 298 ORE 2015 EL files and the 207 DL development files
on one and four threads gave the same results with and without the search on the 1,010
pairs that both builds classified.

On one thread on forge `ore_ont_14817` and `ore_ont_9663` classify 2.1% and 2.4% faster without the
search, below 1 in every round. GO takes 0.2% to 0.7% longer in each round, a median of
0.6 ms of 303 ms, although the two arms of one binary on GO range from 0.997 to 1.009.
Roadmap item 1234 holds that cost. The other files move by less than the spread of their rounds.

### Reduced automata of the disjunctive rules

Roadmap item 712 reduces the automata by which the disjunctive rules unfold their universal
restrictions, as the Horn rules' first two reductions do. `atlas` ran twelve rounds of one
binary with `SPARKLES_DL_AUTOMATA` at 0, the automata as the closure over their
ε-transitions leaves them, and at 2, the default, in alternating order on one and four
threads, one process per level, round and thread count, with five classifications per
process. Each time is the median over the rounds of each process's median classification,
each ratio the median of the rounds' paired ratios, and the range that of the rounds.

| Ontology | Threads | Level 0 ms | Level 2 ms | Ratio | Range of the rounds |
|---|---:|---:|---:|---:|---|
| `ore_ont_12141` | 1 | 56.2 | 31.0 | 0.552 | 0.550 to 0.556 |
| `ore_ont_12141` | 4 | 23.7 | 14.3 | 0.599 | 0.550 to 0.657 |

The 22 unfoldings of BioTop's 11 automata make 62 fresh classes and 77 transition axioms
at level 2 against 111 and 357 at level 0. On one thread the attempt does 66,200 units of
work against 136,117 and stores 42,242 clauses against 75,182, and the run derives 118,814
conclusions against 191,508, with estimated bytes of 12.8 against 21.2 MB. The median
peak resident set of a process is 34 against 68 MiB on one thread and 74 against 86 MiB on
four. Every process exited normally with a complete answer from the disjunctive rules,
and on four threads the work ranged from 138,487 to 154,001 at level 0 and from 67,727 to
75,976 at level 2. The rounds wrote no taxonomies, which the sweep below compares. A pinned process of the measurement build that counts the automata executes 49%
fewer user instructions at level 2 on the laptop. The binary of the rounds is the measurement build of
the same reduction on the pre-landing commit, and the item's build gives the same work, stored
clauses, conclusions and taxonomy on one thread.

The laptop classified every development file and every final file of the ORE 2015 DL
sample, none of the sealed third, once at each level on one thread with the item's build.
Both levels classify 205 of the 207 development files and 183 of the 187 final files, and
the other six fail at both, three at the sweep's 8 GiB cap and three refused by the reader for
an invalid IRI. The taxonomies are equal on every file that both levels classify. BioTop and two other
releases of it among the final files, `ore_ont_16847` and `ore_ont_9024`, halve their work,
and `ore_ont_3258` derives 12 fewer conclusions with the same work. No other file changes
its work, stored clauses, conclusions or outcome.

### Subsumption buckets and single-premise products

Roadmap item 712 keeps each clause's signature and a dead hint in the buckets that the
disjunctive rules search for a subsuming clause, and folds a product of single premises
in place. The comparisons ran on a Boat worker with release builds of
`el_classify` from one checkout across three arms: the baseline, the bucket
change alone, and both changes together. Each comparison
ran six rounds in the order base, change, change, base. Each run is the median
classification of 15 repetitions, three for ore_ont_5438 and one for the larger files.
A ratio is the median of the rounds' paired ratios, and the range that of the rounds.
Instructions are one process's count under `perf stat` over the same repetitions. Boat
timings are approximate, and an Intel host decides the changes.

| File, one thread | Bucket change against the base | Both changes against the bucket change | Both changes against the base |
|---|---|---|---|
| ore_ont_12141, BioTop | 1.012, 1.009 to 1.042, instructions +0.4% | 0.965, 0.938 to 0.990, −3.5% | 0.982, 0.956 to 1.005, −3.1% |
| ore_ont_6485 | 1.015, 1.008 to 1.022 | 0.954, 0.889 to 1.013, −6.1% | 0.945, 0.939 to 0.957, −5.7% |
| ore_ont_5438 | 0.992, 0.965 to 1.024, −2.1% | 0.985, 0.966 to 1.041, −0.7% | 0.993, 0.983 to 1.005, −2.9% |
| ore_ont_15491 | 1.029, 1.002 to 1.071, +1.2% | 1.001, 0.966 to 1.047, −1.0% | not timed |

Two runs of the base binary on BioTop give a ratio of 1.001, with rounds from 0.985 to
1.061. On one thread the taxonomies, the Tier D work, the stored clauses and the
conclusions of all three builds are equal on ore_ont_12141, 6485, 15491, 4897, 6423, 5438,
14817, 16680 and 6952. ore_ont_14817 passes its bound in every build with the same
20,275,376 conclusions. ore_ont_13103 was compared on one thread against a build of the
same changes whose source differs from the landed two-change build in formatting and in the place of two
items, with equal taxonomies and work. On four threads the landed build and the base give equal
taxonomies on ore_ont_15491, 4897, 6423, 13103 and 14817, whose work varies between
parallel runs as the base's own does. The four-thread comparisons of BioTop, ore_ont_6485
and ore_ont_5438 against the base used that other build, with equal taxonomies. On this
worker four threads take BioTop longer than one, so those timings mostly show the
admission lock that roadmap item 1650 follows and are not given here.

### Range universals that the links cover

Roadmap item 693 leaves out the universal restriction on `owl:Thing` of a range of a
property that chains reach when the told ranges of the links that end the property's
paths already give it, as
[F24](../../specs/F24-owl-classification/SPEC.md#the-horn-rules) argues. On `atlas` five
rounds in rotating order compared the base with the build of the rule,
run as it is and with `SPARKLES_HORN_RANGES=keep`, which keeps every
range universal. The last two are one binary, so their ratio isolates the rule. The Uberon
files ran with `--dl-attempt-work 1`, so that the disjunctive attempt ends at once and the
Horn rules answer, and three classifications per process. GO ran five per process, with
the Horn rules as by default and with the EL rules alone. Each time is the median over the
five processes of a side of the process's median classification. Each round divides the
rule's time by the time with every universal kept, the ratio is the median of the five
rounds' ratios, and the range is their range. The conclusions are those of one thread, where
the five processes of a side report the same count. The memory is the median peak resident set. Every taxonomy has the same
hash on the three sides in every round.

| Ontology | Threads | Base ms | Kept ms | Rule ms | Rule / kept | Range of the rounds | Kept MiB | Rule MiB | Conclusions, kept | Conclusions, rule |
|---|---:|---:|---:|---:|---:|---|---:|---:|---:|---:|
| `ore_ont_14817` | 1 | 1,985 | 1,866 | 1,757 | 0.942 | 0.940 to 0.945 | 697 | 638 | 22,090,010 | 20,275,376 |
| | 4 | 755 | 729 | 681 | 0.927 | 0.925 to 0.975 | 844 | 786 | | |
| `ore_ont_9663` | 1 | 2,697 | 2,584 | 2,467 | 0.955 | 0.938 to 0.975 | 959 | 910 | 35,611,566 | 33,065,044 |
| | 4 | 1,024 | 982 | 955 | 0.960 | 0.947 to 1.003 | 1,158 | 1,112 | | |
| GO, Horn rules | 1 | 305 | 298 | 300 | 1.004 | 1.000 to 1.012 | 248 | 248 | 2,937,284 | 2,937,284 |
| | 4 | 105 | 103 | 103 | 1.004 | 1.000 to 1.027 | 267 | 272 | | |
| GO, EL rules | 1 | 269 | 254 | 255 | 1.002 | 0.988 to 1.008 | 196 | 196 | 2,635,665 | 2,635,665 |
| | 4 | 92 | 88 | 88 | 1.001 | 0.993 to 1.008 | 224 | 236 | | |

The rule leaves out all 6 range universals of `ore_ont_14817` and 13 of the 16 of
`ore_ont_9663`, and the Horn rules derive 8.2% and 7.2% fewer conclusions on them. GO has no
range universal, so its two sides do the same work on one binary, and their ratio is the
spread of that binary, at or below 1 in at least one round of each pair. The base differs from the kept side by the intervening commits,
which the EL rules' 6% on GO shows. On the laptop the rule build takes 7.4% and 6.5%
fewer instructions per classification than the immediate pre-change build on the two Uberon files and 0.01% more on GO, counted on
one P-core as the difference between three classifications and one, halved.

A sweep on the laptop ran the build with the rule and with every universal kept on the 207
development and 187 final-set files of the ORE 2015 DL sample on one thread, with the
attempt bounded at 1 and an 8 GiB cap. None of them is in the sealed held-out third. The
taxonomies are equal on the 389 files that both sides classify, and the rule leaves out
1,082 universals on 135 of them. These counts come from the follow-up build that counts each pair of
a property and a range once and leaves ranges of `owl:Thing` to their universals. It gives
the same taxonomies as the build the timing used on all 390 files that it classifies, and
the same conclusion counts on all but two. On `ore_ont_8273` and `ore_ont_9904` it keeps the
universals of ranges of `owl:Thing` and derives 67,608 and 1,617 conclusions against
57,780 and 1,241. `ore_ont_7646` classifies within the cap only with the
rule, with the attempt bounded at 1 as in the whole sweep. The build before the change
gives the same taxonomy and the same conclusion count as the side with
every universal kept on each of the 389 files. With an 18 GiB cap the side with every universal kept gives the same taxonomy, with
398.7 million conclusions, 28.8 s and a peak resident set of 8.0 GiB against 219.2 million,
24.5 s and 5.6 GiB, and the rule leaves out 25 universals. Four files fail on both sides,
three refused by the reader and `ore_ont_7192` at the cap. Of 4,000 generated Horn ontologies with chains, transitive,
symmetric and inverse properties, ranges, domains, assertions and nominals, the 3,537 that
the reader accepts give the same taxonomy with the rule on one and four threads and with
every universal kept, and the rule leaves a universal out on 886 of them. HermiT 1.4.5.519
gives the same taxonomy on 853 of those 886 and refuses the other 33 as property
hierarchies that are not regular.

### Unfolded negative existentials out of the table

Roadmap item 693 leaves the negative existential restrictions that the automata of the
Horn rules unfold out of the index's table of existentials when the reduced automaton keeps
the word of one letter, as
[F24](../../specs/F24-owl-classification/SPEC.md#the-horn-rules) argues. The measurement ran on a Boat worker with one release build of `el_classify`
run as it is and with `SPARKLES_HORN_UNFOLDED=keep`, which keeps every entry.
The runs on GO and the two Uberon files used `--dl-attempt-work 1`, so that the Horn rules
answer. Their counts and timing used one thread, and their parity runs used one, four and
eight threads. The
instructions are the user instructions of `perf stat` on one pinned core, the difference
between three classifications and one, halved. The counts of restrictions unfolded and
left out come from a diagnostic build of the same source with a counter added. The
taxonomies are byte for byte the same on both sides, on one, four and eight threads.

| Ontology | Unfolded | Left out | Conclusions, kept | Conclusions, left out | Instructions, kept | Instructions, left out | Ratio |
|---|---:|---:|---:|---:|---:|---:|---:|
| GO | 691 | 691 | 2,937,284 | 2,816,167 | 5,360,238,425 | 5,339,440,102 | 0.9961 |
| `ore_ont_14817` | 1,129 | 1,129 | 20,275,376 | 18,718,034 | 22,953,705,533 | 22,691,573,228 | 0.9886 |
| `ore_ont_9663` | 1,567 | 1,567 | 33,065,044 | 30,714,729 | 54,960,026,587 | 54,573,104,392 | 0.9930 |

Five rounds of four processes on one pinned core, with nothing else on the worker, in the
order kept, left out, left out, kept in the odd rounds and the reverse in the even ones, gave
per-round ratios of the median times, left out against kept, of 0.859 to 1.123 on GO,
0.918 to 1.001 on `ore_ont_14817` and 0.954 to 1.043 on `ore_ont_9663`, with medians of
0.940, 0.983 and 1.005. No file is below 1 in every round, so the worker shows no change
in time. The median peak resident sets differ by under 1%.

The same comparison ran on the benchmark host `forge` with a release build of
`el_classify` compiled on the Boat worker with the same toolchain. It ran under the host's benchmark and build locks with nothing
beside it, and each process was pinned to CPU 2, a thread of a performance core. The runs
used one thread and `--dl-attempt-work 1`, five classifications per process on GO and three
on the Uberon files, and the same order of rounds. Each sample had to show the Horn rules'
answer and the conclusion count of its side before the next one started. The ratios are
below 1 in every round on all three files, so the change is kept.

| Ontology | Median, kept | Median, left out | Ratios by round | Median ratio |
|---|---:|---:|---:|---:|
| GO | 317.7 ms | 316.1 ms | 0.992 to 0.999 | 0.995 |
| `ore_ont_14817` | 2,279.3 ms | 2,257.1 ms | 0.988 to 0.997 | 0.990 |
| `ore_ont_9663` | 5,540.3 ms | 5,497.2 ms | 0.983 to 0.995 | 0.992 |

The medians are those of the ten processes on each side. The median peak resident sets are
1.7% smaller on GO and 0.3% and 0.2% smaller on the two Uberon files.

The taxonomies of the two sides are equal on the 205 of the 207 development files of the
ORE 2015 DL sample that both classify, on one thread with the attempt bounded at 1 and a
6 GiB cap, and 24 of them change their conclusion count. The reader refuses
`ore_ont_9881`, and `ore_ont_7192` passes the cap, on both sides. None of the files is in
the sealed held-out third. They are also equal on the 3,537 generated Horn
ontologies of [the range universals](#range-universals-that-the-links-cover) that the
reader accepts, on one thread for both sides and on four threads with the entries left
out, with the attempt left at its default bound. The 853 of them that have a stored output of HermiT 1.4.5.519 from the sweep of the
range universals give that taxonomy with the entries left out. Leaving the
entries out changes the conclusion count of 350 of them.

The other candidate of item 693 had a conjunction context read the conclusions of its
largest member instead of deriving them again. A diagnostic build counted at the end of the
saturation, with every entry kept, the subsumers of each conjunction context that the
context of its member with the most subsumers holds, the conclusions that the conjunction
contexts apply, and the told subsumers and conjunctions of the held subsumers, which are
the work that reading the member's conclusions would skip.

| Ontology | Conjunction contexts | Their subsumers | Held by the largest member | Conclusions applied there | Of all conclusions | Told subsumers of held ones | Conjunctions of held ones |
|---|---:|---:|---:|---:|---:|---:|---:|
| GO | 2,609 | 70,502 | 47,591 | 193,625 | 6.6% | 44,300 | 4,982 |
| `ore_ont_14817` | 70,687 | 4,479,449 | 2,205,199 | 13,604,569 | 67.1% | 2,283,471 | 167,648 |
| `ore_ont_9663` | 97,110 | 7,584,155 | 4,562,784 | 22,939,389 | 69.4% | 4,635,101 | 243,994 |

A member that sent each held subsumer once would save at most the last two columns less
the held subsumers, 0.25 and 0.32 million conclusions on the Uberon files, 1.2% and 1.0% of
the total, before the cost of sending them between contexts, and 1,691 on GO, 0.06%. A second count
asked how much a member could send less. A class that no rule takes as a premise, with no
conjunction, existential restriction or disjointness on its left side and no at-most
restriction over it, does nothing in a conjunction context but give its told subsumers.
Of the held subsumers 13,931, 536,416 and 1,285,959 are such classes. A member that sent
only the others would save at most 15,622, 782,336 and 1,602,270 conclusions, 0.6%, 4.2%
and 5.2% of the total with the entries left out, before the cost of sending them. The
candidate was not built. Such classes make 21,394, 1,278,182 and 2,295,668 of all the
subsumers of the conjunction contexts. The conjunction contexts store 5.87 and 9.69 million
of the conclusions they apply on the Uberon files. With the entries left out they apply
12.37 and 21.05 million conclusions, 66% and 69% of the total, and the 6.50 and 11.36
million that they apply but do not store are repeats, whose rules a count by the sending
rule would name.

### Deferred root-unit notices (items 1337 and 1338)

The measurement ran on a Boat worker, comparing the baseline with the
deferred-notice implementation on that base.
The figures count work against the rooted bound, including work before a restart.

| Input and configuration | Conclusions with repair | HermiT taxonomy |
|---|---:|---|
| ore_ont_14924 with shared facts, merging and one cautious thread, borrowed input | 325,143 | Exact |
| ore_ont_14924 with shared facts and merging, owned classifier, one cautious or four eager threads requested | 325,926 | Exact |
| shoi-022 with merging and one cautious thread | 510,508 | Exact |
| shoi-022 with shared facts and merging, four eager threads requested | 503,918 | Exact |
| 300 different individuals with merging and one cautious thread | 471,887 | Exact against the fresh-name oracle |
| shoi-042 with merging and equality splitting, one cautious thread | 38,624 | Exact |

The baseline borrowed-input ore_ont_14924 run needed 587,367 conclusions under a
raised bound and reported 261,686 holder notices. The deferred version reported 294
notices and sent the same 715 markers. Peak estimated memory fell from 291,334,736 to
278,254,120 bytes. For the 300-individual fixture, HermiT requires fresh names for the
two anonymous witnesses in singleton class expressions. The fresh-name oracle is
equivalent for class subsumptions.

Across the 36,360 usable result rows from the generated corpus of item 1231, the
deferred version claims 34,811 results, one more than the baseline, with no newly
disagreeing answer. Both builds retain the two s2-g2-150 disagreements. The 34,810
common claims take 137,083,052 conclusions, down from 138,971,723. The median change in
peak estimated memory per common claim is a decrease of 0.10%. All 50 shoi fixtures
match HermiT with shared facts, merging and splitting in both stepped configurations.

The eager merge-only run of shoi-022 takes 532,653 conclusions under a raised bound.
Its trace contains roughly 16,000 M-return products. Item 1425 tracks the excess.

### Left-linear chains of transitive roles

After item 889 a four-thread saturation of `ore_ont_8737` sent three billion messages,
since a middle context composed its backward links by a transitive role with every
forward link it held, including those that chains had composed, and so derived each link
of the closure once for each intermediate context. Roadmap item 956 makes such a role
linear when its equivalent roles compose alike and every role that composes with it on the
left composes again with a further link by it into the same roles, as
[F24](../../specs/F24-owl-classification/SPEC.md#outcome) describes. A link of a linear
role that a chain composes from two links by its equivalents keeps no forward link at its
source, and the saturation stores the same backward links. `SPARKLES_LINEAR_CHAINS=0`
turns the composition off for measurements.

On forge the base and the build of the item, both built on `wally`, ran under
rules fixed before the run. Each
process ran `el_classify --threads T --repeat 5` in a 12 GiB scope without pinning, the
base first in odd rounds and the build first in even ones, in three rounds for
`ore_ont_8737` and six for the other files. Each time below is a side's median over the
rounds of a process's median classification, or of its last saturation, and the
interval is a 95% bootstrap interval of the ratio that resamples whole rounds. By the
[Intel rule](../../specs/X14-unified-executor/PLAN.md#the-intel-rule) a ratio whose
interval reaches 1.0 is noise. The load average was 3.1 when the run took the host's locks and
1.8 when it ended, and 0.3 to 0.4 GiB of swap was in use. Both sides of every file take
the Horn rules except `ore_ont_3836` and `ore_ont_13482`, which take the EL rules.

| Threads | Base saturation, s | Build, s | Base classification, s | Build, s | Base process, s | Build, s | Base peak, GiB | Build peak, GiB |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 25.41 | 2.99 | 28.33 | 3.91 | 143.7 | 22.4 | 3.81 | 2.11 |
| 4 | 8.22 | 0.94 | 9.07 | 1.39 | 49.0 | 10.1 | 6.33 | 2.27 |
| 12 | 7.05 | 0.70 | 7.39 | 1.13 | 40.6 | 8.8 | 7.42 | 2.70 |

On `ore_ont_8737` the saturation takes 0.10 to 0.12 times the base's time and the
classification 0.14 to 0.15 times, and the process, which reads the file and classifies
it five times, 0.16 to 0.22 times. The peak resident set falls to 0.55 of the base's on
one thread and 0.36 on four and twelve. A one-thread run takes 263 million conclusions
against 1.62 billion. On the laptop an early build of the composition with a patch that
counts them sends 296 million messages on four threads against 2.98 billion with
`SPARKLES_LINEAR_CHAINS=0`, and stores 15.8 million conclusions against 20.9 million.

| Ontology | Threads | Base classification, ms | Build, ms | Build / base | 95% interval | Base saturation, ms | Build, ms | Build / base | 95% interval |
|---|---:|---:|---:|---:|---|---:|---:|---:|---|
| GO | 1 | 315 | 316 | 1.004 | 0.992 to 1.017 | 253 | 255 | 1.005 | 0.984 to 1.019 |
| | 4 | 123 | 122 | 0.990 | 0.950 to 1.033 | 74.4 | 72.8 | 0.979 | 0.946 to 1.023 |
| | 12 | 73.9 | 74.1 | 1.002 | 0.980 to 1.044 | 37.6 | 35.7 | 0.952 | 0.929 to 1.033 |
| ChEBI lite | 1 | 925 | 751 | 0.811 | 0.799 to 0.821 | 566 | 390 | 0.688 | 0.669 to 0.693 |
| | 4 | 435 | 300 | 0.688 | 0.677 to 0.701 | 233 | 105 | 0.451 | 0.424 to 0.496 |
| | 12 | 424 | 203 | 0.480 | 0.446 to 0.502 | 244 | 53.0 | 0.217 | 0.168 to 0.259 |
| `ore_ont_3836` | 1 | 596 | 594 | 0.997 | 0.984 to 1.006 | 134 | 132 | 0.987 | 0.980 to 0.992 |
| | 4 | 272 | 266 | 0.977 | 0.949 to 1.003 | 38.2 | 36.5 | 0.956 | 0.909 to 1.043 |
| | 12 | 197 | 199 | 1.008 | 0.995 to 1.010 | 16.0 | 16.3 | 1.014 | 0.973 to 1.027 |
| `ore_ont_13482` | 1 | 944 | 944 | 1.000 | 0.994 to 1.013 | 569 | 568 | 0.998 | 0.987 to 1.016 |
| | 4 | 429 | 439 | 1.025 | 1.002 to 1.049 | 165 | 176 | 1.068 | 1.008 to 1.126 |
| | 12 | 294 | 295 | 1.006 | 0.995 to 1.014 | 77.2 | 79.0 | 1.024 | 0.976 to 1.031 |
| `ore_ont_9855` | 1 | 925 | 934 | 1.010 | 1.008 to 1.013 | 900 | 908 | 1.009 | 1.004 to 1.018 |
| | 4 | 346 | 345 | 0.997 | 0.970 to 1.030 | 331 | 317 | 0.957 | 0.940 to 1.014 |
| | 12 | 176 | 173 | 0.982 | 0.909 to 1.067 | 157 | 149 | 0.952 | 0.852 to 1.079 |

ChEBI lite classifies in 0.81 times the base's time on one thread, 0.69 on four and 0.48
on twelve, with 17.7 million conclusions against 27.0 million and a peak resident set
0.93 to 0.96 of the base's. GO takes 0.3% fewer conclusions on one thread, and its times are noise.
`ore_ont_3836` and `ore_ont_13482` take the same conclusions on both sides in every
cell, and `ore_ont_9855` on one thread, while its four- and twelve-thread runs vary
between processes on both sides. Their times are noise or slightly faster except in two
cells.
`ore_ont_13482` classifies 2.5% slower on four threads, 10.5 ms, with a saturation 6.8%
slower, and `ore_ont_9855` classifies 1.0% slower on one thread, 9.4 ms, with its
saturation and its process 0.9% slower. On the laptop an earlier composition build
before its table was charged counts 0.3% and 0.2% fewer instructions per classification
of the two files than the base on one pinned thread. Item 1224 tracks the
remaining timing check after the [later layout reruns](#page-aligned-hot-sections-and-four-element-list-checks).

On the laptop that earlier build also counted 0.5% and 0.8% more instructions than the base
in whole processes of `ore_ont_13482` and `ore_ont_3836`, an increase that lies outside
the classification. Twenty rounds of one
process with one classification per side on one thread put the build's process at 0.978
of the base's time on `ore_ont_13482`, with an interval of 0.975 to 0.980, and 0.991 on
`ore_ont_3836`, 0.990 to 0.995, and its read of the file at 0.956 and 0.989, so the count
costs no time. The untimed runs after the rounds wrote the same taxonomy on both sides for
each of the six files on four threads. On the laptop the 298 ORE 2015 EL files, GO and
ChEBI lite gave the base's taxonomies on one and four threads with the earlier build, and
205 of the 207 files of the ORE 2015 DL development set gave them on four threads with
the matching engine-code build, where both sides refuse one file at
the reader and stop one at its memory budget.

### Anonymous individuals and top-property inclusions

Roadmap items 1281 and 1282 take the axioms with anonymous individuals and the
inclusions in a top property that the classifier left out, as
[F24](../../specs/F24-owl-classification/SPEC.md#anonymous-individuals-and-top-property-inclusions)
describes. On `atlas` three rounds of alternating order compared the base
with the final reviewed build on the 59 files of the ORE 2015 DL development set that
hold either, one process per side, file and run with three classifications each on four
threads. Each time is the median of a side's nine classifications. Of the 118 cells, 34
are faster in every classification and 7 slower, and the rest overlap. The table gives
the files above 100 ms and the files that are slower.

| Ontology | Run | Base ms | Tip ms | Ratio | Left out before | Left out after |
|---|---|---:|---:|---:|---:|---:|
| `ore_ont_10073` | default | 769.8 | 105.8 | 0.137 | 457,662 | 0 |
| `ore_ont_10073` | rooted | 770.9 | 105.3 | 0.137 | 457,662 | 0 |
| `ore_ont_5481` | default | 760.6 | 106.6 | 0.140 | 457,662 | 0 |
| `ore_ont_5481` | rooted | 774.9 | 106.9 | 0.138 | 457,662 | 0 |
| `ore_ont_1370` | default | 420.9 | 70.9 | 0.168 | 243,972 | 0 |
| `ore_ont_1370` | rooted | 423.5 | 70.3 | 0.166 | 243,972 | 0 |
| `ore_ont_4755` | default | 382.3 | 85.6 | 0.224 | 244,174 | 0 |
| `ore_ont_4755` | rooted | 386.8 | 86.0 | 0.222 | 244,174 | 0 |
| `ore_ont_5857` | default | 1,388.3 | 311.6 | 0.224 | 723,843 | 38 |
| `ore_ont_5857` | rooted | 3,398.2 | 2,045.1 | 0.602 | 723,805 | 0 |
| `ore_ont_12414` | default | 227.2 | 54.6 | 0.240 | 163,237 | 0 |
| `ore_ont_12414` | rooted | 235.1 | 52.6 | 0.224 | 163,237 | 0 |
| `ore_ont_7914` | default | 356.0 | 247.0 | 0.694 | 108,542 | 41 |
| `ore_ont_7914` | rooted | 1,135.0 | 901.9 | 0.795 | 108,542 | 41 |
| `ore_ont_9654` | default | 330.1 | 405.2 | 1.228 | 3,993 | 12 |
| `ore_ont_9654` | rooted | 316.0 | 402.0 | 1.272 | 3,993 | 12 |
| `ore_ont_4510` | default | 124.6 | 155.0 | 1.244 | 2,505 | 0 |
| `ore_ont_4510` | rooted | 125.1 | 153.0 | 1.223 | 2,505 | 0 |
| `ore_ont_12901` | default | 97.2 | 121.1 | 1.246 | 975 | 0 |
| `ore_ont_12901` | rooted | 100.3 | 125.0 | 1.247 | 975 | 0 |
| `ore_ont_14375` | default | 21.6 | 26.5 | 1.228 | 479 | 0 |
| `ore_ont_14375` | rooted | 21.4 | 25.8 | 1.209 | 479 | 0 |

The files whose anonymous individuals are reifications that occur in one class assertion
each classify in 0.14 to 0.31 times the base's time, since one individual stands for
each class and the EL rules take them. `ore_ont_4510`, `ore_ont_12901`, `ore_ont_14375`
and `ore_ont_9654` take 1.21 to 1.27 times as long while they take the 479 to 3,981 axioms
that the base left out, which roadmap item 1293 follows. On the 29 files with a HermiT
reference whose anonymous individuals were all they left out, the tip's taxonomy equals
HermiT's in both runs.

The same rounds with the pre-review build measured the tip faster on
the largest files. The review fixes change rooted detection, the Horn rules with
individuals and chain deferral, and they bound the scan for shared individuals and count
it in the peak memory. Against the pre-review build
they take 1.18 to 1.21 times as long on `ore_ont_10073` and `ore_ont_5481`, 88 to
90 ms then and 105 to 107 ms now, 1.29 times as long on `ore_ont_5857` by default, 242 ms
then and 312 ms now, and 1.00 to 1.10 times as long on the other files above 100 ms. The
four slower files moved from 1.18 to 1.23 times the base's time to 1.21 to 1.27. The
base's times agree between the two runs within a few percent. Every cell has the same
left-out axioms, tier and consistency in both runs, and the census and the HermiT
comparison of the reviewed build give the same result in every cell as the pre-review build.

### Allocations of the index stage

The index stage checked every axiom against OWL 2 EL with the profile checker, whose
datatype pass builds a signature that copies each class and property IRI of the axiom.
On `ore_ont_13482` on one thread that check took 81 to 88 ms of an index stage of about
320 ms on the laptop. Roadmap item 1269 answers it with a walk that allocates nothing for
an axiom that certainly breaks no rule and falls back to the full check for the rest, so
the rules and messages of the axioms left out are those of the full check. The check
then takes 16.5 ms. The item also looks up the role of an object property in a table of
role ids by its IRI, which a lookup of the whole role name hashed and compared before.

Forge ran nine rounds of three builds on one and four threads, one process per build,
file and thread count, in an order that rotates with the round, under the bench and
heavy locks with nothing else on the host. The three arms compare the base,
the zero-allocation check alone, and the tip adding the role lookup. Each cell is the
median over the rounds of each process's median classification time in ms, the index
time is that of each process's last classification, and the range is that of the nine
rounds' ratios of the tip to the base.

| Ontology | Threads | Base | Check | Tip | Tip / base | Range | Index, base | Index, tip |
|---|---:|---:|---:|---:|---:|---|---:|---:|
| `ore_ont_13482` | 1 | 999.4 | 961.4 | 898.2 | 0.871 | 0.826 to 0.992 | 345.3 | 215.7 |
| | 4 | 462.6 | 441.6 | 418.1 | 0.918 | 0.869 to 0.989 | 241.9 | 192.3 |
| ChEBI lite | 1 | 762.0 | 735.6 | 734.0 | 0.964 | 0.946 to 0.969 | 129.9 | 94.2 |
| | 4 | 295.3 | 282.9 | 281.0 | 0.956 | 0.933 to 0.963 | 84.2 | 72.9 |
| GO | 1 | 313.6 | 298.5 | 317.1 | 1.010 | 1.004 to 1.016 | 31.7 | 24.3 |
| | 4 | 107.2 | 103.1 | 106.0 | 0.988 | 0.982 to 1.003 | 24.5 | 22.2 |

Every process exited normally and each file gave one taxonomy across the builds. On the
laptop the base and the tip classified GO, ChEBI lite, the 298 ORE 2015 EL files and the
207 DL development files on one and four threads, and the 1,010 pairs that both builds
classified gave the same taxonomy, tier, flags, consistency and axioms left out, with the
same rules and messages in the same order. Axioms are left out or used in part in 242 of
those pairs. On both builds the reader refuses one DL file for an invalid IRI, and the 10
GiB cap of its scope ends the process of another. The
index stage of `ore_ont_13482` on one thread takes 0.625 of the base's time, and the
whole classification 0.871, the median of the per-round ratios, which is below 1 in every round. The medians of the two builds' times, 898.2 and 999.4 ms, divide to 0.899. Against ELK's 2,766 ms in
[Against ELK](#against-elk), which was not run again, the tip's 898 ms is 3.08 times
faster. The base itself takes 999 ms in these rounds, against 897 ms in that table. The
peak resident set of `ore_ont_13482` falls from 1,304 to 1,289 MiB, and the classifier's
own estimate does not change.

On the laptop, one pinned thread counts 8.554 billion user instructions per
classification of `ore_ont_13482` for the base, 7.446 billion for the check and 7.259
billion for the tip, and 5.332, 5.144 and 5.141 billion on GO. The tip/check index ratio
of `ore_ont_13482` stays below 1 in every forge round on both thread counts.

GO's saturation takes 262 ms on the tip against 251 ms on the base and 244 ms with the
check alone, in every round, although no saturation code changed and the tip counts
fewer instructions than the check. The saturation's worker function has the same size,
11,475 bytes, in the check and the tip and starts 48 bytes later in the tip, while the
base's is 10,848 bytes, since the inlining in the crate moved with the check's change. On `atlas`, a build of the tip that
copies the IRI at each role it finds, as the base did, ran GO at 1.058 of the check's
time and the tip at 1.057 in seven rounds, so the move comes from where the code lies
and not from the heap. Item 1288 recorded GO's 1.0% on one thread in this
historical arm. The [later layout runs](#page-aligned-hot-sections-and-four-element-list-checks)
describe its matched reruns.

Two further ideas for the index stage were not built. The negative occurrences of the whole index
took 4 ms on `ore_ont_13482` on the laptop, so a reused stack can save less than that,
and the sort and deduplication of the told subsumptions took 10 ms, of which per-key
sorts could save only part.

### Page-aligned hot sections and four-element list checks

Manual report from the `forge` runs cataloged in the
[EL code-layout record](runs/2026-11-29-el-layout-forge-59834007/record.json). All runs
used `forge` alone under both host locks inside named systemd user units, running one
`el_classify` process at a time in a 12 GiB no-swap systemd scope (`timeout 1800`) pinned
to distinct P-cores (`taskset -c 2` on one thread and `2,4,6,8` on four) under user-mode
`perf stat`. Each phase ran nine interleaved rounds in rotating arm order with `--repeat 5`
on GO and the four ORE ontologies and `--repeat 3` on ChEBI lite, reporting medians of
per-round ratios with 95% bootstrap intervals (4,000 resamples, seed 722), followed by
separate untimed `--repeat 1 --taxonomy` processes whose first 16 hex digits (64-bit
prefix) of the sorted taxonomy SHA-256 digest had to match across every arm. All binaries
were built on a single Boat worker with verified identical ELF `.comment` sections across
phases. The `phase4` binaries used `MBX_LEARNED_INCREMENTAL=false`, whereas earlier phases
(`phase1`, `phase2`, `phase2b` and `phase3`) used default `MBX_LEARNED_INCREMENTAL` and
`phase4-hist` reused the byte-identical historical baseline binaries from `phase3` alongside
`r2-cand`; matching ELF `.comment` sections verify the compiler and linker versions rather
than `MBX_LEARNED_INCREMENTAL=false` for those reused historical baselines.

Cold-code perturbations in functions that one-thread EL and Horn runs never execute moved
one-thread classification times on the clean baseline (`phase1`, 441 timed processes and 42
one-thread taxonomy checks) by up to 1.8% on GO (314.2 against 307.8 ms, user-mode
instructions 0.9995, decoded-stream-buffer misses 1.35x) and 1.2% on `ore_ont_3836`.
Aligning five hot saturation functions individually to 64 bytes (`phase2`, later reverted;
630 timed processes and 60 one-thread taxonomy checks) did not hold stability: GO ran 2.2%
slower than the baseline (314.6 against 307.6 ms, DSB misses 1.42x) and drifted to 326.9 ms
(+6.3%, DSB misses 2.03x) under cold lines added to `dl_rules::drain`. Profiling on `forge`
traced the misses to two causes: unpinned `<Out as Sink>::send` shifted modulo 4096 onto
the same 64-set DSB and L1I sets as `Run::worker::<Horn>`, and `Subs::contains` fell
through `as_chunks::<8>()` into a 19-byte scalar loop on lists of one to seven members out
of `SUBS_LIST = 12`, taking about 40% of `worker::<Horn>` cycles on GO and crossing 32- or
64-byte DSB boundaries depending on entry phase.

The kept implementation separates the EL and Horn saturation workers from the disjunctive
worker through `Rules::run_worker`, isolates `horn_rules::{sync, succ, flush}` for `Out`
through `Sink` dispatch hooks so cold `WorldSink` monomorphizations stay in ordinary
`.text`, groups the hot EL and Horn saturation functions in `.text.sparkles_sat` and the
hot index functions in `.text.sparkles_idx` on Linux, requests 4 KiB input-section
alignment on Linux x86-64 and AArch64 through `pin_page_layout()` under `sparkles-owl`'s
single codegen unit, and changes `has()` from `as_chunks::<8>()` to `as_chunks::<4>()` so
lists of four to twelve members use 128-bit SIMD checks with at most a three-element tail.
The `phase4` confirmation built the clean baseline (`r2-base`), the pre-commit candidate
working tree (`r2-cand`), and five cold-code perturbation variants with
`MBX_LEARNED_INCREMENTAL=false`: `p1` and `p3` add one or three cold `eprintln!` lines
behind an unset `SPARKLES_WC722_PERTURB` variable in `Run::worker_disj`, `q1` and `q3` add
one or three in `dl_rules::drain`, and `w1` adds three in `WorldSink::reserve_data`. The
retained release build logs bind each binary to its digest,
`MBX_LEARNED_INCREMENTAL=false`, base commit and working-tree diffstat without recording a
source-tree hash or full build-input diff, while the post-commit Boat test run
independently binds format, Clippy and `sparkles-owl` tests to the signed landing commit.
The archived `only-{p1,p3,q1,q3,w1}.patch.txt` files are regenerated `-p1` (`-U2`) unified
patches that apply cleanly with `git apply --check` against the landed `crates` tree and
produce byte-for-byte identical patched source files to the original `-p5` Boat build
diffs. Across all six candidate binaries, all 20 attributed symbols (14 in
`.text.sparkles_sat` and 6 in `.text.sparkles_idx`, with zero `WorldSink` symbols in
`.text.sparkles_sat`) kept bit-for-bit identical virtual addresses. All 504 timed processes
and 48 separate one-thread taxonomy checks (six files across eight arms, including A/A
`copy`) passed with identical 16-hex-digit sorted taxonomy SHA-256 prefixes.

| Ontology | Threads | Base, ms | Candidate, ms | Candidate / base | 95% interval | Saturation ratio (95% interval) | Total perturbation range vs candidate | Saturation perturbation range vs candidate |
|---|---:|---:|---:|---:|---|---|---|---|
| GO | 1 | 307.7 | 288.5 | 0.9383 | 0.9354 to 0.9387 | 0.9223 (0.9202 to 0.9248) | 0.9970 to 0.9989 | 0.9967 to 0.9987 |
| ChEBI lite | 1 | 770.6 | 772.7 | 1.0027 | 0.9990 to 1.0272 | 1.0010 (0.9971 to 1.0044) | 0.9961 to 0.9983 | 0.9951 to 0.9998 |
| `ore_ont_3836` | 1 | 477.6 | 472.3 | 0.9920 | 0.9868 to 0.9956 | 0.9741 (0.9693 to 0.9790) | 1.0004 to 1.0110 | 1.0010 to 1.0046 |
| `ore_ont_13482` | 1 | 959.0 | 970.0 | 1.0112 | 1.0033 to 1.0155 | 1.0229 (0.9576 to 1.0399) | 0.9936 to 1.0010 | 1.0008 to 1.0158 |
| `ore_ont_7914` | 1 | 833.6 | 833.7 | 0.9996 | 0.9983 to 1.0051 | 1.0038 (0.9996 to 1.0072) | 0.9955 to 0.9989 | 0.9928 to 0.9990 |
| `ore_ont_9855` | 1 | 938.4 | 932.9 | 0.9946 | 0.9922 to 0.9958 | 0.9943 (0.9886 to 0.9961) | 0.9961 to 1.0009 | 0.9962 to 0.9997 |
| `ore_ont_13482` | 4 | 466.3 | 464.0 | 0.9939 | 0.9726 to 1.0133 | 1.0063 (0.9496 to 1.0151) | 0.9932 to 1.0135 | 0.9911 to 1.0181 |

Against `r2-base`, GO classifies 6.2% faster with 9.4% fewer user-mode instructions
(`0.9055`) and 7.8% faster saturation (`0.9223`), `ore_ont_3836` classifies 0.8% faster
with 2.6% faster saturation (`0.9741`), and `ore_ont_9855` classifies 0.5% faster. ChEBI
lite, `ore_ont_7914` and `ore_ont_13482` on four threads stay within noise under the Intel
rule. Under all five perturbation builds including `WorldSink` (`w1`), total
classification on GO stays within 0.30% of the candidate (`0.9970 to 0.9989`), `ore_ont_9855`
within 0.39%, `ore_ont_7914` within 0.45% and ChEBI lite within 0.39%, while `ore_ont_3836`
saturation stays within 0.46% (`1.0010 to 1.0046`) and its total time moves by up to
+1.10% under `p1` (`1.0110`, interval `1.0074 to 1.0150`, final-repeat `indexMs` ratio
`0.9821`, interval `0.9814 to 0.9917`). On `ore_ont_13482` one thread, the candidate
stays within `-0.64%` to `+0.10%` across all five perturbations (`0.9936 to 1.0010`) but
runs 1.12% slower than `r2-base` (`970.0` against `959.0 ms`, interval `1.0033 to 1.0155`,
instructions `1.0000`, cycles `1.0041`, saturation `1.0229` with interval `0.9576 to 1.0399`,
index `0.9897` with interval `0.9832 to 0.9960`); this small real cost is tracked in
roadmap item 1695. An earlier `phase2b` prototype run (`sec-c4`, built before `WorldSink`
isolation and without `MBX_LEARNED_INCREMENTAL=false`, 441 timed processes and 42
one-thread taxonomy checks) measured GO at `0.9378` (interval `0.9352 to 0.9384`),
`ore_ont_3836` at `0.9822` (total perturbation `+1.2%` to `+1.4%` under `q1` and `q3` with
final-repeat `indexMs` ratios `0.9798` and `0.9818`), `ore_ont_13482` one thread at
`1.0057` (interval `0.9926 to 1.0091`, saturation `1.0195`, interval `0.9586 to 1.0279`,
total perturbation `0.9875 to 1.0006`) and `ore_ont_13482` four threads at `1.0017`
(interval `0.9815 to 1.0110`, with `q3` saturation `0.9617`, interval `0.9297 to 0.9895`,
and total perturbation `0.9820 to 0.9984`).

Historical comparisons for items 1224 and 1288 ran in `phase3` (270 timed processes and 30
separate taxonomy checks covering GO one thread, `ore_ont_9855` one thread and
`ore_ont_13482` four threads, all 16-hex-digit sorted taxonomy SHA-256 prefixes identical)
and in `phase4-hist` (81 timed processes and 9 taxonomy checks on the same three cells
with `r2-cand`, all 16-hex-digit sorted taxonomy SHA-256 prefixes identical). Because
`phase3` built its historical binaries (unpinned and 64-byte pinned variants for both
historical pairs) under default `MBX_LEARNED_INCREMENTAL` rather than
`MBX_LEARNED_INCREMENTAL=false` and `phase4-hist` reused the byte-identical unpinned
historical baselines from `phase3` alongside `r2-cand`, both historical comparisons below
carry that build-setting qualification.

* **Item 1224 (left-linear chains tip against base).** On `ore_ont_9855` one thread, the
  unpinned item 1224 tip against its unpinned base ran `932.6` against `939.7 ms`
  (`0.9923`, interval `0.9913 to 0.9968`); disabling left-linear chains with
  `SPARKLES_LINEAR_CHAINS=0` on the tip against the default tip ran `931.6` against
  `932.6 ms` (`0.9990`, interval `0.9967 to 0.9998`, nearly unchanged user-mode cycles
  `1.0000` and instructions `0.9999`, and `0.9912` with interval `0.9909 to 0.9935`
  against the unpinned base); the 64-byte pinned tip against the pinned base ran `938.3`
  against `943.9 ms` (`0.9941`, interval `0.9900 to 0.9953`, saturation `0.9944`, interval
  `0.9897 to 0.9962`). Against the reused unpinned base, `sec-c4` ran `931.5` against
  `939.7 ms` (`0.9914`, interval `0.9897 to 0.9927`) and `r2-cand` ran `931.6` against
  `939.3 ms` (`0.9925`, interval `0.9907 to 0.9936`, saturation `0.9927`, interval
  `0.9914 to 0.9931`). On `ore_ont_13482` four threads, the unpinned tip against its
  unpinned base was inconclusive under the Intel rule at `425.4` against `425.2 ms`
  (`1.0033`, interval `0.9894 to 1.0123`, saturation `167.8` against `164.7 ms`, `1.0196`,
  interval `0.9844 to 1.0246`); disabling chains on the tip against the default tip ran
  `433.6` against `425.4 ms` (`1.0193`, interval `0.9873 to 1.0297`, nearly unchanged
  user-mode cycles `0.9992` and instructions `0.9998`, and `1.0223` with interval
  `0.9907 to 1.0296` against the unpinned base); the 64-byte pinned tip against the pinned
  base ran `418.0` against `426.7 ms` (`0.9810`, interval `0.9650 to 1.0023`, saturation
  `0.9894`, interval `0.9250 to 1.0290`). Those `phase3` intervals crossing `1.0` under
  default `MBX_LEARNED_INCREMENTAL` show a failure to reproduce the original slowdown in
  those builds rather than proof that the chains introduced no slowdown or that the shipped
  layout recovers four threads. Against the reused unpinned item 1224 base on
  `ore_ont_13482` four threads, the current tree runs slower: `449.8` against `425.2 ms`
  (`1.0565`, interval `1.0369 to 1.0739`, saturation `1.0872`, interval `1.0517 to 1.1411`,
  instructions `0.9457`, cycles `0.9569`) for `sec-c4` in `phase3` and `461.0` against
  `445.7 ms` (`1.0339`, interval `1.0237 to 1.0580`, saturation `1.0086`, interval
  `0.9624 to 1.0358`, instructions `0.9456`, cycles `0.9610`) for `r2-cand` in
  `phase4-hist`, whereas `phase3` measured the unpinned item 1269 tip at `372.7 ms`
  (`0.8815` against the unpinned item 1224 base) and `phase2b` and `phase4` measured
  `sec-c4` (`1.0017`, interval `0.9815 to 1.0110`) and `r2-cand` (`0.9939`, interval
  `0.9726 to 1.0133`) flat against `r2-base`. Because no same-run comparison between the
  item 1269 tip and `r2-base` was measured and the historical baselines did not use
  `MBX_LEARNED_INCREMENTAL=false`, item 1224 remains open for its four-thread
  `ore_ont_13482` closure criterion and matched-build attribution across the intervening
  commits, while item 1695 tracks `ore_ont_13482`'s one-thread layout cost under item 722.
* **Item 1288 (index-allocations tip against base on GO one thread).** In `phase3` (under
  default `MBX_LEARNED_INCREMENTAL`), the unpinned pair reproduced the regression (`306.8`
  against `302.9 ms`, `1.0125`, interval `1.0065 to 1.0166`, saturation `1.0453`, interval
  `1.0377 to 1.0549`, DSB misses `1.43x`), 64-byte layout pinning eliminated it (`294.5`
  against `301.9 ms`, `0.9752`, interval `0.9723 to 0.9767`, saturation `1.0012`, interval
  `1.0006 to 1.0022`), and `sec-c4` ran at `288.7 ms` (`0.9525` against the unpinned base,
  interval `0.9477 to 0.9547`). In `phase4-hist`, `r2-cand` ran at `288.3` against the
  reused unpinned base at `303.5 ms` (`0.9506`, interval `0.9470 to 0.9527`, saturation
  `0.9496`, interval `0.9470 to 0.9505`, instructions `0.9104`, cycles `0.9507`),
  qualified by the reused base's default `MBX_LEARNED_INCREMENTAL` build; the matched
  `MBX_LEARNED_INCREMENTAL=false` `phase4` comparison of `r2-cand` against `r2-base`
  independently measures GO one thread at `288.5` against `307.7 ms` (`0.9383`, interval
  `0.9354 to 0.9387`, `9.4%` fewer user-mode instructions).

### Default marker repair and side-table state (items 1231 and 1247)

Manual report from the generated-corpus runs on a Boat worker, cataloged in the
[marker-default and side-table record](runs/2026-11-28-dl-marker-default-boat-4d50167b/record.json).
The corpus arms ran on two patched measurement builds (`flip` and `m1247`, corresponding to
the pre-test-pin and pre-formatting trees for items 1231 and 1247). Both builds were compared
against the previous default (repair off, decline check on) and against both repair and
decline off. The later landed revision updates slot-admission locking, `OnceLock::set`
race cleanup, the post-saturation `live_record_bytes` recount, tests and documentation, and
passed the targeted `sparkles-owl` (1,586 tests) and `handles::ontology` (214 tests) suites
on the same Boat worker without re-running the generated corpus.

The corpus covers 33 generated sets holding 18,916 input files, of which 18,870 have a
usable HermiT 1.4.5 reference. Each file ran in two configurations: one thread with the
cautious strategy (`1c`) and four threads requested with the eager strategy (`4e`), where
the default fixed rooted steps saturate on one worker. The parser rejects the same 690
files in `fz` and `gen` in both configurations across every arm (1,380 rows), leaving
36,360 usable rows (18,180 per configuration).

- **Claims and HermiT agreement (item 1231).** The new default claims 34,810 rows against
  32,674 for the previous default (losing 3 claims, all to the rooted work bound) and
  reduces HermiT disagreements from 1,456 with both repair and decline off to the 2 rows of
  `s2-g2-150` common to every setting, losing 9 claims against the both-off arm (6 in item
  1251's family).
- **Work and peak estimated memory against the both-off arm.** Over common claims against
  repair and decline both off, the new default derives 6.9% more conclusions overall (3 to
  13% on the larger sets, 1.61 times on `av`, 1.96 times on the order-of-arrival fixtures
  and 34.6 times on item 1251's family) and uses 4.9% more peak estimated memory overall
  (2.1 to 4.8% on the larger sets, 1.20 times on `av`, 1.26 times on the fixtures and 4.4
  times on item 1251's family). Because the previous default runs the decline check, peak
  estimated memory against the previous default differs: on `g6` (4,000 common claims) the
  new default uses 1.0396 times the both-off peak and 0.9904 times the previous default's
  peak, and on `p3` (2,400 common claims) the ratios are 1.0349 and 0.9897.
- **Side-table state parity and memory (item 1247).** Across all 36,360 usable rows in all
  three arms (new default, previous default and both off), the patched `m1247` side-table
  build matches the patched `flip` build on claims, HermiT agreement and completeness, and
  matches derived conclusion counts apart from one `p3` row (`p201109.ofn` in `4e`, 46 on
  patched `flip` against 47 on patched `m1247`). Peak
  estimated memory with repair off drops by multiples of 8 bytes (at most 1,488 bytes) and
  with repair on rises by a median of 0.03% (at most 512 bytes for the table and its slots).
- **Concurrent four-worker correctness and open Intel timing.** Separate repeated runs with
  `--no-dl-steps` on four threads, which saturate with four concurrent workers sharing the
  side table, on six sets (`av`, `ps`, fixtures and three others) and `Classifier` runs on
  nine sets produced zero HermiT disagreements. Same-host Intel wall-clock timing of the
  shared side-table mutex on four concurrent workers remains open for `atlas` alongside the
  unified rooted-DL benchmark sweep of item 823.

### Incremental EL normalization (item 1254)

Manual report from two A/Bs on a Boat worker, cataloged in the
[incremental normalization record](runs/2026-11-28-el-incr-norm-boat/record.json). In the
first run the base binary was built from the baseline commit, and the tip binary from a
pre-commit working state of the item's branch that the record identifies by digest. The
second run built the baseline and the follow-up commit holding the item's later fixes from
clean checkouts. Boat timings are approximate, and an `atlas` A/B is open under roadmap
item 1365.

The input is a synthetic EL ontology of 52,668 axioms and 20,000 classes. Each process made
10 edits with seed 7 and checked every kept run against a fresh classifier, and all 24
processes passed that check. Three rounds ran the arms in the order base, tip, tip, base
with one and four threads.

| Threads | Kept edit, base | Kept edit, tip | Kept index stage, base | Kept index stage, tip |
|---:|---:|---:|---:|---:|
| 1 | 25.4 ms | 17.5 ms | 15.6 ms | 6.4 ms |
| 4 | 18.6 ms | 12.4 ms | 12.2 ms | 5.5 ms |

The table holds the first run. Its kept edit took 0.63 to 0.70 of the base's time in
every round. The kept state added 1,075,489 bytes to the kept memory, 2.6% with one thread
and 2.4% with four, and with four threads the kept peak fell from 71.8 to 69.7 MB. In 24
further runs of each arm, the first edit after a run without kept axioms rose from 33.1 to
42.6 ms, and the second edit fell from 31.8 to 20.6 ms. A fresh classifier run beside the
kept one took 1.05 to 1.06 of the base's time with one thread and between 0.92 and 1.04 with
four.

The worker ran slower during the second run, whose base took 37.9 ms for a kept edit with
one thread against 25.4 ms in the first. On the follow-up build the kept edit took 0.60 to 0.82 of
the base's time with one thread and 0.65 to 0.71 with four, and the kept index stage fell
from 22.4 to 8.9 ms with one thread and from 18.3 to 8.5 ms with four. The kept state added
1,075,505 bytes. A fresh classifier run took between 0.97 and 1.23 of the base's time with
one thread, and with four it took more than the base's time in every round, from 1.004 to
1.29. Both runs leave the `atlas` check of item 1365 open.

### Incremental EL index and assertion edits (item 1365)

Manual report from three A/Bs on a Boat worker, cataloged in the
[incremental index record](runs/2026-11-29-el-incr-index-boat/record.json). The Stage 1
run compared the baseline against the Stage 1 tip over the 52,668-axiom synthetic EL
ontology of item 1254. The Stage 2b and 2e runs built the Stage 2b/2e working tree and ran
both the 52,668-axiom ontology and a second file that adds 5,000 named individuals, 5,000
class assertions and 3,000 object property assertions over a role without a range. Boat
timings are approximate, and the `atlas` check of a fresh run beside a kept classifier
stays open under roadmap item 1365.

Each process made 10 edits with seed 7 and checked every kept run against a fresh
classifier, and all 24 processes in each run passed that check with 20 of 20 kept runs
incremental. Three rounds ran the arms in the order base, tip, tip, base with one and four
threads.

| Run | Threads | Kept edit, base | Kept edit, tip | Kept index stage, base | Kept index stage, tip |
|---|---:|---:|---:|---:|---:|
| Stage 1 (TBox) | 1 | 18.1 ms | 16.6 ms | 6.6 ms | 5.4 ms |
| Stage 1 (TBox) | 4 | 12.9 ms | 10.8 ms | 5.8 ms | 3.7 ms |
| Stage 2b/2e (TBox) | 1 | 26.9 ms | 22.2 ms | 10.7 ms | 6.1 ms |
| Stage 2b/2e (TBox) | 4 | 19.0 ms | 18.2 ms | 9.0 ms | 6.9 ms |
| Stage 2b/2e (ABox) | 1 | 50.5 ms | 22.5 ms | 33.2 ms | 13.9 ms |
| Stage 2b/2e (ABox) | 4 | 56.5 ms | 20.3 ms | 31.2 ms | 12.7 ms |

In the Stage 1 run, the kept edit took 0.83 to 0.96 of the base's time per
round with one thread and 0.81 to 0.85 with four. Kept memory grew by 258,099 bytes,
0.60% with one thread and 0.56% with four, and a fresh classifier run beside the kept one
took 0.90 to 1.05 of the base's time.

The worker ran slower during the Stage 2b/2e session. On the ontology without assertions,
the kept edit took 0.67 to 0.89 of the base's time per round with one thread and 0.87 to
0.98 with four, and a fresh run took 0.72 to 0.96 and 0.98 to 1.09. On the ontology with
8,000 assertions, assertion edits took 0.38 to 0.53 of the base's time per round with one
thread and 0.31 to 0.44 with four, kept memory grew by 364,620 bytes (0.78% with one
thread and 0.72% with four), and a fresh run beside the kept classifier took 1.03 to 1.30
of the base's time with one thread, above it in every round, and 0.82 to 1.13 with four.
That one-thread fresh-run reading is recorded in roadmap item 1365 for the `atlas` check.

## Run environment and provenance

The table below preserves the execution host, Boat worker identifier, build toolchain, source commits, trees, input and binary digests and retained run records for every measurement section in this report.

| Run / Section | Host | Build / Commit | Inputs & Digests | Record |
|---|---|---|---|---|
| [ORE 2015 DL held-out & final set](#ore-2015-dl-held-out-and-final-set-item-603-phase-8) | Boat `bx_azx7qhs7` | Commit `d8c62b2128351aae5e5363701121db32e8208ed8`; EL Batch 87 baseline `bf77c294077ca308778f16b97657e3d8ec8194a7` | `ore2015_sample.zip` SHA-256 `775064eb6dfee404d8f0b0e8500974eb420006b656f5cf413e05a9b33c2252e7`; release `el_classify` SHA-256 `69ff52941e13041363a17ef68a26e12475ad450323ebd085700f47e56d750cdc` | Working sweep ([F24 outcome](../../specs/F24-owl-classification/SPEC.md#outcome)) |
| [Horn bounds on ORE 2015 DL](#horn-bounds-on-the-ore-2015-dl-held-out-and-final-set) | Sparkles on `forge` and Konclude on `atlas` (Intel Core i5-13500, `/home/kclejeune/lanes/.heavy.lock`) | Release `el_classify`, `crates` tree `92d82d78e30d65a47a6f291ee909ca1934b3b090`, Rust 1.99.1, Boxington 2.0.1; Konclude 0.7.0-1138 | 384 files of `ore2015_sample.zip`; sweep binary SHA-256 `2cee007ab94267695d64b99c8f98d2483dc0a60f5911d9e93024d823772ac624`; input digests in the record | [record.json](runs/2026-12-09-horn-bounds-konclude-atlas/record.json), [compare.jsonl](runs/2026-12-09-horn-bounds-konclude-atlas/compare.jsonl) |
| [Assigned picks on ORE 2015 DL](#horn-bounds-on-the-ore-2015-dl-held-out-and-final-set) | Sparkles on `forge` and Konclude on `atlas` (Intel Core i5-13500, `/home/kclejeune/lanes/.heavy.lock`) | Release `el_classify`, `crates` tree `721ba6879d9559d9baf96a8cf0453e4a1e0c3e17`, Rust 1.99.1, Boxington 2.0.1; Konclude 0.7.0-1138 | 384 files of `ore2015_sample.zip`; sweep binary SHA-256 `ca192c4dd6e68480d0f0d7efb24459d4a5af9261f6ad2b691a293c0f4deb1216`; input digests in the record | [record.json](runs/2026-12-09-assigned-bounds-konclude-atlas/record.json), [compare.jsonl](runs/2026-12-09-assigned-bounds-konclude-atlas/compare.jsonl) |
| [Constructs outside the datatype checker on ORE 2015 DL](#constructs-outside-the-datatype-checker-and-named-data-values-on-the-ore-2015-dl-set) | Sparkles on `forge` and Konclude on `atlas` (Intel Core i5-13500, `/home/kclejeune/lanes/.heavy.lock`) | Release `el_classify`, `crates` tree in the record, Rust 1.99.1, Boxington 2.0.1; Konclude 0.7.0-1138 | 384 files of `ore2015_sample.zip`; binary and input digests in the record | [record.json](runs/2026-12-09-shape-bounds-forge/record.json), [compare.jsonl](runs/2026-12-09-shape-bounds-forge/compare.jsonl) |
| [Incremental native DL (Boat)](#incremental-native-dl-classification) | Boat `bx_z8s55a5v` (AMD Ryzen 9 9950X, 8 vCPU, Linux 6.8.0-117-generic) | Release `incremental_classify`, `crates` tree `325f4dfd273678cf44ab045513cb090cd0430ef1`, Rust 1.99.1, Boxington 1.29.1 | `horn_indiv_keys_univ_data.ofn` SHA-256 `0deb95d3a081060f85933e0eb64b691a4de485bb5165025d135c85ad54c52836`; `counting_alchiq.ofn` SHA-256 `16998d75cc05183c298a45576dcda1d0826707e8ba5480edc1c9c3d4b624ec48`; `tierd_data_disj.ofn` SHA-256 `e8248fb5623b2d0c71b2e35ce8e58712f5318e31cbb997cfd8dd9c0f2ad102d4` | Boat development run (item 753) |
| [Incremental native DL (Atlas)](#atlas-confirmation) | `atlas` (Intel Core i5-13500, 1 or 4 P-cores, both host locks) | Release `incremental_classify` (pinned in run record) | Same three generated workloads (`--edits 10 --seed 7 --check`) | [record.json](runs/2026-11-30-incremental-dl-atlas-65308d5e/record.json) |
| [Incremental EL against ELK](#incremental-classification-against-elk-item-793) | Parity: `stanley` (`0:80`) and `atlas` (`80:300`); timing: `atlas` (Intel Core i5-13500, `/home/kclejeune/lanes/.heavy.lock` and `/home/kclejeune/lanes/.bench.lock`, 12 GiB scope) | Commit `1c2b1bd0`, tree `39be3230`; ELK 0.6.0 (OWL API 5.1.20, Temurin 17.0.20+8, 4 GiB heap) | 300-case edit roster (298 ORE 2015 EL, GO `2026-07-26`, ChEBI lite 256); root and per-case SHA-256 manifests | [record.json](runs/2026-12-01-incremental-elk-atlas-1c2b1bd0/record.json) |
| [Rooted classification by default (Boat)](#rooted-classification-by-default) | Boat `bx_azx7qhs7` (8 vCPU, 15 GiB RAM) | Release `el_classify`, commit `65d0e0e2` (tree `4ea2de5d`), Rust 1.99.1, Boxington | ORE 2015 DL dev (207 files), ORE EL (298), `go.ofn`, `chebi_lite.ofn`, 3,040 `dl603` cases (seed `8232026`) | [ore-dev-hermit](runs/item-823-rooted-default/ore-dev-hermit-summary.json), [gen3000](runs/item-823-rooted-default/gen3000-report.json), [el-parity](runs/item-823-rooted-default/el-parity-boat-timing.json) |
| [Rooted default EL timing (Atlas)](#rooted-classification-by-default) | `atlas` (13th Gen Intel Core i5-13500, `.heavy.lock` and `.bench.lock`); built on `wally` | Release `el_classify`, commit `fdf32b0b` (`crates` tree `177b8307`), `rustc 1.99.1`, `mbx 1.29.1`, `clang 21.1.8`, `MBX_LEARNED_INCREMENTAL=false` | Binary SHA-256 `89c2f0f74ecdf4e06b0cf242be61f3104aa4ec96685995ae78baeaa9417a9725`; `go.ofn`, `chebi_lite.ofn`, six largest `ore-el` files | [intel-el-atlas-r3.json](runs/item-823-rooted-default/intel-el-atlas-r3.json) |
| [Per-holder witness inequalities](#per-holder-witness-inequalities-beside-counted-loops) | Boat `bx_6924hp6p` | Release `el_classify`, base `95d9de31` vs `9c8fb439`, Rust 1.99.1, Boxington 1.29.1 | 640 `dl603` fixtures, five ORE 2015 DL dev files, HermiT 1.4.5.519 | Working Boat census (items 1555, 1607) |
| [Counting by default](#counting-by-default-on-ore-2015-dl-development-files) | Boat `bx_4xarzecx` | Release `el_classify`, base `e45808db` vs item 896 `da4062d4` (and follow-up commit), Rust 1.99.1, Boxington 1.29.1 | 207 ORE 2015 DL dev files, 3,868 fixtures, Konclude 0.7.0 | Working Boat screen (item 896) |
| [Data attempts in counting classification](#data-attempts-in-counting-classification) | Boat `bx_ddthxzdc` (8 vCPU, 15 GiB RAM) | Release `el_classify`, base `9390dcc5` vs interim `tip1` and signed `da792f32`, Rust 1.99.1, Boxington 1.29.1 | 207 ORE 2015 DL dev files, Kepler16b closure and 13 probes, HermiT 1.4.5.519 | Working Boat sweep (item 1386) |
| [Kept classification with assertions](#kept-classification-with-assertions) | Boat `bx_z8s55a5v` (AMD Ryzen 9 9950X, Linux 6.8.0-117-generic) | Release `kept_assertions_bench`, `crates` tree `d0ce0022f087e56993462ac3054344ec8aec0af9`, Rust 1.99.1, Boxington 1.29.1 | `bench_abox.ofn` SHA-256 `f2a5f4566b580f0cffdcd8efc66883074ae8ef2f53dbc27fec2e35c621dcae2b` (60,668 axioms, 112,665 triples) | Working Boat sweep (item 590) |
| [Rooted maximal literal selection](#rooted-maximal-literal-selection) | Boat `bx_pndjna7a` | Release `el_classify`, base `bbec62eb2`, selector source blob `9801bb39`, Rust 1.99.1, Boxington 1.29.1 | 15 generated disjunction ontologies and 5 rooted fixtures | Working Boat run (item 1524) |
| [Rooted work on part022 p01 and C4](#rooted-work-on-part022-p01-and-c4) | Boat `bx_z8s55a5v` | Release classifier, commit `248f4bc9` | Generated `part022 p01` and `C4`, HermiT 1.4.5 | Retained paired runs |
| [Rooted at-most agreement](#rooted-at-most-agreement) | Boat `bx_9cw43z44` | Release classifier, baseline `05e2278e` vs ground-counting build | 6,000 generated ontologies (3,000 at-most, 3,000 qualified at-most), HermiT 1.4.5.519 | [record.json](runs/2026-11-28-rooted-atmost-boat/record.json), [agreement.tar.gz](runs/2026-11-28-rooted-atmost-boat/agreement.tar.gz) |
| [Repeated counting products](#repeated-counting-products) | Boat `bx_ddthxzdc` (primary), Boat `bx_7ghn4kdv` (r1 and r2) | Base `a599af6a` (prior baseline `05e2278e`), item 1232 `9d7d4a85`, r1 polling build `ae227098` | At-most sets, gate corpora, HermiT 1.4.5.519 | [record.json](runs/2026-11-28-counting-products-boat/record.json), [r1](runs/2026-11-28-counting-products-r1-boat/record.json), [r2](runs/2026-11-28-counting-products-r2-boat/record.json) |
| [Recovered bounds after repaired selection](#recovered-bounds-after-repaired-selection) | Boat `bx_z8s55a5v` | Baseline `a599af6a` vs recovered build, Rust 1.99.1, Boxington 1.29.1 | `s2-g2-011`, premerged `shoi-022`, HermiT | Working Boat run (item 1220) |
| [Pre-derivation subsumption pruning](#pre-derivation-subsumption-pruning-in-rooted-runs) | Boat `bx_dc4ft2az` | Release `el_classify`, base `99691a71` vs commit `e807f626` (`crates` tree `9e0f1b92`), Rust 1.99.1, Boxington 1.29.1 | `s1-g1-112`, `gen` (450), `shoi` (50), `dl1061` (76), ORE 2015 DL dev (206), GO, ChEBI lite, HermiT 1.4.5.519 | Working Boat census (item 1435; raw logs unarchived) |
| [Universal-property cases](#universal-property-cases-in-rooted-classification) | Boat `bx_7ghn4kdv` (initial); Boat `bx_eedvgwb6` (item 1500, 8 vCPU, 15 GiB RAM) | Initial base `dcdf4726`; item 1500 base `99691a71` vs candidate `crates` tree `dd11a426`, Rust 1.99.1, Boxington 1.29.1 | 36 item 805 inputs, 612 public suite files (`s2-g2-150` raw taxonomy `sha256:2547d48c`), HermiT 1.4.5.519 | [record.json](runs/2026-11-29-universal-probes-boat/record.json) |
| [Universal holder lookup](#universal-holder-lookup-on-ore-2015-dl-development-files) | Boat `bx_6924hp6p` | Baseline `a5dfb7c4aa`, Rust 1.99.1, Boxington 1.29.1 | 22 selected ORE 2015 DL dev files | Working Boat census |
| [Rooted equality pruning](#rooted-equality-pruning-on-ore-2015-dl-development-files) | Boat `bx_z8s55a5v` | Release `el_classify` at `ac994f489`; `el_classify_ablated` (`ac994f489` + `dl_eq.rs` patch `42fdb775b`); Rust 1.99.1, Boxington 1.29.1 | 12 historical bound cases (from `b47b582b` census), 6 top-property files (original & ablated), 3 controls, `ore_ont_7192`, HermiT 1.4.5.519 | Working Boat census |
| [Rooted redundancy elision (ordinary)](#rooted-redundancy-elision-and-pure-top-universals-on-development-files) | Boat `bx_pf8y6tj5` | Base `99691a71` (`crates` tree `f71487c9`), change `53a8692b` (`a2dea22e`), re-check tree `c6e0dea3`, Rust 1.99.1, Boxington 1.29.1 | 28 inputs (12 from `b47b582b` census, 6 original + 6 ablated top-property, 3 controls, `ore_ont_15803`), HermiT 1.4.5.519 | Working Boat census (item 1284) |
| [Rooted redundancy elision (diagnostic)](#rooted-redundancy-elision-and-pure-top-universals-on-development-files) | Boat `bx_pf8y6tj5` | Base `99691a71` (patched tree `1c802eb6`, binary SHA-256 `2dc4f331`) vs change `6a1b4338` (patched `bfabf830`, binary SHA-256 `ec6d6fbc`) | Unified `LANE_PRE1286=1` patch SHA-256 `769cd355` on `crates/sparkles-owl/src/classify/mod.rs` | Working Boat diagnostic (item 1284) |
| [Factored object keys](#factored-object-keys-in-rooted-classification) | Boat `bx_6924hp6p` | Base `dcdf472673` vs prototype tree `8504c01e` | Generated sparse and paired key families, 50 `shoi`, 9 `dl1061`, ORE 2015 DL dev controls, HermiT 1.4.5.519 | Working Boat run (item 1522) |
| [Rooted equality partner lookup](#rooted-equality-partner-lookup) | Boat `bx_ddthxzdc` | Release `el_classify`, base `dcdf4726` vs item 1521 `crates` tree `0f8af1e6` (before rebase onto `dca00f03`), Rust 1.99.1, Boxington 1.29.1 | 5 ORE 2015 DL dev files, `shoi`/`sroiq`/`horn-sroiq`/nominal/item 1061 fixtures (167 inputs) | Working Boat census (item 1521) |
| [Anchored conditional contradictions](#anchored-conditional-contradictions-on-ore-2015-dl-development-files) | Boat `bx_her43qgt` | Census: release test build matching commit `bc8f62b6`; timings: base `bbec62eb2` vs same-source switch build; Rust 1.99.1, Boxington 1.29.1 | ORE 2015 DL dev (206 files) | Working Boat census (item 1525) |
| [Object-key encoding per key](#object-key-encoding-per-key) | Boat `bx_azx7qhs7` | Base `e45808db` vs item 1545 tip | 95 generated key ontologies, 50 `shoi`, 9 `dl1061`, 12 ORE dev controls, `ore_ont_15803`, HermiT 1.4.5.519 | Working Boat run (item 1545) |
| [Kept classification reload after a restart](#kept-classification-reload-after-a-restart) | `atlas` (13th Gen Intel Core i5-13500, 20 threads, 15,614 MiB RAM, Linux 7.3.3, 13 GiB scope, no swap) | `kept_restart_bench`, `crates/` tree `1900f74c`, binary SHA-256 `8a124ed0...`, `rustc 1.99.1`, `mbx 1.29.1` | Gene Ontology release `2026-07-26` (`go.ofn`), ChEBI lite 256 (`chebi_lite.ofn`), synthetic 370,001-class SNOMED-scale EL | [record.json](runs/2026-11-29-kept-restart-atlas-1900f74c/record.json) |
| [Agreement](#agreement) | `forge`, `atlas` and laptop (12 GiB cap) | Commits `80644aec`, `aa0a41a6`, `65a7591d`, `790cffae`, `c9b6ebff`; ELK 0.6.0, HermiT 1.4.5.519, Konclude 0.7.0-1138, Whelk 1.2.1 | GO release `2026-07-26`, ChEBI lite 256, 298 ORE 2015 EL, 400 `el587` fixtures (seed 587) | [agreement](runs/2026-11-02-reasoners-agreement-91a7b160/record.json), [ORE ELK](runs/2026-11-02-ore-elk-agreement-aa0a41a6/record.json), [HermiT](runs/2026-11-02-hermit-agreement-aa0a41a6/record.json), [item 587](runs/2026-11-03-el-complete-agreement-c4df06fe/record.json) |
| [ROBOT workflows & Materialize](#robot-workflows) | `forge` and laptop (scale check only) | ROBOT 1.9.11 (bundled ELK 0.6.0, 8 GiB heap) vs `sparkles ontology` | GO release `2026-07-26` and ChEBI lite 256 RDF/XML and OFN | [robot-commands](runs/2026-11-03-robot-commands-forge-71fcf893/record.json), [materialize](runs/2026-11-03-materialize-forge-81851812/record.json), [reasoners](runs/2026-11-03-reasoners-forge-ea96e8f5/record.json) |
| [File classification](#file-classification) | `forge` and `atlas` | Store path `c9b6ebff` vs file path `62704d5b`; parallel taxonomy `e196d28b` | GO, ChEBI lite, 298 ORE EL (904 syntax/error parity files) | [record.json](runs/2026-11-03-file-classification-forge-62704d5b/record.json) |
| [Reference reasoners & Against ELK](#the-reference-reasoners-on-the-benchmark-host) | `forge` (bench lock) | Scaling `65a7591d` vs `790cffae`; earlier `80644aec`, `8e73284a`, `aa0a41a6`; ELK 0.6.0, Konclude 0.7.0-1138, Whelk 1.2.1, HermiT 1.4.5.519 | GO `2026-07-26`, ChEBI lite 256, largest ORE 2015 EL ontologies | [el-scaling](runs/2026-11-03-el-scaling-forge-65a7591d/record.json), [reasoners](runs/2026-11-03-reasoners-forge-ea96e8f5/record.json), [el-speed](runs/2026-11-03-el-speed-forge-80644aec/record.json), [go-chebi](runs/2026-11-02-go-chebi-forge-8e73284a/record.json), [elk](runs/2026-11-02-elk-forge-aa0a41a6/record.json) |
| [Classification time and memory](#classification-time-and-memory) | `forge` (bench and heavy locks); Namespace 4T (`--heap`) | Heap-counted `82d64aed`; item 587 `c9b6ebff` vs `c4df06fe`; item 693 Horn `17d04145` vs `320d4708` | GO, ChEBI lite, ORE 2015 EL and DL Uberon files | [el-complete](runs/2026-11-03-el-complete-forge-c4df06fe/record.json), [horn-cost](runs/2026-11-03-horn-cost-forge-320d4708/record.json), [horn-603](runs/2026-11-03-horn-forge-8966216c/record.json) |
| [Horn rules with individuals & vs Konclude](#the-horn-rules-with-individuals) | `atlas` (13 GiB scope, benchmark and heavy locks) | Item 692 A/B; Konclude comparison `a599af6a` vs Konclude 0.7.0-1138; matched HermiT 1.4.5.519 (`-Xms1g -Xmx10g`) | 47 ORE 2015 DL Horn-with-individuals files, 300 generated Horn cases (seed 692) | [horn-individuals](runs/2026-11-10-horn-individuals-atlas-0f944b5c/record.json), [horn-konclude](runs/2026-11-28-horn-konclude-atlas-a599af6a/record.json), [horn-hermit](runs/2026-12-07-horn-hermit-atlas/record.json) |
| [Code layout](#code-layout) | `forge` (gate and screen) and `atlas` (instructions and compile times) | Base `aa1b4502` (4 CGUs) vs `f93ad3cb` (1 CGU); reference builds `3acec7c2` and `3bc10115` | GO, ChEBI lite, `ore_ont_3836`, `ore_ont_13482`, 12 small ORE DL files | [record.json](runs/2026-11-04-el-layout-forge-f93ad3cb/record.json) |
| [Cold runs of small files & Saturation memory](#cold-runs-of-small-files) | `forge` (small files), `atlas` (`ore_ont_8737`, 13 GiB scope) | Base `ddfd453a` vs initial candidate `6b4c8e87` and final commit `47c13a51` | 12 small ORE 2015 DL files, GO, ChEBI lite, `ore_ont_3836`, `ore_ont_13482`, `ore_ont_8737` | [record.json](runs/2026-11-04-el-small-files-forge-47c13a51/record.json) |
| [Helper starts, one-thread congestion & layout](#helper-starts-one-thread-congestion-and-layout) | `atlas` (no swap, pinned P-cores) | Base `dbac7667`, candidate `5dca16bd`, earlier candidate `70a5234c` | 12 small ORE DL files, GO, ChEBI lite, `ore_ont_3836`, `ore_ont_13482`, `ore_ont_7914`, `ore_ont_8737` | [record.json](runs/2026-11-10-el-cost-atlas-5dca16bd/record.json) |
| [Link products in runs](#link-products-in-runs) | `atlas` (13 GiB scope, no swap) | Base `321508fe`, `a` (`181e9c95`), `b` (`fb894c98`), landed `b3` (`bd924609`) | `ore_ont_8737`, GO, ChEBI lite, `ore_ont_3836`, `ore_ont_13482`, Konclude 0.7.0-1138 | [record.json](runs/2026-11-10-el-threads-atlas-bd924609/record.json) |
| [One copy of each run](#one-copy-of-each-run) | `atlas` (13 GiB scope, no swap) | Base `3a1b9b04`, candidate `1da472f2`, reverted table `79b0c707` | `ore_ont_8737`, GO, ChEBI lite, `ore_ont_3836`, `ore_ont_13482` | [record.json](runs/2026-11-14-el-messages-atlas-1da472f2/record.json) |
| [Symmetric transitive properties](#symmetric-transitive-properties-with-the-horn-rules) | `atlas` | Item 962 build vs base; reviewed build `2fb430aa` (GO/ChEBI 6 rounds) | `ore_ont_8737`, `ore_ont_16744`, GO, ChEBI lite, ORE 2015 DL dev | [record.json](runs/2026-11-14-horn-symmetric-atlas-78010ca4/record.json) |
| [Dominated successors and least unions](#dominated-successors-and-least-unions) | `atlas` and laptop (parity sweep) | Base `a22f6a35` vs items 710/969 `a370d073`; parity baseline `efca1c26` | Generated `g04281`/`g15813`, GO, ChEBI lite, ORE 2015 EL/DL | [record.json](runs/2026-11-15-horn-dominance-atlas-a370d073/record.json) |
| [Bound on the disjunctive attempt](#a-bound-on-the-disjunctive-attempt) | `atlas`, `wally` (Intel Core i7-12800H), laptop | Base `a370d073` vs item 990 build | 12 ORE DL dev files, Uberon files, `ore_ont_3215`, ORE EL/DL | [record.json](runs/2026-11-15-disjunctive-bound-atlas-0decd1de/record.json) |
| [Conjunctions that hold an individual](#conjunctions-that-hold-an-individual) | `atlas` and laptop | Base `e2709fb7` vs item 869 `3d2d4032` | Assertion-heavy ORE DL files, anonymous-individual files, Uberon, GO, ChEBI lite | [record.json](runs/2026-11-16-horn-nominal-successors-atlas-3d2d4032/record.json) |
| [Assertions under a range](#assertions-under-a-range) | `atlas` and laptop | Base `7506edf5` vs items 1025/1026 `c748d5d5`; item 1025 alone `07820015`; pre-item-869 `be684ce5` | Assertion-heavy ORE DL files, 7 changed dev files, Uberon, GO, ChEBI lite | [record.json](runs/2026-11-17-horn-range-successors-atlas-c748d5d5/record.json) |
| [Reduced automata of the Horn rules](#reduced-automata-of-the-horn-rules) | `forge` and laptop | Base `7e272f4d` vs reductions `7d064abd` (levels 0, 2, 3) | GO, ChEBI lite, 15 ORE 2015 DL dev files | [record.json](runs/2026-11-17-horn-automata-forge-7d064abd/record.json) |
| [Guarded Horn rules & Default Uberon attempt](#guarded-horn-rules-with-individuals) | `atlas` (built on `stanley`, Rust 1.99.1; Uberon control built on `wally`) | Guarded Horn `8b311a59` vs `48344bca`; correctness & witness diagnostic `c1619c37`; Uberon control `eda22fce` vs `48344bca` | Assertion-heavy ORE DL files, GO, Uberon, 906 + 369 + 968 witness/generated cases | [guarded Horn](runs/sha256-e22cec10d3b9a13e2f28b723963b8eb98bf9a99d88e2b0e114f6c22aebe0b548/record.json), [witness](runs/sha256-5573f8d9ac3c19caf3a624027fa9dfa37fa574fe58ddb0f6aa7134e7f6b37859/record.json) |
| [Realness in the Horn rules](#realness-in-the-horn-rules-with-individuals) | Boat `bx_zx96ejd8` (8 vCPU AMD EPYC, 16 GB RAM) | Base `e45808db`, pre-fix `9d15a0b5`, initial candidate `86223126`, final `1d82d008`, Rust 1.99.1, Boxington 1.29.1 | 4 Phenoscape files, 207 ORE DL dev, 600 + 300 generated Horn cases, 1,350 fixtures | [realness](runs/2026-11-29-horn-realness-boat-1d82d008/record.json), [review](runs/2026-11-29-horn-realness-review-boat/record.json) |
| [Subsumers in the Horn rules](#subsumers-in-the-horn-rules-with-individuals) | Boat `bx_8s6zyqwr` (8 vCPU AMD EPYC, 16 GiB RAM) | Base `99691a71` vs item 1620 candidate (levels 4–8), Rust 1.99.1, Boxington 1.29.1 | 4 Phenoscape files, 207 ORE DL dev (`ore_ont_7192` hash `116564162182aa0f`), 900 generated Horn cases, 3,875 fixture files | [record.json](runs/2026-11-29-horn-subsumers-boat/record.json) |
| [Products of the disjunctive attempt & Forge A/B](#products-of-the-disjunctive-attempt) | Laptop (instructions) and `forge` (timing) | Laptop: base `09f6ed15` vs `53a51148`; forge: base `09f6ed15` vs `378127e2` (and without repeated-universal check) | GO, 6 disjunctive ORE DL files, ORE EL/DL parity | [laptop](runs/2026-11-20-disjunctive-products-laptop-53a51148/record.json), [forge](runs/2026-11-20-horn-cost-forge-378127e2/record.json) |
| [Disjunctive bound beyond development set](#the-bound-on-the-disjunctive-attempt-beyond-the-development-set) | Boat `bx_ddthxzdc` | Commit `e45808db` (plus checkpoint diagnostic build) | 82 ORE 2015 DL final non-Horn files, dev set, disjoint generated copies | [record.json](runs/2026-11-28-disjunctive-bound-form-boat-e45808db/record.json) |
| [Reduced automata of the disjunctive rules](#reduced-automata-of-the-disjunctive-rules) | `atlas` (timing) and laptop (corpus sweep) | Measurement build on commit `fd47b7ae` (`SPARKLES_DL_AUTOMATA=0` vs `2`) | `ore_ont_12141` (BioTop), 207 dev + 187 final ORE DL files | [record.json](runs/2026-11-21-dl-automata-atlas-fd47b7ae/record.json) |
| [Subsumption buckets and single-premise products](#subsumption-buckets-and-single-premise-products) | Boat `bx_uz85wsny` (8 vCPU) | Base `e45808db`, bucket change `30244447`, both changes `fdddefc2` | BioTop (`ore_ont_12141`), `ore_ont_6485`, `ore_ont_5438`, `ore_ont_15491` and parity files | Working Boat comparison (item 712) |
| [Range universals that the links cover](#range-universals-that-the-links-cover) | `atlas` (timing) and laptop (instructions & sweep) | Base `378127e2`, pre-change `fd47b7ae`, timing build `27471426` (`SPARKLES_HORN_RANGES=keep` vs default), follow-up counts `1580ce54` | Uberon files, GO, 207 dev + 187 final ORE DL files, 4,000 generated Horn ontologies, HermiT 1.4.5.519 | [record.json](runs/2026-11-21-horn-ranges-atlas-27471426/record.json) |
| [Unfolded negative existentials](#unfolded-negative-existentials-out-of-the-table) | Boat `bx_hdzfcc8d` (8 AMD EPYC cores, 16 GiB) and `forge` (Intel Core i5-13500, CPU 2) | Boat: `crates` tree `f4aa1911` on base `e45808db`; forge: `crates` tree `317adae1` (built on Boat); Rust 1.99.1, Boxington 1.29.1 | GO, Uberon files, 207 ORE DL dev, 3,537 generated Horn ontologies, HermiT 1.4.5.519 | Working Boat + forge runs (item 693) |
| [Deferred root-unit notices](#deferred-root-unit-notices-items-1337-and-1338) | Boat `bx_z8s55a5v` | Base `61dabc06` vs deferred-notice implementation, Boxington 1.29.1 | `ore_ont_14924`, `shoi-022`, `shoi-042`, 300-individual fixture, 36,360 item 1231 rows, 50 `shoi` | Working Boat run (items 1337, 1338) |
| [Left-linear chains of transitive roles](#left-linear-chains-of-transitive-roles) | `forge` (built on `wally`) and laptop | Base `5f3f69c2` vs `0134cd85` (`rustc 1.99.1`, `mbx 1.29.1`); laptop instruction/EL build `3f20f7db`; DL dev build `05838a64` | `ore_ont_8737`, GO, ChEBI lite, `ore_ont_3836`, `ore_ont_13482`, `ore_ont_9855`, 298 ORE EL, 207 ORE DL dev | [record.json](runs/2026-11-20-el-linear-chains-forge-0134cd85/record.json) |
| [Anonymous individuals and top-property inclusions](#anonymous-individuals-and-top-property-inclusions) | `atlas` and laptop | Base `0779d666`, pre-review `781da4c8`, reviewed `3c7d0eb0` | 59 ORE 2015 DL dev files, HermiT references | [atlas 3c7d0eb0](runs/2026-11-21-anonymous-individuals-atlas-3c7d0eb0/record.json), [atlas 781da4c8](runs/2026-11-21-anonymous-individuals-atlas-781da4c8/record.json), [laptop](runs/2026-11-21-anonymous-individuals-laptop-3c7d0eb0/record.json) |
| [Allocations of the index stage](#allocations-of-the-index-stage) | `forge` (bench & heavy locks), `atlas` (layout probe) and laptop | Base `b47b582b`, check `15a9f9b2`, tip `89deb60f` | `ore_ont_13482`, ChEBI lite, GO, 298 ORE EL, 207 ORE DL dev | [record.json](runs/2026-11-21-el-index-alloc-forge-89deb60f/record.json) |
| [Page-aligned hot sections (phases 1, 2, 2b)](#page-aligned-hot-sections-and-four-element-list-checks) | `forge` (Intel Core i5-13500, kernel `7.3.3`, `~/lanes/.bench.lock` & `.heavy.lock`); built on Boat `bx_her43qgt` | `rustc 1.99.1 (58cf8f9c3 2026-10-13)`, `mbx 1.29.1`, ELF `.comment` (`GCC 13.3.0`, `clang 23.1.0git`, `LLD 23.1.1`); `phase1` `9390dcc5`; `phase2` `77d7dbf5` (reverted `66536e33`); `phase2b` `sec-c4` (SHA-256 `3de4e532...`, pre-`63885e86`, default `MBX_LEARNED_INCREMENTAL`) | GO, ChEBI lite, `ore_ont_3836`, `ore_ont_13482`, `ore_ont_7914`, `ore_ont_9855` | [record.json](runs/2026-11-29-el-layout-forge-59834007/record.json) |
| [Page-aligned hot sections (phase 4)](#page-aligned-hot-sections-and-four-element-list-checks) | `forge` (same locks & pinning); built on Boat `bx_her43qgt` (`MBX_LEARNED_INCREMENTAL=false`) | `r2-base` `9390dcc5` (SHA-256 `6853baf0...`); `r2-cand` over `045c10db` (SHA-256 `2ea370aa...`, `Cargo.toml` blob `8e01cb5e4bb951cd3e2c736b8c20126e8468ef6f`, landed `e0872439`, `crates` tree `598340077e15d7aea5dbd8cb07faa0f84b98efd5`) | Same 6 ontologies + perturbation patches `only-{p1,p3,q1,q3,w1}.patch.txt` | [record.json](runs/2026-11-29-el-layout-forge-59834007/record.json) |
| [Page-aligned hot sections (phases 3 & 4-hist)](#page-aligned-hot-sections-and-four-element-list-checks) | `forge` (same locks & pinning); built on Boat `bx_her43qgt` (default `MBX_LEARNED_INCREMENTAL` for historical arms) | Item 1224: `5f3f69c2-o`, `0134cd85-o`, `0134cd85-nochain` and `-pin` variants; item 1288: `b47b582b-o`, `89deb60f-o` and `-pin` variants; `phase4-hist` reused `5f3f69c2-o` & `b47b582b-o` alongside `r2-cand` | GO (1T), `ore_ont_9855` (1T), `ore_ont_13482` (4T) | [record.json](runs/2026-11-29-el-layout-forge-59834007/record.json) |
| [Default marker repair & side-table state](#default-marker-repair-and-side-table-state-items-1231-and-1247) | Boat `bx_azx7qhs7` | Patched `flip` (tree `edfabf58`, commit `748a4a4f`), `m1247` (tree `507cc20b`, commit `629fc9d7`), landed revision `4d50167b` | 33 generated sets (18,916 files, 36,360 usable rows), HermiT 1.4.5 | [record.json](runs/2026-11-28-dl-marker-default-boat-4d50167b/record.json) |
| [Incremental EL normalization](#incremental-el-normalization-item-1254) | Boat `bx_4xarzecx` | Base `9621fb27` vs pre-`0a173fef` working state (run 1) and clean `f6afc3bb` (run 2) | 52,668-axiom synthetic EL ontology (20,000 classes, 10 edits, seed 7) | [record.json](runs/2026-11-28-el-incr-norm-boat/record.json) |
| [Incremental EL index & assertion edits](#incremental-el-index-and-assertion-edits-item-1365) | Boat `bx_z8s55a5v` | Base `e45808db` vs Stage 1 `cb52c6e0` and Stage 2b/2e `c351c8ed` (`crates` tree `d615ed7d`) | 52,668-axiom synthetic EL ontology (TBox) + 8,000-assertion variant (ABox) | [record.json](runs/2026-11-29-el-incr-index-boat/record.json) |

## Records

The [item 793 ELK incremental parity and timing record](runs/2026-12-01-incremental-elk-atlas-1c2b1bd0/record.json)
holds the 300-case parity receipts (`0:80` on `stanley`, `80:300` on `atlas`),
the 384-process default timing samples and 96-process `--no-coverage` GO and
ChEBI lite confirmation on `atlas`, the verbatim systemd scope journal and lock
invocations, the timing driver sources and the binary, jar and workload digests.

The [incremental index record](runs/2026-11-29-el-incr-index-boat/record.json) holds the
raw logs of the Stage 1 TBox run and of the Stage 2b and 2e TBox and ABox runs, the build
log, the runner, input-generator and summary scripts, and the digests of the binaries and
inputs.

The [incremental normalization record](runs/2026-11-28-el-incr-norm-boat/record.json)
holds the raw logs of both runs of three A/B rounds and of the first-edit runs, the scripts
that ran the rounds and summarized them, the digests of the binaries and of the input, and
the relation of each tip binary to the item's commits.

The [marker-default and side-table record](runs/2026-11-28-dl-marker-default-boat-4d50167b/record.json)
catalogs the six generated-corpus arms on the Boat worker, the relationship between the
patched measurement builds (`flip` and `m1247`) and the committed revisions, the 1c and 4e
denominators, the baseline-specific memory ratios, and the separate four-worker
`--no-dl-steps` and `Classifier` correctness runs.

The [record of the realness rules](runs/2026-11-29-horn-realness-boat-1d82d008/record.json)
identifies the Boat worker, the binaries and their digests, and holds the timing summaries,
instruction counts, parity logs, mutation log, input digests and scripts of item 1025.
The [review record](runs/2026-11-29-horn-realness-review-boat/record.json) holds the
regression of the composed link, its fix's parity runs and the raw rounds of the level
comparison.

The [record of the guarded Horn rules](runs/sha256-e22cec10d3b9a13e2f28b723963b8eb98bf9a99d88e2b0e114f6c22aebe0b548/record.json)
holds the Atlas process reports and taxonomy hashes, the HermiT comparison summary, the
original count-only witness diagnostics and the separate four-round Atlas control of the
default Uberon attempt. The
[same-snapshot witness record](runs/sha256-5573f8d9ac3c19caf3a624027fa9dfa37fa574fe58ddb0f6aa7134e7f6b37859/record.json)
holds the later correctness comparison of the named-class sets.

The [record of items 1281 and 1282 (reviewed build)](runs/2026-11-21-anonymous-individuals-atlas-3c7d0eb0/record.json)
holds every classification of the rounds on `atlas` with its report, the binary hashes,
the host's state before and after, each cell's ratio to the pre-review run and the
script that ran. The
[pre-review record](runs/2026-11-21-anonymous-individuals-atlas-781da4c8/record.json)
holds every classification of its rounds on `atlas` with its report, the binary hashes,
the host's state before and after, the census of both builds on the laptop with its
left-out counts and peak memory, the HermiT judgements and the scripts that ran. The
[laptop rerun record](runs/2026-11-21-anonymous-individuals-laptop-3c7d0eb0/record.json)
holds its census, its HermiT judgements and their comparison with the pre-review run.

The [record of item 712's reduced automata](runs/2026-11-21-dl-automata-atlas-fd47b7ae/record.json)
holds every process of the twelve rounds on `atlas` with its report, the analysis, the hash
checks of the binary and the input, the host's state before and after, the laptop's corpus
sweep at both levels with the item's build, its counters and profile of the reduced run,
the automata and instruction counts of the measurement build at each level and the scripts
that ran.

The [record of item 1269's index allocations](runs/2026-11-21-el-index-alloc-forge-89deb60f/record.json)
holds every process of the nine rounds on forge with its report, the analysis, the hash
checks of the binaries and inputs, the host's state before and after, the separate
`atlas` rounds with the layout probe, the laptop's instruction counts and stage probe,
the taxonomy and exclusion sweep and the scripts that ran.

The [record of item 956's left-linear chains](runs/2026-11-20-el-linear-chains-forge-0134cd85/record.json)
holds every process of the rounds on forge with its report, the rules fixed before the
run, the analysis, the hash checks of the binaries and inputs, the host's state before and
after, the taxonomy hashes, the laptop's instruction counts, message counts and taxonomy
sweeps, and the scripts that ran.

The [record of item 693's reduced automata](runs/2026-11-17-horn-automata-forge-7d064abd/record.json)
holds every classification of the six rounds on forge of the base and of the build at
levels 0, 2 and 3, the taxonomy hashes, the binary and data hashes, the pinned instruction
counts from the laptop and the scripts that ran.

The [record of items 1025 and 1026](runs/2026-11-17-horn-range-successors-atlas-c748d5d5/record.json)
holds every classification of the rounds on `atlas` of the base, the build of both items,
the prototype of the realness conclusions and the EL rules alone, the twenty rounds of
`ore_ont_9663` and `ore_ont_14817` on the builds before and with item 869, the sweep's
taxonomy hashes, the pair of `ore_ont_7192`, the counts by commit and the pinned
instruction counts from the laptop, the prototype's patch and the scripts that ran.

The [record of item 869](runs/2026-11-16-horn-nominal-successors-atlas-3d2d4032/record.json)
holds every classification of the rounds on `atlas`, the twelve further rounds and the
one-thread runs of `ore_ont_14817` and `ore_ont_3215`, the sweep's
taxonomy hashes, the scan of witnesses and worlds of item 868, the runs of `ore_ont_7192`
and `ore_ont_11378` on the laptop and the scripts that ran.

The [Boat record of item 1011's bound beyond the development set](runs/2026-11-28-disjunctive-bound-form-boat-e45808db/record.json)
holds the triage of the development and final sets, the counters of the unbounded attempts
on eight threads, the drop shares of the matrix on one, four and eight threads, the base
checks with their taxonomy hashes, the runs of the generated copies, the diagnostic patch
and the scripts.

The [laptop record of items 990 and 1011's products](runs/2026-11-20-disjunctive-products-laptop-53a51148/record.json)
holds the instruction counts, the corpus sweep with its comparison, the counter sweeps of
the development set and of the generated ontologies with a union, the profile of
`ore_ont_14817`, the patches of the diagnostic builds and the scripts. Its times come from
a loaded laptop and are not measurements.

The [atlas record of the range universals](runs/2026-11-21-horn-ranges-atlas-27471426/record.json)
holds every classification of the five rounds on `atlas` of the base, the rule and every
universal kept, with their process reports, taxonomy hashes, binary and data hashes and the
host state, the laptop's instruction counts, the corpus sweep, the generated cases with
HermiT's answers and the scripts that ran.

The [forge record of the disjunctive attempt and the universals](runs/2026-11-20-horn-cost-forge-378127e2/record.json)
holds every classification of the five rounds on forge of the base, the tip with and
without the width limit and the build without the check for a repeated universal, with
their process reports, taxonomy hashes, binary and data hashes, the host state before and
after, the patch of that build, the laptop's corpus sweep and debug classifications of
that build and the scripts that ran.

The [record of item 990](runs/2026-11-15-disjunctive-bound-atlas-0decd1de/record.json)
holds every classification of the rounds on `atlas` of both builds, the attempts that pass
the bound, the runs on `wally` with and without the bound, the attempts' conclusions on
the laptop with the diagnostic build, the generated ontologies and fixtures, the A/B of the
bound in steps, the sweep's taxonomy hashes and the scripts that ran.

The [record of items 710 and 969](runs/2026-11-15-horn-dominance-atlas-a370d073/record.json)
holds every classification of the rounds on `atlas` of the items' first build, of the build
with the cheaper sort before its charges were batched and of the final build, the disjunctive attempts of both builds,
the sweep's taxonomy hashes and the diagnostic notes from the laptop and the scripts that
ran.

The [record of item 962](runs/2026-11-14-horn-symmetric-atlas-78010ca4/record.json) holds
every classification of the timing rounds, the sweep's reports and taxonomy hashes on both
builds, the taxonomies of GO and ChEBI lite, the runs with and without the EL rules alone,
the rounds on GO and ChEBI lite of the reviewed build and the scripts that ran on `atlas`.

The [message cost record](runs/2026-11-14-el-messages-atlas-1da472f2/record.json) holds the
rounds of `ore_ont_8737` of every side on one, four and twelve threads, the rounds on GO,
ChEBI lite, `ore_ont_3836` and `ore_ont_13482` with their taxonomy hashes, the profiles
taken on `atlas`, the scripts that ran there, and the profiles, rounds and taxonomy sweeps
taken on the laptop.

The [link products record](runs/2026-11-10-el-threads-atlas-bd924609/record.json) holds the
runs of `ore_ont_8737` of every side on one, four and twelve threads, the Konclude runs, the
rounds on GO, ChEBI lite, `ore_ont_3836` and `ore_ont_13482` with their taxonomy hashes, the
scripts that ran on `atlas`, and the profiles and message counters taken on the laptop.

The [helper starts record](runs/2026-11-10-el-cost-atlas-5dca16bd/record.json) holds every
cold and warm time of the 12 small files, the rounds on GO, ChEBI lite, `ore_ont_3836`,
`ore_ont_13482` and `ore_ont_7914` on one, four and eight threads with their taxonomy
hashes, the instruction and cycle counts, the runs of `ore_ont_8737`, the variants that
measured no better and the scripts that ran on `atlas`.

The [small files and memory record](runs/2026-11-04-el-small-files-forge-47c13a51/record.json)
holds every cold and warm time of the 12 small files on one, four and eight threads, the
rounds on GO, ChEBI lite, `ore_ont_3836` and `ore_ont_13482` with their taxonomy hashes,
the run with the experimental one-thread worker, the rounds of six larger development
files and of the final commit, the runs of `ore_ont_8737` on `atlas`, the
taxonomy hashes of the identity sweep of 502 files on `atlas` and the scripts that ran.

The [code layout record](runs/2026-11-04-el-layout-forge-f93ad3cb/record.json) holds every
classification time of the gate, the screen with the reference builds, the pinned
eight-thread rounds and the pinned two-unit rounds, the taxonomy hashes, the scripts that
ran, and the build times and instruction counts taken on `atlas`.

The [record of item 693's A/B](runs/2026-11-03-horn-cost-forge-320d4708/record.json)
holds every classification time of the three sides, the stage times, the conjunction
contexts, the taxonomy hashes and the script that ran. The [record of item 603's
A/B](runs/2026-11-03-horn-forge-8966216c/record.json) holds the same for the Horn rules
as item 603 left them, against the build that item started from.

The [materialize record](runs/2026-11-03-materialize-forge-81851812/record.json) holds
every round of `materialize`, `reason` and the chain on GO and ChEBI lite, the binary
and data hashes, the comparison with ROBOT's materialize outputs and the warnings.

The [record of item 587's A/B](runs/2026-11-03-el-complete-forge-c4df06fe/record.json)
holds every classification time of both builds, the stage times, the taxonomy hashes and
the script that ran, and the [agreement record of item
587](runs/2026-11-03-el-complete-agreement-c4df06fe/record.json) holds the comparisons on
GO, ChEBI lite and the ORE 2015 sample and the reference reasoners' outputs on the 400
fixtures.

The [scaling record](runs/2026-11-03-el-scaling-forge-65a7591d/record.json) holds the
host, the binaries, harness and data hashes, every classification time of the build
before items 644, 645, 648 and 665, the build after them, ELK and Konclude on GO, ChEBI
lite and 13 ORE ontologies, the stage times, the taxonomy checks and the oracle's
reports. Its directory keeps every output line, the environment with the load when
each process started, and the script that ran.

The [EL speed run record](runs/2026-11-03-el-speed-forge-80644aec/record.json) holds the host,
the binary, harness and data hashes, the settings, every classification time of both
tools, the taxonomy hashes and the agreement checks of the tables above. Its directory
keeps both tools' output lines, ELK's warnings, the oracle's reports, the environment
with the load when each process started, and the script that ran.

The [earlier GO and ChEBI record](runs/2026-11-02-go-chebi-forge-8e73284a/record.json) and
the [earlier ELK record](runs/2026-11-02-elk-forge-aa0a41a6/record.json) hold
the measurements of earlier builds on GO and ChEBI lite. The [ORE agreement record](runs/2026-11-02-ore-elk-agreement-aa0a41a6/record.json)
and the [HermiT agreement record](runs/2026-11-02-hermit-agreement-aa0a41a6/record.json)
hold the comparisons on the ORE 2015 sample and the range test ontologies. Their times
come from a loaded laptop and are not measurements.

The [reference reasoner agreement record](runs/2026-11-02-reasoners-agreement-91a7b160/record.json)
holds Whelk's and Konclude's output lines and comparisons on the range test ontologies,
GO, ChEBI lite and the ORE 2015 sample, the ROBOT runs and their checks, and the trace of
Konclude's extra GO subsumptions. Its times also come from a loaded laptop.

The [F24 outcome](../../specs/F24-owl-classification/SPEC.md#outcome) records the
conclusion counts and HermiT agreement checks for item 1250's ground-body cut across 104
generated input files with the selection off. Those figures are synthetic conclusion
counts rather than benchmark-host timings.

Item 1251's [F24 outcome](../../specs/F24-owl-classification/SPEC.md#outcome) records the
nested-condition subset with the marker repair off, with only its sends, and with its
default returns. All 144 classifications agree exactly with HermiT 1.4.5. The maximum
with the default repair is 147,952 conclusions against the default bound of 524,288.
