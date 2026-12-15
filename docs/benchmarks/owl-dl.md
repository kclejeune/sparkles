---
description: Published OWL 2 DL classification results on the full 591-ontology ORE 2015 DL corpus against Konclude and HermiT.
---

# OWL 2 DL classification

Sparkles classifies OWL 2 DL ontologies natively using Horn saturation, guarded upper bounds and module tableaux. All headline ORE 2015 DL comparisons below ran on the quiet Intel `forge` benchmark host (Intel Core i5-13500, 20 logical CPUs, 15.6 GiB RAM, Linux 7.2.9) on build `fae32d79b`.

[Comparison methods](reference/README.md) · [Full EL and DL report](el-classification/RESULTS.md) · [Methodology](el-classification/README.md)

## ORE 2015 DL corpus on forge

Under a 120-second timeout and 10 GiB memory cap at 4 threads, Sparkles classifies 590 of 591 ORE 2015 DL ontologies completely with zero partial results and zero out-of-memory kills. That total comprises 587 ontologies in strict mode and 3 ontologies with non-standard IRIs in lenient IRI mode (0.62 s combined). The remaining ontology, `ore_ont_1194.owl`, completes in 156.42 s, bringing full corpus completion to 591 of 591.

| Comparison | Common completed | Sparkles total (s) | Peer total (s) | Total speedup | Geomean speedup | Sparkles wins | Sparkles median (ms) | Peer median (ms) | Sparkles p95 (s) | Peer p95 (s) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| vs Konclude 0.7.0-1138 (4T) | 580 | 237.97 | 904.27 | 3.80× | 2.62× | 539 / 580 (92.9%) | 73.0 | 172.0 | 2.40 | 8.12 |
| vs Konclude 0.7.0-1138 (1T) | 579 | 356.75 | 1,159.46 | 3.25× | 2.53× | 540 / 579 (93.3%) | 73.1 | 170.7 | 3.48 | 8.94 |
| vs HermiT 1.4.5.519 (1T, 30 s) | 458 | 91.30 | 1,909.39 | 20.91× | 25.21× | 456 / 458 (99.6%) | 46.4 | 1,136.4 | 0.84 | 24.11 |

Konclude 0.7.0-1138 completes 583 of 591 ontologies at 4 threads (4 OOMs, 3 timeouts, 1 error) and 582 of 591 at 1 thread. HermiT 1.4.5.519 completes 459 of 591 ontologies under the 30-second limit with 128 timeouts.

The immutable summary record is [2026-12-15-ore-dl-el-forge-fae32d79b/summary.json](el-classification/runs/2026-12-15-ore-dl-el-forge-fae32d79b/summary.json).

## Correctness evidence

The recorded checks in `summary.json` cover thread determinism and external oracle agreement on the `forge` run.

- All 590 ontologies completed within 120 seconds (587 strict plus 3 lenient) produce byte-identical SHA-256 taxonomies between 1-thread and 4-thread runs.
- Across the 580 common completed ontologies against Konclude 0.7.0-1138, 575 match `el-oracle.py` exactly, and 4 additional files (`ore_ont_15516.owl`, `ore_ont_2669.owl`, `ore_ont_15682.owl` and `ore_ont_9540.owl`) match HermiT 1.4.5.519 exactly (`rc=0`).
- The remaining file, `ore_ont_10621.owl`, exceeded the memory limit of `el-oracle.py` on the benchmark host.

## Hard-ontology spotlight

Representative hard ontologies from the quiet `forge` ORE 2015 DL run show where Sparkles finishes ahead of Konclude, where Konclude hits memory or time limits, and where Konclude remains faster.

| Ontology | Sparkles 4T (ms) | Sparkles 1T (ms) | Konclude 4T (ms) | Konclude 4T status |
|---|---:|---:|---:|---|
| `ore_ont_3215.owl` | 3,436.5 | 7,334.3 | 43,502.7 | ok |
| `ore_ont_7192.owl` | 7,206.1 | 9,181.3 | 120,379.4 | timeout |
| `ore_ont_9151.owl` | 2,488.8 | 3,853.9 | 797.9 | ok |
| `ore_ont_13912.owl` | 31.8 | 41.6 | 108.3 | ok |
| `ore_ont_15682.owl` | 110.1 | 201.9 | 78.1 | ok |
| `ore_ont_15803.owl` | 2,220.9 | 2,353.0 | 19,116.0 | ok |
| `ore_ont_4911.owl` | 5,989.8 | 7,123.6 | 17,210.2 | ok |
| `ore_ont_13647.owl` | 4,209.0 | 4,672.7 | 15,125.5 | ok |
| `ore_ont_9899.owl` | 303.0 | 367.6 | 499.3 | ok |
| `ore_ont_6132.owl` | 297.8 | 350.4 | 542.6 | ok |
| `ore_ont_7646.owl` | 51,772.2 | 80,515.7 | 42,058.4 | oom |
| `ore_ont_11553.owl` | 14,361.7 | 48,756.0 | 20,064.5 | oom |
| `ore_ont_11196.owl` | 13,406.2 | 44,555.7 | 20,961.7 | oom |
| `ore_ont_10621.owl` | 10,812.9 | 18,627.1 | 8,850.4 | ok |

## Incremental native DL and Horn profiles

On the Atlas Intel host, incremental Horn TBox and ABox edits reuse retained classifier state and finish up to 39× faster than a fresh rebuild on 1 thread, with all 150 removals and returns matching fresh classification exactly. Counting ALCHIQ and Tier D edits run 3.2× to 5.0× faster than fresh rebuilds on 4 threads.

See [the Horn rules with individuals against Konclude](el-classification/RESULTS.md#the-horn-rules-with-individuals-against-konclude), [incremental native DL classification](el-classification/RESULTS.md#incremental-native-dl-classification) and [kept classification reload](el-classification/RESULTS.md#kept-classification-reload) for per-ontology Atlas tables and raw run records.
