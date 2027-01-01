---
description: Published exact and approximate vector search results for Sparkles.
---

# Vector search results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup](../reference/README.md)

## Vector search

The benchmark compared HNSW with an exact cosine scan over 100,000 clustered 384-dimensional vectors. The [run record](#run-environment) identifies the build but omits the quantization setting. At that revision, the [harness](../../../scripts/bench-vector.sh) left `--quantization` unset, so a fresh index used the default SQ8 traversal with exact `f32` reranking.

Client and CPU idle-state noise dominates mean latencies below roughly 0.7 ms, so those means cannot reliably rank `ef` settings.

| Search | Recall@10 against exact | Mean (ms) | p50 (ms) | p99 (ms) |
|---|---:|---:|---:|---:|
| Exact | **1.0000** | 6.23 | 6.18 | 8.17 |
| HNSW `ef=16` | 0.9947 | 0.67 | 0.67 | 0.81 |
| HNSW `ef=32` | 0.9996 | 0.41 | 0.31 | 0.99 |
| HNSW `ef=64` | 0.9996 | 0.41 | 0.36 | 0.92 |
| HNSW `ef=128` | 0.9996 | 0.53 | 0.54 | 0.62 |
| HNSW `ef=256` | 0.9996 | 0.84 | 0.84 | 1.07 |

Index load took 1.42 s (1,292.4 MB peak RSS), HNSW build (`M=16`, `efConstruction=128`) took 6.38 s (655.0 MB peak RSS, 211.3 MB mapped files), and post-run server RSS was 399.6 MB.

## Hybrid ranking on 50,000 documents

A synthetic query fused the first 10,000 text hits and 10,000 vector hits by
reciprocal rank fusion. Both builds returned the same 100 documents in the
same order with identical scores and component ranks.

On the reference Core i5-13500, six pairs with default scheduling gave medians
of 8.091 ms on `v0.1.0` at `2c792011d5` and 6.595 ms on `cd7a5d64d1`.
The two control processes running the same binary differed by 3.393 ms.
With the server pinned to one performance core, the medians across ten pairs
were 6.701 and 4.230 ms respectively, a 1.58× speedup. Peak server RSS in
the pinned run rose from 204.0 to 208.7 MiB.

The [two runs](runs/sha256-dd62d333e7480326d1fa87201e9cf2d649e639309cd890494b556b5876b26a2e/record.json) alternate build order and use a fresh server per arm.
After one warm-up, each process contributed the median of seven requests
with default scheduling or fifteen with the server pinned.

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| Vector search (100k × 384-d HNSW vs. exact) | `forge` (Intel Core i5-13500, Linux `7.3.3`, quiet single-job) | Sparkles `27b2cd3aaa2c44c412de06d94f51e8ede3aa3305` (SHA-256 `891de77f9dbc8f44775d99195c8eb906120bbc143e510f9072b9091202eb8298`) | [record.json](runs/2026-12-28-forge-27b2cd3/record.json) |
