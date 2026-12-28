---
description: Published exact and approximate vector search results for Sparkles.
---

# Vector search results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup](../reference/README.md)

## Vector search

Vector search measures approximate nearest-neighbor recall and latency for embedding similarity lookups against exact cosine scanning on 100k clustered 384-d vectors (see
[Run environment](#run-environment)). Means below ~0.7 ms are dominated by client and CPU
idle-state noise (`ef=16` varied from 0.29 to 0.60 ms across passes), so sub-0.7 ms rows
cannot rank `ef` settings.

| Search | Recall@10 against exact | Mean (ms) | p50 (ms) | p99 (ms) |
|---|---:|---:|---:|---:|
| Exact | **1.0000** | 6.23 | 6.18 | 8.17 |
| HNSW `ef=16` | 0.9947 | 0.67 | 0.67 | 0.81 |
| HNSW `ef=32` | 0.9996 | 0.41 | 0.31 | 0.99 |
| HNSW `ef=64` | 0.9996 | 0.41 | 0.36 | 0.92 |
| HNSW `ef=128` | 0.9996 | 0.53 | 0.54 | 0.62 |
| HNSW `ef=256` | 0.9996 | 0.84 | 0.84 | 1.07 |

Index load took 1.42 s (1,292.4 MB peak RSS), HNSW build (`M=16`, `efConstruction=128`) took 6.38 s (655.0 MB peak RSS, 211.3 MB mapped files), and post-run server RSS was 399.6 MB.

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| Vector search (100k × 384-d HNSW vs. exact) | `forge` (Intel Core i5-13500, Linux `7.3.3`, quiet single-job) | Sparkles `27b2cd3aaa2c44c412de06d94f51e8ede3aa3305` (SHA-256 `891de77f9dbc8f44775d99195c8eb906120bbc143e510f9072b9091202eb8298`) | [record.json](runs/2026-12-28-forge-27b2cd3/record.json) |
