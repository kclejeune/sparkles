---
description: Published spatial query and GeoSPARQL compliance results for Sparkles.
---

# Spatial queries results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup](../reference/README.md)

## Spatial queries

Spatial benchmarks measure how R-tree indexing speeds up GeoSPARQL containment, distance, nearest-neighbor and polygon queries, plus conformance against the 206-query GeoSPARQL 1.0 suite. Sparkles-only means ± σ in ms (`scripts/bench-geo.sh`, identical coordinate-normalized
answers with index on and off, index builds in 0.54 s at 13.8 MiB). No peer engine is
measured.

| query | rows | with the index (ms) | without (ms) | speedup | rewrites off (ms) |
|---|---:|---:|---:|---:|---:|
| geo-q1-within | 2861 | **21.9 ± 4.0** | 793.7 ± 48.6 | 36.3× | — |
| geo-q2-distance | 85 | **16.0 ± 2.9** | 419.6 ± 41.6 | 26.2× | — |
| geo-q3-nearby | 10 | **15.9 ± 1.5** | 400.1 ± 15.7 | 25.1× | — |
| geo-q4-withinbox | 1 | **31.2 ± 3.1** | 344.4 ± 6.5 | 11.0× | — |
| geo-q5-points-per-state | 562 | **47.2 ± 2.2** | 100.9 ± 5.1 | 2.1× | — |
| geo-q6-touching-counties | 1 | **241.2 ± 4.0** | 309.5 ± 4.3 | 1.3× | — |
| geo-q7-knn | 10 | **7.2 ± 2.3** | 492.5 ± 10.8 | **68.0×** | 304.2 ± 43.1 |
| geo-q8-area | 1 | **756.2 ± 0.9** | 971.6 ± 9.9 | 1.3× | — |
| geo-q9-star | 1374 | **23.8 ± 5.3** | 821.7 ± 22.2 | 34.6× | — |

### GeoSPARQL Compliance Benchmark

On the 206-query GeoSPARQL 1.0 benchmark (Jovanovik, Homburg and Spasić, 2021,
`scripts/geosparql-benchmark.sh`), Sparkles scores 187/206 (88.5% mean per requirement,
R17 has no query, vs 177/206 published for GeoSPARQL Fuseki 3.17). Running every query
with RDFS entailment and query rewrite enabled scores 147/206 because non-rewrite
requirements exclude inferred answers. Answers match within 1e-6 numeric tolerance and
6-decimal normalized GeoJSON coordinates.

| Requirement | Correct | Queries |
|---|---:|---:|
| R1 core: SPARQL protocol | 1 | 1 |
| R2 core: spatial object class | 1 | 1 |
| R3 core: feature class | 1 | 1 |
| R4 topology vocabulary: Simple Features relations | 8 | 8 |
| R5 topology vocabulary: Egenhofer relations | 8 | 8 |
| R6 topology vocabulary: RCC8 relations | 8 | 8 |
| R7 geometry class | 1 | 1 |
| R8 feature properties | 2 | 2 |
| R9 geometry properties | 6 | 6 |
| R10 WKT literal | 1 | 1 |
| R11 WKT literal default CRS | 1 | 1 |
| R12 WKT axis order | 1 | 1 |
| R13 empty WKT literal | 0 | 2 |
| R14 `asWKT` | 1 | 1 |
| R15 GML literal | 1 | 1 |
| R16 empty GML literal | 0 | 2 |
| R18 `asGML` | 1 | 1 |
| R19 query functions | 22 | 28 |
| R20 `getSRID` | 2 | 2 |
| R21 `relate` | 4 | 4 |
| R22 Simple Features functions | 32 | 32 |
| R23 Egenhofer functions | 32 | 32 |
| R24 RCC8 functions | 32 | 32 |
| R25 RDFS entailment: basic graph patterns | 3 | 3 |
| R26 RDFS entailment: WKT geometry types | 2 | 2 |
| R27 RDFS entailment: GML geometry types | 1 | 1 |
| R28 query rewrite: Simple Features | 6 | 8 |
| R29 query rewrite: Egenhofer | 5 | 8 |
| R30 query rewrite: RCC8 | 4 | 8 |
| **Total** | **187** | **206** |

The 19 failing queries reflect deliberate semantic differences:

- R13 and R16 (4 queries) treat empty geometries as `sfEquals`, while Sparkles (like Jena) treats them as disjoint.
- Six R19 queries expect non-geodesic/non-haversine distances or a 10-degree buffer for 10 meters.
- Nine R28–R30 queries expect relations inconsistent with DE-9IM (such as a region being a tangential proper part of itself or a feature excluding its own geometries from `sfIntersects`).

## Run environment

| Run | Host | Harness | Record |
|---|---|---|---|
| Spatial indexed vs. unindexed queries | Historical manual run (no host or commit record archived) | `scripts/bench-geo.sh` | Summary table above ([empty run catalog](RUNS.json)) |
| GeoSPARQL 1.0 compliance (206 queries) | Historical manual run (no host or commit record archived) | `scripts/geosparql-benchmark.sh` | Summary table above ([empty run catalog](RUNS.json)) |
