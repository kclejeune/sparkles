---
description: Methodology for exact and approximate vector search benchmarks.
---

# Vector search

This Sparkles-only benchmark searches 100,000 synthetic clustered 384-dimensional vectors by cosine distance over a persistent HTTP connection (20 warm-ups, 1,000 top-10 queries, complete TSV response). Recall@10 compares half-precision HNSW results across `ef` settings against Sparkles' exact cosine scan.

On the Intel Core i5-13500 reference host, HNSW reaches 0.9996 recall@10 at `ef=32` in 0.31 ms median latency (0.41 ms mean) versus 6.18 ms median (6.23 ms mean) for the exact scan. Means below roughly 0.7 ms are dominated by client and CPU idle-state noise, so sub-0.7 ms rows cannot rank `ef` settings. These numbers reflect a synthetic clustered distribution with no peer vector-database rankings.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../../scripts/bench-vector.sh)
