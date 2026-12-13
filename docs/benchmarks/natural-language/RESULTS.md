---
description: Published natural-language question answering results with stated datasets, models, budgets and scoring rules.
---

# Natural-language questions results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup and answer checks](../reference/README.md)

## Natural-language questions

These runs evaluate `sparkles ask` and GraphRAG global answering through a local cost-capped proxy (see `testsuite/ask/README.md`, `testsuite/graphrag/README.md` and [Methodology](README.md)). Most runs shared a busy development laptop, so wall times are context rather than latency measurements.

| Measurement context | |
|---|---|
| Date and host | Ask measured on 2026-10-31 and 2026-11-01 on a development laptop that was running other work, and global answering on 2026-10-24, both with local data |
| Models | Ask uses Claude Haiku 5.5, Sonnet 5.5 and Opus 5.5 at effort `medium`, with a 200,000-token context. Global answering uses Sonnet 5.5 with Opus 5.5 as judge. |
| Builds | Ask from commit 7b3b6df5, global answering from commit 847d8d0b |
| Cost | $39.22 for the Ask baseline under a cap of $45. Global answering cost $11.25. |

### Ask on DBpedia

Questions run on DBpedia 2022.12.01 (1.01B quads) against recomputed gold answers that all passed before any provider call. Projected-column matching (`rdf-term-set-projected-columns-v2`) is the headline score, while equal-width scoring rejects any extra label or ranking column. QALD-9-plus (107 of 150 test questions valid on this release) was used during grounding tuning, whereas Text2SPARQL'25 db25 (74 of 100) was not.

| Set and model | Runs | Correct with projected columns | Correct with equal width | Clarifications answered | Cost per run |
|---|---|---|---|---|---|
| QALD-9-plus, Haiku 5.5 | 3 | 28, 29 and 27, a mean of 28.0 (26%) | 25, 25 and 23 | 84 | $0.31 |
| QALD-9-plus, Sonnet 5.5 | 2 | 32 and 34, a mean of 33.0 (31%) | 14 and 11 | 85 | $5.47 |
| QALD-9-plus, Opus 5.5 | 1 | 41 (38%) | 13 | 84 | $11.60 |
| Text2SPARQL'25 db25, Haiku 5.5 | 1 | 19 (26%) | 15 | 58 | $0.22 |
| Text2SPARQL'25 db25, Sonnet 5.5 | 1 | 32 (43%) | 15 | 58 | $3.35 |
| Text2SPARQL'25 db25, Opus 5.5 | 1 | 33 (45%) | 13 | 58 | $6.86 |

A host failure interrupted earlier Sonnet ($5.34) and Opus ($3.40, after 22 questions) attempts, and those charges remain in the $39.22 campaign spend. Two Opus QALD failures were out-of-memory kills, and Opus ran db25 in three blocks to clear per-block cost projection.

Sonnet and Opus include label columns beside IRIs far more often than Haiku, reversing the equal-width order on QALD. Opus gains over Sonnet mostly when the needed predicate is absent from the prompt (19 of 66 QALD vs 12 for Sonnet and 6 for Haiku, and 12 of 34 db25 vs 9 and 0) and refuses less often (9 vs 15 and 43 per run). When all gold terms are present, all three models answer roughly two thirds.

#### Run-to-run noise

Repeating a model on the 107 QALD questions shifts 4 to 10 answers (4, 7 and 9 for Haiku, 10 for Sonnet). Paired 95% half-widths are 3.7 to 5.8 points within a model and 6.8 to 8.9 points between models on QALD (10.9 points on db25), so a single paired QALD run needs roughly 6 points to clear noise, or two runs for about 4 points.

#### Why answers fail

Automated classification of saved prompts, queries and gold checks counts wrong answers per run.

| Cause | Haiku QALD | Sonnet QALD | Opus QALD | Haiku db25 | Sonnet db25 | Opus db25 |
|---|---|---|---|---|---|---|
| A needed predicate or class is missing from the prompt | 46.0 | 25.0 | 17 | 27 | 18 | 9 |
| Wrong or unlinked resource | 16.0 | 25.0 | 15 | 17 | 9 | 9 |
| Clarification policy | 0 | 1.0 | 1 | 0 | 0 | 0 |
| Wrong query shape, or a refusal with the needed terms in context | 9.3 | 16.0 | 24 | 7 | 11 | 20 |
| A right answer that the scorer marks wrong | 0.3 | 0 | 1 | 3 | 3 | 2 |
| Gold answer wrong or broken on this release | 7.0 | 7.0 | 6 | 1 | 1 | 1 |
| Provider error, truncation or an out-of-memory failure | 0.3 | 0 | 2 | 0 | 0 | 0 |

Missing schema grounding dominates for Haiku and ties with entity linking for Sonnet, whereas wrong query shape dominates for Opus because it answers rather than refusing. Its typical miss unions `dbo:` and `dbp:` predicates and returns extra rows beside the gold set (21 Opus and 10 to 12 Sonnet QALD misses).

#### Scorer and gold checks

Inspecting 22 low-scoring questions found nine broken gold answers (invalid `xsd:gYear` casts, unbound projections, `SELECT *`, infobox redirect text and empty-string rows). Excluding those nine yields projected scores of 27, 28 and 26 of 99 for Haiku, 31 and 33 for Sonnet and 39 for Opus on QALD, and 19, 32 and 33 of 73 on db25. Strict scoring also rejects 0 to 3 right answers per run on integer datatypes, label-vs-IRI mismatches or comma-separated literals, which the record tracks as a separate lenient count.

Projected-column matching can be gamed by adding competing guess columns or duplicate rows, though no measured run used `SELECT *`. Across 121 projection-only passes, extra columns held labels (65), numbers or dates (34), related resources (42) or predicates (19), with 15 repeating answers across rows. Capping extra columns at three and flagging predicate columns, row-dropping projections or non-first same-type matches closes those loopholes and flags 26 current passes (0 to 7 per run).

#### Memory

Generated queries hit out-of-memory kills three times: twice at about 28 GB on unbounded redirect/disambiguation property paths and once at a 12 GB cap on `skos:broader?/skos:broader?`. These runs predate [property path memory and deadline limits](../../specs/X08-disk-spill-and-server-memory.md#property-path-closures-2026-10-31), so Ask's 2048 MiB budget and 60 s timeout did not interrupt eager closures.

Per-case diagnostics and source digests live in [the baseline record](../2026-11-01-ask-model-baseline-paid.json) and [the evaluation design](../../specs/C18-natural-language-questions-and-ingest/OUTCOME.md#ask-model-baseline-item-263). In a separate [offline check](../2026-10-25-ask-grounding-offline.json) on 181 questions and 58,564 predicates, schema grounding retrieved 189 of 304 gold predicate IRIs (excluding variable predicates). Resource ranking only orders offered choices and still requests clarification on ambiguous mentions.

#### Ask repair options

Four optional repair turns were tested on Haiku 5.5 across three runs each on 51 validation questions (35 QALD validation plus 16 uninspected training questions, short of the 105 target because remaining training items had been inspected). An option becomes default only when its mean gain clears the baseline spread.

| Measurement context | |
|---|---|
| Date and host | 2026-11-01 on a development laptop that was running other work, with binaries built on atlas |
| Build | Commit `dfc799dc`, one batch child per run with six questions at once |
| Settings | Effort `medium`, a 200,000-token context and answered clarifications |
| Questions | 51, with the moved IDs and the rule that chose them in the [paid record](../2026-11-01-ask-hillclimb-paid.json) |

| Option | Strict score in three runs | Mean | Cost per question | Default |
|---|---|---|---|---|
| None | 25, 26 and 24 | 25.0 | $0.0019 | |
| Exploration | 29, 28 and 27 | 28.0 | $0.0022 | On |
| Shape check | 25, 25 and 25 | 25.0 | $0.0020 | Off |
| Three drafts with a vote | 26, 25 and 27 | 26.0 | $0.0031 | Off |
| Type hints | 23, 21 and 24 | 22.7 | $0.0021 | Off |
| Exploration, shape check and three drafts | 29, 26 and 28 | 27.7 | $0.0035 | |

Guarded scores matched strict scores in every run. Exploration (redrafting once on an empty result or missing query with extra entity predicates) cuts refusals from 24 to 8 and clears baseline spread at 16% extra cost, so it is on by default. Shape check (fired on at most 3 of 51 questions), voting (+1.0 inside spread at +63% cost) and type hints (-2.3, doubling empty results from 11 to 22) remain off by default but configurable.

#### Ask across providers

Anthropic and OpenAI runs enabled exploration only, with OpenAI repeating the first draft message to reuse prompt caching. The primary held-out benchmark is 150 uninspected QALD-9-plus training questions, while QALD test and db25 act as regression checks. Guarded uses `rdf-term-set-projected-guarded-lenient-v3` over valid gold items. Opus answered unseen in three 50-question blocks to fit per-block cost admission.

| Measurement context | |
|---|---|
| Date and host | 2026-11-01 and 2026-11-02 on a development laptop that was running other work, with binaries built on atlas |
| Builds | Anthropic `dfc799dc` and OpenAI `3a138901` |
| Settings | Medium effort, a 200,000-token context, answered clarifications and six concurrent questions. |
| Cost | The full campaign cost $51.72 for Anthropic and $33.95 for OpenAI, including runs omitted here. |

Gemini 4 Hydrogen and Neon ran on `stanley` through Google AI Studio's OpenAI-compatible endpoint against a reloaded format-2 DBpedia store with matching quad, vocabulary and text counts, identical settings and a 16,384-token completion cap (see [Run environment](#run-environment)). On unseen, Neon hit 13 provider timeouts and one Ask deadline (counted wrong). The Gemini ledger settled $28.52 of its $40 cap (including $2.23 held for five timed-out Neon requests), leaving insufficient budget headroom to admit Neon's QALD and db25 blocks.

QALD-9-plus test, 107 questions

| Model | Build | Strict | Guarded | Correct after clarification | Macro-F1 | Cost per question | Cost per correct answer |
|---|---|---|---|---|---|---|---|
| Haiku 5.5 | Final | 46 (43%) | 48 of 102 | 38 | 0.47 | $0.0023 | $0.0054 |
| Sonnet 5.5 | Final | 55 (51%) | 56 of 102 | 46 | 0.59 | $0.0296 | $0.0576 |
| Opus 5.5 | Final | 60 (56%) | 62 of 102 | 48 | 0.66 | $0.0660 | $0.1177 |
| GPT-6 Luna | Final | 47 (44%) | 49 of 102 | 37 | 0.50 | $0.0023 | $0.0051 |
| GPT-6.1 Terra | Final | 52 (49%) | 54 of 102 | 43 | 0.58 | $0.0183 | $0.0376 |
| GPT-6.1 Sol | Final | 52 (49%) | 53 of 102 | 44 | 0.58 | $0.0345 | $0.0711 |
| Gemini 4 Hydrogen | `d51f1c0d` | 50 (47%) | 52 of 102 | 40 | 0.54 | $0.0473 | $0.1012 |
| Gemini 4 Neon | `d51f1c0d` | Deferred for budget | | | | | |

Text2SPARQL'25 db25, 74 questions

| Model | Build | Strict | Guarded | Correct after clarification | Macro-F1 | Cost per question | Cost per correct answer |
|---|---|---|---|---|---|---|---|
| Haiku 5.5 | Final | 37 (50%) | 39 of 73 | 28 | 0.58 | $0.0020 | $0.0039 |
| Sonnet 5.5 | Final | 45 (61%) | 47 of 73 | 33 | 0.70 | $0.0287 | $0.0473 |
| Opus 5.5 | Final | 46 (62%) | 48 of 73 | 35 | 0.70 | $0.0613 | $0.0986 |
| GPT-6 Luna | Final | 40 (54%) | 42 of 73 | 29 | 0.62 | $0.0021 | $0.0038 |
| GPT-6.1 Terra | Final | 43 (58%) | 45 of 73 | 32 | 0.67 | $0.0171 | $0.0295 |
| GPT-6.1 Sol | Final | 42 (57%) | 44 of 73 | 31 | 0.66 | $0.0325 | $0.0572 |
| Gemini 4 Hydrogen | `d51f1c0d` | 43 (58%) | 45 of 73 | 31 | 0.66 | $0.0393 | $0.0677 |
| Gemini 4 Neon | `d51f1c0d` | Deferred for budget | | | | | |

Unseen, 150 QALD-9-plus training questions

| Model | Build | Strict | Guarded | Correct after clarification | Macro-F1 | Cost per question | Cost per correct answer |
|---|---|---|---|---|---|---|---|
| Haiku 5.5 | Final | 95 (63%) | 97 of 150 | 79 | 0.69 | $0.0020 | $0.0032 |
| Sonnet 5.5 | Final | 106 (71%) | 106 of 150 | 92 | 0.76 | $0.0288 | $0.0407 |
| Opus 5.5 | Final | 111 (74%) | 112 of 150 | 93 | 0.78 | $0.0624 | $0.0843 |
| GPT-6 Luna | Final | 106 (71%) | 107 of 150 | 88 | 0.76 | $0.0021 | $0.0029 |
| GPT-6.1 Terra | Final | 108 (72%) | 109 of 150 | 92 | 0.77 | $0.0170 | $0.0237 |
| GPT-6.1 Sol | Final | 113 (75%) | 114 of 150 | 96 | 0.79 | $0.0329 | $0.0437 |
| Gemini 4 Hydrogen | `d51f1c0d` | 102 (68%) | 103 of 150 | 84 | 0.72 | $0.0423 | $0.0622 |
| Gemini 4 Neon | `d51f1c0d` | 105 (70%) | 106 of 150 | 85 | 0.73 | $0.0946 | $0.1351 |

##### The default model

Preset defaults choose the cheapest model per correct unseen answer whose 10,000-resample paired bootstrap 95% interval against the top model (Sol at 113) includes zero. GPT-6 Luna passes against both Sol (-0.7 to +10.0 points) and Opus (-2.7 to +9.3) at $0.0029 per correct answer, setting the `openai` default, while Haiku fails (+5.3 to +19.3). Within Anthropic, Sonnet 5.5 stays within Opus's noise and remains the `anthropic` default.

On the tuning check sets, larger models pull outside noise (Opus 60 vs Luna 47 on QALD, 46 vs 40 on db25). Full bootstrap intervals and ledgers appear in [the provider matrix record](../2026-11-02-ask-fair-matrix-paid.json).

#### Ask on the cheapest models

A second round tested whether GPT-6 Luna or Claude Haiku 5.5 (about $0.002 per question) could reach at least 105 of 150 unseen questions while staying within Sol's 95% paired bootstrap interval.

| Measurement context | |
|---|---|
| Date and host | 2026-11-02 on a development laptop that was running other work, with binaries built on atlas |
| Build | `ace00e4b` |
| Settings | Medium effort, a 200,000-token context, answered clarifications and eight concurrent questions per Ask child. |
| Data | The DBpedia 2022.12.01 database of the provider comparison. The finals of the two providers ran at once, the Claude models on a hardlinked copy of the database that changes no file. |
| Cost | $9.23 for the Claude finals, $7.73 for the OpenAI finals and $4.48 for the trials |

Unseen, 150 QALD-9-plus training questions, final build

| Model | Strict | Without the 7 overlapping questions | Cost | Cost per correct answer |
|---|---|---|---|---|
| GPT-6 Luna | 101 (67%) | 96 of 143 | $0.29 | $0.0028 |
| Claude Haiku 5.5 | 102 (68%) | 97 of 143 | $0.29 | $0.0029 |
| GPT-6.1 Terra | 111 (74%) | 106 of 143 | $2.51 | $0.0227 |
| GPT-6.1 Sol | 109 (73%) | 104 of 143 | $4.93 | $0.0452 |
| Claude Opus 5.5 | 114 (76%) | 110 of 143 | $8.93 | $0.0784 |

The seven excluded questions share at least half their tokens with synthetic training prompts. Neither cheap model met the 105-question bar (Haiku 102, Luna 101). Both stayed within Sol's bootstrap noise (-2.0 to +11.3 and -0.7 to +11.3 points) but fell outside Opus's noise on this build (+2.0 to +14.0 and +2.0 to +15.3), whereas Terra stayed within Opus's noise at about nine times Luna's cost.

##### Effort for the cheapest models

Three runs each at effort `high` (16,384 output token limit, 180 s timeout, zero truncations) were compared against `medium` on the 51 validation questions.

| Model | Medium | Mean | High | Mean | Cost per run at high |
|---|---|---|---|---|---|
| Claude Haiku 5.5 | 29, 27, 30 | 28.7 | 26, 27, 29 | 27.3 | $0.122 to $0.124, against $0.105 to $0.109 |
| GPT-6 Luna | 30, 29, 30 | 29.7 | 31, 28, 30 | 29.7 | $0.116 with a cold cache, against $0.101 to $0.104 |

High effort added 42% output tokens on Haiku and 64% reasoning tokens on Luna (23% and 56% slower) without clearing medium spread, so neither advanced to the held-out set and default effort stays `medium` (see [the effort record](../2026-11-03-ask-effort-paid.json)).

##### Synthetic questions

The generated DBpedia sets in `testsuite/ask/synth` are far easier than QALD: Haiku scores about 82% (109 and 110 of 134) and Luna 88% (118) against 53% to 55% on the 51 QALD validation questions, limiting them to coarse ranking.

##### Experiments not kept

A database library of 99 stored queries from synthetic training templates raised Haiku on synthetic validation (121 and 119 vs 110 and 109) but dropped it on QALD validation (25 vs 30 and 26), while Luna stayed within spread (29 vs 27). Drafts copied synthetic predicate shapes such as `dbo:language` instead of DBpedia's actual properties, so the library was discarded (see [the cheap-tier record](../2026-11-02-ask-cheap-tier-paid.json)).

### Global answering

Sonnet 5.5 answered 30 generated whole-graph questions on the demo organisation graph across four modes, and Opus 5.5 judged each pair in both orders on the criteria of Edge et al. (tie = 0.5). The table shows win rates for global answering from the finest community level (27 reports).

| Against | Comprehensiveness | Diversity | Empowerment | Directness |
|---|---|---|---|---|
| Local Ask | 0.88 | 0.97 | 0.92 | 0.68 |
| BM25 over 20 documents | 1.00 | 1.00 | 0.98 | 1.00 |
| Global from the coarsest level | 0.62 | 0.57 | 0.55 | 0.79 |

Global answers took a median of 10.4 s against 4.7 s for local Ask. Every cited fact existed, with 44% of fine-level claims judged fully supported and 48% partly supported (see [the global answering study](../../specs/C22-graph-rag-community-summaries.md#paid-acceptance-and-evaluation-2026-10-24)).

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| Ask baseline (Claude Haiku / Sonnet / Opus) | Development laptop (shared, local DBpedia 2022.12.01) | Sparkles `7b3b6df5`, 2026-10-31 to 2026-11-01 | [2026-11-01-ask-model-baseline-paid.json](../2026-11-01-ask-model-baseline-paid.json) |
| Ask offline predicate retrieval | Development laptop | Offline check, 2026-10-25 | [2026-10-25-ask-grounding-offline.json](../2026-10-25-ask-grounding-offline.json) |
| Ask repair options (51 validation questions) | Development laptop (binaries built on `atlas`) | Sparkles `dfc799dc`, 2026-11-01 | [2026-11-01-ask-hillclimb-paid.json](../2026-11-01-ask-hillclimb-paid.json) |
| Ask across providers (Anthropic and OpenAI) | Development laptop (binaries built on `atlas`) | Anthropic `dfc799dc` and OpenAI `3a138901`, 2026-11-01 to 2026-11-02 | [2026-11-02-ask-fair-matrix-paid.json](../2026-11-02-ask-fair-matrix-paid.json) |
| Ask across providers (Gemini 4 Hydrogen and Neon) | `stanley` (format-2 DBpedia 2022.12.01 store) | Sparkles `d51f1c0d`, 2026-11-30 | [record.json](runs/2026-11-30-ask-gemini-paid/record.json) |
| Ask on the cheapest models | Development laptop (binaries built on `atlas`) | Finals `ace00e4b`, 2026-11-02 | [2026-11-02-ask-cheap-tier-paid.json](../2026-11-02-ask-cheap-tier-paid.json) |
| Effort comparison (medium vs. high) | Development laptop (binaries built on `atlas`) | Sparkles `ace00e4b`, 2026-11-03 | [2026-11-03-ask-effort-paid.json](../2026-11-03-ask-effort-paid.json) |
| Global answering (GraphRAG community summaries) | Development laptop | Sparkles `847d8d0b`, 2026-10-24 | [Global answering evaluation](../../specs/C22-graph-rag-community-summaries.md#paid-acceptance-and-evaluation-2026-10-24) |
