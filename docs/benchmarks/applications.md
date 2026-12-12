---
description: What does a single lookup cost through the Jena API?
---

# Client libraries and Ask

What does a single lookup cost through the Jena API?

![Star lookup in ms. Jena in memory 0.426, TDB2 and Sparkles on disk 0.739 each, Sparkles in memory 0.800.](../images/benchmark-applications.svg)

Jena’s in-memory store finished this small lookup first. On the same
[105,302-triple graph](bindings/RESULTS.md#jvm), a two-hop count took 1.239 ms
with Sparkles on disk and 56.3 ms with TDB2. The mix of calls matters.

## Choose the boundary to measure

[Python](bindings/RESULTS.md#python) and [Node.js](bindings/RESULTS.md#nodejs)
include the cost of consuming results. The export test checks row counts only.

For [natural-language questions](natural-language/RESULTS.md#ask-across-providers),
compare answer quality and cost per correct answer on the same question set.
The [scoring rules](natural-language/README.md) explain how the harness handles clarification and provider costs.

[Comparison methods](reference/README.md) · [All benchmarks](../BENCHMARKS.md)
