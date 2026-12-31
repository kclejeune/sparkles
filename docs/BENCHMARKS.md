---
description: Sixty-second headline benchmark overview comparing Sparkles query latency, loading, OWL 2 reasoning, search, and embedded bindings against peer engines.
---

# Benchmarks

Sparkles classifies the Gene Ontology's 51,986 classes in 77 ms (post-parse, 8 threads), loads 1.24B-line English DBpedia in 439 s under 5.6 GiB peak RSS, and averages a 4.46 ms WatDiv geometric mean across 20 templates on 10.97M triples. Exploration, typeahead, OWL classification, and grounded Ask stay interactive on one workstation.

Reference suites run each engine alone on an Intel Core i5-13500 host (16 GiB RAM, NVMe SSD, 12 GiB memory cap unless noted) with result caches off and verified answers ([reference setup](benchmarks/reference/README.md)). Runs on other hardware, runs without isolation, and runs without archived commits are labeled explicitly. For engine capabilities and non-measured peers, see [Engine comparison](COMPARISON.md).

## Warm SPARQL latency at 10.5M triples

![Warm HTTP query medians across 28 synthetic SPARQL queries at 10.5M triples on the Intel Core i5-13500 reference host on a logarithmic scale where lower is faster: Sparkles holds the lowest plotted median on all 28 plotted queries.](benchmarks/synthetic/figures/10.5m-warm.svg)

On the reference host (12 GiB cap, warm HTTP including ~3.5 ms client startup), Sparkles holds the lowest plotted median on all 28 synthetic queries and all 28 warm means in the manual table. Sparkles leads QLever on all 28 queries (median 5.8x), Fuseki on all 27 default-stack completions and all 28 with a 256 MiB JVM stack, and Oxigraph with 26 wins and 2 ties (median 152x). Sparkles ties Fluree within 10% on `count-all` and `distinct-obj`, and ties Oxigraph on `path-plus` and `values-star`.

Omitted points cover Fluree's `count-all` (recovered separately), Fluree's `optional-chain` (OOM-killed at 12 GiB) plus its 14 later unchecked queries, and Fuseki's `knows-reach`, which errored on the default JVM stack in the generated table. See [synthetic methodology](benchmarks/synthetic/README.md), [synthetic results](benchmarks/synthetic/RESULTS.md), and the [1.05M warm chart](benchmarks/synthetic/figures/1.05m-warm.svg).

## Workload summaries

### SPARQL queries

- **Synthetic (1.05M and 10.5M triples):** 16-client `star-join` reaches 1,188 and 222 q/s versus 475 and 90 q/s for QLever. At 10.5M triples, 11 of 28 warm means exceed 10 ms ([Synthetic](benchmarks/synthetic/README.md), [results](benchmarks/synthetic/RESULTS.md)).
- **WatDiv (10.97M triples, 20 templates):** Sparkles posts a 4.46 ms geometric mean versus 6.97 ms for Fluree and 13.6 ms for Fuseki, leading 18 templates and tying Fluree within 10% on `L1` and `S1` ([WatDiv](benchmarks/watdiv/README.md), [results](benchmarks/watdiv/RESULTS.md#watdiv)).
- **SP²Bench (10M triples, 12 GiB cap):** Sparkles completes all 17 queries with verified answers within 600 s, including `q2` in 329.9 ms, `q4` in 10.8 s (with a 4 GiB response cap), and `q5a` in 4.45 s where all peers time out. Oxigraph leads `q12b` at 3.7 versus 4.1 ms ([SP²Bench](benchmarks/sp2bench/README.md), [results](benchmarks/sp2bench/RESULTS.md)).
- **DBpedia (50M slice and 1.24B lines):** 1.01B distinct triples run under a 14 GiB cap at 1,180 q/s on `entity-facts-1` and 1,183 q/s on `place-births-1` versus 1,064 and 231 q/s for QLever. QLever leads three cold queries including `geo-box` ([DBpedia](benchmarks/dbpedia/README.md), [results](benchmarks/dbpedia/RESULTS.md)).
- **BSBM (10M triples):** Explore reaches 814,819 standard QMpH and 918,784 SELECT-only QMpH at 16 clients. Sparkles leads nine of ten ranked Explore templates (tying Oxigraph on `q7`) and seven of eight BI templates (`q4` at 81.82 vs Fluree 162.22 ms, `q6` at 6.78 vs Jena 23.72 ms), while QLever leads BI `q3` (27.62 vs 34.18 ms). On the 500-mix BI driver without a cgroup cap, Sparkles reaches 4,779.96 QMpH at 4 clients and 6,496.83 QMpH at 16 clients; 1 client times out at 443 mixes, with no qualified peer BI driver completion ([BSBM](benchmarks/bsbm/README.md), [results](benchmarks/bsbm/RESULTS.md)).

### Reasoning and ontologies

- **OWL 2 EL:** 8-thread post-parse classification takes 77 ms on GO (ELK 579 ms) and 393 ms on ChEBI lite (ELK 2,591 ms). All 298 ORE 2015 EL ontologies finish in 70.00 s at 4 threads; ELK stays faster on large structural removals ([OWL 2 EL](benchmarks/owl-el.md)).
- **OWL 2 DL (4 threads, 120 s / 10 GiB caps):** all 591 ORE 2015 DL ontologies finish in 292.37 s with zero timeouts or OOMs, beating Konclude 0.7.0-1138 across 580 common strict files at 184.26 versus 904.27 s (552/580 wins). One of the 580 common completions lacks a carried-over oracle entry ([OWL 2 DL](benchmarks/owl-dl.md)).
- **OWL 2 RL and QL:** LUBM(100) RL closure finishes in 21.08 s at 20 threads versus 305.34 s total for single-threaded Nemo 0.10.1. QL rewriting beats Ontop 5.5.0 on verified LUBM (14/14, 33.44x geomean), NPD (26/31 exact bags, 69.91x geomean), OWL2Bench(1) (9/10, 39.21x), and OWL2Bench(5) (9/10, 20.46x); OWL2Bench `q20` is excluded for extra reflexive rows ([OWL 2 RL and QL](benchmarks/owl-rl-ql.md)).

### Loading, memory, and durable writes

- **Bulk loading:** 10.5M triples load in 3.00 s versus 9.35 s for QLever, SP²Bench 10M loads in 3.26 s, and 1.24B DBpedia loads in 439 s at 5,723 MiB peak RSS versus 1,674 s for QLever. Oxigraph read standard input to preserve blank nodes ([Loading](benchmarks/loading/README.md), [results](benchmarks/loading/RESULTS.md#bulk-loading)).
- **Memory and disk:** the 10.5M index takes 254 MiB on disk (QLever 276 MiB) with 697 MiB post-run RSS and 1,007 MiB throughput peak RSS. CLI `sparkles dump` exports 10.5M N-Quads in 0.68 s (0.70 s with `zstd-3`) and Graph Store HTTP export runs in 1.98 s ([Memory](benchmarks/memory/README.md), [results](benchmarks/memory/RESULTS.md#memory-and-the-speed-it-buys)).
- **Durable writes:** synced 10.5M churn reaches 422 commits/s in the drive's slow NVMe sync state (prior fast-state runs reached 684; unsynced Oxigraph 715, synced Fuseki 26) and 16-writer group commit reaches 18,304 tx/s. Beside one writer, 16 readers hold 2,358 reads/s at 1.05M and 223 at 10.5M versus 15.7 and 0 for Oxigraph ([Writes](benchmarks/writes/README.md), [results](benchmarks/writes/RESULTS.md)).

### Search, spatial, and graph

- **Full-text:** BM25 `text:query` beats Fuseki across all seven queries at 1.05M and 10.5M triples. Sparkles leads QLever on six of seven queries at both 1.05M (tying highlight within 5%) and 10.5M (`common-count` 6.6 vs 13.5 ms, `text-join` 33.6 vs 46.6 ms), trailing QLever only on unhighlighted 10.5M highlight; common-top10 and highlight check hit counts only ([Full-text](benchmarks/full-text/README.md), [results](benchmarks/full-text/RESULTS.md)).
- [**Ontology typeahead**](benchmarks/entity-search/RESULTS.md) runs at 0.75 ms median on GO (3.93 ms p99) and 0.73 ms on ChEBI lite (5.02 ms p99).
- [**Vector search**](benchmarks/vector/RESULTS.md) reaches 0.9996 recall@10 at `ef=32` over 100,000 vectors with 384 dimensions each. Mean latency is 0.41 ms for HNSW and 6.23 ms for the exact cosine scan. The harness defaults to SQ8 traversal with `f32` reranking.
- **GeoSPARQL and graph algorithms:** spatial indexing cuts `geo-q1-within` from 1,471.4 to 37.6 ms and `geo-q7-knn` from 982.5 to 7.9 ms (124.1x), scoring 187/206 on GeoSPARQL 1.0 compliance. Bidirectional pair search finds 17-edge paths at 10.5M in 3.24 ms, 4-thread PageRank over 1M nodes runs in 161.6 ms, and Graphalytics checks pass 12/12 ([Spatial](benchmarks/spatial/RESULTS.md), [Graph](benchmarks/graph/RESULTS.md)).

### Client libraries and Ask

- **Embedded bindings (1.05M triples):** across ten JVM, Python, and Node.js engines with 36/36 value agreement, Sparkles leads joins, aggregations, loads, and 500k-row exports over TDB2, TIM, `pyoxigraph`, `rdflib`, Oxigraph JS, and Comunica. Direct in-runtime calls still win tiny single lookups ([Bindings](benchmarks/bindings/README.md), [results](benchmarks/bindings/RESULTS.md)).
- **Grounded Ask (DBpedia and domain packs):** on 150 unseen QALD-9-plus DBpedia questions (shared laptop), strict accuracy reaches 63% for Haiku 5.5 ($0.0032/correct), 71% for GPT-6 Luna ($0.0029), and 75% for GPT-6.1 Sol ($0.0437). Across eight domain RDF packs (245 answerable questions, Intel Core i7-12800H workstation), Claude Opus 5.6 leads at 86.9% ($0.0329/correct), ahead of Claude Sonnet 5.6 and GPT-6.2 Sol tied at 81.6%. On the six-pack subset, Claude Opus 5.6 hits 88.7%, Gemini 4 Neon hits 85.5%, and Gemini 4 Helium hits 83.6%. In the separate domain-pack refresh, Claude Sonnet 5.6 reaches 82.4% on all eight packs and Claude Opus 5.6 reaches 88.7% on the seven non-demo packs ([Natural language](benchmarks/natural-language/RESULTS.md)).
- **GraphRAG global answering (Intel Core i7-12800H workstation):** on 30 global questions over the demo organization graph (unified GPT-6.1 Terra judge across Claude Sonnet 5.6, Gemini 4 Helium, and GPT-6.2 Sol), fine-level answers reach 0.82 to 0.88 comprehensiveness over local Ask and 0.92 to 0.97 over BM25, with 90.4% to 91.5% order agreement. GPT-6.2 Sol verifies all 4,780 cited facts with 64.4% of claims fully supported and routes 29/30 global and 20/20 local queries ([GraphRAG comparison](benchmarks/natural-language/RESULTS.md#multi-model-graphrag-comparison)).

## Known tradeoffs

- **Small embedded lookups:** Jena TIM leads tiny JVM calls (`star-lookup` 0.452 vs 0.822 ms at 1.05M triples; `Graph.contains` 0.53 vs 1.68 µs). `pyoxigraph` and Oxigraph JS also lead tiny point lookups such as `values-star` and employee-docs ([Bindings results](benchmarks/bindings/RESULTS.md)).
- **Resident memory:** QLever uses less peak RSS under 16 concurrent readers at 1.05M triples (339 vs 522 MiB) and 10.5M triples (939 vs 1,007 MiB). Disabling the block cache lowers Sparkles RSS to 304 MiB at 3.4x latency ([Memory results](benchmarks/memory/RESULTS.md#memory-and-the-speed-it-buys)).
- For **OWL 2 RL materialization**, Nemo 0.10.1 uses less memory than 20-thread Sparkles on LUBM(10) and OWL2Bench(1). Sparkles uses less on LUBM(100) (3,085 vs 4,235 MiB). On OWL2Bench(5), Sparkles peaks at 583 MiB with one thread and 671 MiB with 20. Nemo peaked at 2,933 MiB on a separate Intel Core i5-13500 host. ELK stays faster on large EL removals ([OWL 2 RL and QL](benchmarks/owl-rl-ql.md#owl-2-rl-materialization-against-nemo-0101), [OWL 2 EL](benchmarks/owl-el.md#incremental-el-edits-and-restart-reload)).
- **Sync durability:** unsynced Oxigraph commits faster serially (0.549 to 0.929 vs 1.075 to 1.284 ms) and during unpaced mixed writes, while its concurrent read rate falls to 12 to 16 reads/s at 1.05M and zero at 10.5M ([Writes results](benchmarks/writes/RESULTS.md)).
- **Cold reads after pauses:** after a 1 s pause at 1.05M triples, NVMe wake latency puts Fluree ahead on `count-all` (2.8 vs 10.1 ms). QLever also leads cold 1.24B DBpedia `geo-box` (157.9 vs 277.1 ms) and `country-population` (45.6 vs 56.5 ms) ([Synthetic cold study](benchmarks/synthetic/RESULTS.md#cold-against-fluree-at-105m), [DBpedia](benchmarks/dbpedia/RESULTS.md#dbpedia-at-124-billion-triples)).

## Measurement coverage

The [workload index](benchmarks/README.md) catalogs every suite and run record. Spatial, vector, typeahead, graph algorithm, and on-demand RL and RDFS query-time suites have no peer rankings. Unmeasured workloads and peers include 100M BSBM and SP²Bench, multi-hour writes, clustering, Virtuoso, RDF4J, MillenniumDB, Blazegraph, GraphDB, Stardog, Neptune, AllegroGraph, Neo4j, Memgraph, SurrealDB, TerminusDB, and TypeDB.

## Reading the comparisons

Differences within 1.10x count as ties. Unresolved disagreements, errors, and timeouts stay out of rankings. Compare timings only within one host, run, and timing contract ([reference setup](benchmarks/reference/README.md)).

[Reference setup](benchmarks/reference/README.md) · [Workload index](benchmarks/README.md) · [Engine comparison](COMPARISON.md) · [Running benchmarks](BENCHMARKING.md)
