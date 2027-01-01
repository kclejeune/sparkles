---
description: Published OWL 2 EL and DL classification results comparing Sparkles taxonomy agreement, coverage, runtime and memory against ELK and peer reasoners.
---

# OWL 2 EL and native DL classification results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Run environment and provenance](#run-environment-and-provenance)

These suites measure ontology classification (computing every implied subclass and equivalence relation) across biomedical ontologies (Gene Ontology, ChEBI lite), the standard ORE 2015 EL and DL corpora, incremental edits and restart reloads.

## Result index

- [Quiet forge ORE 2015 DL and EL corpus](#quiet-forge-ore-2015-dl-and-el-corpus)
- [Classification coverage](#classification-coverage), [reference agreement](#agreement), [ELK](#against-elk), [ROBOT](#robot) and [other reasoners](#reference-reasoners)
- [ORE 2015 DL parity](#ore-2015-dl-held-out-and-final-set), [Horn bounds](#horn-bounds-on-the-ore-2015-dl-held-out-and-final-set) and [Horn rules against Konclude](#the-horn-rules-with-individuals-against-konclude)
- [Incremental DL](#incremental-native-dl-classification), [incremental EL](#incremental-classification-against-elk) and [reload](#kept-classification-reload)
- [Rooted classification](#rooted-classification-by-default), [counting](#counting-by-default-on-ore-2015-dl-development-files) and [object keys](#object-key-encoding-per-key)

## Quiet forge ORE 2015 DL and EL corpus

On `forge` (Intel Core i5-13500, 20 CPUs, 15.6 GiB RAM; Sparkles DL on Linux 7.3.3,
reused Konclude/HermiT runs on Linux 7.2.9), build `daed58f82` completes all 591/591 ORE
2015 DL ontologies at 4T within 120 s and 10 GiB (292.37 s total; 588 strict including
`ore_ont_1194.owl` in 53.93 s, 3 lenient IRI in 0.60 s, 0 timeouts/partials/OOMs) and
590/591 at 1T (587 strict, 3 lenient in 0.83 s, `ore_ont_1194.owl` timeout). Konclude
0.7.0-1138 completes 583/591 at 4T (4 OOM, 3 timeout, 1 error) and 582/591 at 1T (6 OOM,
2 timeout, 1 error). HermiT 1.4.5.519 completes 459/591 under 30 s (128 timeout, 4
error). All 590 common 1T/4T outputs match byte-for-byte by SHA-256, all 591 4T outputs
match `fae32d79b`, and among 580 common strict completions vs Konclude, 575 match Konclude
and 4 (`ore_ont_15516.owl`, `ore_ont_2669.owl`, `ore_ont_15682.owl`, `ore_ont_9540.owl`)
match HermiT (1/580 lacks a carried-over oracle entry).

| Comparison | Common ok | Sparkles total (s) | Peer total (s) | Total speedup | Geomean speedup | Sparkles wins | Sparkles median (ms) | Peer median (ms) | Sparkles p95 (s) | Peer p95 (s) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| vs Konclude 0.7.0-1138 (4T) | 580 | **184.26** | 904.27 | 4.91× | 2.79× | **552 / 580 (95.2%)** | **70.7** | 172.0 | **1.74** | 8.12 |
| vs Konclude 0.7.0-1138 (1T) | 579 | **312.70** | 1,159.46 | 3.71× | 2.60× | **537 / 579 (92.7%)** | **87.8** | 170.7 | **3.33** | 8.94 |
| vs HermiT 1.4.5.519 (1T, 30 s) | 458 | **84.92** | 1,909.39 | **22.48×** | **25.73×** | **458 / 458 (100.0%)** | **48.0** | 1,136.4 | **0.70** | 24.11 |

Representative hard ORE 2015 DL ontologies from the same `forge` run:

| Ontology | Sparkles 4T (ms) | Sparkles 1T (ms) | Konclude 4T (ms) | Konclude 4T status |
|---|---:|---:|---:|---|
| `ore_ont_3215.owl` | **2,602.7** | 7,314.3 | 43,502.7 | ok |
| `ore_ont_7192.owl` | **4,167.9** | 6,992.1 | 120,379.4 | timeout |
| `ore_ont_9151.owl` | 2,076.1 | 3,539.1 | **797.9** | ok |
| `ore_ont_13912.owl` | 30.3 | **23.9** | 108.3 | ok |
| `ore_ont_15682.owl` | 99.9 | 210.2 | **78.1** | ok |
| `ore_ont_15803.owl` | **1,582.3** | 2,275.0 | 19,116.0 | ok |
| `ore_ont_4911.owl` | **3,700.1** | 8,632.5 | 17,210.2 | ok |
| `ore_ont_13647.owl` | **2,690.8** | 5,681.0 | 15,125.5 | ok |
| `ore_ont_9899.owl` | **277.6** | 335.4 | 499.3 | ok |
| `ore_ont_6132.owl` | **271.1** | 313.7 | 542.6 | ok |
| `ore_ont_7646.owl` | **24,380.2** | 47,661.4 | 42,058.4 | oom |
| `ore_ont_11553.owl` | **7,022.1** | 24,799.6 | 20,064.5 | oom |
| `ore_ont_11196.owl` | **8,190.2** | 28,891.9 | 20,961.7 | oom |
| `ore_ont_10621.owl` | **4,465.3** | 9,913.7 | 8,850.4 | ok |
| `ore_ont_1194.owl` | **53,932.6** | timeout | 23,951.5 | oom |

On the same quiet `forge` host, build `27b2cd3` classified all 298 ORE 2015 EL ontologies
at both thread counts in 70.00 s total (45.5 ms median, 1,558.3 ms p95) at 4 threads and
92.80 s total (36.1 ms median, 2,079.0 ms p95) at 1 thread, with 298 of 298 byte-identical
1T/4T SHA-256 outputs and without re-running the external oracle. Dedicated ELK and
Konclude agreement runs appear in [Agreement](#agreement). On the 315-file ORE 2015 DL
competition subset under the same 120 s and 10 GiB caps, build `27b2cd3` completed 314 of
315 files in strict mode at both 4 threads (122.77 s total, 63.1 ms median, 1,935.7 ms
p95, with `ore_ont_1194.owl` in 20.97 s) and 1 thread (233.00 s total, 80.1 ms median,
3,340.1 ms p95, with `ore_ont_1194.owl` in 62.63 s), with 314 of 314 byte-identical 1T/4T
SHA-256 outputs and one strict invalid-IRI parse reject (`ore_ont_9881.owl`).

| Corpus | Threads | Completed | Total wall (s) | Median (ms) | p95 (ms) |
|---|---:|---:|---:|---:|---:|
| ORE 2015 EL (`27b2cd3`) | 4 | 298 / 298 | **70.00** | 45.5 | **1,558.3** |
| ORE 2015 EL (`27b2cd3`) | 1 | 298 / 298 | 92.80 | **36.1** | 2,079.0 |
| ORE 2015 DL 315-file subset (`27b2cd3`) | 4 | 314 / 315 | **122.77** | **63.1** | **1,935.7** |
| ORE 2015 DL 315-file subset (`27b2cd3`) | 1 | 314 / 315 | 233.00 | 80.1 | 3,340.1 |

See [DL 591-file summary.json](runs/2026-12-16-ore-dl-forge-daed58f82/summary.json), [EL 298 / DL 315 summary.json](runs/2026-12-28-ore-el-dl-forge-27b2cd3/summary.json) and [prior EL summary.json](runs/2026-12-15-ore-dl-el-forge-fae32d79b/summary.json) for the immutable records.

## Checked finite models on the rooted wine ablations

On `wally` (work limit 524,288, 1 and 4 threads, cautious and eager), both ablated wine
ontologies hit the search bound and returned partial taxonomies with unknown consistency,
agreeing with HermiT and Konclude on signature, equivalence nodes and unsatisfiable classes
while missing 72 transitive subclass pairs each ([details](../../specs/F24-owl-classification/SPEC.md#checked-finite-models-for-counted-frontiers)).

| Ablated input | Checked models | Excluded axioms | Missing direct edges | Extra direct edges |
|---|---:|---:|---:|---:|
| `ore_ont_9890` | 5 | 87 | 25 | 11 |
| `ore_ont_13545` | 16 | 61 | 25 | 11 |

## Classification coverage

The [Atlas checks](runs/2026-12-13-coverage/atlas.json) used the same four-thread
classifier from `fe929d19` with a 180-second limit per input. For each reported
match, the taxonomy was byte-identical to a Sparkles result checked against
the named reference. Classification checks the class hierarchy. It does not
test query answers or materialization.

| Input | Sparkles result | Reference agreement |
|---|---|---|
| ChEBI | Complete, 238,370 classes | ELK and Konclude agreed. |
| OWL2Bench QL and RL, one and five universities each | All four complete | Konclude agreed on all four. HermiT agreed on both QL inputs and RL at one university. |
| `ore_ont_205` | Complete, 5,496 classes | HermiT and Konclude agreed on the hierarchy and equivalent classes. |
| MONDO | Both runs complete, 63,607 classes and 47 unsatisfiable classes | Both runs produced identical taxonomies. No complete independent reference was available. |
| OWL2Bench DL, one and five universities | Both partial, with 19 excluded axioms each | Neither run established consistency for the full input. |
| `ore_ont_1194` and `ore_ont_15687` | Both partial | Both processes exited successfully, but neither certified the full input. |

The [384-file Forge sweep](runs/2026-12-13-coverage/forge.json) on `00ff1d292`
recorded 369 complete classifications, 12 partial results, two timeouts and
one error. It used corrected IRIs in two files. The sweep measured coverage.
The reference checks below use different builds and input sets.

## ORE 2015 DL held-out and final set

The baseline on build `d8c62b212` covered 384 held-out and final ORE 2015 DL inputs on Boat (4 threads,
default settings, strict taxonomy parity against Konclude and HermiT, zero soundness
mismatches on complete results, [analysis](../../specs/F24-owl-classification/SPEC.md#outcome)).
Both final parse rejects contain invalid IRIs. Boat timings are approximate.

| Split | Inputs | Complete | Partial | Sparkles timeout | Parse rejected | Inconsistent | Konclude exact | HermiT exact | HermiT timeouts | HermiT errors |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Held-out | 197 | 126 | 70 | 1 | 0 | 3 | 126/126 | 120/120 | 4 | 2 |
| Final | 187 | 123 | 62 | 0 | 2 | 4 | 123/123 | 116/116 | 3 | 4 |
| Combined | 384 | 249 | 132 | 1 | 2 | 7 | 249/249 | 236/236 | 7 | 6 |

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

`dl-oiq` and `dl-q` account for 116 of the 132 partial results. Parity checks cover
complete results with an available reference only.

## Horn bounds on the ORE 2015 DL held-out and final set

Adding [Horn bounds](../../specs/F24-owl-classification/SPEC.md#horn-bounds-after-a-fallback),
[guarded bounds](../../specs/F24-owl-classification/SPEC.md#guarded-upper-bounds) and
[assigned picks](../../specs/F24-owl-classification/SPEC.md#assigned-picks) settles 78
additional inputs on Forge (4 threads, 180 s limit, 904 s total on a shared host), with
Tier D settling `ore_ont_1853` directly:

| Configuration | Complete | Partial | Timeout | Settled by the bounds | With a module's rows | Inconsistent among them |
|---|---:|---:|---:|---:|---:|---:|
| Assigned picks and lemmas | 345 | 38 | 1 | 78 | 27 | 3 |

Strict Konclude parity on Atlas across the 79 newly settled inputs
([first batch](runs/2026-12-09-horn-bounds-konclude-atlas/record.json),
[second batch](runs/2026-12-09-assigned-bounds-konclude-atlas/record.json)):

| Check | Inputs | Agree |
|---|---:|---:|
| Taxonomy | 56 | 56 |
| Consistency | 56 | 56 |
| Named types of individuals | 56 | 55 |
| Taxonomy, guarded and assigned bounds | 23 | 23 |
| Consistency, guarded and assigned bounds | 23 | 23 |
| Named types of individuals, guarded and assigned bounds | 23 | 23 |

The single realization difference is `ore_ont_10929`, where Konclude omits asserted and
one-step defined types for 1,817 individuals that Sparkles reports. Konclude crashes with
SIGSEGV on `ore_ont_10860` (uncompared), and 31 inputs with anonymous individuals converted
Konclude's output without input declarations.

### Split upper bounds and the SRIQ(D) module tableau

Seven additional modules classify completely on Forge (4 threads, cautious, byte-identical
across 1/4 threads and cautious/eager, strict taxonomy and realization match with Konclude
across 189,316 classes). Four other inputs exhausted the memory budget before bounds ran.

| Input | Module axioms | Forge 4-thread cautious time |
|---|---:|---:|
| `ore_ont_1603` | 1,086 | 2.7 s |
| `ore_ont_11554` | 668 | 7.8 s |
| `ore_ont_7532` | 3,228 | 13.3 s |
| `ore_ont_11695` | 43,592 to 43,991 | 13.5 s |
| `ore_ont_13229`, `ore_ont_5162`, `ore_ont_9791` | 43,592 to 43,991 | 21.4 to 22.2 s |

## Constructs outside the datatype checker and named data values on the ORE 2015 DL set

[Datatype bounds](../../specs/F24-owl-classification/SPEC.md#bounds-for-constructs-outside-the-datatype-checker)
and named-value checks settle undefined datatypes, non-OWL literals and `pattern` facets
(shared Forge sweep, 4 threads, 180 s limit, SWRL rules excluded,
[record](runs/2026-12-09-shape-bounds-forge/record.json)):

| Build | Complete | Partial | Timeout | Sweep time |
|---|---:|---:|---:|---:|
| With the bounds and the named values | 328 | 56 | 0 | 642 s |

| Input | Time | How it is settled |
|---|---:|---|
| `ore_ont_16632` | 0.17 s | A named `xsd:integer` value violates an `xsd:string` range, making the ontology inconsistent. |
| `ore_ont_3816` | 0.62 s | After checking named values, the first Horn lower bound proves inconsistency. |
| `ore_ont_1270` | 2.2 s | One bound covers 33 undefined datatypes used as property ranges. |
| `ore_ont_12955` | 0.36 s | Horn reasoning settles both bounds for six literals with an unexpanded `xsd:dateTime` datatype. |
| `ore_ont_9600` | 0.02 s | Two bounds cover five patterns. |
| `ore_ont_2669` | 0.25 s | Horn reasoning proves the lower bound inconsistent for one `rdfs:Literal` value. |

Konclude parity on Atlas (with `DLSafeRule` stripped from `ore_ont_2669` and `ore_ont_2526`,
which Konclude does not parse):

| Check | Inputs | Agree |
|---|---:|---:|
| Taxonomy | 7 | 7 |
| Consistency | 7 | 7 |
| Named types of individuals | 7 | 7 |

For SWRL rules, see [DL-safe SWRL rule evaluation](#dl-safe-swrl-rule-evaluation).

### DL-safe SWRL rule evaluation

All three ORE 2015 DL files containing `DLSafeRule` axioms produce byte-identical
taxonomies and realizations on Forge across 1/4 threads and cautious/eager expansion:

| Input | Rules | Outcome | `forge` wall time | Reference comparison |
|---|---:|---|---:|---|
| `ore_ont_2526` | 3 cyclic rules | Consistent, complete (64 classes, 16 individuals, 55 assertions) | 1.77 to 1.99 s | Matches Konclude 0.7.0-1138 on `atlas` strictly on reduced taxonomy (66 nodes, 68 edges) and realization (55 assertions). |
| `ore_ont_10860` | 17 rules (1 with Stanford SWRLTab built-ins) | Inconsistent, complete (176 unsatisfiable classes) | 1.32 to 1.38 s | A rule without built-ins derives an object-property assertion from disjoint department and clinic classes, contradicting `ObjectExactCardinality(0)`. Konclude crashed on this input. |
| `ore_ont_2669` | 8 rules | Inconsistent, complete (89 unsatisfiable classes) | 0.23 to 0.24 s | Inconsistent from its OWL lower bound and confirmed inconsistent by Konclude without rules. |

## Incremental native DL classification

Approximate Boat measurements (`incremental_classify --edits 10 --seed 7 --check`) remove
and restore 10 axioms across three generated workloads: Horn with individuals/keys/data
(11,517 axioms, 3,007 classes, 1,500 individuals), counting ALCHIQ (3,670 axioms, 1,680
classes) and Tier D data+counting (2,642 axioms, 1,201 classes). All 240 edits matched
fresh classification. On Tier D, 2 of 20 operations removed/restored a datatype restriction
and triggered a full rebuild (raising peak classifier memory 24.5% during index overlap),
while retained memory stayed within 0.4% of cold across all rows.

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

### Atlas confirmation

Pinned P-core ABBA confirmation on Atlas (3 rounds Horn, 5 rounds counting,
[record](runs/2026-11-30-incremental-dl-atlas-65308d5e/record.json)) matched fresh
classification on all 300 edits (reusing state on 232 of 240 primary edits). Cells show
pooled fresh removal / kept removal / kept return medians (ms) and min–max round speedups.
Four-thread Horn cold samples varied substantially, limiting precision for small effects.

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

Median memory (MiB, `VmHWM` reset before each call, retained classifier memory within
0.34% of cold):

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

Fallback controls (edits that force a full rebuild, where counting ALCHIQ rebuilds add 10–11%
over fresh removal while Horn and Tier D stay near parity):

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

## Incremental classification against ELK

Across 300 EL cases (298 ORE EL, GO and ChEBI lite), all 5,400 strict edit/restore
comparisons between Sparkles (`--el-only`) and ELK 0.6.0 passed, and both stayed
incremental on all 600 edits ([record](runs/2026-12-01-incremental-elk-atlas-1c2b1bd0/record.json)).
Atlas P-core timings below exclude parsing and taxonomy export. Peak RSS intervals differ:
Sparkles resets `VmHWM` post-parse, while ELK reports cumulative process peak including
parsing. Retained Sparkles memory grew by at most 6.7%.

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

Sparkles took less time than ELK on fresh classification (1.9–81×), synthetic additions (1.9–8.6×)
and `ore_ont_3524` removal, while ELK is faster on most large-ontology edits and restores
(1.5–6.6× on ORE restores). On GO and ChEBI lite, Sparkles' incomplete-class coverage pass
(which ELK does not run) accounts for ~780–985 ms per edit. Disabling it (`--no-coverage`,
10 edits/restores per process, 3 ABBA rounds) narrows the gap, though ELK remains 1.9–8.1×
faster on later removals because Sparkles rebuilds indexes and taxonomy around 0.2–19.8 ms
saturation:

| Case | Threads | Sparkles `--no-coverage` cold / fresh (ms) | Sparkles later removal / restore (ms) | Sparkles fresh / kept round range | ELK cold / fresh (ms) | ELK later removal / restore (ms) | Sparkles / ELK kept round range |
|---|---:|---:|---:|---:|---:|---:|---:|
| GO 2026-07-26 | 1 | **328.0 / 327.7** | 89.9 / 88.8 | 3.64–3.64× | 4,999.7 / 5,417.5 | **48.0 / 46.1** | 1.86–1.93× |
| GO 2026-07-26 | 4 | **132.5 / 132.8** | 61.3 / 60.0 | 2.15–2.18× | 1,720.6 / 1,766.0 | **18.8 / 17.2** | 3.18–3.56× |
| ChEBI lite 256 | 1 | **1,222.4 / 1,222.9** | 612.4 / 610.2 | 1.99–2.00× | 13,298.7 / 12,957.0 | **119.1 / 113.5** | 4.63–6.01× |
| ChEBI lite 256 | 4 | **496.8 / 499.0** | 308.2 / 306.9 | 1.62–1.64× | 4,462.2 / 4,482.2 | **38.7 / 37.9** | 7.61–8.07× |

### Wide intersection probing and sorted edit batches

On a quiet `forge` Intel host (Intel Core i5-13500, Linux 7.3.3, release builds with `CARGO_PROFILE_RELEASE_DEBUG=0`), a 3-round interleaved comparison of `feb6c3357` against `0d298f4c7` and ELK 0.6.0 exercises GO (`go.ofn`, SHA-256 `472e010745089b1c9c8651e9eb1d0fab4c7d1d402973d62323b419e6f31b0318`) and ChEBI lite (`chebi_lite.ofn`, SHA-256 `6a35ae15db3dcb3e75b6b222e68794fb7ed9e3c485d422c109fe815592fceb1b`) across one, four and eight threads and removal batches of 1, 100, 500 and 2,000. All 24 correctness checks passed, and no cell ran slower than `feb6c3357` across all three rounds. Medians are taken over the three rounds for the first removal timing in each cell.

| Cell | Base median (ms) | Tip median (ms) | Delta | ELK 0.6.0 median (ms) | ELK / tip | Step 0 base to tip (ms) | First edit base to tip (ms) |
|---|---:|---:|---:|---:|---:|---:|---:|
| `go-t1-b1` | 23.84 | 23.87 | +0.2% | 17.00 | 0.71× | 13.98 to 14.03 | 60.25 to 60.08 |
| `go-t1-b100` | 35.01 | 32.88 | −6.1% | 141.01 | 4.29× | 19.21 to 17.82 | 127.74 to 114.52 |
| `go-t1-b500` | 99.42 | 84.29 | −15.2% | 562.41 | 6.67× | 42.98 to 30.11 | 149.82 to 131.51 |
| `go-t1-b2000` | 246.24 | 208.31 | −15.4% | 1259.82 | 6.05× | 87.31 to 56.25 | 281.23 to 227.51 |
| `go-t4-b1` | 25.91 | 26.35 | +1.7% | 17.27 | 0.66× | 15.64 to 16.00 | 49.74 to 48.35 |
| `go-t4-b100` | 35.33 | 33.38 | −5.5% | 42.79 | 1.28× | 21.54 to 20.12 | 89.53 to 74.03 |
| `go-t4-b500` | 79.73 | 63.77 | −20.0% | 219.04 | 3.43× | 45.38 to 33.01 | 103.99 to 84.39 |
| `go-t4-b2000` | 168.94 | 129.56 | −23.3% | 452.75 | 3.49× | 90.57 to 60.98 | 194.99 to 142.19 |
| `go-t8-b1` | 24.05 | 24.18 | +0.5% | 17.34 | 0.72× | 14.30 to 14.41 | 43.36 to 41.63 |
| `go-t8-b100` | 32.62 | 30.47 | −6.6% | 42.87 | 1.41× | 19.24 to 18.01 | 75.48 to 62.40 |
| `go-t8-b500` | 74.65 | 57.79 | −22.6% | 169.28 | 2.93× | 43.81 to 31.50 | 90.43 to 71.30 |
| `go-t8-b2000` | 152.56 | 116.48 | −23.7% | 385.92 | 3.31× | 89.19 to 58.23 | 174.10 to 122.40 |
| `chebi_lite-t1-b1` | 97.01 | 97.44 | +0.4% | 57.72 | 0.59× | 53.90 to 53.87 | 427.92 to 427.67 |
| `chebi_lite-t1-b100` | 119.18 | 118.22 | −0.8% | 366.94 | 3.10× | 71.94 to 72.00 | 452.87 to 448.03 |
| `chebi_lite-t1-b500` | 155.90 | 155.72 | −0.1% | 363.09 | 2.33× | 83.77 to 83.50 | 513.91 to 510.64 |
| `chebi_lite-t1-b2000` | 396.07 | 381.48 | −3.7% | 2276.99 | 5.97× | 103.53 to 102.22 | 727.12 to 701.05 |
| `chebi_lite-t4-b1` | 101.94 | 102.14 | +0.2% | 54.28 | 0.53× | 59.56 to 59.56 | 244.74 to 245.34 |
| `chebi_lite-t4-b100` | 123.78 | 124.14 | +0.3% | 95.36 | 0.77× | 78.81 to 77.22 | 256.86 to 262.64 |
| `chebi_lite-t4-b500` | 159.33 | 154.11 | −3.3% | 130.87 | 0.85× | 88.62 to 87.20 | 308.39 to 298.98 |
| `chebi_lite-t4-b2000` | 362.95 | 353.13 | −2.7% | 837.57 | 2.37× | 111.77 to 107.78 | 489.47 to 466.94 |
| `chebi_lite-t8-b1` | 96.49 | 95.77 | −0.7% | 48.33 | 0.50× | 54.40 to 54.44 | 233.21 to 220.14 |
| `chebi_lite-t8-b100` | 118.14 | 134.87 | +14.2% | 61.47 | 0.46× | 73.58 to 72.74 | 239.22 to 237.65 |
| `chebi_lite-t8-b500` | 150.72 | 151.93 | +0.8% | 113.96 | 0.75× | 87.65 to 83.77 | 275.61 to 280.50 |
| `chebi_lite-t8-b2000` | 385.17 | 339.67 | −11.8% | 718.95 | 2.12× | 121.78 to 115.66 | 465.14 to 462.12 |

Wide intersection probing lowers step 0 retraction time on large GO batches from 90.57 to 60.98 ms at four threads (`go-t4-b2000`) and from 89.19 to 58.23 ms at eight threads (`go-t8-b2000`), cutting total removal medians by 23.3% and 23.7% respectively. On ChEBI lite batch 2,000, removals improve by 11.8% at eight threads and 3.7% at one thread. Sparkles stays ahead of ELK 0.6.0 on all GO batches of 100 to 2,000 across every thread count, all single-thread cells except `b1`, and ChEBI lite batch 2,000 at every thread count, while ELK 0.6.0 remains faster on `b1` single-axiom edits and on multi-thread ChEBI lite batches of 100 and 500. Two GO batch 2,000 cells remain above the earlier `e50990dc8` baseline of 114.1 ms at four threads and 93.7 ms at eight threads.

### Removing 2,000 EL axioms

On the reference Core i5-13500, removing 2,000 axioms changed median classification
time by less than 0.4% on two ORE 2015 files. The synthetic case has 50,000
independent pairs of named classes. The edit cleared 1,983 contexts there,
and the new build ran faster in all six pairs.

| Input | v0.1.0 median | `cd7a5d64d1` median | Classes after removal | Direct edges |
|---|---:|---:|---:|---:|
| GO, `ore_ont_10175` | 159.418 ms | 158.866 ms | 39,007 | 64,220 |
| BioChEBI, `ore_ont_13224` | 178.361 ms | 178.542 ms | 44,354 | 68,485 |
| Synthetic | 61.726 ms | 56.974 ms | 100,001 | 100,001 |

The [paired runs](runs/sha256-0930b0d778494b8bc2ce8e3c4c86ea7a0bda1b21728291e616eb06b9b756d5e4/record.json) alternate `2c792011d5` and `cd7a5d64d1` on one
performance core. Each process used seed 7 for the first batch. The timer
covers classification after removal. The retained classifier matched fresh
classification after both removal and restoration on every run.

## Rooted classification by default

On Boat (206 readable ORE 2015 DL dev files, 3,040 generated/hand DL cases, 302 EL parity
runs), enabling rooted classification by default matched HermiT on all 49 complete ORE DL
files (0 unsound subsumptions across 96 HermiT-completed files) and all 2,554 complete
generated cases (zero EL taxonomy diffs). Files that hit rooted/counting bounds took longer
(`ore_ont_16462` 622.8 to 10,117.0 ms, `ore_ont_10754` 21.1 to 804.6 ms and 15.4 to 690.5 MiB).
Full logs are stored in the [DL agreement](runs/item-823-rooted-default/ore-dev-hermit-summary.json), [generated cases](runs/item-823-rooted-default/gen3000-report.json) and [EL agreement](runs/item-823-rooted-default/el-parity-boat-timing.json) records.

| File | Outside (`--no-rooted` to default) | `--no-rooted` 4t ms | Default 4t ms | HermiT 1.4.5.519 parity |
|---|---:|---:|---:|---|
| `ore_ont_10321` | 1 to 0 | 0.6 | 1.0 | Exact match, complete |
| `ore_ont_10362` | 3 to 0 | 1.0 | 12.6 | Exact match, complete |
| `ore_ont_5857` | 38 to 0 | 770.4 | 1,819.3 | Exact match, complete |
| `ore_ont_9904` | 6 to 0 | 0.9 | 38.6 | Exact match, complete |
| `ore_ont_15803` | 16 to 0 | 941.1 | 3,117.2 | Complete. HermiT timed out at 120 s on Boat. Taxonomy matched `--no-rooted`. |
| `ore_ont_3250` | 19 to 15 | 0.5 | 118.5 | Sound partial (0 extra pairs) |
| `ore_ont_10006` | 12 to 2 | 69.4 | 1,817.9 | Sound partial (byte-equal to unrooted) |

Pinned P-core Atlas ABBA timing on EL inputs ([record](runs/item-823-rooted-default/intel-el-atlas-r3.json))
found 7 of 10 configurations within noise and +0.67% to +0.72% on three single-thread ORE
files:

| File | Threads | `--no-rooted` median ms | Default median ms | Paired median ratio | 95% bootstrap interval | Delta ms |
|---|---:|---:|---:|---:|---|---:|
| `go.ofn` | 1 | 308.35 | 307.60 | 0.9977x | `[0.9945, 1.0016]` | -0.74 |
| `go.ofn` | 4 | 108.96 | 108.94 | 1.0004x | `[0.9950, 1.0040]` | -0.01 |
| `chebi_lite.ofn` | 1 | 765.17 | 765.15 | 1.0002x | `[0.9978, 1.0051]` | -0.03 |
| `chebi_lite.ofn` | 4 | 291.94 | 291.09 | 0.9980x | `[0.9937, 1.0051]` | -0.84 |
| `ore_ont_15059.owl` | 1 | 1,016.05 | 1,016.69 | 1.0002x | `[0.9957, 1.0054]` | +0.64 |
| `ore_ont_1559.owl` | 1 | **926.80** | 931.26 | 1.0070x | `[1.0040, 1.0142]` | +4.46 |
| `ore_ont_3836.owl` | 1 | 465.88 | 468.97 | 1.0053x | `[0.9874, 1.0075]` | +3.09 |
| `ore_ont_3524.owl` | 1 | **535.41** | 538.95 | 1.0067x | `[1.0048, 1.0120]` | +3.54 |
| `ore_ont_13482.owl` | 1 | **909.40** | 916.77 | 1.0072x | `[1.0045, 1.0099]` | +7.37 |
| `ore_ont_868.owl` | 1 | 1,459.28 | 1,460.31 | 1.0011x | `[0.9990, 1.0021]` | +1.02 |

## Per-holder witness inequalities beside counted loops

Across 640 DL fixtures on Boat against HermiT 1.4.5.519, zero modes reported errors or
unsound subsumptions:

| Mode | Complete | Exact HermiT matches | Excluded axioms | Over bound |
|---|---:|---:|---:|---:|
| Counting off (run default), 1T | 291 | 579 | 1,030 | **0** |
| Counting, 1T | **440** | **604** | **532** | 2 |
| Counting, 4T | **440** | **604** | **532** | 2 |
| Counting eager, 4T | **440** | **604** | **532** | 2 |
| Counting, no number order, 1T | 438 | **604** | 545 | 4 |
| Counting, no number order, 4T | 438 | **604** | 545 | 4 |

## Counting by default on ORE 2015 DL development files

Screening 206 readable ORE 2015 DL development files on Boat (4 threads, 300 s limit)
completed `ore_ont_6485`, `ore_ont_6952` and `ore_ont_10140` with exact Konclude parity.

## Datatype components above the eager cap

On `stanley`, Sparkles completed `ore_ont_6446` (15 outside-EL axioms, 35 classes,
inconsistent) and two 375-class synthetic ontologies (370 singleton values each) within
the default 262,144 counting bound on 1 and 4 threads, matching HermiT exactly
([record](runs/2026-12-08-above-cap-stanley/README.md)).

## Data attempts in counting classification

Approximate single-thread Boat medians across ORE 2015 DL development files (all complete
answers matched HermiT):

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

Approximate Boat timings on `bench_abox.ofn` (60,668 axioms, 5,000 class assertions, 3,000
object-property assertions, 112,665 triples, 11 rounds). All 99 checks matched fresh
classification. Classifier estimates exclude facade maps and process RSS (max kept-insert
peak was 27.96 MiB on 1 thread and 56.18 MiB on 4).

| Mode | Threads | Kept add (ms) | Fresh add (ms) | Kept del after DL query (ms) | Fresh del (ms) | DL instances kept / fresh (ms) | Kept / fresh classifier estimate (MiB) |
|---|---:|---:|---:|---:|---:|---:|---:|
| Default | 1 | **37.33** (`idx=19.22`, `sat=0.19`, `tax=3.67`) | 355.87 (9.53×) | **106.13** | 326.41 (3.08×) | **138.18** / 368.77 (2.67×) | 26.49 / **22.41** |
| Default | 4 | **24.43** (`idx=14.32`, `sat=0.26`, `tax=3.42`) | 331.49 (13.57×) | **85.04** | 324.01 (3.81×) | **98.16** / 362.23 (3.69×) | 29.82 / **23.64** |
| EL-only | 1 | **36.81** (`idx=15.57`, `sat=0.17`, `tax=3.91`) | 356.87 (9.69×) | **103.60** | 322.01 (3.11×) | **119.31** / 338.71 (2.84×) | 26.49 / **22.41** |

## Rooted at-most agreement

On 6,000 generated ontologies (1/4 threads, cautious/eager, Boat), all complete answers
matched HermiT ([record](runs/2026-11-28-rooted-atmost-boat/record.json),
[archive](runs/2026-11-28-rooted-atmost-boat/agreement.tar.gz)). The parser rejected 377
duplicate-union inputs (collapsing duplicates yielded 1,448 complete matches in 1,508 runs).

| Generated set | Ground counting complete | Ground counting disagreements |
|---|---:|---:|
| At-most | 10,128 | 0 |
| Qualified at-most | 10,710 | 0 |

## Repeated counting products

Differential parity on Boat across the two sets above plus 23,329 generated/hand-written
inputs ([record](runs/2026-11-28-counting-products-boat/record.json),
[raw](runs/2026-11-28-counting-products-boat/results.tar.xz)):

| Inputs and route | Attempts | Parsed | Complete | Checked | Disagreements |
|---|---:|---:|---:|---:|---:|
| At-most, rooted counting | 12,000 | 10,492 | 10,144 | 10,144 | 0 |
| Qualified at-most, rooted counting | 12,000 | 12,000 | 10,898 | 10,898 | 0 |
| Test corpora, rooted counting | 93,316 | 90,472 | 34,928 | 34,704 | 0 |
| Test corpora, rooted | 93,316 | 90,472 | 17,926 | 17,858 | 0 |
| Test corpora, counting | 93,316 | 90,472 | 5,992 | 5,980 | 0 |

## Object-key encoding per key

Across 95 generated key ontologies on Boat (1/4 workers, zero unsound subsumptions),
automatic per-key selection combines pair encoding for bounded keys with factored encoding
for wide sparse keys:

| Encoding | Exact matches with HermiT out of 190 runs |
| --- | ---: |
| Per-key choice | **124** |
| Pair encoding forced | 110 |
| Factored encoding forced | 94 |

Single-worker approximate Boat timings (paired keys hit the work bound from 22 names,
bounded enumerations from 6 names):

| Case | Derived conclusions | Classification time | Peak RSS |
| --- | ---: | --- | --- |
| Sparse, 48 names and 2 properties | 1,383 | 310 ms | 394 MiB |
| Sparse, 96 names and 2 properties | 49,361 | 24 ms | 26.3 MiB |
| Paired, 64 names and 2 properties | work bound | 244 ms | 136 MiB |

Forcing factored encoding on the 48-name sparse case cuts time to 14–18 ms at 22 MiB.

## Kept classification reload

Persistent datasets persist kept classifications in `<store-root>/kept-classification/`
(binary `SPKCLSF` v1) to avoid reclassifying on restart.

### Kept classification reload after a restart

Five Atlas rounds (8 threads, 13 GiB scope, no swap,
[record](runs/2026-11-29-kept-restart-atlas-1900f74c/record.json)) compared cold `classify()`,
reopen-and-reuse `classify()` and direct kept reads (including SHA-256 verification and
taxonomy validation). SNOMED CT is unavailable to the project, so a 370,001-class synthetic
EL ontology matches its class count. All rounds produced identical taxonomy fingerprints.

| Ontology | Classes | Quads | File size | Cold `classify` median | Cold classifier stages median | Reload kept read median | Reload `classify` median | Speedup vs cold `classify` | Speedup vs cold stages |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Gene Ontology (`go.ofn`) | 51,986 | 267,499 | 3.11 MB | 789.50 ms | 215.74 ms | **15.71 ms** | 517.35 ms | **50.3x** | **13.7x** |
| ChEBI lite (`chebi_lite.ofn`) | 238,150 | 975,615 | 14.83 MB | 2,862.81 ms | 625.61 ms | **78.99 ms** | 2,057.41 ms | 36.2x | 7.9x |
| Synthetic SNOMED-scale EL | 370,001 | 1,405,968 | 18.05 MB | 4,526.21 ms | 1,030.27 ms | **110.62 ms** | 3,140.41 ms | 40.9x | 9.3x |

Speedups divide cold times by the direct kept-read median. Calling `classify()` after
restart still opens the ontology to populate `Classified`, skipping saturation, coverage
and persistence.

## Agreement

Sparkles matches ELK 0.6.0 on GO, ChEBI lite and all 298 ORE 2015 EL ontologies
(11,183,153 classes, 13,144,288 direct edges, 1 and 8 threads, including inconsistent
`ore_ont_6720`, [record](runs/2026-11-02-ore-elk-agreement-aa0a41a6/record.json)). Both
exclude one `InverseObjectProperties` axiom each on GO and ChEBI lite. Sparkles also
matches GO's asserted release hierarchy (57,456 edges) and the transitive reduction of
ChEBI lite's asserted hierarchy (296,173 direct edges). SNOMED CT was not tested.

### Complete reasoner

HermiT 1.4.5.519 matched both Sparkles and ELK on all 36 ORE EL files where either EL
reasoner reported partial axiom use or possible incompleteness. On four small range-plus-individual
test ontologies (`crates/sparkles-owl/tests/integration/classify.rs`), Sparkles, HermiT,
Konclude and Whelk derive three entailments/inconsistencies that ELK misses.

### Complete EL

On the [OWL 2 EL coverage run](runs/2026-11-03-el-complete-agreement-c4df06fe/record.json),
Sparkles reported zero partially used axioms across all 298 ORE EL files and matched ELK
everywhere (and Konclude everywhere except [GO](#whelk-and-konclude)). On 400 generated
OWL 2 EL ontologies (seed 587, `tests/el_fixtures.rs`), Sparkles matched HermiT on all
400 (76 inconsistent), while Konclude crashed on 10 and differed from HermiT on 4.

### Whelk and Konclude

Konclude 0.7.0-1138 matches Sparkles on all 298 ORE EL files and ChEBI lite. On GO,
Konclude derives 14 additional subsumptions (7 direct edges) via the one non-EL axiom
`InverseObjectProperties(part_of has_part)` that EL reasoners omit. Whelk 1.2.1 matches
on GO, ChEBI lite and 296 ORE files, missing 401 subsumptions on `ore_ont_412` and hitting
the 12 GiB laptop cap on `ore_ont_3524`
([record](runs/2026-11-02-reasoners-agreement-91a7b160/record.json)).

## ROBOT

`sparkles ontology reason`, `reduce`, `relax` and `materialize` mirror ROBOT 1.9.11
defaults and chain in memory without intermediate disk I/O.

### ROBOT workflows

All four commands and the `reason relax reduce` chain match ROBOT 1.9.11 (bundled ELK
0.6.0) axiom for axiom on GO and ChEBI lite, including annotations:

| Output | GO axioms | GO logical axioms | ChEBI lite axioms | ChEBI lite logical axioms |
|---|---:|---:|---:|---:|
| `reason` | 622,357 | 96,847 | 1,682,146 | 424,904 |
| `reduce` | 608,460 | 82,950 | 1,658,143 | 400,901 |
| `relax` | 617,214 | 91,704 | 1,666,767 | 409,525 |
| `reason relax reduce` | 622,357 | 96,847 | 1,677,573 | 420,331 |

End-to-end Forge medians (3 runs, RDF/XML to functional-style, seconds and peak RSS MiB,
ROBOT with 8 GiB heap, [record](runs/2026-11-03-robot-commands-forge-71fcf893/record.json),
[ROBOT reason](runs/2026-11-03-reasoners-forge-ea96e8f5/record.json)):

| Run | GO time | GO peak RSS | ChEBI lite time | ChEBI lite peak RSS |
|---|---:|---:|---:|---:|
| `robot reason` | 14.04 | 3,597 | 30.63 | 8,287 |
| `sparkles ontology reason` | 3.45 | 1,525 | 7.74 | 2,516 |
| `sparkles ontology reduce` | 3.49 | 1,521 | 8.30 | 2,508 |
| `sparkles ontology relax` | 3.04 | 1,492 | 5.70 | **2,499** |
| `sparkles ontology reason relax reduce` | 3.87 | 1,527 | 10.27 | 2,516 |
| `sparkles ontology classify` | **2.77** | **1,374** | **5.61** | 2,563 |

Approximate single-run laptop scale reference for ROBOT commands (8 GiB heap, under load,
not comparable with Forge):

| Run | GO time | GO peak RSS | ChEBI lite time | ChEBI lite peak RSS |
|---|---:|---:|---:|---:|
| `robot reason` | 21.2 | 3,743 | 40.3 | 7,361 |
| `robot reason` from the functional-style file | 7.1 | 1,255 | 21.1 | 4,549 |
| `robot reduce` | 12.5 | 2,080 | 44.0 | 7,570 |
| `robot relax` | 9.0 | 1,491 | 14.8 | 2,279 |
| `robot materialize` | 14.4 | 2,106 | 37.7 | 7,509 |
| `robot reason relax reduce` | 23.2 | 7,088 | 68.4 | 8,612 |

### Materialize

Single-property materialization (`BFO:0000050` on GO, `RO:0000087` on ChEBI lite) matches
`robot materialize` axiom for axiom. Forge medians (3 runs, RDF/XML to functional-style,
[record](runs/2026-11-03-materialize-forge-81851812/record.json)):

| Run | GO time | GO peak RSS | ChEBI lite time | ChEBI lite peak RSS |
|---|---:|---:|---:|---:|
| `sparkles ontology reason` | 3.47 | 1,520 | 8.77 | 2,506 |
| `sparkles ontology materialize` with one property | 3.31 | 1,522 | 8.32 | 2,824 |
| `sparkles ontology materialize` with every property | 4.20 | 1,681 | 14.89 | 5,084 |
| `sparkles ontology materialize --term RO:0002211` | 3.42 | 1,519 | | |
| `sparkles ontology reason materialize reduce` | 4.14 | 1,530 | | |

Each materialized property adds named restriction classes (~280–318 MiB per property on
ChEBI lite, 161 MiB across all nine on GO). ROBOT parity covered the single-property runs
only.

## File classification

End-to-end `sparkles ontology classify FILE` Forge medians (5 rounds, seconds and peak
RSS MiB). Functional-style parses directly in parallel, whereas RDF/XML spends most of its
time in single-threaded reverse mapping (0.57 s parse / 1.4 s map on GO, 0.81 s / 2.9 s
on ChEBI lite on Atlas). Unlike [`robot reason`](#robot-workflows), `classify` writes only
the taxonomy.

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

## Reference reasoners

### The reference reasoners on the benchmark host

Post-parse classification medians on Forge in seconds ([Sparkles, ELK, Konclude](runs/2026-11-03-el-scaling-forge-65a7591d/record.json),
[Whelk, HermiT](runs/2026-11-03-reasoners-forge-ea96e8f5/record.json)). Konclude's logged
processing time minus parsing includes writing the hierarchy. All taxonomies matched
Sparkles except GO, where Konclude and HermiT derive [7 extra direct edges](#whelk-and-konclude)
via `InverseObjectProperties`.

| Ontology | Threads | Classifier | ELK | Konclude | Whelk | HermiT |
|---|---:|---:|---:|---:|---:|---:|
| GO | 1 | **0.28** | 1.18 | 1.32 | 3.37 | 28.97 |
|  | 8 | **0.08** | 0.58 | 1.32 |  |  |
| ChEBI lite | 1 | **1.05** | 6.61 | 4.24 | 16.47 | 111.55 |
|  | 8 | **0.39** | 2.59 | 4.16 |  |  |

| Ontology | Classes | Classifier 1 | Classifier 8 | ELK 1 | ELK 8 | Konclude 1 | Konclude 8 | Whelk | HermiT |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ore_ont_868` | 981,151 | 1.41 | **0.60** | 11.77 | 5.53 | 12.39 | 12.23 | 28.46 | 39.31 |
| `ore_ont_10689` | 981,148 | 1.38 | **0.59** | 11.26 | 5.15 | 12.10 | 11.94 | 26.97 | 38.85 |
| `ore_ont_9674` | 981,148 | 1.40 | **0.57** | 11.53 | 5.14 | 12.19 | 12.32 | 26.26 | 40.22 |
| `ore_ont_8486` | 903,617 | 1.24 | **0.55** | 10.86 | 4.63 | 10.89 | 11.07 | 24.27 | 37.03 |
| `ore_ont_14459` | 847,760 | 1.16 | **0.46** | 9.75 | 4.29 | 10.36 | 10.55 | 23.26 | 33.77 |
| `ore_ont_16008` | 733,100 | 1.07 | **0.43** | 8.41 | 3.63 | 8.81 | 8.93 | 19.89 | 29.75 |
| `ore_ont_14042` | 517,023 | 1.10 | **0.47** | 6.96 | 8.09 | 7.11 | 7.02 | 14.63 | 513.47 |
| `ore_ont_11395` | 517,023 | 1.09 | **0.49** | 6.96 | 7.03 | 7.09 | 7.09 | 15.14 | 525.19 |

Peak RSS (MiB, 8 threads where supported). JVM resident sets reflect fixed heaps (4–10 GiB)
more than live data:

| Ontology | Classifier | ELK | Konclude | Whelk | HermiT |
|---|---:|---:|---:|---:|---:|
| GO | **295** | 2,398 | 713 | 5,167 | 6,011 |
| ChEBI lite | **988** | 4,452 | 2,233 | 8,372 | 7,351 |

| Ontology | Classifier | ELK | Konclude | Whelk | HermiT |
|---|---:|---:|---:|---:|---:|
| `ore_ont_868` | **1,688** | 9,185 | 5,952 | 11,015 | 10,146 |
| `ore_ont_10689` | **1,721** | 9,478 | 5,811 | 10,952 | 10,141 |
| `ore_ont_9674` | **1,656** | 9,700 | 5,809 | 11,011 | 10,638 |
| `ore_ont_8486` | **1,526** | 8,977 | 5,373 | 10,938 | 10,468 |
| `ore_ont_14459` | **1,488** | 8,183 | 5,060 | 10,975 | 9,648 |
| `ore_ont_16008` | **1,296** | 7,659 | 4,413 | 10,770 | 9,895 |
| `ore_ont_14042` | **1,383** | 7,225 | 4,212 | 9,873 | 8,271 |
| `ore_ont_11395` | **1,406** | 6,645 | 4,283 | 9,918 | 8,242 |

## Against ELK

Post-parse classification medians (ms) and peak RSS (MiB) on Forge (identical taxonomies
across all rows and thread counts). ELK used fixed 4 GiB heaps on GO/ChEBI and 10 GiB on
ORE (live heap after full GC in a [smaller-heap run](runs/2026-11-02-elk-forge-aa0a41a6/record.json)
was 150 MiB on GO and 688 MiB on ChEBI lite). `ore_ont_868`, `9674` and `10689` are
versions of one ontology.

| Ontology | Classes | Threads | Classifier | Peak RSS | ELK | ELK peak RSS | ELK time over the classifier's |
|---|---:|---:|---:|---:|---:|---:|---:|
| GO 2026-07-26 | 51,986 | 1 | **279** | **196** | 1,182 | 2,402 | 4.2 |
| | | 8 | **77** | **295** | 579 | 2,398 | 7.6 |
| ChEBI lite 256 | 238,150 | 1 | **1,049** | **650** | 6,611 | 4,457 | 6.3 |
| | | 8 | **393** | **988** | 2,591 | 4,452 | 6.6 |
| `ore_ont_13482` | 58,376 | 1 | **897** | **1,294** | 2,766 | 5,260 | 3.1 |
| | | 8 | **368** | **1,491** | 3,244 | 7,985 | 8.8 |
| `ore_ont_868` | 981,151 | 1 | **1,405** | **1,535** | 11,772 | 9,627 | 8.4 |
| | | 8 | **599** | **1,688** | 5,532 | 9,185 | 9.2 |
| `ore_ont_9674` | 981,148 | 1 | **1,397** | **1,535** | 11,530 | 9,347 | 8.3 |
| | | 8 | **574** | **1,656** | 5,142 | 9,700 | 9.0 |
| `ore_ont_10689` | 981,148 | 1 | **1,379** | **1,537** | 11,259 | 9,700 | 8.2 |
| | | 8 | **587** | **1,721** | 5,147 | 9,478 | 8.8 |
| `ore_ont_1559` | 264,022 | 1 | **993** | **1,776** | 8,166 | 10,171 | 8.2 |
| | | 8 | **425** | **1,853** | 6,873 | 10,465 | 16.2 |
| `ore_ont_15059` | 142,884 | 1 | **1,132** | **2,039** | 9,336 | 6,684 | 8.2 |
| | | 8 | **467** | **2,217** | 8,162 | 8,866 | 17.5 |
| `ore_ont_3524` | 123,311 | 1 | **563** | **1,422** | 7,563 | 6,784 | 13.4 |
| | | 8 | **250** | **1,539** | 5,073 | 6,104 | 20.3 |
| `ore_ont_3836` | 58,887 | 1 | **569** | **1,182** | 4,829 | 5,545 | 8.5 |
| | | 8 | **225** | **1,202** | 4,621 | 5,847 | **20.5** |

## Classification time and memory

Stage breakdown (ms) from the same Forge run plus peak post-parse heap (MiB) from a
separate four-thread Namespace `--heap` run. Estimates stay within 15% of counted heap. On
8 threads, single-threaded index merging dominates `ore_ont_13482` and `ore_ont_1559`.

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

### Reduced automata of the Horn rules

Six alternating Forge rounds (1 thread, identical taxonomy hashes) comparing baseline vs
all three property-chain automaton reductions:

| ORE ontology | Classification time | Peak memory | Conclusions |
|---|---:|---:|---:|
| 9654 | 3,088 → **762 ms** | 1,359 → **665 MiB** | 45,903,674 → **9,576,942** |
| 14817 | **58,433** → 59,904 ms | 1,695 → **1,694 MiB** | 29,062,079 → **22,090,247** |

### Horn individuals

Across 73 ORE 2015 DL development Horn files (68 with HermiT references within 1,200 s,
`ore_ont_9881` rejected for invalid IRI), Sparkles matched HermiT on 34 complete files and
returned sound partial results on 33 (excluding anonymous individuals on 29 and non-EL
datatypes/cardinalities on 4), plus 300/300 generated Horn ontologies (seed 692,
[spec](../../specs/F24-owl-classification/SPEC.md#the-horn-rules-with-individuals)).

### The Horn rules with individuals against Konclude

Three alternating Atlas rounds across all [47 Horn-with-individuals files](#horn-individuals)
(1 and 4 threads, 13 GiB scope, [record](runs/2026-11-28-horn-konclude-atlas-a599af6a/record.json))
plus a [separate 1-thread HermiT run](runs/2026-12-07-horn-hermit-atlas/record.json)
(10 GiB heap, 180 s limit). All three reasoners agreed on the 44 HermiT-completed files,
and Sparkles matched Konclude on the other 3.

Across all 47 files, Sparkles beat Konclude in every round with geometric mean speedups of
11.5× (1 thread) and 12.0× (4 threads) post-parse (5.6× and 6.7× including Sparkles read
time vs Konclude full wall time). Across the 44 HermiT-completed files, geometric means
were 9.61 / 9.48 ms (Sparkles 1T/4T), 119.5 / 116.6 ms (Konclude 1T/4T) and 390.6 ms
(HermiT 1T). On the two largest OBO files (4 threads), Sparkles used 2.2 and 2.5 GiB peak
RSS vs Konclude's 6.7 and 7.8 GiB. Konclude logs whole milliseconds, limiting precision on
files under 20 ms. Table lists files above 40 ms on 1 thread plus two assertion-heavy files:

| Ontology | Classifier 1 | Konclude 1 | Ratio 1 | Classifier 4 | Konclude 4 | Ratio 4 | HermiT 1 |
|---|---:|---:|---:|---:|---:|---:|---:|
| `ore_ont_16744` | **4,352** | 10,811 | 0.40 | **1,790** | 10,920 | 0.16 | timeout (>180 s) |
| `ore_ont_8737` | **4,100** | 9,557 | 0.43 | **1,529** | 9,400 | 0.16 | error (exit 1) |
| `ore_ont_3914` | **880** | 5,117 | 0.17 | **501** | 3,642 | 0.14 | 50,890 |
| `ore_ont_10073` | **154** | 2,326 | 0.07 | **106** | 1,857 | 0.06 | 3,500 |
| `ore_ont_5481` | **138** | 2,253 | 0.06 | **107** | 1,836 | 0.06 | 3,230 |
| `ore_ont_4755` | **135** | 1,484 | 0.09 | **83.0** | 1,268 | 0.07 | 4,117 |
| `ore_ont_4510` | **197** | 1,323 | 0.15 | **133** | 871 | 0.15 | 64,417 |
| `ore_ont_1370` | **101** | 1,319 | 0.08 | **72.3** | 2,125 | **0.03** | 3,577 |
| `ore_ont_4572` | **289** | 1,138 | 0.25 | **277** | 771 | 0.36 | 1,569 |
| `ore_ont_12414` | **69.8** | 1,079 | 0.06 | **56.5** | 924 | 0.06 | 2,024 |
| `ore_ont_12901` | **144** | 971 | 0.15 | **102** | 647 | 0.16 | 20,224 |
| `ore_ont_12448` | **58.6** | 733 | 0.08 | **42.0** | 671 | 0.06 | 1,802 |
| `ore_ont_11110` | **42.5** | 568 | 0.07 | **30.2** | 512 | 0.06 | 1,410 |
| `ore_ont_11311` | **48.2** | 437 | 0.11 | **28.9** | 411 | 0.07 | timeout (>180 s) |
| `ore_ont_14375` | **26.9** | 362 | 0.07 | **24.3** | 320 | 0.08 | 1,176 |
| `ore_ont_10951` | **12.0** | 251 | **0.05** | **12.1** | 245 | 0.05 | 515 |

### Link products in runs

Single-run Atlas scaling on `ore_ont_8737` (2,544,786 $C \sqsubseteq \exists r.D$ axioms over a transitive
symmetric role, 13 GiB limit). Konclude took 9.49–9.73 s (plus 13.7–14.2 s parse) at
6.7 GiB RSS across 1, 4 and 12 workers:

| Threads | Classification, s | Saturation, s | Peak resident set, GiB | Peak estimate, GiB | Conclusions taken, billions |
|---:|---:|---:|---:|---:|---:|
| 1 | 45.92 | 45.0 | 3.76 | 1.70 | 1.62 |
| 4 | 14.0 | 13.5 | 5.07 | 2.15 | 1.26 |
| 12 | 9.4 | 9.0 | 7.86 | 3.48 | 1.32 |

### Guarded Horn rules with individuals

HermiT agreed on 906 ontologies (levels 0–2) and 369 witness cases (1 and 8 threads).
Covered-successor recognition never changed the selected named-class set across 2,674
diagnostic runs ([record](runs/sha256-5573f8d9ac3c19caf3a624027fa9dfa37fa574fe58ddb0f6aa7134e7f6b37859/record.json)):

| Corpus | Inputs per thread count | Threads | Changed witness sets | Changed named-class sets |
|---|---:|---:|---:|---:|
| HermiT-checked hand and generated cases | 369 | 1 | 39 | 0 |
| HermiT-checked hand and generated cases | 369 | 8 | 36 | 0 |
| Full generated corpus | 968 | 1 | 18 | 0 |
| Full generated corpus | 968 | 8 | 16 | 0 |

### The bound on the disjunctive attempt beyond the development set

On Boat (ORE 2015 DL development and final sets, 32 disjunctive attempts), default limits
stopped 9 files (`ore_ont_7192` hit its 6 GiB cap). Disabling limits on 8 threads finished
only 2 of the 9 (`ore_ont_2738` and `ore_ont_1603`), while the other 7 hit memory or the
900 s timeout ([record](runs/2026-11-28-disjunctive-bound-form-boat-e45808db/record.json)):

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

Subsumed-conclusion share at the 2,097,152 checkpoint separates finishing from OOM files
within each thread count, though no single threshold separates them across all thread
counts ([clause-store analysis](../../specs/F24-owl-classification/SPEC.md#outcome)):

| Threads | Runs | Files that finish | Files that pass their memory budget |
|---:|---|---:|---:|
| 1 | 3 per file | 0.638 to 0.709 | 0.000 to 0.469 |
| 2 | 10 of `ore_ont_2738` | 0.524 to 0.724 | Not run |
| 4 | 3 per file and 10 more of `ore_ont_2738` | 0.409 to 0.696 | 0.000 to 0.319 |
| 8 | 3 per file and 10 more of `ore_ont_2738` | 0.390 to 0.678 | 0.000 to 0.287 |

### Default marker repair and side-table state

Across 18,180 parsed generated files per mode (36,360 usable rows, patched Boat builds,
[record](runs/2026-11-28-dl-marker-default-boat-4d50167b/record.json)), default marker
repair returned 34,810 answers matching HermiT except `s2-g2-150` (4 subsumptions HermiT
omitted). Four-worker side-table runs (`--no-dl-steps`) had zero HermiT disagreements.
Mutex cost was not measured on Intel hardware.

## Run environment and provenance

The table gives host, build and input details for each study. Working
measurements have no linked run archive.

For the [wine ablations](#checked-finite-models-on-the-rooted-wine-ablations),
the release executable had SHA-256 `92f546cfaaf4b1e2ff4715d697fc491ff4257d66a16bc28119e58e41f3af5e7a`.
The ablated input digests were `5ba013ac17cf83868fcf5efcd214aa71b359a3a0012de3d8f10b6a9c1f2ab349`
for `9890` and `7347c22705ae9d5e8254d84d005ceaa59512f36ef7e26d37442b8cc7df5e3a28`
for `13545`.

The input for ORE 6446 is `pool_sample/files/ore_ont_6446.owl` in
`ore2015_sample.zip` from Zenodo record 18578. Its SHA-256 is
`5bec1016e6e08740f1c442e2fa06ba47ad532ddd549f851bfd4ff89742faf55d`.

| Study | Host | Build | Inputs and digests | Evidence |
|---|---|---|---|---|
| [ORE 2015 DL corpus on forge](#quiet-forge-ore-2015-dl-and-el-corpus) | `forge` (Intel Core i5-13500, 20 logical CPUs, 15.6 GiB RAM; Sparkles DL on Linux 7.3.3; reused peer runs on Linux 7.2.9; host exclusivity is operational and not independently telemetry-logged in the summary) | Sparkles DL `daed58f82ddde36d82a0bb484562d4e4402c961e` (binary SHA-256 `f0a2f7b67929a3e018133f9a010ef6a6cc6af67d508a49ff764289987ac80daf`), reused Konclude 0.7.0-1138 and HermiT 1.4.5.519 | Full 591-ontology ORE 2015 DL corpus (`ore2015_sample.zip` SHA-256 `775064eb6dfee404d8f0b0e8500974eb420006b656f5cf413e05a9b33c2252e7`) | [DL summary.json](runs/2026-12-16-ore-dl-forge-daed58f82/summary.json) |
| [ORE 2015 EL 298 and DL 315-file subset on forge](#quiet-forge-ore-2015-dl-and-el-corpus) | `forge` (Intel Core i5-13500, 20 logical CPUs, 15.6 GiB RAM, Linux 7.3.3, quiet single-job) | Sparkles `27b2cd3aaa2c44c412de06d94f51e8ede3aa3305` (`el_classify` SHA-256 `4c39d410a755f17b7642782088906ae2f1a68c763c7344cd8cbdaa2ce27a6764`) | 298 ORE 2015 EL and 315 ORE 2015 DL subset files (`ore2015_sample.zip` SHA-256 `775064eb6dfee404d8f0b0e8500974eb420006b656f5cf413e05a9b33c2252e7`) | [EL/DL summary.json](runs/2026-12-28-ore-el-dl-forge-27b2cd3/summary.json) |
| [ORE 2015 EL corpus on forge (prior baseline)](#quiet-forge-ore-2015-dl-and-el-corpus) | `forge` (Intel Core i5-13500, 20 logical CPUs, 15.6 GiB RAM, Linux 7.2.9) | Sparkles EL `c02d0ffd8fcfe3a9fdb00f532ad1609dec09f12b`, Konclude 0.7.0-1138, ELK 0.6.0 | 298-ontology ORE 2015 EL corpus (`ore2015_sample.zip` SHA-256 `775064eb6dfee404d8f0b0e8500974eb420006b656f5cf413e05a9b33c2252e7`) | [EL summary.json](runs/2026-12-15-ore-dl-el-forge-fae32d79b/summary.json) |
| [ORE 2015 DL held-out and final set](#ore-2015-dl-held-out-and-final-set) | Boat `bx_azx7qhs7` | Commit `d8c62b2128351aae5e5363701121db32e8208ed8` | `ore2015_sample.zip` SHA-256 `775064eb6dfee404d8f0b0e8500974eb420006b656f5cf413e05a9b33c2252e7`, release `el_classify` SHA-256 `69ff52941e13041363a17ef68a26e12475ad450323ebd085700f47e56d750cdc` | [Coverage analysis](../../specs/F24-owl-classification/SPEC.md#outcome) |
| [Horn bounds on ORE 2015 DL](#horn-bounds-on-the-ore-2015-dl-held-out-and-final-set) | Sparkles on `forge` and Konclude on `atlas` (Intel Core i5-13500, heavy lock) | Release `el_classify`, `crates` tree `92d82d78e30d65a47a6f291ee909ca1934b3b090`, Rust 1.99.1, Boxington 2.0.1, Konclude 0.7.0-1138 | 384 files of `ore2015_sample.zip`, sweep binary SHA-256 `2cee007ab94267695d64b99c8f98d2483dc0a60f5911d9e93024d823772ac624`, input digests in the record | [record.json](runs/2026-12-09-horn-bounds-konclude-atlas/record.json), [compare.jsonl](runs/2026-12-09-horn-bounds-konclude-atlas/compare.jsonl) |
| [Assigned picks on ORE 2015 DL](#horn-bounds-on-the-ore-2015-dl-held-out-and-final-set) | Sparkles on `forge` and Konclude on `atlas` (Intel Core i5-13500, heavy lock) | Release `el_classify`, `crates` tree `721ba6879d9559d9baf96a8cf0453e4a1e0c3e17`, Rust 1.99.1, Boxington 2.0.1, Konclude 0.7.0-1138 | 384 files of `ore2015_sample.zip`, sweep binary SHA-256 `ca192c4dd6e68480d0f0d7efb24459d4a5af9261f6ad2b691a293c0f4deb1216`, input digests in the record | [record.json](runs/2026-12-09-assigned-bounds-konclude-atlas/record.json), [compare.jsonl](runs/2026-12-09-assigned-bounds-konclude-atlas/compare.jsonl) |
| [Constructs outside the datatype checker on ORE 2015 DL](#constructs-outside-the-datatype-checker-and-named-data-values-on-the-ore-2015-dl-set) | Sparkles on `forge` and Konclude on `atlas` (Intel Core i5-13500, heavy lock) | Release `el_classify`, `crates` tree in the record, Rust 1.99.1, Boxington 2.0.1, Konclude 0.7.0-1138 | 384 files of `ore2015_sample.zip`, binary and input digests in the record | [record.json](runs/2026-12-09-shape-bounds-forge/record.json), [compare.jsonl](runs/2026-12-09-shape-bounds-forge/compare.jsonl) |
| [Incremental native DL (Boat)](#incremental-native-dl-classification) | Boat `bx_z8s55a5v` (AMD Ryzen 9 9950X, 8 vCPU, Linux 6.8.0-117-generic) | Release `incremental_classify`, `crates` tree `325f4dfd273678cf44ab045513cb090cd0430ef1`, Rust 1.99.1, Boxington 1.29.1 | `horn_indiv_keys_univ_data.ofn` SHA-256 `0deb95d3a081060f85933e0eb64b691a4de485bb5165025d135c85ad54c52836`, `counting_alchiq.ofn` SHA-256 `16998d75cc05183c298a45576dcda1d0826707e8ba5480edc1c9c3d4b624ec48`, `tierd_data_disj.ofn` SHA-256 `e8248fb5623b2d0c71b2e35ce8e58712f5318e31cbb997cfd8dd9c0f2ad102d4` | Working measurement |
| [Incremental native DL (Atlas)](#atlas-confirmation) | `atlas` (Intel Core i5-13500, 1 or 4 P-cores, both host locks) | Release `incremental_classify` (pinned in run record) | Same three generated workloads (`--edits 10 --seed 7 --check`) | [record.json](runs/2026-11-30-incremental-dl-atlas-65308d5e/record.json) |
| [Incremental EL against ELK](#incremental-classification-against-elk) | Agreement on `stanley` and `atlas`, timing on `atlas` (Intel Core i5-13500, both locks, 12 GiB scope) | Commit `1c2b1bd0`, tree `39be3230`, ELK 0.6.0 (OWL API 5.1.20, Temurin 17.0.20+8, 4 GiB heap) | 300-case edit roster (298 ORE 2015 EL, GO `2026-07-26`, ChEBI lite 256), root and per-case SHA-256 manifests | [record.json](runs/2026-12-01-incremental-elk-atlas-1c2b1bd0/record.json) |
| [Rooted classification by default (Boat)](#rooted-classification-by-default) | Boat `bx_azx7qhs7` (8 vCPU, 15 GiB RAM) | Release `el_classify`, commit `65d0e0e2` (tree `4ea2de5d`), Rust 1.99.1, Boxington | ORE 2015 DL dev (207 files), ORE EL (298), `go.ofn`, `chebi_lite.ofn`, 3,040 DL cases (seed `8232026`) | [DL agreement](runs/item-823-rooted-default/ore-dev-hermit-summary.json), [generated cases](runs/item-823-rooted-default/gen3000-report.json), [EL agreement](runs/item-823-rooted-default/el-parity-boat-timing.json) |
| [Wide intersection probing and sorted edit batches](#wide-intersection-probing-and-sorted-edit-batches) | `forge` (Intel Core i5-13500, 20 logical CPUs, 15.6 GiB RAM, Linux 7.3.3, heavy and bench locks) | Release `feb6c3357` (`836555b3`), `0d298f4c7` (`70588c28`), `CARGO_PROFILE_RELEASE_DEBUG=0`, ELK 0.6.0 | `go.ofn` (`472e0107`) and `chebi_lite.ofn` (`6a35ae15`), 24 cells, 3 interleaved rounds | Working measurement |
| [Rooted default EL timing (Atlas)](#rooted-classification-by-default) | `atlas` (13th Gen Intel Core i5-13500, `.heavy.lock` and `.bench.lock`), built on `wally` | Release `el_classify`, commit `fdf32b0b` (`crates` tree `177b8307`), `rustc 1.99.1`, `mbx 1.29.1`, `clang 21.1.8`, `MBX_LEARNED_INCREMENTAL=false` | Binary SHA-256 `89c2f0f74ecdf4e06b0cf242be61f3104aa4ec96685995ae78baeaa9417a9725`, `go.ofn`, `chebi_lite.ofn`, six largest `ore-el` files | [EL timing](runs/item-823-rooted-default/intel-el-atlas-r3.json) |
| [Per-holder witness inequalities](#per-holder-witness-inequalities-beside-counted-loops) | Boat `bx_6924hp6p` | Release `el_classify`, `9c8fb439`, Rust 1.99.1, Boxington 1.29.1 | 640 DL fixtures, five ORE 2015 DL dev files, HermiT 1.4.5.519 | Working measurement |
| [Counting by default](#counting-by-default-on-ore-2015-dl-development-files) | Boat `bx_4xarzecx` | Release `el_classify`, `da4062d4`, Rust 1.99.1, Boxington 1.29.1 | 207 ORE 2015 DL dev files, 3,868 fixtures, Konclude 0.7.0 | Working measurement |
| [Data attempts in counting classification](#data-attempts-in-counting-classification) | Boat `bx_ddthxzdc` (8 vCPU, 15 GiB RAM) | Release `el_classify`, signed `da792f32`, Rust 1.99.1, Boxington 1.29.1 | 207 ORE 2015 DL dev files, Kepler16b closure and 13 probes, HermiT 1.4.5.519 | Working measurement |
| [Kept classification with assertions](#kept-classification-with-assertions) | Boat `bx_z8s55a5v` (AMD Ryzen 9 9950X, Linux 6.8.0-117-generic) | Release `kept_assertions_bench`, `crates` tree `d0ce0022f087e56993462ac3054344ec8aec0af9`, Rust 1.99.1, Boxington 1.29.1 | `bench_abox.ofn` SHA-256 `f2a5f4566b580f0cffdcd8efc66883074ae8ef2f53dbc27fec2e35c621dcae2b` (60,668 axioms, 112,665 triples) | Working measurement |
| [Rooted at-most agreement](#rooted-at-most-agreement) | Boat `bx_9cw43z44` | Release classifier, ground-counting build | 6,000 generated ontologies (3,000 at-most, 3,000 qualified at-most), HermiT 1.4.5.519 | [record.json](runs/2026-11-28-rooted-atmost-boat/record.json), [agreement.tar.gz](runs/2026-11-28-rooted-atmost-boat/agreement.tar.gz) |
| [Repeated counting products](#repeated-counting-products) | Boat `bx_ddthxzdc` (primary), Boat `bx_7ghn4kdv` (additional checks) | Release classifier `9d7d4a85` | At-most sets, test corpora, HermiT 1.4.5.519 | [record.json](runs/2026-11-28-counting-products-boat/record.json), [at-most checks](runs/2026-11-28-counting-products-r1-boat/record.json), [ground products](runs/2026-11-28-counting-products-r2-boat/record.json) |
| [Object-key encoding per key](#object-key-encoding-per-key) | Boat `bx_azx7qhs7` | Release classifier with per-key selection | 95 generated key ontologies, 50 `shoi`, 9 rooted DL fixtures, 12 ORE dev controls, `ore_ont_15803`, HermiT 1.4.5.519 | Working measurement |
| [Kept classification reload after a restart](#kept-classification-reload-after-a-restart) | `atlas` (13th Gen Intel Core i5-13500, 20 threads, 15,614 MiB RAM, Linux 7.3.3, 13 GiB scope, no swap) | `kept_restart_bench`, `crates/` tree `1900f74c`, binary SHA-256 prefix `8a124ed0`, `rustc 1.99.1`, `mbx 1.29.1` | Gene Ontology release `2026-07-26` (`go.ofn`), ChEBI lite 256 (`chebi_lite.ofn`), synthetic 370,001-class SNOMED-scale EL | [record.json](runs/2026-11-29-kept-restart-atlas-1900f74c/record.json) |
| [Agreement](#agreement) | `forge`, `atlas` and `stanley` (laptop, 12 GiB cap) | Sparkles `aa0a41a6`, `c4df06fe`, ELK 0.6.0, HermiT 1.4.5.519, Konclude 0.7.0-1138, Whelk 1.2.1 | GO release `2026-07-26`, ChEBI lite 256, 298 ORE 2015 EL, 400 generated EL fixtures (seed 587) | [agreement](runs/2026-11-02-reasoners-agreement-91a7b160/record.json), [ORE ELK](runs/2026-11-02-ore-elk-agreement-aa0a41a6/record.json), [HermiT](runs/2026-11-02-hermit-agreement-aa0a41a6/record.json), [EL coverage](runs/2026-11-03-el-complete-agreement-c4df06fe/record.json) |
| [ROBOT workflows and materialization](#robot-workflows) | `forge` and laptop (scale check only) | ROBOT 1.9.11 (bundled ELK 0.6.0, 8 GiB heap) vs `sparkles ontology` | GO release `2026-07-26` and ChEBI lite 256 RDF/XML and OFN | [robot-commands](runs/2026-11-03-robot-commands-forge-71fcf893/record.json), [materialize](runs/2026-11-03-materialize-forge-81851812/record.json), [reasoners](runs/2026-11-03-reasoners-forge-ea96e8f5/record.json) |
| [File classification](#file-classification) | `forge` and `atlas` | File path `62704d5b` | GO, ChEBI lite, 298 ORE EL (904 syntax/error parity files) | [record.json](runs/2026-11-03-file-classification-forge-62704d5b/record.json) |
| [Reference reasoners and ELK](#the-reference-reasoners-on-the-benchmark-host) | `forge` (bench lock) | Sparkles `65a7591d`, `80644aec`, `8e73284a`, `aa0a41a6`, ELK 0.6.0, Konclude 0.7.0-1138, Whelk 1.2.1, HermiT 1.4.5.519 | GO `2026-07-26`, ChEBI lite 256, largest ORE 2015 EL ontologies | [el-scaling](runs/2026-11-03-el-scaling-forge-65a7591d/record.json), [reasoners](runs/2026-11-03-reasoners-forge-ea96e8f5/record.json), [el-speed](runs/2026-11-03-el-speed-forge-80644aec/record.json), [go-chebi](runs/2026-11-02-go-chebi-forge-8e73284a/record.json), [elk](runs/2026-11-02-elk-forge-aa0a41a6/record.json) |
| [Classification time and memory](#classification-time-and-memory) | `forge` (bench and heavy locks), Namespace 4T (`--heap`) | Heap-counted `82d64aed` | GO, ChEBI lite, ORE 2015 EL and DL Uberon files | [el-complete](runs/2026-11-03-el-complete-forge-c4df06fe/record.json), [horn-cost](runs/2026-11-03-horn-cost-forge-320d4708/record.json), [Horn classification](runs/2026-11-03-horn-forge-8966216c/record.json) |
| [Horn rules with individuals](#horn-individuals) | `stanley` for agreement, `atlas` for timing (13 GiB scope, benchmark and heavy locks) | Sparkles `0f944b5c` and `a599af6a`, Konclude 0.7.0-1138, HermiT 1.4.5.519 (`-Xms1g -Xmx10g`) | 47 ORE 2015 DL Horn-with-individuals files, 300 generated Horn cases (seed 692) | [horn-individuals](runs/2026-11-10-horn-individuals-atlas-0f944b5c/record.json), [horn-konclude](runs/2026-11-28-horn-konclude-atlas-a599af6a/record.json), [horn-hermit](runs/2026-12-07-horn-hermit-atlas/record.json) |
| [Link products in runs](#link-products-in-runs) | `atlas` (13 GiB scope, no swap) | Release `el_classify` at `bd924609` | `ore_ont_8737`, GO, ChEBI lite, `ore_ont_3836`, `ore_ont_13482`, Konclude 0.7.0-1138 | [record.json](runs/2026-11-10-el-threads-atlas-bd924609/record.json) |
| [Guarded Horn rules](#guarded-horn-rules-with-individuals) | `atlas` (built on `stanley`, Rust 1.99.1, Uberon control built on `wally`) | Correctness and witness diagnostic `c1619c37` | Assertion-heavy ORE DL files, GO, Uberon, 906 + 369 + 968 witness/generated cases | [guarded Horn](runs/sha256-e22cec10d3b9a13e2f28b723963b8eb98bf9a99d88e2b0e114f6c22aebe0b548/record.json), [witness](runs/sha256-5573f8d9ac3c19caf3a624027fa9dfa37fa574fe58ddb0f6aa7134e7f6b37859/record.json) |
| [Disjunctive bound beyond development set](#the-bound-on-the-disjunctive-attempt-beyond-the-development-set) | Boat `bx_ddthxzdc` | Commit `e45808db` (plus checkpoint diagnostic build) | 207 development and 187 final ORE 2015 DL files, disjoint generated copies | [record.json](runs/2026-11-28-disjunctive-bound-form-boat-e45808db/record.json) |
| [Default marker repair and side-table state](#default-marker-repair-and-side-table-state) | Boat `bx_azx7qhs7` | Patched source trees `edfabf58` and `507cc20b` | 33 generated sets (18,916 files, 36,360 usable rows), HermiT 1.4.5 | [record.json](runs/2026-11-28-dl-marker-default-boat-4d50167b/record.json) |

## Records

Additional synthetic studies (ground-body cut and nested-condition marker repair) are
recorded in the [classification spec outcome](../../specs/F24-owl-classification/SPEC.md#outcome).
All retained archives above appear in [Run environment and provenance](#run-environment-and-provenance).
