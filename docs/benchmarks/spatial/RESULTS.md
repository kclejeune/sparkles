---
description: Published spatial query and GeoSPARQL compliance results for Sparkles.
---

# Spatial queries results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup](../reference/README.md)

## Spatial queries

Spatial benchmarks measure how R-tree indexing speeds up GeoSPARQL containment, distance, nearest-neighbor and polygon queries, plus conformance against the 206-query GeoSPARQL 1.0 suite. Sparkles-only means ${}\pm \sigma$ in ms (`scripts/bench-geo.sh` on quiet `forge`, identical coordinate-normalized answers with index on and off; load takes 0.62 s and the spatial index builds in 1.21 s over 190,820 rows and 180,640 literals with 0.9 MiB in-memory geometry state and 86.3 MiB mapped files). No peer engine is measured.

| query | rows | with the index (ms) | without (ms) | speedup | rewrites off (ms) |
|---|---:|---:|---:|---:|---:|
| geo-q1-within | 2861 | **37.6 ± 3.1** | 1471.4 ± 91.1 | 39.2× | — |
| geo-q2-distance | 85 | **14.9 ± 2.0** | 1329.1 ± 120.1 | 89.3× | — |
| geo-q3-nearby | 10 | **14.9 ± 1.2** | 572.8 ± 3.2 | 38.5× | — |
| geo-q4-withinbox | 1 | **82.8 ± 6.2** | 582.6 ± 1.7 | 7.0× | — |
| geo-q5-points-per-state | 562 | **122.8 ± 0.6** | 238.6 ± 1.9 | 1.9× | — |
| geo-q6-touching-counties | 1 | **2529.7 ± 19.8** | 2745.2 ± 35.4 | 1.1× | — |
| geo-q7-knn | 10 | **7.9 ± 1.5** | 982.5 ± 53.2 | **124.1×** | 248.6 ± 22.7 |
| geo-q8-area | 1 | **41.5 ± 0.8** | 657.4 ± 69.5 | 15.8× | — |
| geo-q9-star | 1374 | **36.3 ± 0.3** | 1270.9 ± 97.0 | 35.0× | — |

### Indexed rectangle joins

On the reference Core i5-13500, the indexed county join counted 508,182
ordered pairs of touching counties. Its median fell from 2,572.154 ms on
`v0.1.0` at `2c792011d5` to 167.346 ms on `cd7a5d64d1`, a 15.37× speedup.
Peak server RSS rose from 356.4 to 366.4 MiB. The points per state query
returned the same 562 groups and took 113.946 and 111.428 ms respectively.

The [six alternating pairs](runs/sha256-5ba4981ffd791f49cd4c12bed83ec750be1e19dff8bd57326809c5f2151385c3/record.json) used one spatial index over the 100,000-point
fixture. Each server ran one warm-up request under a 12 GiB cap. The comparison
takes the median across processes, using three timed requests per process for
points per state and one for touching counties. It excludes the same-binary control.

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

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| Spatial indexed vs. unindexed queries (`geo-100k`) | `forge` (Intel Core i5-13500, Linux `7.3.3`, quiet single-job) | Sparkles `27b2cd3aaa2c44c412de06d94f51e8ede3aa3305` (SHA-256 `891de77f9dbc8f44775d99195c8eb906120bbc143e510f9072b9091202eb8298`) | [geo-100k-record.json](runs/2026-12-28-forge-27b2cd3/geo-100k-record.json) |
| GeoSPARQL 1.0 compliance (206 queries, 29 requirements) | `forge` (Intel Core i5-13500, Linux `7.3.3`, quiet single-job) | Sparkles `27b2cd3aaa2c44c412de06d94f51e8ede3aa3305` (SHA-256 `891de77f9dbc8f44775d99195c8eb906120bbc143e510f9072b9091202eb8298`) | [geo-compliance-record.json](runs/2026-12-28-forge-27b2cd3/geo-compliance-record.json) |
