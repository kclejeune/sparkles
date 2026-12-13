---
description: Methodology for exact and approximate vector search benchmarks.
---

# Vector search

The vector harness searches 100,000
clustered vectors of 384 dimensions by cosine distance. Each configuration
runs 20 warm-ups and 1,000 top-ten queries over a persistent HTTP connection.
Latency includes the complete TSV response.

Recall@10 measures how many of the ten exact neighbors HNSW retrieves on
the same vectors. The graph uses a half-precision copy. Compare recall as
search breadth `ef` changes. Means below about 0.7 ms vary too much between
runs on this host to select the fastest setting. The comparison covers one
synthetic distribution and one engine.

[Manual results](RESULTS.md) · [Empty run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../../scripts/bench-vector.sh)
