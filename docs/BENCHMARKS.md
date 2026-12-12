---
description: Representative query, load, write, memory and reasoning results for Sparkles against Jena, QLever, Fluree, Oxigraph and reasoners, including known tradeoffs.
---

# Benchmarks

Sparkles is measured against Apache Jena/Fuseki, QLever, Fluree, and Oxigraph across SPARQL queries, bulk loading, durable writes, memory use, and embedded language bindings, and against Nemo, ELK, Konclude, Whelk, HermiT, and ROBOT across reasoning and ontology classification.

Reference comparisons run alone on an Intel Core i5-13500 with 16 GiB RAM and an NVMe SSD under a 12 GiB memory cap with result caches disabled and workload-specific answer checks. Each figure below applies strictly to its linked report's dataset, build revision, and timing contract.

| Dimension | Executive takeaway | Primary report |
|---|---|---|
| SPARQL queries | Records the lowest mean on 27 of 28 synthetic queries at 10.5M triples (3.8× median speedup over QLever) and posts a 4.63 ms WatDiv geometric mean vs. 6.97 ms for Fluree and 17.9 ms for QLever. | [Synthetic](benchmarks/synthetic/RESULTS.md), [WatDiv](benchmarks/watdiv/RESULTS.md) |
| Bulk loading | Loads 10.5M triples in 3.67 s (vs. 9.35 s QLever, 18.22 s Oxigraph, 45.70 s TDB2) and 1.24B English DBpedia triples in 480 s (vs. 1,674 s QLever, 2,919 s Fluree). | [Loading](benchmarks/loading/RESULTS.md), [DBpedia](benchmarks/dbpedia/RESULTS.md) |
| Reasoning and OWL 2 | GO took 77 ms with eight EL threads. On 47 ORE Horn files, the geometric mean speedup over Konclude was 11.5× at one thread and 12.0× at four. | [Reasoning](benchmarks/reasoning/RESULTS.md), [EL and DL classification](benchmarks/el-classification/RESULTS.md) |
| Key tradeoffs | Trades RAM for speed via a shared, host-sized decoded-block cache (`--cache-mb`), uses synchronized commits by default, and carries fixed binding overhead on tiny lookups. | [Known tradeoffs](#known-tradeoffs), [Memory](benchmarks/memory/RESULTS.md#memory-and-the-speed-it-buys) |

## Representative results

Individual reports record any exception to the reference hardware, memory cap, or timing contract.

### SPARQL queries

| Workload | Sparkles | Reference comparison | Report |
|---|---|---|---|
| Synthetic suite (10.5M triples) | Lowest native mean on 27 of 28 queries; ties Fluree within 10% on `count-all`. | 3.8× median speedup over QLever. | [Synthetic](benchmarks/synthetic/RESULTS.md) |
| WatDiv (10.97M triples) | 4.63 ms geometric mean across 20 templates (88 instances). | 6.97 ms for Fluree and 17.9 ms for QLever. | [WatDiv](benchmarks/watdiv/RESULTS.md) |
| SP²Bench (10M triples) | The 12 GiB server cap and 4 GiB response allowance let `q4` finish in 30.626 s. The default response limit is 1 GiB. | Only Sparkles finished `q5a` within 600 s. Fuseki also completed `q6`, which took Sparkles 978.4 ms. | [SP²Bench](benchmarks/sp2bench/RESULTS.md) |
| LUBM queries (24.3M OWL 2 RL closure) | The query input took 17.8 s to materialize. The paired `q2` mean was 26.8 ms. | 60.6 ms for QLever on the same materialized closure. | [Reasoning](benchmarks/reasoning/RESULTS.md) |

### Loading and durable writes

| Workload | Sparkles | Reference comparison | Report |
|---|---|---|---|
| Bulk load (10.5M triples) | 3.67 s end-to-end load. | 9.35 s for QLever, 18.22 s for Oxigraph, and 45.70 s for TDB2. | [Loading](benchmarks/loading/RESULTS.md) |
| Bulk load (1.24B English DBpedia) | 480 s end-to-end load. | 1,674 s for QLever and 2,919 s for Fluree. | [DBpedia](benchmarks/dbpedia/RESULTS.md) |
| Serial literal inserts before write-through fences (`4f2e1633`, 10.5M triples) | 1.167–1.254 ms per synchronized commit. | 0.594–0.625 ms for unsynchronized Oxigraph commits (different durability contracts). | [Writes](benchmarks/writes/RESULTS.md#serial-writes-with-reader-work) |

### Reasoning and ontology classification

| Workload | Sparkles | Reference comparison | Report |
|---|---|---|---|
| OWL 2 RL materialization (LUBM-100) | From loaded data, 10.9M derived triples took 32.8 s on one thread or 21.1 s on 20. | Nemo 0.10.1 took 304.3 s on one thread including input parsing. It used less peak memory on seven of eight inputs. | [Against Nemo](benchmarks/reasoning/RESULTS.md#against-nemo) |
| OWL 2 EL classification (GO, ChEBI lite) | 77 ms on GO and 393 ms on ChEBI lite on 8 threads. | 579 ms and 2,591 ms for ELK 0.6.0; leads every measured ORE 2015 ontology with identical taxonomies. | [Against ELK](benchmarks/el-classification/RESULTS.md#against-elk) |
| OWL 2 EL single-thread (GO, 981k-class ORE) | 0.28 s on GO and 1.4 s on the 981,151-class ORE 2015 ontology. | 1.3 s and 12.4 s for Konclude 0.7.0-1138 on one thread. | [Reference reasoners](benchmarks/el-classification/RESULTS.md#reference-reasoners) |
| Native DL classification | On `atlas`, 47 Horn files gave 11.5× and 12.0× geometric mean speedups over Konclude at one and four threads respectively. | In a separate Phase 8 sweep on `d8c62b212`, 249 of 384 inputs completed. Konclude agreed on 249 and HermiT on the 236 it completed. | [DL parity](benchmarks/el-classification/RESULTS.md#ore-2015-dl-held-out-and-final-set-item-603-phase-8), [Horn vs. Konclude](benchmarks/el-classification/RESULTS.md#the-horn-rules-with-individuals-against-konclude) |
| End-to-end ontology file CLI | Classifies ChEBI lite from functional syntax in 1.13 s. | `ontology classify` is 5.1× faster than `robot reason` on GO; `ontology reason` is 4.1× faster. | [ROBOT workflows](benchmarks/el-classification/RESULTS.md#robot) |

## Known tradeoffs

These selected comparisons cover write durability, cold reads, memory and binding overhead. Within-10% ties include Fluree on `distinct-obj` (1.05M), `count-all` (10.5M), and two small DBpedia 50M queries, plus Oxigraph on SP²Bench `q12b` (within 8%); Fluree's 1.11× lead on WatDiv `L1-1` in the full run did not recur in three later rounds.

| Area | Case | Reference lead | Qualification |
|---|---|---|---|
| Writes | [Serial literal inserts](benchmarks/writes/RESULTS.md#serial-writes-with-reader-work) at 10.5M | Oxigraph took 0.594–0.625 ms against 1.167–1.254 ms for Sparkles. | Oxigraph ran unsynchronized. Sparkles synchronized each commit on `4f2e1633`. |
| Writes | Serial durable commits (1.05M) | Unsynced Oxigraph 1.41× (1 of 4 runs) | Three other runs stayed within 10%; Sparkles leads or ties on 5,000-commit churn. Synchronized commits depend on drive write latency. |
| Writes | Mixed load on `98f1728d` and `b62d3722` | Oxigraph 5.0–5.2× (1.05M), 2.7× (10.5M) | Oxigraph completes 12–16 reads/s at 1.05M and none at 10.5M versus Sparkles' 2,101–2,198 and 197; durability differs ([roadmap item 600](ROADMAP.md)). |
| Cold queries | Cold `count-all` (1.05M, after 1 s pause) | Fluree 3.6× (2.8 vs 10.1 ms) | Sparkles wins every cold query run immediately after readiness; after a 1 s pause, one vocabulary read takes ~8 ms ([Cold against Fluree](benchmarks/synthetic/RESULTS.md#cold-against-fluree-at-105m)). |
| Cold queries | DBpedia cold `outlink-classes-2` | QLever 1.25× | Sparkles wins 29 of 31 cold DBpedia queries. |
| Memory | Server RSS after run (1.05M) | QLever 1.32× | Without its block cache, Sparkles holds 345 MiB, and Sparkles records the lowest RSS after the run at 10.5M. |
| Memory | Peak RSS under 16 readers | QLever 1.67× (1.05M), 1.43× (10.5M) | Sparkles peaks at 567 and 1,339 MiB versus 339 and 939 MiB for QLever. |
| Memory | Bulk load peak RSS | QLever 2.90× (LUBM-100), 1.23× (SP²Bench); Fluree 1.26× (SP²Bench) | Sparkles records the lowest peak at 1.05M and on DBpedia, and stays within 10% of QLever at 10.5M. |
| Memory | DBpedia server RSS | QLever 3.14× | Sparkles memory-maps its index, so touched file pages count toward RSS. |
| Reasoning | OWL 2 RL / RDFS materialization peak RSS | Nemo 0.10.1 1.3–9.8× (7 of 8 cases) | At 20 threads on LUBM-100 OWL 2 RL, Sparkles uses 3,713 MiB versus Nemo's 4,230 MiB and runs faster on every input ([roadmap item 845](ROADMAP.md)). |
| Full-text | Text index size on disk | QLever ~1.18× (1.05M), 1.23× (10.5M) | The indexed predicates and features differ across engines. |
| Bindings | JVM small lookups | TIM 1.3–2.1×, TDB2 1.1–1.4× (`star-lookup`, `values-star`, `employee-docs`) | Fixed per-query overhead through Jena dominates short lookups. |
| Bindings | [Python plugin lookups](benchmarks/bindings/RESULTS.md) | rdflib Memory took 3.1 µs for `contains` and 5.1 µs for `Graph.value`. | Sparkles took 4.0 µs and 6.7 µs respectively. |
| Bindings | Python small lookups | pyoxigraph 1.49× (value lookups, `knows-reach`), 1.23× (subject scans) | Gaps are 0.67 µs/value, 20 µs/query, and 2.06 µs/subject; Sparkles leads employee and star lookups. |
| Bindings | Node.js small lookups and adds | Oxigraph 1.1–1.4× (4 small queries); N3.js 1.2–1.5× (adds, `has()`) | Each add crosses to the transaction's thread. |
| Bindings | Node.js `export-500k` | N3.js with Comunica 1.44× | Each row's terms cross the native boundary into JavaScript. |

Lowering the default 1 GiB decoded-block cache (`--cache-mb`) cuts steady-state memory at a cost to query latency. The [memory report](benchmarks/memory/RESULTS.md#memory-and-the-speed-it-buys) separates cache, execution, and index memory costs.

## Measurement coverage

Implementation delivery and peer measurement coverage are tracked separately; [CAPABILITIES.md](CAPABILITIES.md#capability-status) lists complete, partial, and planned feature scope.

| Area | Measurement status | Scope |
|---|---|---|
| Query, load, and write comparisons | Measured with partial coverage | Published tables cover named datasets, engines, and timing contracts; larger suites, sustained runs, and broader hardware remain open. |
| Bindings and model-assisted workflows | Partial coverage | Listed APIs, models, and question sets have measurements; targeted controls and internal A/Bs do not replace peer-suite refreshes. |
| Spatial and query-time reasoning | Unmeasured against peers | Conformance suites and internal checks do not establish comparative rankings. |
| OWL 2 EL and native DL classification | Measured on EL and Horn DL; full ORE DL timing open | Intel runs cover EL vs. ELK/Konclude, 47 ORE Horn-with-individuals files vs. Konclude, incremental DL, and kept reload; full ORE 2015 DL Intel timing and remaining partial inputs stay open. |
| OWL 2 RL materialization | Measured against Nemo on a benchmark worker | [Nemo 0.10.1](benchmarks/reasoning/RESULTS.md#against-nemo) `owl-rl` and `rdfs` runs cover LUBM(10), LUBM(100), and OWL2Bench(1)/(5) with identical closures, leading on every input; a reference-host run remains open. |
| Evidence, durable jobs, and maintained analysis | Unmeasured | Evidence proposals, resolution, projections, durable `quads` jobs, delivery outboxes, recurring schedules, and temporal queries lack peer benchmarks; maintained analysis remains planned. |

## Reading the comparisons

| Rule | Policy |
|---|---|
| Tie band | Two results tie when the larger value divided by the smaller is at most 1.10. A minimum can still be within the tie band. |
| Correctness first | Answer disagreements report separately and stay unranked unless resolved independently; timeouts and errors are missing comparisons, never fast answers. |
| No cross-contract pooling | Each report preserves its own host, build revision, units, and statistics. HTTP times, internal execution times, means, and medians are never pooled into one ranking. |

Reusing a peer measurement requires its recorded version and environment to stay valid. The [reference methodology](benchmarks/reference/README.md) specifies hardware, engine versions, coverage limits, and answer verification rules.

## Reports and reproduction

The [workload index](benchmarks/README.md) links to every suite's methodology, result report, charts, and immutable run catalog. Manually maintained reports and generated record tables are labeled separately so generated medians supplement rather than replace manual timing contracts. [BENCHMARKING.md](BENCHMARKING.md) explains how to execute harnesses and A/B regression screens using each report's recorded configuration.
