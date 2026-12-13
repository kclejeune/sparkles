---
description: Published ontology entity search results for typeahead latency, index builds and memory on ChEBI lite and the Gene Ontology.
---

# Ontology entity search results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Run environment](#run-environment)

## Typeahead latency

Quiet Atlas run (1,560 queries per ontology, 5 rounds each). Queries of 1–3 characters
allow no typos and stay under 1 ms at p99. The slowest ChEBI lite queries are long
punctuated chemical prefixes with two typos (such as `1-pwxmitole`, with the second slowest
at 11.9 ms).

| Ontology | Typos | Searches | p50 | p95 | p99 | Max |
|---|---|---|---|---|---|---|
| ChEBI lite | 0 | 3,600 | 0.09 ms | 5.77 ms | 7.59 ms | 10.88 ms |
| ChEBI lite | 1 | 2,700 | 1.71 ms | 6.16 ms | 8.51 ms | 11.06 ms |
| ChEBI lite | 2 | 1,500 | 4.31 ms | 6.68 ms | 8.92 ms | 18.26 ms |
| ChEBI lite | all | 7,800 | 1.07 ms | 6.18 ms | 8.34 ms | 18.26 ms |
| GO | 0 | 3,600 | 0.09 ms | 2.88 ms | 3.58 ms | 4.62 ms |
| GO | 1 | 2,700 | 2.32 ms | 4.47 ms | 5.75 ms | 6.77 ms |
| GO | 2 | 1,500 | 2.99 ms | 4.38 ms | 5.66 ms | 6.32 ms |
| GO | all | 7,800 | 0.99 ms | 4.07 ms | 4.87 ms | 6.77 ms |

## Index build and memory

The first search on a branch builds and holds a branch-local index in memory (resident
growth includes allocator slack and multiplies per searched branch):

| Ontology | Quads | Entities | Indexed values | Words | Build | Estimate | Resident growth |
|---|---|---|---|---|---|---|---|
| ChEBI lite | 1,994,673 | 238,190 | 731,179 | 324,140 | 1.32 s | 233 MiB | 292 MiB |
| GO | 1,445,043 | 52,057 | 326,642 | 83,432 | 0.64 s | 99 MiB | 116 MiB |

## Maintenance

All 50 small commits per ontology updated the index incrementally on the next search
without full rebuilds, taking 1.10 ms median (2.19 ms max) on ChEBI lite and 0.25 ms
median (1.39 ms max) on GO. Commits do not wait for index updates.

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| Typeahead latency, index build and commit maintenance | `atlas` (Intel Core i5-13500, 20 logical CPUs, 15 GiB RAM, quiet) | Sparkles `e3056dda`, 2026-11-03 | [2026-11-03-chebi-go-atlas-e3056dda](runs/2026-11-03-chebi-go-atlas-e3056dda/record.json) |
