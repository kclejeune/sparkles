---
description: Methodology for natural-language question answering benchmarks, including datasets, models, budgets and scoring rules.
---

# Natural-language questions

Natural-language benchmarks evaluate `sparkles ask` over DBpedia 2022.12.01 (1.01B quads) and GraphRAG global answering over the demo organisation graph. Model and prompt choice dominate these results more than query-engine speed. General benchmark rules live in [the reference setup](../reference/README.md).

The [provider comparison](RESULTS.md#ask-across-providers) scores 150 held-out QALD-9-plus training questions. Strict scoring compares RDF term sets on the gold query's projected columns (`rdf-term-set-projected-columns-v2`), and the harness answers entity clarifications from the gold query. The QALD-9-plus test (107 questions) and Text2SPARQL'25 db25 (74 questions) sets serve as regression checks.

Per-question and per-correct costs include only ledger charges for scored cases. Preflight calls remain in total campaign spend.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../../scripts/eval-ask)
