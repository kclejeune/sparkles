---
description: Methodology for exact and approximate vector search benchmarks.
---

# Vector search

This Sparkles-only benchmark searches 100,000 synthetic clustered 384-dimensional vectors by cosine distance over a persistent HTTP connection (20 warm-ups, 1,000 top-10 queries, complete TSV response). Recall@10 compares half-precision HNSW results across `ef` settings against Sparkles' exact cosine scan.

On the Intel Core i5-13500 reference host, HNSW reaches 0.9994 recall@10 at `ef=32` in 0.72 ms median latency versus 5.39 ms for the exact scan. These numbers reflect a synthetic clustered distribution with no peer vector-database rankings.

[Manual results](RESULTS.md) · [Empty run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../../scripts/bench-vector.sh)
