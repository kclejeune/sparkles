---
description: Published OWL 2 DL classification results on the full 591-ontology ORE 2015 DL corpus against Konclude and HermiT.
---

# OWL 2 DL classification

OWL 2 DL classification computes complete class hierarchies across expressive ontologies with disjunction, inverses, and cardinality restrictions from the standard 591-ontology ORE 2015 DL corpus. Sparkles classifies OWL 2 DL ontologies natively using Horn saturation, guarded upper bounds, and module tableaux; all headline comparisons below ran on the dedicated Intel `forge` host (Sparkles build `daed58f82`) against reused Konclude and HermiT measurements from the same host.

At 4 threads under 120 s and 10 GiB caps, Sparkles completes all 591 of 591 ontologies in 292.37 s with zero timeouts or OOMs, beating Konclude 0.7.0-1138 across 580 common strict files (184.26 vs 904.27 s, 552 of 580 wins) and HermiT 1.4.5.519 across 458 common 1-thread files (84.92 vs 1,909.39 s). Konclude stays faster on 28 of the 580 common strict files, Sparkles times out on `ore_ont_1194.owl` at 1 thread, and 1 of the 580 common completions lacks a carried-over oracle entry.

[Comparison methods](reference/README.md) · [Full EL and DL report](el-classification/RESULTS.md) · [Methodology](el-classification/README.md)

## ORE 2015 DL corpus on forge

Under 120 s and 10 GiB caps at 4T, Sparkles completes all 591/591 ORE 2015 DL ontologies in 292.37 s (588 strict including `ore_ont_1194.owl` in 53.93 s, plus 3 lenient IRI files in 0.60 s), with zero timeouts, partials or OOMs. At 1T it completes 590/591 (587 strict, 3 lenient in 0.83 s), timing out on `ore_ont_1194.owl`.

| Comparison | Common ok | Sparkles total (s) | Peer total (s) | Speedup (total / geomean) | Sparkles wins | Sparkles med (ms) | Peer med (ms) | Sparkles p95 (s) | Peer p95 (s) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| vs Konclude 0.7.0-1138 (4T) | 580 | **184.26** | 904.27 | 4.91× / 2.79× | **552 / 580 (95.2%)** | **70.7** | 172.0 | **1.74** | 8.12 |
| vs Konclude 0.7.0-1138 (1T) | 579 | **312.70** | 1,159.46 | 3.71× / 2.60× | **537 / 579 (92.7%)** | **87.8** | 170.7 | **3.33** | 8.94 |
| vs HermiT 1.4.5.519 (1T, 30 s) | 458 | **84.92** | 1,909.39 | **22.48× / 25.73×** | **458 / 458 (100.0%)** | **48.0** | 1,136.4 | **0.70** | 24.11 |

Konclude 0.7.0-1138 completes 583 of 591 ontologies at 4 threads (4 OOMs, 3 timeouts, 1 error) and 582 of 591 at 1 thread (6 OOMs, 2 timeouts, 1 error). HermiT 1.4.5.519 completes 459 of 591 ontologies under the 30-second limit with 128 timeouts and 4 errors. Paired rows compare strict-mode completions common to both engines; including the 3 lenient IRI ontologies yields 583 common completions against Konclude at 4 threads (184.86 s vs 906.28 s, 4.90× total and 2.80× geomean).

The immutable summary record for the full 591-ontology paired comparison is [2026-12-16-ore-dl-forge-daed58f82/summary.json](el-classification/runs/2026-12-16-ore-dl-forge-daed58f82/summary.json).

On the same quiet `forge` host, build `27b2cd3` ran the 315-file ORE 2015 DL competition classification subset in strict mode under the same 120 s and 10 GiB caps ([2026-12-28-ore-el-dl-forge-27b2cd3/summary.json](el-classification/runs/2026-12-28-ore-el-dl-forge-27b2cd3/summary.json)). It completed 314 of 315 ontologies at both 4 threads (122.77 s total, 63.1 ms median, 1,935.7 ms p95) and 1 thread (233.00 s total, 80.1 ms median, 3,340.1 ms p95), with 314 of 314 byte-identical 1T/4T SHA-256 outputs and one strict invalid-IRI reject (`ore_ont_9881.owl`). On `ore_ont_1194.owl`, wall time dropped from 53.93 s to 20.97 s at 4 threads and from a 120 s timeout to 62.63 s at 1 thread.

## Correctness evidence

The recorded checks in `summary.json` cover thread determinism, regression parity and external oracle agreement on the `forge` run.

- All 590 ontologies completed within 120 seconds at both thread counts (587 strict plus 3 lenient) produce byte-identical SHA-256 taxonomies between 1-thread and 4-thread runs.
- All 591 completed 4-thread taxonomies (588 strict including `ore_ont_1194.owl`, plus 3 lenient) match the recorded `fae32d79b` outputs byte-for-byte by SHA-256.
- Across the 580 common strict completed ontologies against Konclude 0.7.0-1138, the carried-over oracle checks record exact agreement on 575 against Konclude and 4 additional files (`ore_ont_15516.owl`, `ore_ont_2669.owl`, `ore_ont_15682.owl` and `ore_ont_9540.owl`) against HermiT 1.4.5.519. The remaining 1 of 580 common completions is not covered by the recorded oracle summary.

## Representative hard ontologies

This selection from the `forge` ORE 2015 DL run covers Sparkles wins, Konclude timeouts and out-of-memory failures, and two cases where Konclude finishes faster.

| Ontology | Sparkles 4T (ms) | Konclude 4T (ms) | Konclude status | Sparkles 1T (ms) |
|---|---:|---:|---|---:|
| `ore_ont_3215.owl` | **2,602.7** | 43,502.7 | ok | 7,314.3 |
| `ore_ont_7192.owl` | **4,167.9** | 120,379.4 | timeout | 6,992.1 |
| `ore_ont_9151.owl` | 2,076.1 | **797.9** | ok | 3,539.1 |
| `ore_ont_13912.owl` | 30.3 | 108.3 | ok | **23.9** |
| `ore_ont_15682.owl` | 99.9 | **78.1** | ok | 210.2 |
| `ore_ont_15803.owl` | **1,582.3** | 19,116.0 | ok | 2,275.0 |
| `ore_ont_4911.owl` | **3,700.1** | 17,210.2 | ok | 8,632.5 |
| `ore_ont_13647.owl` | **2,690.8** | 15,125.5 | ok | 5,681.0 |
| `ore_ont_9899.owl` | **277.6** | 499.3 | ok | 335.4 |
| `ore_ont_6132.owl` | **271.1** | 542.6 | ok | 313.7 |
| `ore_ont_7646.owl` | **24,380.2** | 42,058.4 | oom | 47,661.4 |
| `ore_ont_11553.owl` | **7,022.1** | 20,064.5 | oom | 24,799.6 |
| `ore_ont_11196.owl` | **8,190.2** | 20,961.7 | oom | 28,891.9 |
| `ore_ont_10621.owl` | **4,465.3** | 8,850.4 | ok | 9,913.7 |
| `ore_ont_1194.owl` | **53,932.6** | 23,951.5 | oom | timeout |

## Incremental native DL and Horn profiles

On the Atlas Intel host, incremental Horn TBox and ABox edits reuse retained classifier state and finish up to 39× faster than a fresh rebuild on 1 thread, with all 150 removals and returns matching fresh classification exactly. Counting ALCHIQ and Tier D edits run 3.2× to 5.0× faster than fresh rebuilds on 4 threads.

See [the Horn rules with individuals against Konclude](el-classification/RESULTS.md#the-horn-rules-with-individuals-against-konclude), [incremental native DL classification](el-classification/RESULTS.md#incremental-native-dl-classification) and [kept classification reload](el-classification/RESULTS.md#kept-classification-reload) for per-ontology Atlas tables and raw run records.
