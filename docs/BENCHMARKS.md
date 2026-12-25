---
description: Compare Sparkles query latency, loading speed, OWL 2 reasoning, search and embedded bindings against peer engines on named datasets.
---

# Benchmarks

Fast queries, loads and classification keep graph editing interactive on a single workstation.
Classifying the Gene Ontology's 51,986 classes in 77 ms (post-parse, 8 threads on Forge) lets
editors preview inferred hierarchy changes before committing, and a 4.63 ms WatDiv geometric
mean across 20 templates on 10.97M triples keeps exploration, typeahead and grounded Ask
responsive.

Reference suites run each engine alone on Forge (Intel Core i5-13500, 16 GiB RAM, NVMe SSD,
12 GiB cap unless noted) with result caches off and verified answers
([reference setup](benchmarks/reference/README.md)). Atlas runs, laptop runs and exceptions
without full host isolation or archived commit records are labeled below. Benchmark numbers
reflect fixed workloads and hardware and do not predict production latency.

## Visual overview

### Warm SPARQL latency at 10.5M triples

How do five RDF engines compare across 28 SPARQL query shapes on Forge at 10.5M triples when
every plotted point passes answer verification?

![Warm HTTP query medians across 28 synthetic SPARQL queries at 10.5M triples on Forge on a logarithmic scale where lower is faster: Sparkles holds the lowest plotted median on all 28 plotted queries.](benchmarks/synthetic/figures/10.5m-warm.svg)

- **Head-to-head results (Forge, 12 GiB cap, warm HTTP including ~3.5 ms client startup):**
  Sparkles holds the lowest plotted median on all 28 queries in the chart (27 of 28 warm means
  in the recovered table), beating QLever on all 28 queries (median 3.8×), Fuseki on all 28
  completed queries and Oxigraph with 26 wins and 2 ties (median 100×).
- **Ties:** Sparkles ties Fluree within 10% on recovered `count-all` and `distinct-obj` and
  ties Oxigraph on `path-plus` and `values-star`.
- **Omitted points:** the chart omits Fluree's `count-all` (recovered separately), Fluree's
  `optional-chain` (OOM-killed at 12 GiB) plus its 14 later unchecked queries, and Fuseki's
  `knows-reach` (stack overflow under the default JVM stack).
- **Full tables:** see the [synthetic methodology](benchmarks/synthetic/README.md),
  [synthetic results](benchmarks/synthetic/RESULTS.md) and
  [1.05M warm chart](benchmarks/synthetic/figures/1.05m-warm.svg).

### Reasoning speedups on OWL workloads

How much wall time do Sparkles' native OWL optimizations save across EL, Horn and RL stages on
identical hardware?

![Percentage of earlier Sparkles wall time saved on five OWL reasoning workloads on Forge and Atlas, from 46.4% on batched Horn links for ORE 8737 saturation at 4 threads to 92.9% on RL closure operators for OWL2Bench U1 query 7.](images/owl-reasoning-impact.svg)

- **Same-host before and after pairs:** each bar compares two Sparkles builds on a different
  reasoning stage, so percentages are not additive and linked reports include workloads that
  slowed down ([reasoning optimizations](reasoning/optimizations.md#execution-time-reductions)).
  Tracked pairs cover [OWL2Bench Q7](benchmarks/reasoning/RESULTS.md#query-time-closure-operators-on-owl2bench)
  on Forge (117.4 s to 8.39 s), ORE 1559 (8,099 to 781 ms, 8 threads, Atlas) and ChEBI lite
  (912 to 393 ms, 8 threads, Forge), [ORE 9654](benchmarks/el-classification/RESULTS.md#reduced-automata-of-the-horn-rules)
  (3,088 to 762 ms, 1 thread, Forge) and [ORE 8737](benchmarks/el-classification/RESULTS.md#link-products-in-runs)
  saturation (25.2 to 13.5 s; 14.0 s full classification, 4 threads, Atlas).
- **Peer comparisons:** head-to-head runs against ELK 0.6.0, Konclude 0.7.0-1138, HermiT
  1.4.5.519, Nemo 0.10.1 and Ontop 5.5.0 appear in the reasoning summaries below.

## Workload summaries

### SPARQL queries

- **Synthetic (Forge, 1.05M and 10.5M):** 16-client `star-join` throughput reaches 1,205 and
  239 q/s versus 475 and 90 q/s for QLever; 13 of 28 warm means at 10.5M exceed 10 ms
  ([methodology](benchmarks/synthetic/README.md), [results](benchmarks/synthetic/RESULTS.md)).
- **WatDiv (Forge, 10.97M, 20 templates):** 4.63 ms geometric mean versus 6.97 ms for Fluree
  and 13.6 ms for Fuseki, leading 19 templates and tying Fluree on `S7`
  ([methodology](benchmarks/watdiv/README.md), [results](benchmarks/watdiv/RESULTS.md#watdiv)).
- **SP²Bench (Forge, 10M, 12 GiB cap):** completes all 17 queries within 600 s (including `q5a`
  in 3.95 s where all peers time out), using a 4 GiB response cap for `q4` and tying Oxigraph
  on `q12b` ([methodology](benchmarks/sp2bench/README.md),
  [results](benchmarks/sp2bench/RESULTS.md)).
- **DBpedia (Forge, 50M and 1.24B lines):** 1.01B distinct triples run under a 14 GiB cap at
  1,517 q/s on `entity-facts-1` versus 1,064 q/s for QLever; QLever leads cold
  `outlink-classes-2` (34.9 vs 43.8 ms) and ties `people-no-birthdate`
  ([methodology](benchmarks/dbpedia/README.md), [results](benchmarks/dbpedia/RESULTS.md)).
- **BSBM (Forge, 10M):** lowest median on every ranked Explore and BI template; BI `q4` ties
  Fluree within 10%, and no engine completed a qualified BI driver run
  ([methodology](benchmarks/bsbm/README.md), [results](benchmarks/bsbm/RESULTS.md)).

### Loading, memory and durable writes

- **Bulk loading (Forge):** 10.5M triples load in 3.67 s versus 9.35 s for QLever, and 1.24B
  DBpedia loads in 480 s at 6,059 MiB peak RSS versus 1,674 s for QLever; Oxigraph ran over
  standard input to preserve blank nodes ([methodology](benchmarks/loading/README.md),
  [results](benchmarks/loading/RESULTS.md#bulk-loading)).
- **Memory and disk (Forge):** the 10.5M index takes 287 MiB on disk (QLever 276 MiB) with
  780 MiB post-run RSS; a 256 MiB block cache matches the 1 GiB default within 1%
  ([methodology](benchmarks/memory/README.md),
  [results](benchmarks/memory/RESULTS.md#memory-and-the-speed-it-buys)).
- **Durable writes (Forge and Atlas):** synced 10.5M churn reaches 684 commits/s (unsynced
  Oxigraph 715, synced Fuseki 26) and 16-writer group commit reaches 18,304 tx/s; beside one
  writer, 16 readers hold 2,198 reads/s at 1.05M versus 15.7 for Oxigraph
  ([methodology](benchmarks/writes/README.md), [results](benchmarks/writes/RESULTS.md)).

### Reasoning and ontology classification

- **OWL 2 EL (Forge):** 8-thread post-parse classification takes 77 ms on GO (ELK 579 ms) and
  393 ms on ChEBI lite (ELK 2,591 ms), with all 298 ORE 2015 EL ontologies finishing in 73.84 s
  at 4 threads; ELK remains faster on large structural removals
  ([methodology](benchmarks/el-classification/README.md), [EL report](benchmarks/owl-el.md)).
- **OWL 2 DL (Forge, 4 threads, 120 s and 10 GiB caps):** all 591 ORE 2015 DL ontologies finish
  in 292.37 s (zero timeouts or OOMs), beating Konclude 0.7.0-1138 across 580 common strict
  files at 184.26 versus 904.27 s (552/580 wins); 1 of 580 lacks a carried-over oracle entry
  ([methodology](benchmarks/el-classification/README.md), [DL report](benchmarks/owl-dl.md)).
- **OWL 2 RL and QL (Forge):** LUBM(100) RL closure finishes in 21.08 s at 20 threads versus
  305.34 s total for single-threaded Nemo 0.10.1, and QL rewriting beats Ontop 5.5.0 on
  verified LUBM (14/14, 25.58× geomean) and NPD (26/31 exact bags, 71.35× geomean); OWL2Bench
  `q20` is excluded for extra reflexive rows ([methodology](benchmarks/reasoning/README.md),
  [RL and QL report](benchmarks/owl-rl-ql.md)).

### Search, spatial and graph traversal

- **Full-text (Forge):** BM25 `text:query` beats Fuseki across all seven queries at 1.05M and
  10.5M and ties QLever on 10.5M `common-count` (14.8 vs 13.5 ms); the 10.5M run had no
  CPU/cgroup isolation and `common-top10` and `highlight` check counts only
  ([methodology](benchmarks/full-text/README.md), [results](benchmarks/full-text/RESULTS.md)).
- **Typeahead and vectors (Atlas and Forge):** ontology typeahead runs at 0.99 ms median on GO
  and 1.07 ms on ChEBI lite on quiet Atlas; HNSW cosine search over 100k 384-d vectors hits
  0.9994 recall@10 at `ef=32` in 0.72 ms versus 5.39 ms exact on Forge, with no peer rankings
  ([entity search](benchmarks/entity-search/RESULTS.md),
  [vector search](benchmarks/vector/RESULTS.md)).
- **GeoSPARQL and graph algorithms:** spatial indexing cuts `geo-q1-within` from 793.7 to
  21.9 ms in a historical Sparkles-only run with no archived host or commit record; on Forge,
  bidirectional pair search finds 17-edge paths at 10.5M in 3.24 ms and 4-thread PageRank over
  1M nodes runs in 161.6 ms ([spatial](benchmarks/spatial/RESULTS.md),
  [graph](benchmarks/graph/RESULTS.md)).

### Client libraries and Ask

- **Embedded bindings (Atlas and Forge):** JVM, Python and Node.js bindings lead joins and
  aggregations over TDB2, TIM, `pyoxigraph`, `rdflib`, Oxigraph JS and Comunica, while direct
  in-runtime calls win tiny lookups ([methodology](benchmarks/bindings/README.md),
  [results](benchmarks/bindings/RESULTS.md)).
- **Ask on DBpedia (local DBpedia 2022.12.01, development laptop):** on 150 unseen QALD-9-plus
  questions, strict accuracy spans 63% for Haiku 5.5 ($0.0032/correct), 71% for GPT-6 Luna
  ($0.0029) and 75% for GPT-6.1 Sol ($0.0437); timings reflect a shared laptop
  ([methodology](benchmarks/natural-language/README.md),
  [results](benchmarks/natural-language/RESULTS.md#ask-across-providers)).
- **Ask on domain RDF packs (eight packs, `wally`):** across 245 answerable questions in a
  single pass, Claude Opus 5.6 leads at 86.9% ($0.0329/correct), ahead of Claude Sonnet 5.6
  and GPT-6.2 Sol (81.6%) and GPT-6.1 Terra (81.2%, $0.0069/correct); on six packs, Gemini 4
  Neon reaches 85.5% at 16,384 output tokens and Gemini 4 Helium reaches 83.6% across a mixed
  cap of 4,096 tokens on `multi-domain-combined` and 16,384 on the other five packs
  ([results](benchmarks/natural-language/RESULTS.md#ask-on-domain-rdf-packs)).
- **GraphRAG global answering (demo organisation graph, `wally`):** with GPT-6.2 Sol building
  and answering and GPT-6.1 Terra judging 30 global questions, fine-level global answers reach
  0.85 comprehensiveness over local Ask and 0.93 over BM25 (local Ask answered only 12/30 to
  15/30 questions in the two judged runs with recorded outcome splits); all 4,995 cited facts exist
  in the graph, 67.9% of claims were judged fully supported and `auto` mode classified 29/30
  global and 20/20 local queries
  ([results](benchmarks/natural-language/RESULTS.md#multi-model-graphrag-comparison)).

## Known tradeoffs

- **Small embedded lookups:** Jena TIM leads tiny single-JVM calls (`Graph.contains` 0.53 vs
  1.68 µs on Atlas); `pyoxigraph` and Oxigraph JS lead tiny point lookups, and N3.js with
  Comunica exports 500k rows faster in Node.js (406.8 vs 586.8 ms)
  ([bindings results](benchmarks/bindings/RESULTS.md)).
- **Resident memory:** QLever uses less peak RSS under 16 concurrent readers at 10.5M (939 vs
  1,339 MiB on Forge); disabling the block cache drops Sparkles RSS to 304 MiB at 3.4× latency
  ([memory results](benchmarks/memory/RESULTS.md#memory-and-the-speed-it-buys)).
- **Reasoning RAM and EL removals:** Nemo 0.10.1 uses less RAM on smaller RL inputs and
  OWL2Bench(5) on Atlas (2,933 vs 9,808 MiB), while Sparkles uses less on LUBM(100) on Forge
  (3,085 vs 4,235 MiB); ELK stays faster on large EL removals
  ([RL and QL](benchmarks/owl-rl-ql.md#owl-2-rl-materialization-against-nemo-0101),
  [EL](benchmarks/owl-el.md#incremental-el-edits-and-restart-reload)).
- **Sync durability:** unsynced Oxigraph commits faster serially (0.549–0.929 vs
  1.075–1.284 ms) and during unpaced mixed writes, while its read rate falls to 12–16 reads/s
  at 1.05M and zero at 10.5M ([writes results](benchmarks/writes/RESULTS.md)).
- **Cold reads after pauses:** after a 1 s pause on Forge at 1.05M, NVMe wake latency puts
  Fluree ahead on `count-all` (2.8 vs 10.1 ms), and QLever leads cold 1.24B DBpedia
  `outlink-classes-2` (34.9 vs 43.8 ms)
  ([cold study](benchmarks/synthetic/RESULTS.md#cold-against-fluree-at-105m),
  [DBpedia](benchmarks/dbpedia/RESULTS.md#dbpedia-at-124-billion-triples)).

## Measurement coverage

The [workload index](benchmarks/README.md) catalogs every suite and run record. Spatial,
vector, typeahead, graph algorithm and on-demand RL/RDFS query-time suites have no peer
rankings; 100M BSBM/SP²Bench, multi-hour writes, clustering and Blazegraph, GraphDB, Stardog or
Neo4j comparisons are unmeasured. See [Sparkles compared](COMPARISON.md) for behavioral
differences affecting interpretation.

## Reading the comparisons

Differences within 1.10× count as ties. Unresolved disagreements, errors and timeouts stay out
of rankings. Compare times only within one host, run and timing contract
([comparison methods](benchmarks/reference/README.md)).

[Comparison methods](benchmarks/reference/README.md) · [Workload index](benchmarks/README.md) · [Run the benchmarks](BENCHMARKING.md)
