---
description: Representative query, load, write, memory and reasoning results for Sparkles against Jena, QLever, Fluree, Oxigraph and reasoners, including where Sparkles loses.
---

# Benchmarks

Sparkles is benchmarked against Apache Jena/Fuseki, QLever, Fluree and Oxigraph across
SPARQL queries, bulk loading, durable writes, memory use and embedded language bindings.
Reasoning and ontology classification are measured separately against Nemo, ELK, Konclude,
Whelk, HermiT and ROBOT.

Reference comparisons run on an Intel Core i5-13500 with 16 GiB of RAM and an NVMe SSD.
Each engine runs alone under a 12 GiB memory limit with result caches disabled, and answers
are checked before timing. Every figure below belongs to its linked report's dataset, build
revision and timing contract rather than every workload or the current checkout.

## Representative results

Individual reports record any exception to the reference hardware, memory cap or timing
contract.

### SPARQL queries

| Workload | Sparkles | Reference comparison | Report |
|---|---|---|---|
| Synthetic suite (10.5M triples) | Lowest native mean on 27 of 28 queries; ties Fluree within 10% on `count-all`. | 3.8× median speedup over QLever. | [Synthetic](benchmarks/synthetic/RESULTS.md) |
| WatDiv (10.97M triples) | 4.63 ms geometric mean across 20 templates (88 instances). | 6.97 ms for Fluree and 17.9 ms for QLever. | [WatDiv](benchmarks/watdiv/RESULTS.md) |
| SP²Bench (10M triples) | 30.626 s for `q4` and 978.4 ms for `q6` under a 12 GiB server cap. | Complete source-verified answers; other hard queries retain qualified timeouts or failures. | [SP²Bench](benchmarks/sp2bench/RESULTS.md) |
| LUBM queries (24.3M OWL 2 RL closure) | 26.8 ms paired `q2` mean over the precomputed closure. | 60.6 ms for QLever on the same materialized closure. | [Reasoning](benchmarks/reasoning/RESULTS.md) |

### Loading and durable writes

| Workload | Sparkles | Reference comparison | Report |
|---|---|---|---|
| Bulk load (10.5M triples) | 3.67 s end-to-end load. | 9.35 s for QLever, 18.22 s for Oxigraph and 45.70 s for TDB2. | [Loading](benchmarks/loading/RESULTS.md) |
| Bulk load (1.24B English DBpedia) | 480 s end-to-end load. | 1,674 s for QLever and 2,919 s for Fluree. | [DBpedia](benchmarks/dbpedia/RESULTS.md) |
| Serial literal inserts (10.5M triples) | 1.167–1.254 ms per synchronized commit. | 0.594–0.625 ms for unsynchronized Oxigraph commits (different durability contracts). | [Writes](benchmarks/writes/RESULTS.md#serial-writes-with-reader-work) |

### Reasoning and ontology classification

| Workload | Sparkles | Reference comparison | Report |
|---|---|---|---|
| OWL 2 RL materialization (LUBM-100) | 32.8 s (1 thread) and 21.1 s (20 threads) for the 10.9M-triple closure. | 304.3 s for Nemo 0.10.1; faster on all eight measured inputs, higher memory on seven. | [Against Nemo](benchmarks/reasoning/RESULTS.md#against-nemo) |
| OWL 2 EL classification (GO, ChEBI lite) | 77 ms on GO and 393 ms on ChEBI lite on 8 threads. | 579 ms and 2,591 ms for ELK 0.6.0; leads every measured ORE 2015 ontology with identical taxonomies. | [Against ELK](benchmarks/el-classification/RESULTS.md#against-elk) |
| OWL 2 EL single-thread (GO, 981k-class ORE) | 0.28 s on GO and 1.4 s on the 981,151-class ORE 2015 ontology. | 1.3 s and 12.4 s for Konclude 0.7.0-1138 on one thread. | [Reference reasoners](benchmarks/el-classification/RESULTS.md#reference-reasoners) |
| Native DL classification | Coverage and exact taxonomy agreement by split and fragment. | Checked against HermiT and Konclude; includes incremental edits and kept reload. | [DL parity](benchmarks/el-classification/RESULTS.md#ore-2015-dl-held-out-and-final-set-item-603-phase-8) |
| End-to-end ontology file CLI | Classifies ChEBI lite from functional syntax in 1.13 s. | `ontology classify` is 5.1× faster than `robot reason` on GO; `ontology reason` is 4.1× faster. | [ROBOT workflows](benchmarks/el-classification/RESULTS.md#robot) |

## Where Sparkles loses

This table lists every recorded comparison where another engine leads by about 10% or
more, including paired passes where only one pass clears that threshold. Fluree's warm
advantages on `distinct-obj` at 1.05M, `count-all` at 10.5M and two small DBpedia 50M
queries are within 10%, and SP²Bench `q12b` is within 8% of Oxigraph. Fluree's 1.11× lead
on WatDiv `L1-1` in the full run did not recur in three later rounds.

| Area | Case | Reference lead | Qualification |
|---|---|---|---|
| Writes | Serial durable commits (1.05M) | Unsynced Oxigraph 1.41× (1 of 4 runs) | Three other runs stayed within 10%; Sparkles leads or ties on 5,000-commit churn. Synchronized commits depend on drive write latency. |
| Writes | Writes during mixed load | Oxigraph 5.0–5.2× (1.05M), 2.7× (10.5M) | Oxigraph completes 12–16 reads/s at 1.05M and none at 10.5M versus Sparkles' 2,101–2,198 and 197; durability differs ([roadmap item 600](ROADMAP.md)). |
| Cold queries | Cold `count-all` (1.05M, after 1 s pause) | Fluree 3.6× (2.8 vs 10.1 ms) | Sparkles wins every cold query run immediately after readiness; after a 1 s pause, one vocabulary read takes ~8 ms ([Cold against Fluree](benchmarks/synthetic/RESULTS.md#cold-against-fluree-at-105m)). |
| Cold queries | DBpedia cold `outlink-classes-2` | QLever 1.25× | Sparkles wins 29 of 31 cold DBpedia queries. |
| Memory | Server RSS after run (1.05M) | QLever 1.32× | Without its block cache, Sparkles holds 345 MiB, and Sparkles records the lowest RSS after the run at 10.5M. |
| Memory | Peak RSS under 16 readers | QLever 1.67× (1.05M), 1.43× (10.5M) | Sparkles peaks at 567 and 1,339 MiB versus 339 and 939 MiB for QLever. |
| Memory | Bulk load peak RSS | QLever 2.90× (LUBM-100), 1.23× (SP²Bench); Fluree 1.26× (SP²Bench) | Sparkles records the lowest peak at 1.05M and on DBpedia, and stays within 10% of QLever at 10.5M. |
| Memory | DBpedia server RSS | QLever 3.14× | Sparkles memory-maps its index, so touched file pages count toward RSS. |
| Reasoning | OWL 2 RL / RDFS materialization peak RSS | Nemo 0.10.1 1.3–9.8× (7 of 8 cases) | At 20 threads on LUBM-100 OWL 2 RL, Sparkles uses 3,713 MiB versus Nemo's 4,230 MiB and runs faster on every input ([roadmap item 845](ROADMAP.md)). |
| Full-text | Text index size on disk | QLever ~1.18× (1.05M), 1.23× (10.5M) | The indexed predicates and features differ across engines. |
| Bindings | JVM small lookups | TIM 1.3–2.1×, TDB2 1.1–1.4× (`star-lookup`, `values-star`, `employee-docs`) | Fixed per-query overhead through Jena dominates short lookups. |
| Bindings | Python small lookups | pyoxigraph 1.49× (value lookups, `knows-reach`), 1.23× (subject scans) | Gaps are 0.67 µs/value, 20 µs/query and 2.06 µs/subject; Sparkles leads employee and star lookups. |
| Bindings | Node.js small lookups and adds | Oxigraph 1.1–1.4× (4 small queries); N3.js 1.2–1.5× (adds, `has()`) | Each add crosses to the transaction's thread. |
| Bindings | Node.js `export-500k` | N3.js with Comunica 1.44× | Each row's terms cross the native boundary into JavaScript. |

Sparkles trades memory for speed through a configurable decoded-block cache. Its default
1 GiB cache (`--cache-mb`) can be lowered at a cost to query speed. The
[memory report](benchmarks/memory/RESULTS.md#memory-and-the-speed-it-buys) separates
cache, execution and index memory costs.

## Measurement coverage

Implementation status and measurement coverage are tracked separately. An available
feature can lack a peer comparison, and an internal regression guard does not establish a
ranking against another engine. [FEATURES.md](FEATURES.md#capability-status) lists
complete, partial and planned implementation scope.

| Area | Measurement status | Scope |
|---|---|---|
| Query, load and write comparisons | Measured with partial coverage | Published tables cover their named data, engines and timing contracts. Larger suites, sustained workloads and broader hardware remain open. |
| Bindings and model-assisted workflows | Partial coverage | Listed APIs, models and question sets have measurements. Selected API controls and internal A/B runs do not replace a peer-suite refresh. |
| Spatial and query-time reasoning | Unmeasured against peers | Conformance suites and internal measurements do not establish comparative performance. |
| OWL 2 EL classification | Measured against ELK, Konclude, Whelk, HermiT and ROBOT | Published [ELK 0.6.0](benchmarks/el-classification/RESULTS.md#against-elk) and [reference reasoner](benchmarks/el-classification/RESULTS.md#reference-reasoners) results cover GO, ChEBI lite and the largest ORE 2015 EL ontologies, leading ELK and Konclude on every measured input and thread count. |
| OWL 2 RL materialization | Measured against Nemo on a benchmark worker | Published [Nemo 0.10.1](benchmarks/reasoning/RESULTS.md#against-nemo) `owl-rl` and `rdfs` results cover LUBM(10), LUBM(100) and OWL2Bench(1)/(5) with identical closures, leading on every input and thread count. A reference-host run remains open. |
| Evidence and maintained analysis | Unmeasured | Evidence proposals, reference resolution, review projections, `quads` jobs and temporal queries lack peer benchmarks. Maintained analysis, outboxes and recurring jobs remain planned. |

## Reading the comparisons

Differences within 10% are treated as ties rather than statistical significance tests.
Answer disagreement is reported separately from timing and remains unranked unless
independent evidence resolves it; majority agreement screens for discrepancies without
proving correctness, and errors or timeouts are missing comparisons rather than fast
answers.

Each report retains its own host, build identity, units and statistics, so full-response
HTTP timings, internal execution timings, means and medians cannot be pooled into one
ranking. Reusing a peer measurement requires its recorded version and environment to
remain applicable. See the [reference methodology](benchmarks/reference/README.md) for
coverage limits and answer-checking rules.

## Reports and reproduction

The [workload index](benchmarks/README.md) links to every suite's methodology page, result
report, charts and immutable run catalog. Manually maintained reports and generated record
tables are identified separately; generated medians supplement the manual reports and do
not replace their timing contracts.

[BENCHMARKING.md](BENCHMARKING.md) documents how to run the harnesses and regression
comparisons. Use a report's recorded configuration when reproducing a result.
