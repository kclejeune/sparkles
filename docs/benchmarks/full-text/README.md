---
description: Methodology for full-text SPARQL query and text index cost benchmarks.
---

# Full-text search

Seven queries search the 1.05M and 10.5M synthetic datasets. Sparkles and
Jena index names, titles and labels. QLever indexes all literals and joins
on the predicate. The HTTP means include TSV delivery over ten requests at
1.05M and five after one warm-up at 10.5M. The larger run lacks the smaller
run’s CPU and memory isolation.

The comparison checks hit sets and counts. For `common-top10` and `highlight`
it checks counts alone. QLever returns plain text for the highlighting case.
Scores and the order of tied hits are outside the check. The
[index build measurements](../loading/RESULTS.md#index-builds) cover setup costs.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#full-text-search)
