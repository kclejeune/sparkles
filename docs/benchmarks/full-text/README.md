---
description: Methodology of the full-text search benchmarks, covering full-text queries and text index costs.
---

# Full-text search

`scripts/bench-text.sh` compares full-text queries on the same generated data. Engine-specific text indexes and checkpointing costs are recorded separately from ordinary SPARQL timings.

The [results](RESULTS.md) are a
[manual report](../README.md#evidence-and-generated-reports). Read them with the
[run catalog](RUNS.json) and the [shared reference setup](../reference/README.md).
Commands and output formats are in the [harness guide](../../BENCHMARKING.md).