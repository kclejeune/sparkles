---
description: Compare Sparkles query latency, loading speed, OWL 2 reasoning, search and embedded bindings against peer engines on named datasets.
---

# Benchmarks

Fast queries, loads and classification keep graph editing interactive on a single workstation.
Classifying the Gene Ontology's 51,986 classes in 77 ms lets editors preview inferred hierarchy
changes before committing, and single-digit millisecond SPARQL queries keep exploration,
typeahead and grounded Ask responsive over tens of millions of triples.

Reference suites run each engine alone on Forge (Intel Core i5-13500, 16 GiB RAM, NVMe SSD,
12 GiB cap unless noted) with result caches off and verified answers
([reference setup](benchmarks/reference/README.md)). Atlas and laptop runs are labeled by host.
Benchmark numbers reflect fixed workloads and hardware and do not predict production latency.

## Visual overview

### Warm SPARQL latency at 10.5M triples

How do five RDF engines compare across 28 SPARQL query shapes on Forge at 10.5M triples when
every plotted point passes answer verification?

![Warm HTTP query medians across 28 synthetic SPARQL queries at 10.5M triples on Forge on a logarithmic scale where lower is faster: Sparkles holds the lowest median on 27 of 28 queries and ties Fluree within 10% on count-all and distinct-obj.](benchmarks/synthetic/figures/10.5m-warm.svg)

- **Head-to-head medians (Forge, 12 GiB cap, warm HTTP including ~3.5 ms client startup):**
  Sparkles beats QLever on all 28 queries (median 3.8×), Fuseki on all 28 completed queries and
  Oxigraph on all 28 queries (median 100×).
- **Ties and omissions:** Sparkles ties Fluree within 10% on `count-all` and `distinct-obj` and
  ties Oxigraph on `path-plus` and `values-star`. Fluree OOM-killed on optional-chain under the
  12 GiB cap during answer checks, leaving its 14 later queries unplotted.
- **Full tables:** see the [synthetic methodology](benchmarks/synthetic/README.md),
  [synthetic results](benchmarks/synthetic/RESULTS.md) and
  [1.05M warm chart](benchmarks/synthetic/figures/1.05m-warm.svg).

### Reasoning speedups on OWL workloads

How much wall time do Sparkles' native OWL optimizations save on identical hardware?

![Percentage of earlier Sparkles wall time saved on five OWL reasoning workloads on Forge and Atlas, from 46.4% on batched Horn links for ORE 8737 at 4 threads to 92.9% on RL closure operators for OWL2Bench U1 query 7.](images/owl-reasoning-impact.svg)

- **Measured reductions (same-host before/after):** OWL2Bench U1 query 7 on Forge drops from
  117.4 s to 8.39 s; ORE 1559 at 8 threads on Atlas drops from 8,099 ms to 781 ms; ORE 9654 at
  1 thread on Forge drops from 3,088 ms to 762 ms; ChEBI lite at 8 threads on Forge drops from
  912 ms to 393 ms; ORE 8737 at 4 threads on Atlas drops from 25.2 s to 13.5 s.
- **Peer comparisons:** head-to-head runs against ELK 0.6.0, Konclude 0.7.0-1138, HermiT
  1.4.5.519, Nemo 0.10.1 and Ontop 5.5.0 appear in the reasoning summaries below.

## Workload summaries

### SPARQL queries

- **Synthetic (Forge, 1.05M and 10.5M):** lowest warm mean on 27 of 28 queries at both sizes;
  16-client throughput reaches 1,205 and 239 q/s versus 475 and 90 q/s for QLever
  ([methodology](benchmarks/synthetic/README.md), [results](benchmarks/synthetic/RESULTS.md)).
- **WatDiv (Forge, 10.97M, 20 templates):** 4.63 ms geometric mean versus 6.97 ms for Fluree,
  13.6 ms for Fuseki, 16.2 ms for Oxigraph and 17.9 ms for QLever; leads 19 templates, ties
  Fluree on `S7` ([methodology](benchmarks/watdiv/README.md),
  [results](benchmarks/watdiv/RESULTS.md#watdiv)).
- **SP²Bench (Forge, 10M, 12 GiB cap):** finishes all 17 queries within 600 s (4 GiB response
  cap for `q4`'s 1.82 GiB TSV), completes `q5a` in 3.95 s where all four peers time out and ties
  Oxigraph on `q12b` ([methodology](benchmarks/sp2bench/README.md),
  [results](benchmarks/sp2bench/RESULTS.md)).
- **DBpedia (Forge, 50M and 1.24B lines):** 1.01B distinct triples run under a 14 GiB cap at
  1,517 q/s on `entity-facts-1` (16 clients) versus 1,064 q/s for QLever; QLever leads two cold
  1.24B queries ([methodology](benchmarks/dbpedia/README.md),
  [results](benchmarks/dbpedia/RESULTS.md)).
- **BSBM (Forge, 10M):** lowest median across every ranked Explore and BI template; BI `q4`
  ties Fluree within 10% (152.80 vs 162.22 ms), and no engine completed a qualified BI driver
  run ([methodology](benchmarks/bsbm/README.md), [results](benchmarks/bsbm/RESULTS.md)).

### Loading, memory and durable writes

- **Bulk loading (Forge):** 10.5M triples load in 3.67 s (QLever 9.35 s, Fluree 10.20 s,
  Oxigraph stdin 18.22 s, TDB2 45.70 s); 1.24B-line DBpedia loads in 480 s at 6,059 MiB peak
  RSS versus 1,674 s at 11,401 MiB for QLever ([methodology](benchmarks/loading/README.md),
  [results](benchmarks/loading/RESULTS.md#bulk-loading)).
- **Memory and disk (Forge):** 10.5M index is 287 MiB on disk (QLever 276 MiB, TDB2 1.3 GiB)
  with 780 MiB post-run RSS including 379 MiB of block cache; a 256 MiB cache matches 1 GiB
  within 1% ([methodology](benchmarks/memory/README.md),
  [results](benchmarks/memory/RESULTS.md#memory-and-the-speed-it-buys)).
- **Durable writes (Forge and Atlas):** synced churn reaches 684 commits/s at 10.5M (unsynced
  Oxigraph 715, synced Fuseki 26); 16-writer group commit reaches 18,304 tx/s, and 16 readers
  hold 2,198 reads/s at 1.05M beside a writer versus 15.7 for Oxigraph
  ([methodology](benchmarks/writes/README.md), [results](benchmarks/writes/RESULTS.md)).

### Reasoning and ontology classification

- **OWL 2 EL (Forge):** 8-thread classification takes 77 ms on GO (ELK 579 ms, Konclude
  1.32 s), 393 ms on ChEBI lite (ELK 2,591 ms) and 599 ms on 981k-class `ore_ont_868` (ELK
  5,532 ms); all 298 ORE 2015 EL ontologies finish in 73.84 s at 4 threads
  ([methodology](benchmarks/el-classification/README.md), [EL report](benchmarks/owl-el.md)).
- **OWL 2 DL (Forge, 4 threads, 120 s cap, 10 GiB cap):** all 591 ORE 2015 DL ontologies
  (588 strict, 3 lenient IRI) finish in 292.37 s with zero timeouts or OOMs; across 580 common
  strict ontologies, 184.26 s versus 904.27 s for Konclude 0.7.0-1138 (4.91× total, 552/580
  wins) ([methodology](benchmarks/el-classification/README.md), [DL report](benchmarks/owl-dl.md)).
- **OWL 2 RL and QL (Forge):** LUBM(100) RL closure (10.9M derived triples) runs in 21.08 s at
  20 threads (33.13 s at 1 thread) versus 305.34 s total for Nemo 0.10.1; QL rewriting beats
  Ontop 5.5.0 on LUBM (14/14, 25.58× geomean) and NPD (26/31 exact bags, 71.35× geomean)
  ([methodology](benchmarks/reasoning/README.md), [RL and QL report](benchmarks/owl-rl-ql.md)).

### Search, spatial and graph traversal

- **Full-text (Forge):** BM25 `text:query` beats Fuseki across all seven queries at 1.05M and
  10.5M and ties QLever on 10.5M `common-count` at 14.8 versus 13.5 ms
  ([methodology](benchmarks/full-text/README.md), [results](benchmarks/full-text/RESULTS.md)).
- **Typeahead and vectors (Atlas and Forge):** ontology typeahead runs at 0.99 ms median on GO
  and 1.07 ms on ChEBI lite on quiet Atlas; HNSW cosine search over 100k 384-d vectors hits
  0.9994 recall@10 at `ef=32` in 0.72 ms versus 5.39 ms exact on Forge
  ([entity search](benchmarks/entity-search/RESULTS.md),
  [vector search](benchmarks/vector/RESULTS.md)).
- **GeoSPARQL and graph algorithms:** spatial indexing cuts `geo-q1-within` from 793.7 to
  21.9 ms and `geo-q7-knn` from 492.5 to 7.2 ms (historical Sparkles-only run); on Forge,
  bidirectional pair search finds 17-edge paths at 10.5M in 3.24 ms and 4-thread PageRank over
  1M nodes runs in 161.6 ms ([spatial](benchmarks/spatial/RESULTS.md),
  [graph](benchmarks/graph/RESULTS.md)).

### Client libraries and Ask

- **Embedded bindings (Atlas and Forge):** JVM, Python and Node.js bindings lead joins and
  aggregations over TDB2, TIM, `pyoxigraph`, `rdflib`, Oxigraph JS and Comunica, while direct
  in-runtime calls win tiny lookups ([methodology](benchmarks/bindings/README.md),
  [results](benchmarks/bindings/RESULTS.md)).
- **Ask (local DBpedia 2022.12.01, development laptop):** on 150 unseen QALD-9-plus questions,
  strict accuracy spans 63% for Haiku 5.5 ($0.0032/correct), 71% for GPT-6 Luna ($0.0029) and
  75% for GPT-6.1 Sol ($0.0437) ([methodology](benchmarks/natural-language/README.md),
  [results](benchmarks/natural-language/RESULTS.md#ask-across-providers)).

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
  Fluree ahead on `count-all` (2.8 vs 10.1 ms), and QLever leads two cold 1.24B DBpedia queries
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
