---
description: Published OWL 2 EL and DL classification results comparing Sparkles taxonomy agreement, coverage, runtime and memory against ELK and peer reasoners.
---

# OWL 2 EL and native DL classification results

This [manual report](../README.md#evidence-and-generated-reports) includes
working measurements where noted. The [methodology](README.md) describes
the checks. [Run environment and provenance](#run-environment-and-provenance)
identifies hosts, builds and input digests. Switches reflect the recorded
builds. The current classifier selects its tier and bounded attempts from
the input.

## Result index

- [Reference agreement](#agreement), [ELK](#against-elk), [ROBOT](#robot) and [other reasoners](#reference-reasoners)
- [ORE 2015 DL parity](#ore-2015-dl-held-out-and-final-set-item-603-phase-8), [Horn bounds](#horn-bounds-on-the-ore-2015-dl-held-out-and-final-set) and [Horn rules against Konclude](#the-horn-rules-with-individuals-against-konclude)
- [Incremental DL](#incremental-native-dl-classification), [incremental EL](#incremental-classification-against-elk-item-793) and [reload](#kept-classification-reload)
- [Rooted classification](#rooted-classification-by-default), [counting](#counting-by-default-on-ore-2015-dl-development-files) and [object keys](#object-key-encoding-per-key)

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

The [F24 checker outcome](../../specs/F24-owl-classification/SPEC.md#checked-finite-models-for-counted-frontiers)
identifies the outstanding queries.

## ORE 2015 DL held-out and final set (item 603 Phase 8)

The sweep recorded all 384 inputs from `ore2015_sample.zip` on a Boat worker
using a release `el_classify` build of `d8c62b212`. Sparkles used four threads and default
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
298 ORE EL ontologies, GO and ChEBI lite.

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
default settings and a 180-second limit, one input at a time. This coverage
sweep is separate from the Phase 8 reference comparison.
The [assigned bounds record](runs/2026-12-09-assigned-bounds-konclude-atlas/record.json)
identifies the sweep binary by SHA-256 prefix `ca192c4d`. The table identifies
its source tree.

| Build | Complete | Partial | Timeout | Settled by the bounds | With a module's rows | Inconsistent among them |
|---|---:|---:|---:|---:|---:|---:|
| `7da47f53c` with the assigned picks and the lemmas | 345 | 38 | 1 | 78 | 27 | 3 |

With [guarded bounds](../../specs/F24-owl-classification/SPEC.md#guarded-upper-bounds)
and [assigned picks](../../specs/F24-owl-classification/SPEC.md#assigned-picks),
the sweep took 904 s. The 26 inputs whose bounds declined took 192 s in total.
`ore_ont_1853` completes in Tier D itself. The [Horn run](runs/2026-12-09-horn-bounds-konclude-atlas/record.json)
and assigned bounds record distinguish sweep binaries from final builds.

Konclude 0.7.0-1138 classified and realized 55 of the 78 settled inputs and `ore_ont_1853` on
`atlas` with one worker. The taxonomy check is the strict comparison of the Phase 8 sweep
on Konclude's reduced hierarchy, and the realization check compares the named types of
every individual and requires the same individuals. The second run covers the other 23, comprising
13 settled by guarded bounds and 10 by assigned picks.

| Check | Inputs | Agree |
|---|---:|---:|
| Taxonomy | 56 | 56 |
| Consistency | 56 | 56 |
| Named types of individuals | 56 | 55 |
| Taxonomy, guarded and assigned bounds | 23 | 23 |
| Consistency, guarded and assigned bounds | 23 | 23 |
| Named types of individuals, guarded and assigned bounds | 23 | 23 |

The 55 settled inputs in the first run hold 327,439 classes and 124,284 individuals. Both reasoners find
`ore_ont_12174` and `ore_ont_5753` inconsistent. On `ore_ont_10929` Konclude writes only
`owl:Thing` for 1,817 individuals that have an asserted class. Sparkles answers every
type Konclude gives and 3,633 more, of which 1,817 are asserted and 1,816 follow from an
asserted class and an asserted property value through one definition. The converter of
`konclude.py` rejects an input with anonymous individuals, so the realization of 31
inputs was converted from Konclude's output alone, without the input's declarations.
The 23 inputs of the second run hold 301,499 classes and 34,595 individuals with 263,102
named types, and both reasoners find `ore_ont_13219` inconsistent. Konclude ends with a
segmentation fault on `ore_ont_10860`, which stays partial and is not compared.

### Split upper bounds and the SRIQ(D) module tableau

Split upper bounds, a synthetic `owl:Thing` individual for reflexive properties
or self restrictions, and the SRIQ(D) module tableau settle seven modules.
On `forge`, the release `el_classify` example classifies all seven inputs completely at four threads
with cautious expansion within default memory.

| Input | Module axioms | Forge 4-thread cautious time |
|---|---:|---:|
| `ore_ont_1603` | 1,086 | 2.7 s |
| `ore_ont_11554` | 668 | 7.8 s |
| `ore_ont_7532` | 3,228 | 13.3 s |
| `ore_ont_11695` | 43,592 to 43,991 | 13.5 s |
| `ore_ont_13229`, `ore_ont_5162`, `ore_ont_9791` | 43,592 to 43,991 | 21.4 to 22.2 s |

All seven inputs give byte-identical taxonomy and realization outputs across one and
four threads under both cautious and eager expansion. Konclude 0.7.0-1138 on `atlas`
matches all seven strictly on consistency, reduced taxonomy across 189,316 classes with
zero unentailed and zero missing direct edges, and individual realization.
[Roadmap item 1748](../../ROADMAP.md) retains the remaining four inputs whose Horn runs
pass memory before the bounds run.

## Constructs outside the datatype checker and named data values on the ORE 2015 DL set

The [bounds for constructs outside the datatype checker](../../specs/F24-owl-classification/SPEC.md#bounds-for-constructs-outside-the-datatype-checker)
settle an ontology with a datatype that has no definition, a literal of a datatype
outside the OWL 2 datatype map or a `pattern` facet, and the datatype checker decides a
problem whose minimums name their values
[without its search](../../specs/F24-owl-classification/SPEC.md#the-datatype-checker).
On `forge` the release `el_classify` example classified the 384 held-out and final
inputs at four threads with default settings and a 180-second limit, one input at a
time. The [datatype run](runs/2026-12-09-shape-bounds-forge/record.json) used a shared host.

| Build | Complete | Partial | Timeout | Sweep time |
|---|---:|---:|---:|---:|
| With the bounds and the named values | 328 | 56 | 0 | 642 s |

The six cases below gave identical taxonomy and realization bytes on one
and four threads under both expansion strategies. All four inputs that ran
the bounds were settled by them.

| Input | Time | How it is settled |
|---|---:|---|
| `ore_ont_16632` | 0.17 s | Named values. Inconsistent, since one individual holds an `xsd:integer` under a range of `xsd:string`. |
| `ore_ont_3816` | 0.62 s | Named values, then the first Horn lower bound. Inconsistent. |
| `ore_ont_1270` | 2.2 s | One bound: 33 undefined datatypes as property ranges. |
| `ore_ont_12955` | 0.36 s | Two bounds for six literals of an unexpanded `xsd:dateTime`, each settled by the Horn bounds. |
| `ore_ont_9600` | 0.02 s | Two bounds for five patterns. |
| `ore_ont_2669` | 0.25 s | A lower bound for one literal of `rdfs:Literal`, which the Horn bounds show inconsistent. |

This sweep excluded SWRL rules. `ore_ont_2669` is inconsistent even without
its rules. For the comparison with rules, see [DL-safe SWRL rule evaluation](#dl-safe-swrl-rule-evaluation-items-970-and-971).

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
over 408, the same for both, and `ore_ont_2526` without its rules has the same 55.
`ore_ont_15526` needs a rooted data attempt without individuals and `ore_ont_5107`
a minimum of 300 successors in the Horn bounds. Konclude classifies them in
0.19 s and 0.03 s respectively.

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
| `ore_ont_15803` | 16 to 0 | 941.1 | 3,117.2 | Complete. HermiT timed out at 120 s on Boat. The taxonomy matched `--no-rooted` byte for byte. |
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

On Boat, the release `el_classify` binary ran 640 `dl603` fixtures in six
modes against HermiT 1.4.5.519. This is an approximate development run.
No mode reported an error, an unentailed subsumption or a complete taxonomy that
disagreed with HermiT.

| Mode | whole | HermiT-exact | left out | over bound |
|---|---:|---:|---:|---:|
| Default (counting off), 1T | 291 | 579 | 1,030 | 0 |
| Counting, 1T | 440 | 604 | 532 | 2 |
| Counting, 4T | 440 | 604 | 532 | 2 |
| Counting eager, 4T | 440 | 604 | 532 | 2 |
| Counting, no number order, 1T | 438 | 604 | 545 | 4 |
| Counting, no number order, 4T | 438 | 604 | 545 | 4 |

## Counting by default on ORE 2015 DL development files

On Boat, release `el_classify` screened 207 development files on four threads
with a 300 s limit. The reader rejected `ore_ont_9881`. The default
classification gave complete taxonomies for `ore_ont_6485`, `ore_ont_6952`
and `ore_ont_10140`. All three agree with Konclude 0.7.0 when expressed as
the same subsumptions.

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

The signed release build ran three classifications per process on one
thread on Boat. These approximate timings cover the ORE 2015 DL development
set, where 206 files parsed and `ore_ont_9881` did not. All complete answers
below matched HermiT 1.4.5.519 on subsumptions and unsatisfiable classes.

| File | Mode | Median ms | HermiT 1.4.5.519 parity |
|---|---|---:|---|
| `ore_ont_1445` | `count` | 50.14 | Exact match, complete |
| `ore_ont_3231` | `count` | 110.15 | Exact match, complete |
| `ore_ont_7584` | `count` | 86.87 | Exact match, complete |
| `ore_ont_7639` | `count` | 0.48 | Exact match, complete |
| `ore_ont_13306` | `count` | 0.58 | Exact match, complete |
| `ore_ont_15273` | `count` | 34.08 | Exact match, complete |
| `ore_ont_11401` | `count` | 4.51 | Exact match, complete |
| `ore_ont_12536` | `count` | 162.77 | Exact match, complete |
| `ore_ont_7525` | `count` | 4.13 | Exact match, complete |
| `ore_ont_10321` | `count-rooted` | 0.79 | Exact match, complete |
| `ore_ont_9904` | `count-rooted` | 25.00 | Exact match, complete |
| `ore_ont_8273` | `count` | 538.91 | Counting bound reached |
| `ore_ont_15993` | `count` | 199.32 | Counting bound reached |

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

## Rooted at-most agreement

The release classifier on a Boat worker classified 3,000 generated ontologies in
each set with rooted counting. Each input ran on one and four threads with cautious
and eager expansion. HermiT 1.4.5.519 checked consistency, unsatisfiable classes and
the subsumptions between named classes for every complete answer. The
[run record](runs/2026-11-28-rooted-atmost-boat/record.json)
identifies the ground counting build and the
[raw results](runs/2026-11-28-rooted-atmost-boat/agreement.tar.gz)
include the generators and HermiT references.

| Generated set | Ground counting complete | Ground counting disagreements |
|---|---:|---:|
| At-most | 10,128 | 0 |
| Qualified at-most | 10,710 | 0 |

The parser rejected 377
inputs where duplicate union operands collapse to one. Replacing each such union
with its operand produced 1,448 complete answers in 1,508 runs, all agreeing
with HermiT. Roadmap item 1319 tracks the parser rejections.

## Repeated counting products

The release classifier ran the two generated sets above and the generated
and fixture gate corpora on Boat. An attempt is one input in one configuration.
HermiT 1.4.5.519 checked each complete answer with a reference.
The [run record](runs/2026-11-28-counting-products-boat/record.json) identifies the build,
and the [raw results](runs/2026-11-28-counting-products-boat/results.tar.xz) hold every
row.

| Inputs and route | Attempts | Parsed | Complete | Checked | Disagreements |
|---|---:|---:|---:|---:|---:|
| At-most, rooted counting | 12,000 | 10,492 | 10,144 | 10,144 | 0 |
| Qualified at-most, rooted counting | 12,000 | 12,000 | 10,898 | 10,898 | 0 |
| Gate corpora, rooted counting | 93,316 | 90,472 | 34,928 | 34,704 | 0 |
| Gate corpora, rooted | 93,316 | 90,472 | 17,926 | 17,858 | 0 |
| Gate corpora, counting | 93,316 | 90,472 | 5,992 | 5,980 | 0 |

## Object-key encoding per key

On Boat, the item 1545 release build ran on one and four workers with the
same rooted limits. Each configuration ran with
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
| Per-key choice | 124 |
| Pair encoding forced | 110 |
| Factored encoding forced | 94 |

The per-key choice handles sparse keys with 64 and 96 names, which the pair
limit refuses, and the three `mixed3`
ontologies. There the bounded key keeps the pair encoding and the wide key is factored,
and the runs derive 44,182 to 135,707 conclusions against 130,320 to 315,806 with both
keys factored. No incomplete answer in
any arm holds a subsumption that HermiT does not derive.

The paired family finishes with pairs through 21 names, at 465,789 derived conclusions,
and reaches the rooted work bound from 22 through 48 names in every arm. At 64 names the
pair limit refuses the key, so the forced pair arm takes the default answer
while the per-key and forced factored arms reach the work bound. Bounded keys over
enumerations of six or more names, and the two-property key over four, give no exact
taxonomy in any arm. Each such run either reaches the work bound or, when the pair limit
refuses the key, takes the default answer. Controls with the same enumerations and no key
reach the work bound alone from eight names.

The following approximate timings come from one Boat run per configuration with one
worker. They are not a published measurement.

| Case | Derived conclusions | Classification time | Peak RSS |
| --- | ---: | --- | --- |
| Sparse, 48 names and 2 properties | 1,383 | 310 ms | 394 MiB |
| Sparse, 96 names and 2 properties | 49,361 | 24 ms | 26.3 MiB |
| Paired, 64 names and 2 properties | work bound | 244 ms | 136 MiB |

The sparse case with 48 names uses pairs by default.
The forced factored encoding finishes that case in 14 to 18 ms at 22 MiB, with HermiT's
taxonomy. Item 1625 follows such keys, which keep the pair encoding
because it fits. When the pair limit refuses a dense key, the factored attempt reaches the
work bound. The ORE development files contain no keys. `ore_ont_15803` gives
HermiT's taxonomy after 3,778,885 conclusions and 303,372 stored clauses in
the per-key and forced factored modes on both worker counts.

## Kept classification reload

A persistent dataset saves its kept classification to `<store-root>/kept-classification/`
under version 1 of the binary `SPKCLSF` format so a restart reloads the kept taxonomy,
provenance, excluded-axiom records and unmapped sample instead of classifying again.

### Kept classification reload after a restart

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
report. The classifier's taxonomy is the same on one and eight threads.

### Complete reasoner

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

### Complete EL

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

### Whelk and Konclude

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

## ROBOT

OBO release pipelines classify with ROBOT's `reason`, `reduce`, `relax` and `materialize`
commands. `sparkles ontology reason`, `reduce`, `relax` and `materialize` take ROBOT
1.9.11's options and defaults and chain in one process.

### ROBOT workflows

ROBOT 1.9.11 ran each command with its bundled ELK 0.6.0 on GO and ChEBI lite, from the release's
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

`sparkles ontology classify FILE` reads a single graph into memory without a
store. The Forge figures are medians over five rounds, from process start to
exit including taxonomy output. Times are in seconds and peak RSS in MiB.

| File | Threads | File path | File path peak RSS |
|---|---:|---:|---:|
| GO, functional-style | all | 0.25 | 286 |
| | 1 | 0.40 | 281 |
| GO, RDF/XML | all | 2.76 | 1,395 |
| | 1 | 2.92 | 1,382 |
| ChEBI lite, functional-style | all | 1.13 | 931 |
| | 1 | 1.57 | 901 |
| ChEBI lite, RDF/XML | all | 5.93 | 2,503 |
| | 1 | 6.59 | 2,482 |

The functional-style reader parses the document in parallel and keeps its axioms, so it maps
nothing to triples and back. From RDF/XML the parse runs on several threads, and the
reverse mapping of the triples, which runs on one, takes most of what remains. A
phase-timed run on `atlas` gives 0.57 s for GO's parse and 1.4 s for its reverse
mapping in a run of 2.9 s, and 0.81 s and 2.9 s in ChEBI lite's 5.7 s, which roadmap
item 668 follows.

`robot reason` took 14.0 s on GO and 30.6 s on ChEBI lite on the same host from the
RDF/XML file, as [above](#robot), so the file path classifies the same files 5.1 and
5.2 times as fast. ROBOT writes the whole ontology with the inferred axioms, while
`sparkles ontology classify` writes only the taxonomy.

## Reference reasoners

The classifier, ELK 0.6.0, Konclude 0.7.0-1138, Whelk 1.2.1 and HermiT 1.4.5.519 ran on
forge, one process at a time under the bench lock.

### The reference reasoners on the benchmark host

Times are the median classification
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
bounds what it states. The classifier reads the axioms in place, as the server's kept classification
reads those of the open ontology, so the peak resident set above holds one copy of the
axioms.

### Horn individuals

Roadmap item 692 runs the Horn rules on ontologies with individuals, functional data
properties and top properties, as
[F24](../../specs/F24-owl-classification/SPEC.md#the-horn-rules-with-individuals)
describes. Its gate is the Horn stratum of the ORE 2015 DL development set, 73 files, of
which HermiT 1.4.5.519 classifies 68 within 1200 s on the laptop, and the 47 files among
them with individuals, functional data properties or top properties, 44 of which have a
reference, since `ore_ont_11311`, `ore_ont_16744` and `ore_ont_8737` are among the five
without one. On four threads the
classifier's taxonomy equals HermiT's on 34 files and is sound on 33, with no taxonomy
difference against HermiT on any file. The 33 sound classifications leave out only axioms outside the Horn
rules' scope, anonymous individuals in 29 files and datatypes outside OWL 2 EL or data
cardinalities in 4, and the record lists them by file. The reader refuses `ore_ont_9881`
for an invalid IRI.
A differential run of 300 generated Horn ontologies with nominals, inverse roles,
functionality, universals, self restrictions and disjoint and asymmetric roles, written
by the dl603 fixture generator with a family of its own and seed 692, equals HermiT's
taxonomy on every file on one and eight threads.

### The Horn rules with individuals against Konclude

Roadmap item 885 times the 47 files of [the Horn rules with individuals](#horn-individuals)
against Konclude 0.7.0-1138 on `atlas`. The Sparkles classifier and Konclude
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
geometric mean of Sparkles time divided by Konclude time is 0.087 on one thread
and 0.084 on four. Computing the reciprocal ratios from the [47 raw timings](runs/2026-11-28-horn-konclude-atlas-a599af6a/record.json)
gives speedups of 11.5× and 12.0× respectively. The largest time ratio is 0.43, for `ore_ont_8737` on one thread. Setting the classifier's internal read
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

### Link products in runs

The `b3` build classified `ore_ont_8737` once per thread count on quiet
Atlas with a 13 GiB limit and no swap in use. This ontology contains
2,544,786 axioms of the form `C ⊑ ∃r.D` over a transitive symmetric role
and has no class hierarchy.

| Side | Threads | Saturation, s | Peak resident set, GiB | Peak estimate, GiB | Conclusions taken, billions |
|---|---:|---:|---:|---:|---:|
| b3 | 1 | 45.0 | 3.76 | 1.70 | 1.62 |
| b3 | 4 | 13.5 | 5.07 | 2.15 | 1.26 |
| b3 | 12 | 9.0 | 7.86 | 3.48 | 1.32 |

Konclude 0.7.0-1138 classified the same file on
`atlas` in 9.49 s with one worker, 9.65 s with four and 9.73 s with twelve, after 13.7 to
14.2 s of parsing, at 6.7 GiB of resident memory, so its classification does not use the
workers. The run of b3 on twelve threads is faster than Konclude's classification, and its
run on four threads takes 1.4 times Konclude's time in three quarters of its memory.

### Guarded Horn rules with individuals

HermiT agrees on the named-class taxonomy of 906 ontologies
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
39.4 to 40.2 million conclusions and `ore_ont_1603` after 9.0 to 12.1 million. The release build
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

### Default marker repair and side-table state (items 1231 and 1247)

Manual report from the generated-corpus runs on a Boat worker, cataloged in the
[marker-default and side-table record](runs/2026-11-28-dl-marker-default-boat-4d50167b/record.json).
The runs used patched measurement builds. The landed revision updated locking,
race cleanup and memory accounting without rerunning the generated corpus.

The corpus covers 33 generated sets holding 18,916 input files, of which 18,870 have a
usable HermiT 1.4.5 reference. Each file ran in two configurations: one thread with the
cautious strategy (`1c`) and four threads requested with the eager strategy (`4e`), where
the default fixed rooted steps saturate on one worker. The parser rejects the same 690
files in `fz` and `gen` in both configurations across every arm (1,380 rows), leaving
36,360 usable rows (18,180 per configuration).

With default marker repair, the classifier claimed 34,810 rows. Two rows
of `s2-g2-150` disagreed with HermiT in every setting.

Four concurrent workers shared the side table with `--no-dl-steps`.
Repeated runs on six sets including `av`, `ps` and fixtures, and `Classifier`
runs on nine sets, produced zero HermiT disagreements. The four-worker mutex
still needs Intel timing on Atlas alongside the rooted-DL sweep of item 823.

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
| [Per-holder witness inequalities](#per-holder-witness-inequalities-beside-counted-loops) | Boat `bx_6924hp6p` | Release `el_classify`, `9c8fb439`, Rust 1.99.1, Boxington 1.29.1 | 640 `dl603` fixtures, five ORE 2015 DL dev files, HermiT 1.4.5.519 | Working Boat census (items 1555, 1607) |
| [Counting by default](#counting-by-default-on-ore-2015-dl-development-files) | Boat `bx_4xarzecx` | Release `el_classify`, item 896 `da4062d4`, Rust 1.99.1, Boxington 1.29.1 | 207 ORE 2015 DL dev files, 3,868 fixtures, Konclude 0.7.0 | Working Boat screen (item 896) |
| [Data attempts in counting classification](#data-attempts-in-counting-classification) | Boat `bx_ddthxzdc` (8 vCPU, 15 GiB RAM) | Release `el_classify`, signed `da792f32`, Rust 1.99.1, Boxington 1.29.1 | 207 ORE 2015 DL dev files, Kepler16b closure and 13 probes, HermiT 1.4.5.519 | Working Boat sweep (item 1386) |
| [Kept classification with assertions](#kept-classification-with-assertions) | Boat `bx_z8s55a5v` (AMD Ryzen 9 9950X, Linux 6.8.0-117-generic) | Release `kept_assertions_bench`, `crates` tree `d0ce0022f087e56993462ac3054344ec8aec0af9`, Rust 1.99.1, Boxington 1.29.1 | `bench_abox.ofn` SHA-256 `f2a5f4566b580f0cffdcd8efc66883074ae8ef2f53dbc27fec2e35c621dcae2b` (60,668 axioms, 112,665 triples) | Working Boat sweep (item 590) |
| [Rooted at-most agreement](#rooted-at-most-agreement) | Boat `bx_9cw43z44` | Release classifier, ground-counting build | 6,000 generated ontologies (3,000 at-most, 3,000 qualified at-most), HermiT 1.4.5.519 | [record.json](runs/2026-11-28-rooted-atmost-boat/record.json), [agreement.tar.gz](runs/2026-11-28-rooted-atmost-boat/agreement.tar.gz) |
| [Repeated counting products](#repeated-counting-products) | Boat `bx_ddthxzdc` (primary), Boat `bx_7ghn4kdv` (r1 and r2) | Item 1232 `9d7d4a85` | At-most sets, gate corpora, HermiT 1.4.5.519 | [record.json](runs/2026-11-28-counting-products-boat/record.json), [r1](runs/2026-11-28-counting-products-r1-boat/record.json), [r2](runs/2026-11-28-counting-products-r2-boat/record.json) |
| [Object-key encoding per key](#object-key-encoding-per-key) | Boat `bx_azx7qhs7` | Item 1545 | 95 generated key ontologies, 50 `shoi`, 9 `dl1061`, 12 ORE dev controls, `ore_ont_15803`, HermiT 1.4.5.519 | Working Boat run (item 1545) |
| [Kept classification reload after a restart](#kept-classification-reload-after-a-restart) | `atlas` (13th Gen Intel Core i5-13500, 20 threads, 15,614 MiB RAM, Linux 7.3.3, 13 GiB scope, no swap) | `kept_restart_bench`, `crates/` tree `1900f74c`, binary SHA-256 `8a124ed0...`, `rustc 1.99.1`, `mbx 1.29.1` | Gene Ontology release `2026-07-26` (`go.ofn`), ChEBI lite 256 (`chebi_lite.ofn`), synthetic 370,001-class SNOMED-scale EL | [record.json](runs/2026-11-29-kept-restart-atlas-1900f74c/record.json) |
| [Agreement](#agreement) | `forge`, `atlas` and laptop (12 GiB cap) | Commits `80644aec`, `aa0a41a6`, `65a7591d`, `790cffae`, `c9b6ebff`; ELK 0.6.0, HermiT 1.4.5.519, Konclude 0.7.0-1138, Whelk 1.2.1 | GO release `2026-07-26`, ChEBI lite 256, 298 ORE 2015 EL, 400 `el587` fixtures (seed 587) | [agreement](runs/2026-11-02-reasoners-agreement-91a7b160/record.json), [ORE ELK](runs/2026-11-02-ore-elk-agreement-aa0a41a6/record.json), [HermiT](runs/2026-11-02-hermit-agreement-aa0a41a6/record.json), [item 587](runs/2026-11-03-el-complete-agreement-c4df06fe/record.json) |
| [ROBOT workflows & Materialize](#robot-workflows) | `forge` and laptop (scale check only) | ROBOT 1.9.11 (bundled ELK 0.6.0, 8 GiB heap) vs `sparkles ontology` | GO release `2026-07-26` and ChEBI lite 256 RDF/XML and OFN | [robot-commands](runs/2026-11-03-robot-commands-forge-71fcf893/record.json), [materialize](runs/2026-11-03-materialize-forge-81851812/record.json), [reasoners](runs/2026-11-03-reasoners-forge-ea96e8f5/record.json) |
| [File classification](#file-classification) | `forge` and `atlas` | File path `62704d5b` | GO, ChEBI lite, 298 ORE EL (904 syntax/error parity files) | [record.json](runs/2026-11-03-file-classification-forge-62704d5b/record.json) |
| [Reference reasoners & Against ELK](#the-reference-reasoners-on-the-benchmark-host) | `forge` (bench lock) | Scaling `65a7591d`; earlier `80644aec`, `8e73284a`, `aa0a41a6`; ELK 0.6.0, Konclude 0.7.0-1138, Whelk 1.2.1, HermiT 1.4.5.519 | GO `2026-07-26`, ChEBI lite 256, largest ORE 2015 EL ontologies | [el-scaling](runs/2026-11-03-el-scaling-forge-65a7591d/record.json), [reasoners](runs/2026-11-03-reasoners-forge-ea96e8f5/record.json), [el-speed](runs/2026-11-03-el-speed-forge-80644aec/record.json), [go-chebi](runs/2026-11-02-go-chebi-forge-8e73284a/record.json), [elk](runs/2026-11-02-elk-forge-aa0a41a6/record.json) |
| [Classification time and memory](#classification-time-and-memory) | `forge` (bench and heavy locks); Namespace 4T (`--heap`) | Heap-counted `82d64aed` | GO, ChEBI lite, ORE 2015 EL and DL Uberon files | [el-complete](runs/2026-11-03-el-complete-forge-c4df06fe/record.json), [horn-cost](runs/2026-11-03-horn-cost-forge-320d4708/record.json), [horn-603](runs/2026-11-03-horn-forge-8966216c/record.json) |
| [Horn rules with individuals & vs Konclude](#horn-individuals) | `atlas` (13 GiB scope, benchmark and heavy locks) | Item 692; Konclude comparison `a599af6a` vs Konclude 0.7.0-1138; matched HermiT 1.4.5.519 (`-Xms1g -Xmx10g`) | 47 ORE 2015 DL Horn-with-individuals files, 300 generated Horn cases (seed 692) | [horn-individuals](runs/2026-11-10-horn-individuals-atlas-0f944b5c/record.json), [horn-konclude](runs/2026-11-28-horn-konclude-atlas-a599af6a/record.json), [horn-hermit](runs/2026-12-07-horn-hermit-atlas/record.json) |
| [Link products in runs](#link-products-in-runs) | `atlas` (13 GiB scope, no swap) | `b3` (`bd924609`) | `ore_ont_8737`, GO, ChEBI lite, `ore_ont_3836`, `ore_ont_13482`, Konclude 0.7.0-1138 | [record.json](runs/2026-11-10-el-threads-atlas-bd924609/record.json) |
| [Guarded Horn rules](#guarded-horn-rules-with-individuals) | `atlas` (built on `stanley`, Rust 1.99.1; Uberon control built on `wally`) | Correctness and witness diagnostic `c1619c37` | Assertion-heavy ORE DL files, GO, Uberon, 906 + 369 + 968 witness/generated cases | [guarded Horn](runs/sha256-e22cec10d3b9a13e2f28b723963b8eb98bf9a99d88e2b0e114f6c22aebe0b548/record.json), [witness](runs/sha256-5573f8d9ac3c19caf3a624027fa9dfa37fa574fe58ddb0f6aa7134e7f6b37859/record.json) |
| [Disjunctive bound beyond development set](#the-bound-on-the-disjunctive-attempt-beyond-the-development-set) | Boat `bx_ddthxzdc` | Commit `e45808db` (plus checkpoint diagnostic build) | 82 ORE 2015 DL final non-Horn files, dev set, disjoint generated copies | [record.json](runs/2026-11-28-disjunctive-bound-form-boat-e45808db/record.json) |
| [Default marker repair & side-table state](#default-marker-repair-and-side-table-state-items-1231-and-1247) | Boat `bx_azx7qhs7` | Patched `flip` (tree `edfabf58`, commit `748a4a4f`), `m1247` (tree `507cc20b`, commit `629fc9d7`), landed revision `4d50167b` | 33 generated sets (18,916 files, 36,360 usable rows), HermiT 1.4.5 | [record.json](runs/2026-11-28-dl-marker-default-boat-4d50167b/record.json) |

## Records

The [item 793 ELK incremental parity and timing record](runs/2026-12-01-incremental-elk-atlas-1c2b1bd0/record.json)
holds the 300-case parity receipts (`0:80` on `stanley`, `80:300` on `atlas`),
the 384-process default timing samples and 96-process `--no-coverage` GO and
ChEBI lite confirmation on `atlas`, the verbatim systemd scope journal and lock
invocations, the timing driver sources and the binary, jar and workload digests.

The [materialize record](runs/2026-11-03-materialize-forge-81851812/record.json) holds
every round of `materialize`, `reason` and the chain on GO and ChEBI lite, the binary
and data hashes, the comparison with ROBOT's materialize outputs and the warnings.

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
