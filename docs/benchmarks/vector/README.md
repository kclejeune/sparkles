---
description: Methodology for exact and approximate vector search benchmarks.
---

# Vector search

This Sparkles-only benchmark searches 100,000 synthetic clustered 384-dimensional vectors
by cosine distance over a persistent HTTP connection (20 warm-ups, 1,000 top-10 queries,
complete TSV response). Recall@10 compares half-precision HNSW results across `ef` settings
against Sparkles' exact cosine scan. Results reflect this synthetic distribution only, and
no peer vector engine is measured.

[Manual results](RESULTS.md) · [Empty run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../../scripts/bench-vector.sh)
