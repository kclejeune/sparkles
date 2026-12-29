---
description: Published OWL 2 EL classification results on GO, ChEBI lite and ORE 2015 EL against ELK, Konclude, Whelk, HermiT and ROBOT.
---

# OWL 2 EL classification

OWL 2 EL classification computes the full subclass and equivalence hierarchy of ontologies written in the polynomial-time EL profile, using the Gene Ontology, ChEBI lite, and the 298-ontology ORE 2015 EL corpus. Sparkles classifies OWL 2 EL ontologies in memory with a parallel saturation engine, and every comparison below ran on the quiet Intel `forge` benchmark host unless noted otherwise.

On `forge` at 8 threads (post-parse), Sparkles classifies GO in 77 ms (ELK 579 ms, Konclude 1.32 s) and ChEBI lite in 393 ms (ELK 2,591 ms, Konclude 4.16 s), and completes all 298 ORE 2015 EL ontologies in 70.00 s at 4 threads on `27b2cd3` with zero timeouts. ELK is faster on large structural removals in incremental edit benchmarks, while Konclude and HermiT also derive seven extra direct edges on GO from its single inverse-property axiom.

[Comparison methods](reference/README.md) · [Full EL and DL report](el-classification/RESULTS.md) · [Methodology](el-classification/README.md)

## ORE 2015 EL corpus on forge

The full 298-ontology ORE 2015 EL corpus ran on quiet `forge` (Intel Core i5-13500, 20 logical CPUs, 15.6 GiB RAM, Linux `7.3.3`, build `27b2cd3`). That sweep completes 298 of 298 ontologies in 70.00 s at 4 threads and 92.80 s at 1 thread with zero timeouts, zero errors, and 298 of 298 byte-identical SHA-256 outputs between 1 and 4 threads, without re-running the external oracle. Exact 298 of 298 class-hierarchy agreement with ELK 0.6.0 and Konclude is established by the dedicated agreement runs in [reference agreement](el-classification/RESULTS.md#agreement).

| Threads | Completed | Total wall (s) | Median (ms) | p95 (ms) |
|---|---:|---:|---:|---:|
| 4 | 298 / 298 | **70.00** | 45.5 | **1,558.3** |
| 1 | 298 / 298 | 92.80 | **36.1** | 2,079.0 |

The immutable summary record is [2026-12-28-ore-el-dl-forge-27b2cd3/summary.json](el-classification/runs/2026-12-28-ore-el-dl-forge-27b2cd3/summary.json) (prior `c02d0ffd8` baseline: [2026-12-15-ore-dl-el-forge-fae32d79b/summary.json](el-classification/runs/2026-12-15-ore-dl-el-forge-fae32d79b/summary.json)).

## Biomedical and large ORE ontologies

Post-parse classification medians on `forge` compare Sparkles against ELK 0.6.0, Konclude, Whelk 1.2.1 and HermiT. Whelk and HermiT run single-threaded. All five reasoners produce identical taxonomies on ChEBI lite and `ore_ont_868`, while Konclude and HermiT derive seven extra direct edges on GO from its single `InverseObjectProperties` axiom.

| Ontology | Classes | Sparkles 8T | ELK 8T | Konclude 8T | Whelk 1T | HermiT 1T |
|---|---:|---:|---:|---:|---:|---:|
| GO 2026-07-26 | 51,986 | **77 ms** | 579 ms | 1.32 s | 3.37 s | 28.97 s |
| ChEBI lite 256 | 238,150 | **393 ms** | 2,591 ms | 4.16 s | 16.47 s | 111.55 s |
| `ore_ont_868` | 981,151 | **599 ms** | 5,532 ms | 12.23 s | 28.46 s | 39.31 s |
| `ore_ont_3836` | 58,887 | **225 ms** | 4,621 ms | — | — | — |

Peak resident memory on `forge` at 8 threads (1 thread for Whelk and HermiT) reflects JVM fixed heaps of 4 to 10 GiB for the Java reasoners alongside Sparkles' native allocations.

| Ontology | Sparkles (MiB) | ELK (MiB) | Konclude (MiB) | Whelk (MiB) | HermiT (MiB) |
|---|---:|---:|---:|---:|---:|
| GO | **295** | 2,398 | 713 | 5,167 | 6,011 |
| ChEBI lite | **988** | 4,452 | 2,233 | 8,372 | 7,351 |
| `ore_ont_868` | **1,688** | 9,185 | 5,952 | 11,015 | 10,146 |

Single-threaded timings across eight large ORE ontologies and the full ELK scaling table appear in [reference reasoners](el-classification/RESULTS.md#reference-reasoners) and [against ELK](el-classification/RESULTS.md#against-elk).

## ROBOT 1.9.11 workflows

`sparkles ontology reason`, `reduce`, `relax` and `materialize` mirror ROBOT 1.9.11 defaults and chain in memory without intermediate files. Every command and the `reason relax reduce` pipeline match ROBOT 1.9.11 axiom for axiom on GO and ChEBI lite, including annotations.

| Command | GO time (s) | GO peak RSS (MiB) | ChEBI lite time (s) | ChEBI lite peak RSS (MiB) |
|---|---:|---:|---:|---:|
| `robot reason` | 14.04 | 3,597 | 30.63 | 8,287 |
| `sparkles ontology reason` | 3.45 | 1,525 | 7.74 | **2,516** |
| `sparkles ontology reason relax reduce` | 3.87 | 1,527 | 10.27 | **2,516** |
| `sparkles ontology classify` | **2.77** | **1,374** | **5.61** | 2,563 |

All rows are 3-run `forge` medians from RDF/XML input to functional-style output with an 8 GiB heap for ROBOT.

## Incremental EL edits and restart reload

Sparkles tracks inter-context dependencies so small ontology edits clear only affected contexts instead of reclassifying the full hierarchy. ELK is faster on large structural removals. Persisted classifications reload with SHA-256 verification instead of re-running saturation on startup.

See [incremental classification against ELK](el-classification/RESULTS.md#incremental-classification-against-elk), [kept classification reload](el-classification/RESULTS.md#kept-classification-reload) and [ROBOT workflows](el-classification/RESULTS.md#robot) for the complete tables and provenance records.
