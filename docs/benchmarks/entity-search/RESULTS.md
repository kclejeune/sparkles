---
description: Published ontology entity search results for typeahead latency, index builds and memory on ChEBI lite and the Gene Ontology.
---

# Ontology entity search results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Run environment](#run-environment)

## Typeahead latency

Quiet Forge run on build `27b2cd3` (1,560 queries per ontology, 5 rounds each). Queries of
1–3 characters allow no typos and stay under 1.02 ms max on GO and 0.72 ms max on ChEBI
lite. The slowest ChEBI lite queries are long punctuated chemical prefixes with one or two
typos (such as `N-(2-hydroy` at 6.44 ms and `Methyzl4-me` at 6.26 ms).

| Ontology | Typos | Searches | p50 | p95 | p99 | Max |
|---|---|---|---|---|---|---|
| ChEBI lite | 0 | 3,600 | 0.13 ms | 3.49 ms | 4.39 ms | 6.21 ms |
| ChEBI lite | 1 | 2,700 | 1.24 ms | 3.86 ms | 5.02 ms | 6.44 ms |
| ChEBI lite | 2 | 1,500 | 2.74 ms | 4.00 ms | 5.37 ms | 6.26 ms |
| ChEBI lite | all | 7,800 | 0.73 ms | 3.75 ms | 5.02 ms | 6.44 ms |
| GO | 0 | 3,600 | 0.12 ms | 2.07 ms | 2.53 ms | 3.73 ms |
| GO | 1 | 2,700 | 1.84 ms | 3.54 ms | 4.84 ms | 5.24 ms |
| GO | 2 | 1,500 | 2.06 ms | 3.44 ms | 4.87 ms | 5.60 ms |
| GO | all | 7,800 | 0.75 ms | 3.22 ms | 3.93 ms | 5.60 ms |

## Index build and memory

The first search on a branch builds and holds a branch-local index in memory (resident
growth includes allocator slack and multiplies per searched branch):

| Ontology | Quads | Entities | Indexed values | Words | Build | Estimate | Resident growth |
|---|---|---|---|---|---|---|---|
| ChEBI lite | 1,994,673 | 238,190 | 731,179 | 324,140 | 1.57 s | 195 MiB | 282 MiB |
| GO | 1,445,043 | 52,057 | 326,642 | 83,432 | 0.78 s | 83 MiB | 116 MiB |

## Maintenance

All 50 small commits per ontology updated the index incrementally on the next search
without full rebuilds, taking 14.06 ms median (15.06 ms max) on ChEBI lite and 4.57 ms
median (7.33 ms max) on GO (commit writes themselves took 0.93 ms median on ChEBI lite and
0.77 ms median on GO). Commits do not wait for index updates.

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| Typeahead latency, index build and commit maintenance (refresh) | `forge` (Intel Core i5-13500, 20 logical CPUs, 15.6 GiB RAM, Linux `7.3.3`, quiet) | Sparkles `27b2cd3aaa2c44c412de06d94f51e8ede3aa3305`, 2026-12-28 | [2026-12-28-chebi-go-forge-27b2cd3](runs/2026-12-28-chebi-go-forge-27b2cd3/record.json) |
| Typeahead latency, index build and commit maintenance (prior Atlas baseline) | `atlas` (Intel Core i5-13500, 20 logical CPUs, 15 GiB RAM, quiet) | Sparkles `e3056dda`, 2026-11-03 | [2026-11-03-chebi-go-atlas-e3056dda](runs/2026-11-03-chebi-go-atlas-e3056dda/record.json) |
