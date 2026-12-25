---
description: Index of Sparkles benchmark workloads, linking each suite's methodology, published results, generated charts and raw run catalogs.
---

# Benchmarks

[Compare results by task](../BENCHMARKS.md) or check the [shared methods](reference/README.md).

## Workloads

### Core SPARQL suites

| Workload | Scope | Methodology | Results |
|---|---|---|---|
| Synthetic suite | 28 HTTP SPARQL queries over generated people, organisations and documents at 1.05M and 10.5M triples. | [Methodology](synthetic/README.md) | [Results](synthetic/RESULTS.md) |
| WatDiv | Waterloo SPARQL Diversity Test: 20 e-commerce templates (88 instances) covering linear, star, snowflake and complex joins at 10.97M triples. | [Methodology](watdiv/README.md) | [Results](watdiv/RESULTS.md) |
| SP²Bench | DBLP-style bibliographic queries stressing OPTIONAL, FILTER, UNION and large joins at 10M triples. | [Methodology](sp2bench/README.md) | [Results](sp2bench/RESULTS.md) |
| DBpedia | Real-world Wikipedia-derived RDF across a 50M slice and the full 1.24B-line English release. | [Methodology](dbpedia/README.md) | [Results](dbpedia/RESULTS.md) |
| BSBM | Berlin SPARQL Benchmark: e-commerce product discovery (Explore) and analytical aggregation (BI) under single and concurrent clients at 10M triples. | [Methodology](bsbm/README.md) | [Results](bsbm/RESULTS.md) |

### Reasoning and ontologies

| Workload | Scope | Methodology | Results |
|---|---|---|---|
| OWL 2 EL classification | Computes class hierarchies on biomedical ontologies (Gene Ontology, ChEBI lite) and 298 ORE 2015 EL ontologies against ELK, Konclude, Whelk, HermiT and ROBOT. | [Methodology](el-classification/README.md) | [OWL 2 EL](owl-el.md) · [Full log](el-classification/RESULTS.md) |
| OWL 2 DL classification | Classifies all 591 standard ORE 2015 DL ontologies against Konclude and HermiT, plus incremental edits and restart reload. | [Methodology](el-classification/README.md) | [OWL 2 DL](owl-dl.md) · [Full log](el-classification/RESULTS.md) |
| OWL 2 RL and QL | Tests forward-chaining OWL 2 RL closure against Nemo and OWL 2 QL query rewriting against Ontop on university (LUBM, OWL2Bench) and oil-and-gas (NPD) suites. | [Methodology](reasoning/README.md) | [OWL 2 RL and QL](owl-rl-ql.md) · [Full log](reasoning/RESULTS.md) |

### Search, spatial and graph

| Workload | Scope | Methodology | Results |
|---|---|---|---|
| Full-text search | BM25 `text:query` comparisons against Fuseki jena-text and QLever. | [Methodology](full-text/README.md) | [Results](full-text/RESULTS.md) |
| Ontology entity search | Typeahead prefix and typo-tolerant search over GO and ChEBI lite. | [Methodology](entity-search/README.md) | [Results](entity-search/RESULTS.md) |
| Vector search | Exact and HNSW approximate recall and latency. | [Methodology](vector/README.md) | [Results](vector/RESULTS.md) |
| Spatial queries | Indexed GeoSPARQL queries and GeoSPARQL compliance coverage. | [Methodology](spatial/README.md) | [Results](spatial/RESULTS.md) |
| Paths and graph algorithms | Shortest-path, weighted-pair, and graph algorithm timings. | [Methodology](graph/README.md) | [Results](graph/RESULTS.md) |

### Storage, writes and applications

| Workload | Scope | Methodology | Results |
|---|---|---|---|
| Loading and index builds | Bulk loads across suites, compressed inputs, and compaction. | [Methodology](loading/README.md) | [Results](loading/RESULTS.md) |
| Writes and updates | Durable commits, group commit, mixed read/write load, and incremental views. | [Methodology](writes/README.md) | [Results](writes/RESULTS.md) |
| Language bindings | Embedded JVM (Jena), Python, and Node.js API comparisons. | [Methodology](bindings/README.md) | [Results](bindings/RESULTS.md) |
| Natural-language questions | Offline and model-assisted SPARQL generation accuracy and latency. | [Methodology](natural-language/README.md) | [Results](natural-language/RESULTS.md) |
| Memory and disk | Server RSS, index sizes, block-cache tradeoffs, and spill records. | [Methodology](memory/README.md) | [Results](memory/RESULTS.md) |

[Recovery and startup checks](recovery/README.md) cover an installed catalog,
the application replays, embedded and HTTP startup and ontology previews.

## Evidence and generated reports

- Manual `RESULTS.md` reports retain original statistics, footnotes and timing contracts
  unless marked generated. Claims lacking revision, host, durability or answer checks need
  a fresh run.
- Immutable `RUNS.json` catalogs index raw runs by SHA-256 of the record bytes. Legacy
  records remain in place; new runs live under `<workload>/runs/<run-id>/record.json`.
- Generated [synthetic record tables](synthetic/RECORDS.md) and charts cite explicit hashes
  and carried-over numbers in [report.json](synthetic/report.json) without replacing
  manual reports.

Run `python3 scripts/bench-docs.py --check` to verify catalog hashes and generated output.
