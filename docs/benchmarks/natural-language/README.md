---
description: Methodology for natural-language question answering benchmarks, including datasets, models, budgets and scoring rules.
---

# Natural-language questions

The [provider comparison](RESULTS.md#ask-across-providers) scores 150 held-out
QALD-9-plus training questions on DBpedia 2022.12.01. The strict score compares
sets of RDF terms on the gold query’s projected columns. The harness answers
clarification questions using the gold query. The QALD and db25 sets used
during tuning serve as regression checks.

Only charges for scored cases
count toward unit costs. Divide those charges by the number of scored questions
or strictly correct answers. Preflight charges stay on the bill.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../../scripts/eval-ask)
