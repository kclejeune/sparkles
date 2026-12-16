---
description: Published OWL 2 DL classification results on the full 591-ontology ORE 2015 DL corpus against Konclude and HermiT.
---

# OWL 2 DL classification

Sparkles classifies OWL 2 DL ontologies natively using Horn saturation, guarded upper bounds and module tableaux. All headline ORE 2015 DL comparisons below ran on the dedicated Intel `forge` benchmark host (Intel Core i5-13500, 20 logical CPUs, 15.6 GiB RAM) on Sparkles build `daed58f82` (Linux 7.3.3), compared against reused Konclude and HermiT measurements recorded on the same `forge` host (Linux 7.2.9).

[Comparison methods](reference/README.md) · [Full EL and DL report](el-classification/RESULTS.md) · [Methodology](el-classification/README.md)

## ORE 2015 DL corpus on forge

Under a 120-second timeout and 10 GiB memory cap at 4 threads, Sparkles classifies all 591 of 591 ORE 2015 DL ontologies completely with zero timeouts, zero partial results and zero out-of-memory kills. That total comprises 588 ontologies in strict mode (including `ore_ont_1194.owl` in 53.93 s) and 3 ontologies with non-standard IRIs in lenient IRI mode (0.60 s combined), for 292.37 s total across the corpus. At 1 thread under the same 120-second limit, Sparkles completes 590 of 591 ontologies (587 strict plus 3 lenient in 0.83 s), with `ore_ont_1194.owl` timing out at 120 s and zero OOMs or partial results.

| Comparison | Common completed | Sparkles total (s) | Peer total (s) | Total speedup | Geomean speedup | Sparkles wins | Sparkles median (ms) | Peer median (ms) | Sparkles p95 (s) | Peer p95 (s) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| vs Konclude 0.7.0-1138 (4T) | 580 | 184.26 | 904.27 | 4.91× | 2.79× | 552 / 580 (95.2%) | 70.7 | 172.0 | 1.74 | 8.12 |
| vs Konclude 0.7.0-1138 (1T) | 579 | 312.70 | 1,159.46 | 3.71× | 2.60× | 537 / 579 (92.7%) | 87.8 | 170.7 | 3.33 | 8.94 |
| vs HermiT 1.4.5.519 (1T, 30 s) | 458 | 84.92 | 1,909.39 | 22.48× | 25.73× | 458 / 458 (100.0%) | 48.0 | 1,136.4 | 0.70 | 24.11 |

Konclude 0.7.0-1138 completes 583 of 591 ontologies at 4 threads (4 OOMs, 3 timeouts, 1 error) and 582 of 591 at 1 thread (6 OOMs, 2 timeouts, 1 error). HermiT 1.4.5.519 completes 459 of 591 ontologies under the 30-second limit with 128 timeouts and 4 errors. Paired rows compare strict-mode completions common to both engines; including the 3 lenient IRI ontologies yields 583 common completions against Konclude at 4 threads (184.86 s vs 906.28 s, 4.90× total and 2.80× geomean).

The immutable summary record is [2026-12-16-ore-dl-forge-daed58f82/summary.json](el-classification/runs/2026-12-16-ore-dl-forge-daed58f82/summary.json).

## Correctness evidence

The recorded checks in `summary.json` cover thread determinism, regression parity and external oracle agreement on the `forge` run.

- All 590 ontologies completed within 120 seconds at both thread counts (587 strict plus 3 lenient) produce byte-identical SHA-256 taxonomies between 1-thread and 4-thread runs.
- All 591 completed 4-thread taxonomies (588 strict including `ore_ont_1194.owl`, plus 3 lenient) match the recorded `fae32d79b` outputs byte-for-byte by SHA-256.
- Across the 580 common strict completed ontologies against Konclude 0.7.0-1138, the carried-over oracle checks record exact agreement on 575 against Konclude and 4 additional files (`ore_ont_15516.owl`, `ore_ont_2669.owl`, `ore_ont_15682.owl` and `ore_ont_9540.owl`) against HermiT 1.4.5.519. The remaining 1 of 580 common completions is not covered by the recorded oracle summary.

## Hard-ontology spotlight

Representative hard ontologies from the `forge` ORE 2015 DL run show where Sparkles finishes ahead of Konclude, where Konclude hits memory or time limits, and where Konclude remains faster.

| Ontology | Sparkles 4T (ms) | Sparkles 1T (ms) | Konclude 4T (ms) | Konclude 4T status |
|---|---:|---:|---:|---|
| `ore_ont_3215.owl` | 2,602.7 | 7,314.3 | 43,502.7 | ok |
| `ore_ont_7192.owl` | 4,167.9 | 6,992.1 | 120,379.4 | timeout |
| `ore_ont_9151.owl` | 2,076.1 | 3,539.1 | 797.9 | ok |
| `ore_ont_13912.owl` | 30.3 | 23.9 | 108.3 | ok |
| `ore_ont_15682.owl` | 99.9 | 210.2 | 78.1 | ok |
| `ore_ont_15803.owl` | 1,582.3 | 2,275.0 | 19,116.0 | ok |
| `ore_ont_4911.owl` | 3,700.1 | 8,632.5 | 17,210.2 | ok |
| `ore_ont_13647.owl` | 2,690.8 | 5,681.0 | 15,125.5 | ok |
| `ore_ont_9899.owl` | 277.6 | 335.4 | 499.3 | ok |
| `ore_ont_6132.owl` | 271.1 | 313.7 | 542.6 | ok |
| `ore_ont_7646.owl` | 24,380.2 | 47,661.4 | 42,058.4 | oom |
| `ore_ont_11553.owl` | 7,022.1 | 24,799.6 | 20,064.5 | oom |
| `ore_ont_11196.owl` | 8,190.2 | 28,891.9 | 20,961.7 | oom |
| `ore_ont_10621.owl` | 4,465.3 | 9,913.7 | 8,850.4 | ok |
| `ore_ont_1194.owl` | 53,932.6 | timeout | 23,951.5 | oom |

## Incremental native DL and Horn profiles

On the Atlas Intel host, incremental Horn TBox and ABox edits reuse retained classifier state and finish up to 39× faster than a fresh rebuild on 1 thread, with all 150 removals and returns matching fresh classification exactly. Counting ALCHIQ and Tier D edits run 3.2× to 5.0× faster than fresh rebuilds on 4 threads.

See [the Horn rules with individuals against Konclude](el-classification/RESULTS.md#the-horn-rules-with-individuals-against-konclude), [incremental native DL classification](el-classification/RESULTS.md#incremental-native-dl-classification) and [kept classification reload](el-classification/RESULTS.md#kept-classification-reload) for per-ontology Atlas tables and raw run records.
