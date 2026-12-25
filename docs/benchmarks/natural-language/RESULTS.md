---
description: Published natural-language question answering results with stated datasets, models, budgets and scoring rules.
---

# Natural-language questions results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup and answer checks](../reference/README.md)

## Natural-language questions

These runs evaluate `sparkles ask` and GraphRAG global answering through a local cost-capped proxy (see `testsuite/ask/README.md`, `testsuite/graphrag/README.md` and [Methodology](README.md)). Earlier DBpedia and baseline global runs shared a busy development laptop, Gemini DBpedia runs used `stanley` and the multi-model domain RDF pack and GraphRAG sweeps ran on `wally` (shared workstation), so wall times are context rather than latency measurements.

The baseline context below applies to the initial DBpedia Ask and GraphRAG baselines; later provider comparisons, domain RDF pack runs and multi-model GraphRAG sweeps list their own host, build and budget context in their sections.

- **Date and host:** Ask measured on 2026-10-31 and 2026-11-01 on a development laptop that was running other work, and global answering on 2026-10-24, both with local data.
- **Models:** Ask uses Claude Haiku 5.5, Sonnet 5.5 and Opus 5.5 at effort `medium`, with a 200,000-token context; global answering uses Sonnet 5.5 with Opus 5.5 as judge.
- **Builds:** Ask from commit `7b3b6df5`, global answering from commit `847d8d0b`.
- **Cost:** $39.22 for the Ask baseline under a cap of $45; global answering cost $11.25.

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

### Ask on domain RDF packs

Eight domain RDF packs (`multi-domain-combined`, `bio-kg`, `cyber-cti`, `software-sbom`, `ecommerce-stress`, `agent-context`, `agent-memory` and `demo`, totaling 300 questions with 245 answerable, 26 clarification and 29 unanswerable cases) evaluate `sparkles ask` in a single repeat per model and pack across Anthropic (Claude 5.5 and 5.6), OpenAI (GPT-6, 6.1 and 6.2) and Google AI Studio (Gemini 4 Helium and Neon) models.

- **Host and build:** `wally` (12th Gen Intel Core i7-12800H, 14 cores / 20 threads, 31 GiB RAM, NixOS Linux 7.3.8, shared workstation; wall times are context), Sparkles binary SHA-256 `e50d361d3d1c...`, harness commit `2f590616`.
- **Settings:** single repeat per model and pack, medium effort, answered clarifications, 100,000-token Ask budget, 5 s query timeout, 300 s Ask deadline, four concurrent jobs and batched workers.
- **Output caps and timeouts:** 4,096 output tokens and 120 s harness request timeout for Anthropic, OpenAI and the initial Gemini run (`ask-gemini-4`), raised to 16,384 output tokens and 180 s for the Gemini pack follow-up (`ask-gemini-16k-packs`). Sparkles' outbound HTTP client kept its fixed 60 s `DEFAULT_TIMEOUT` (`crates/sparkles-core/src/outbound.rs:67`), so raising the harness request timeout to 180 s did not lift the 60 s client limit.
- **Campaign spend:** $20.62 Anthropic ($4.39 + $16.23), $6.10 OpenAI ($1.25 + $4.85) and $22.59 Gemini ($5.53 + $17.06) across all completed cases and preflights.

Summary across all eight packs (245 answerable, 300 total) and the six-pack subset where Gemini 4 Neon also completed (159 answerable, 198 total)

| Model | 8-pack strict | 8-pack end-to-end | 8-pack cost | Cost per correct | 6-pack strict | 6-pack cost |
|---|---|---|---|---|---|---|
| Claude Sonnet 5.5 | 166/245 (67.8%) | 199/300 (66.3%) | $2.46 | $0.0148 | 111/159 (69.8%) | $1.56 |
| Claude Sonnet 5.6 | 200/245 (81.6%) | 237/300 (79.0%) | $3.98 | $0.0199 | 133/159 (83.6%) | $2.58 |
| Claude Opus 5.5 | 196/245 (80.0%) | 231/300 (77.0%) | $7.17 | $0.0366 | 134/159 (84.3%) | $4.54 |
| Claude Opus 5.6 | 213/245 (86.9%) | 250/300 (83.3%) | $7.01 | $0.0329 | 141/159 (88.7%) | $4.30 |
| GPT-6 Luna | 156/245 (63.7%) | 189/300 (63.0%) | $0.28 | $0.0018 | 102/159 (64.2%) | $0.18 |
| GPT-6.1 Terra | 199/245 (81.2%) | 234/300 (78.0%) | $1.37 | $0.0069 | 137/159 (86.2%) | $0.86 |
| GPT-6.1 Sol | 197/245 (80.4%) | 235/300 (78.3%) | $2.29 | $0.0116 | 137/159 (86.2%) | $1.51 |
| GPT-6.2 Sol | 200/245 (81.6%) | 238/300 (79.3%) | $2.15 | $0.0108 | 137/159 (86.2%) | $1.35 |
| Gemini 4 Helium (4k/16k mix) | 151/186 (7 packs) | 182/232 (7 packs) | $5.48 (7 packs) | $0.0363 (7 packs) | 133/159 (83.6%) | $4.29 |
| Gemini 4 Neon (16k) | Not run | Not run | Not run | $0.0959 (6 packs) | 136/159 (85.5%) | $13.04 |

Gemini 4 Helium's 6-pack total (133/159) combines 26/36 on `multi-domain-combined` at 4,096 output tokens with 107/123 on the other five packs at 16,384 output tokens; Helium did not rerun `multi-domain-combined` at 16,384 tokens. Claude Opus 5.6 leads on the eight-pack aggregate (86.9% strict) with its largest margin on `agent-memory` (24/27 vs 16/27 for GPT-6.2 Sol). Claude Sonnet 5.6 improves 13.9 percentage points (34/245) over Sonnet 5.5 (81.6% vs 67.8%). GPT-6.1 Terra matches GPT-6.1 Sol and GPT-6.2 Sol on the six-pack subset (137/159) and trails GPT-6.2 Sol by one answer across all eight packs (199 vs 200) at 64% of the cost ($0.0069 vs $0.0108 per correct answer). Full per-pack metrics and digests live in [the multi-model pack record](runs/2026-12-24-ask-multi-model-packs/record.json).

#### Per-pack strict accuracy

Each cell reports strict projected-column accuracy (`correct/answerable`) from one repeat over the pack's answerable questions. Gemini 4 Helium ran `multi-domain-combined` at 4,096 output tokens and the remaining six packs at 16,384; Gemini 4 Neon ran all six listed packs at 16,384, and budget limits deferred `agent-memory` for Neon and `demo` for both Gemini models.

| Model | `multi-domain` | `bio-kg` | `cyber-cti` | `software-sbom` | `ecommerce` | `agent-context` | `agent-memory` | `demo` |
|---|---|---|---|---|---|---|---|---|
| Claude Sonnet 5.5 | 16/36 | 19/24 | 20/24 | 18/24 | 23/24 | 15/27 | 10/27 | 45/59 |
| Claude Sonnet 5.6 | 24/36 | 22/24 | 23/24 | 20/24 | 23/24 | 21/27 | 21/27 | 46/59 |
| Claude Opus 5.5 | 29/36 | 21/24 | 20/24 | 19/24 | 23/24 | 22/27 | 14/27 | 48/59 |
| Claude Opus 5.6 | 30/36 | 23/24 | 22/24 | 20/24 | 24/24 | 22/27 | 24/27 | 48/59 |
| GPT-6 Luna | 16/36 | 21/24 | 17/24 | 14/24 | 19/24 | 15/27 | 11/27 | 43/59 |
| GPT-6.1 Terra | 29/36 | 23/24 | 23/24 | 19/24 | 22/24 | 21/27 | 15/27 | 47/59 |
| GPT-6.1 Sol | 28/36 | 24/24 | 23/24 | 20/24 | 22/24 | 20/27 | 14/27 | 46/59 |
| GPT-6.2 Sol | 29/36 | 23/24 | 23/24 | 18/24 | 23/24 | 21/27 | 16/27 | 47/59 |
| Gemini 4 Helium (4k/16k mix) | 26/36 | 23/24 | 23/24 | 20/24 | 23/24 | 18/27 | 18/27 | Deferred |
| Gemini 4 Neon (16k) | 26/36 | 24/24 | 22/24 | 20/24 | 24/24 | 20/27 | Deferred | Deferred |

#### Gemini output cap and cascade audit

Inspection of all 2,874 per-case JSON outputs and all six proxy ledgers confirms zero live model fallbacks or escalations across Gemini, Anthropic and OpenAI (0 live escalations in per-case execution traces and 0 multi-model cases in `ledger.jsonl`). The evaluator's `gemini-helium > gemini-4-neon` rows in raw reports are post-hoc offline simulations derived from the single-model runs.

Only `multi-domain-combined` for Gemini 4 Neon provides a before-and-after cap comparison (`21/36` at 4,096 output tokens to `26/36` at 16,384); `bio-kg`, `ecommerce-stress` and the other single-domain packs had no 4,096-token baseline, and Gemini 4 Helium did not rerun `multi-domain-combined` at 16,384 tokens. At 4,096 output tokens on `multi-domain-combined`, Gemini 4 Neon scored 21/36 (58.3%) with 16 provider errors: 14 schema failures from reasoning exhaustion (`finish_reason: "length"` with empty content on 30 of 82 replies) and 2 client 60 s response timeouts. Gemini 4 Helium at 4,096 tokens had 3 empty `finish_reason: "length"` replies and 1 failed case (26/36). In `ask-gemini-16k-packs` at 16,384 output tokens, Gemini 4 Helium recorded zero `finish_reason: "length"` replies and zero provider errors across 374 replies on six packs; Gemini 4 Neon scored 26/36 on `multi-domain-combined` and 24/24 on `bio-kg` and `ecommerce-stress`, with 8 client 60 s response timeouts, 3 empty `finish_reason: "length"` replies across 372 replies and 1 Ask deadline timeout.

### Global answering

Sonnet 5.5 answered 30 generated whole-graph questions on the demo organisation graph across four modes, and Opus 5.5 judged each pair in both orders on the criteria of Edge et al. (tie = 0.5). The table shows win rates for global answering from the finest community level (27 reports).

| Against | Comprehensiveness | Diversity | Empowerment | Directness |
|---|---|---|---|---|
| Local Ask | 0.88 | 0.97 | 0.92 | 0.68 |
| BM25 over 20 documents | 1.00 | 1.00 | 0.98 | 1.00 |
| Global from the coarsest level | 0.62 | 0.57 | 0.55 | 0.79 |

Global answers took a median of 10.4 s against 4.7 s for local Ask. Every cited fact existed, with 44% of fine-level claims judged fully supported and 48% partly supported (see [the global answering study](../../specs/C22-graph-rag-community-summaries.md#paid-acceptance-and-evaluation-2026-10-24)).

#### Multi-model GraphRAG comparison

A multi-provider GraphRAG sweep on `wally` (Sparkles binary SHA-256 `e50d361d3d1c...`, harness commit `2f590616`, medium effort, 128,000-token context, $15.00 hard cap per provider) evaluated the demo organisation graph using 30 shared global questions generated once by Claude Sonnet 5.6 (each evaluation config's `generatorModel` field was unused during the evaluate phase) and 20 local questions for `auto` routing. Each row's three comparisons cover 180 of the 360 bidirectional pairwise verdicts (30 questions across two orders for three pairs involving `global-fine`), where fine-level answers read level-2 communities from the 3-level, 46-community build against local Ask, BM25 text retrieval and coarse-level answers (7 communities at level 0); order agreement spans all 360 verdicts (720 criterion pairs).

| Build and answer model | Judge model | vs Local (C / D / E / Dir) | vs BM25 (C / D / E / Dir) | vs Coarse (C / D / E / Dir) | Order agreement | Median fine latency | Status and spend |
|---|---|---|---|---|---|---|---|
| GPT-6.2 Sol | GPT-6.1 Terra | 0.85 / 0.86 / 0.83 / 0.68 | 0.93 / 0.92 / 0.90 / 0.83 | 0.78 / 0.57 / 0.66 / 0.67 | 655/720 (91.0%) | 17.5 s | Complete ($4.79) |
| GPT-6.1 Terra | GPT-6.2 Sol | 0.78 / 0.93 / 0.80 / 0.63 | 0.92 / 0.90 / 0.88 / 0.81 | 0.67 / 0.63 / 0.65 / 0.63 | 670/720 (93.1%) | 13.7 s | Verdicts complete ($2.67) |
| Claude Opus 5.6 | Claude Sonnet 5.6 | 0.93 / 0.97 / 0.92 / 0.66 | 0.95 / 0.97 / 0.97 / 0.92 | 0.74 / 0.59 / 0.75 / 0.67 | 654/720 (90.8%) | 25.0 s | Verdicts complete ($14.42) |

Columns abbreviate comprehensiveness (C), diversity (D), empowerment (E) and directness (Dir). Point estimates favour fine-level global answers over local Ask, BM25 and coarse-level summaries on every criterion. GPT-6.2 Sol's 95% bootstrap interval for coarse-vs-fine diversity (`0.308` to `0.575`) includes `0.5`, and the partial GPT-6.1 Terra and Claude Opus 5.6 records carry no bootstrap intervals. Local Ask win rates reflect a confounder: local Ask answered only 12/30 global questions for GPT-6.1 Terra and 15/30 for Claude Opus 5.6, with the remaining responses sent to the judge as clarification prompts or unanswerable replies, and the archived GPT-6.2 Sol record retains no local outcome breakdown.

GPT-6.2 Sol completed every evaluation phase (`complete: true`):

- **Scope routing:** `auto` mode classified 29/30 global questions as global (96.7% recall, 100% precision) and 20/20 local questions as local (100% recall, 95.2% precision), with zero unclassified queries.
- **Citation grounding:** every cited fact existed (`global-fine` 4,995/4,995; `global-coarse` 4,359/4,359). On `global-fine`, 108/159 claims (67.9%) were judged fully supported, 49 (30.8%) partly supported and 2 (1.3%) unsupported, with 29/30 answers spanning multiple communities (`global-coarse`: 95/151 fully supported, 53 partly, 3 unsupported, 28/30 cross-community).
- **Build and answer times:** community builds finished in 316.9 s (46 fine communities) and 65.0 s (7 coarse communities); median wall times were 2.6 s for BM25 text, 9.7 s for local Ask, 13.5 s for coarse global and 17.5 s for fine global.

#### Partial and deferred GraphRAG runs

Four runs stopped before completing all phases, and seven runs did not start under the $15.00 per-provider caps (full logs and digests live in [the GraphRAG sweep record](runs/2026-12-25-graphrag-multi-model/record.json)):

- **Claude Opus 5.6 (`org`):** finished both community builds (340.4 s fine, 94.6 s coarse), all 120 answers and all 360 pairwise verdicts, then stopped during `auto` scope classification at `auto-g322` when the $15.00 Anthropic cap refused a request ($14.48 settled across the Anthropic ledger).
- **GPT-6.1 Terra (`org`):** finished both community builds (320.8 s fine, 68.1 s coarse), all 120 answers and all 360 pairwise verdicts, then stopped during `auto` classification on `classify:g511` after a 120 s provider timeout (whose outstanding request later settled at $0 with DNS error `gaierror`).
- **Gemini 4 Helium (`org`):** finished both community builds (517.6 s fine, 112.3 s coarse) and all 120 answers (median latencies 4.1 s text, 13.5 s local, 18.9 s coarse, 23.4 s fine), then stopped on the first pairwise judge call (`judge:g111`) when judge model Gemini 4 Neon returned HTTP 200 with `completion_tokens: 0` on all three attempts.
- **Gemini 4 Neon (`org`):** terminated with `SIGTERM` at the 600 s child timeout before finishing the 46-community fine build.
- **Deferred for budget:** `anthropic-sonnet-org` and all six `multi-domain-combined` GraphRAG evaluations were refused before execution because projected evaluation spend ($6.95 to $8.61) exceeded remaining per-provider cap headroom.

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
| Ask on domain RDF packs (Anthropic, OpenAI and Gemini) | `wally` (shared workstation, 8 RDF packs) | Binary `e50d361d`, harness `2f590616`, 2026-12-24 | [record.json](runs/2026-12-24-ask-multi-model-packs/record.json) |
| Global answering (GraphRAG baseline, Sonnet 5.5) | Development laptop | Sparkles `847d8d0b`, 2026-10-24 | [Global answering evaluation](../../specs/C22-graph-rag-community-summaries.md#paid-acceptance-and-evaluation-2026-10-24) |
| Global answering (multi-model GraphRAG sweep) | `wally` (shared workstation, demo `org` graph) | Binary `e50d361d`, harness `2f590616`, 2026-12-25 | [record.json](runs/2026-12-25-graphrag-multi-model/record.json) |
