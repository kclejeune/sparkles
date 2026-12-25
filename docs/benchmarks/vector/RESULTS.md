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
| Exact | **1.0000** | 5.39 | 5.44 | 5.99 |
| HNSW `ef=16` | 0.9903 | 0.45 | 0.52 | 0.60 |
| HNSW `ef=32` | 0.9994 | 0.72 | 0.72 | 0.86 |
| HNSW `ef=64` | 0.9994 | 0.46 | 0.35 | 0.94 |
| HNSW `ef=128` | 0.9994 | 0.54 | 0.54 | 0.65 |
| HNSW `ef=256` | 0.9994 | 0.92 | 0.91 | 1.37 |

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| Vector search (100k × 384-d HNSW vs. exact) | `forge` | Index built 2026-10-13 | Summary table above |
