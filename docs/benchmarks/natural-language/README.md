---
description: Methodology for natural-language question answering benchmarks, including datasets, models, budgets and scoring rules.
---

# Natural-language questions

Natural-language benchmarks evaluate `sparkles ask` over DBpedia 2022.12.01 (1.01B quads), eight multi-domain RDF packs (300 questions across domain, security, agent-memory, and demo graphs), and GraphRAG global answering over the demo organisation graph. Model and prompt choice dominate accuracy and cost here more than query-engine latency; general rules live in [the reference setup](../reference/README.md).

On 150 unseen QALD-9-plus DBpedia questions (shared laptop), strict accuracy reaches 63% for Haiku 5.5 ($0.0032/correct), 71% for GPT-6 Luna ($0.0029), and 75% for GPT-6.1 Sol ($0.0437); across eight domain packs on `wally`, Claude Opus 5.6 leads at 86.9% ($0.0329/correct) ahead of GPT-6.2 Sol and Claude Sonnet 5.6 (81.6%) and GPT-6.1 Terra (81.2%, $0.0069/correct). On 30 global GraphRAG questions, fine community reports reach 0.85 comprehensiveness over local Ask and 0.93 over BM25 with 100% existing citations and 67.9% judged fully supported; no external GraphRAG or NL-to-SPARQL product is ranked in this suite.

The [DBpedia provider comparison](RESULTS.md#ask-across-providers) scores 150 held-out QALD-9-plus training questions, with QALD-9-plus test (107 questions) and Text2SPARQL'25 db25 (74 questions) as regression checks. The [domain RDF pack comparison](RESULTS.md#ask-on-domain-rdf-packs) evaluates Anthropic (Claude 5.5 and 5.6), OpenAI (GPT-6, 6.1 and 6.2) and Google AI Studio (Gemini 4 Helium and Neon) models on answerable, clarification and unanswerable cases. Strict scoring compares RDF term sets on the gold query's projected columns (`rdf-term-set-projected-columns-v2`), and the harness answers entity clarifications from the gold query.

The [GraphRAG global answering](RESULTS.md#global-answering) harness (`scripts/eval-graphrag`) builds coarse and fine community summaries, answers 30 generated whole-graph questions across four modes (`local`, BM25 `text`, `global-coarse` and `global-fine`), runs bidirectional pairwise judging, verifies cited facts and measures `auto` scope classification under per-provider cost caps.

Per-question and per-correct costs include only ledger charges for scored cases. Preflight calls remain in total campaign spend.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Ask harness](../../../scripts/eval-ask) · [GraphRAG harness](../../../scripts/eval-graphrag)
