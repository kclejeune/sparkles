---
description: Methodology for exact and approximate vector search benchmarks.
---

# Vector search

This benchmark searches 100,000 synthetic 384-dimensional vectors arranged in clusters. For each search mode, the client sends 20 warm-up queries followed by 1,000 top-10 queries over a persistent HTTP connection. Timings include the complete TSV response.

The harness builds the HNSW index with the default 8-bit scalar quantization (SQ8). Sparkles uses SQ8 to select candidates during graph traversal, then reranks them by cosine similarity using the original `f32` vectors. Recall@10 measures the fraction of the exact cosine scan's top 10 results that HNSW returns at each `ef` setting.

On the Intel Core i5-13500 reference host, HNSW reaches 0.9996 recall@10 at `ef=32` in 0.31 ms median latency (0.41 ms mean) versus 6.18 ms median (6.23 ms mean) for the exact scan. Means below roughly 0.7 ms are dominated by client and CPU idle-state noise, so sub-0.7 ms rows cannot rank `ef` settings. These numbers reflect a synthetic clustered distribution with no peer vector-database rankings.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../../scripts/bench-vector.sh)
