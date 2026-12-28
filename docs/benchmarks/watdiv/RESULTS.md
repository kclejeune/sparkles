---
description: Published Sparkles results on WatDiv query templates and instances over HTTP.
---

# WatDiv results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup](../reference/README.md)

## Comparison summary

WatDiv (Waterloo SPARQL Diversity Test) measures how engines handle diverse e-commerce SPARQL shapes across linear, star, snowflake and complex joins. Across 20 templates (88 instances) at 10.97M triples, Sparkles reaches a 4.46 ms overall geometric mean, holds the lowest displayed mean on 18 templates, and ties Fluree within the [10% tie rule](../../BENCHMARKS.md#reading-the-comparisons) on `L1` and `S1`.
A [paired rerun](#l1-l3-and-s7-rerun) on `L1`, `L3` and `S7` gave Sparkles the lower
geometric mean on all three in every round.

## WatDiv

Bold marks the lowest displayed mean (both on ties). Every engine agreed by RDF value multiset on all 88
instances (peer agreement only, without an independent oracle). `C3` returns 419,866 rows
and includes the full HTTP response. See [Run environment](#run-environment) for revisions
and records.

| template | instances | sparkles (ms) | jena-fuseki (ms) | qlever (ms) | fluree (ms) | oxigraph (ms) |
|---|---:|---:|---:|---:|---:|---:|
| L1 | 5 | 3.71 | 7.59 | 9.39 | **3.62** | 4.44 |
| L2 | 5 | **3.69** | 12.4 | 8.94 | 5.18 | 14.5 |
| L3 | 5 | **3.65** | 6.68 | 6.88 | 3.84 | 4.16 |
| L4 | 5 | **3.71** | 8.04 | 6.84 | 4.09 | 7.33 |
| L5 | 5 | **4.10** | 11.0 | 11.1 | 4.64 | 13.3 |
| S1 | 5 | 4.54 | 6.74 | 92.6 | **4.29** | 6.72 |
| S2 | 5 | **3.87** | 6.55 | 7.84 | 4.36 | 6.53 |
| S3 | 5 | **3.75** | 10.4 | 11.0 | 5.14 | 14.8 |
| S4 | 5 | **3.70** | 13.1 | 7.62 | 5.01 | 28.4 |
| S5 | 5 | **3.60** | 6.90 | 10.2 | 4.35 | 13.4 |
| S6 | 5 | **3.58** | 6.61 | 6.99 | 3.90 | 6.19 |
| S7 | 5 | **3.46** | 5.39 | 9.48 | 3.56 | 3.65 |
| F1 | 5 | **3.85** | 8.00 | 16.0 | 4.12 | 14.1 |
| F2 | 5 | **3.95** | 7.09 | 33.0 | 4.20 | 8.42 |
| F3 | 5 | **3.79** | 6.31 | 17.3 | 27.7 | 6.03 |
| F4 | 5 | **4.82** | 7.35 | 59.0 | 28.2 | 8.86 |
| F5 | 5 | **4.09** | 6.53 | 19.3 | 4.32 | 7.21 |
| C1 | 1 | **4.86** | 17.6 | 36.2 | 7.95 | 28.6 |
| C2 | 1 | **5.03** | 149 | 54.5 | 41.7 | 362 |
| C3 | 1 | **42.2** | 11866 | 303 | 94.8 | 23094 |

| category | templates | sparkles (ms) | jena-fuseki (ms) | qlever (ms) | fluree (ms) | oxigraph (ms) |
|---|---:|---:|---:|---:|---:|---:|
| **linear (L)** | 5 of 5 | **3.77** | 8.89 | 8.47 | 4.24 | 7.64 |
| **star (S)** | 7 of 7 | **3.77** | 7.60 | 12.2 | 4.34 | 9.21 |
| **snowflake (F)** | 5 of 5 | **4.08** | 7.03 | 25.3 | 8.99 | 8.56 |
| **complex (C)** | 3 of 3 | **10.1** | 314 | 84.3 | 31.6 | 621 |
| **all templates** | 20 of 20 | **4.46** | 13.6 | 17.9 | 6.97 | 16.2 |

At the instance level, Sparkles had the lowest mean on 81 of 88 instances. The only peer
lead outside 5% in the full run was Fluree on `L1-1` (11% faster), which did not recur
in the rerun below.

### L1, L3 and S7 rerun

A three-round paired rerun with fresh servers gave Sparkles the lower geometric mean on
`L1`, `L3` and `S7` and the lower mean on `L1-1` (3.57–3.71 ms vs 3.57–3.80 ms) in every
round. Server execution on `L1-1` is ~0.29 ms, with `curl` startup accounting for the rest.

WatDiv was created by G. Aluç, O. Hartig, M. T. Özsu and K. Daudjee, “Diversified Stress
Testing of RDF Data Management Systems,” ISWC 2014.

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| WatDiv scale 100 Sparkles refresh | `forge` (Intel Core i5-13500, Linux `7.3.3`, quiet single-job) | Sparkles `27b2cd3aaa2c44c412de06d94f51e8ede3aa3305` (SHA-256 `891de77f9dbc8f44775d99195c8eb906120bbc143e510f9072b9091202eb8298`) | [record.json](runs/2026-12-28-forge-27b2cd3/record.json) |
| WatDiv scale 100 5-engine peer baselines | `forge` | Sparkles `6699f27d` (2026-10-23); peer engines 2026-10-20 | [2026-10-23-watdiv-100-forge.json](../2026-10-23-watdiv-100-forge.json) |
| L1, L3 and S7 rerun (Sparkles vs. Fluree) | `forge` | Sparkles `b62d3722` vs. Fluree 4.2.2, 2026-11-02 | [2026-11-02-l1-rerun-forge](runs/2026-11-02-l1-rerun-forge/README.md) |
