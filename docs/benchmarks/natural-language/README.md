---
description: Methodology for natural-language question answering benchmarks, including datasets, models, budgets and scoring rules.
---

# Natural-language questions

The [provider comparison](RESULTS.md#ask-across-providers) scores 150 held-out
QALD-9-plus training questions on DBpedia 2022.12.01. The strict score compares
sets of RDF terms on the gold query’s projected columns. The harness answers
clarification questions using the gold query. The QALD and db25 sets used
during tuning serve as regression checks. The held-out Opus baseline was
omitted for budget reasons.

The [latency study](RESULTS.md#ask-latency) measures time to clarification,
local processing and total wall time per question on a warm file cache.
Fake-provider timings isolate local work. Paid runs include model responses
and require prior approval and a spending cap. Cost per question divides the
bill by attempts, while cost per correct answer divides it by successes.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../../scripts/eval-ask)
