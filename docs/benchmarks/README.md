---
description: Index of Sparkles benchmark workloads, linking each suite's methodology, published results, generated charts and raw run catalogs.
---

# Benchmarks

[Compare results by task](../BENCHMARKS.md) or check the [shared methods](reference/README.md).

## Workloads

### Core SPARQL suites

| Workload | Scope | Methodology | Results |
|---|---|---|---|
| Synthetic suite | 28 HTTP SPARQL queries at 1.05M and 10.5M triples (warm, cold, changed-store, and mixed-load). | [Methodology](synthetic/README.md) | [Results](synthetic/RESULTS.md) |
| WatDiv | 20 basic templates (88 instances) at 10.97M triples. | [Methodology](watdiv/README.md) | [Results](watdiv/RESULTS.md) |
| SP²Bench | Bibliographic queries at 10M triples under a 12 GiB server cap. | [Methodology](sp2bench/README.md) | [Results](sp2bench/RESULTS.md) |
| DBpedia | 50M slice and full 1.24B-triple English DBpedia loads and queries. | [Methodology](dbpedia/README.md) | [Results](dbpedia/RESULTS.md) |
| BSBM | Explore and Business Intelligence queries and driver mixes at 10M triples. | [Methodology](bsbm/README.md) | [Results](bsbm/RESULTS.md) |

### Reasoning and ontologies

| Workload | Scope | Methodology | Results |
|---|---|---|---|
| OWL 2 EL classification | GO, ChEBI lite and 298 ORE 2015 EL ontologies against ELK, Konclude, Whelk, HermiT and ROBOT. | [Methodology](el-classification/README.md) | [OWL 2 EL](owl-el.md) · [Full log](el-classification/RESULTS.md) |
| OWL 2 DL classification | Full 591-ontology ORE 2015 DL corpus against Konclude and HermiT, plus incremental native DL and reload. | [Methodology](el-classification/README.md) | [OWL 2 DL](owl-dl.md) · [Full log](el-classification/RESULTS.md) |
| OWL 2 RL and QL | OWL 2 RL materialization against Nemo, OWL 2 QL rewriting against Ontop, LUBM(100) queries and incremental updates. | [Methodology](reasoning/README.md) | [OWL 2 RL and QL](owl-rl-ql.md) · [Full log](reasoning/RESULTS.md) |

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

| Artifact | Role and verification contract |
|---|---|
| Manual `RESULTS.md` reports | Retain original statistics, footnotes, and timing contracts unless marked generated. Claims missing a build revision, host detail, durability class, or answer check require a fresh run. |
| Immutable `RUNS.json` catalogs | Index raw runs by SHA-256 of the record bytes. Legacy records stay at existing paths; new runs live under `<workload>/runs/<run-id>/record.json` beside their manifest and raw outputs. |
| Generated tables and charts | [Synthetic record tables](synthetic/RECORDS.md) and charts cite explicit source hashes, eligibility rules, and carried-over numbers in [report.json](synthetic/report.json), supplementing manual reports without replacing their contracts. |

Run `python3 scripts/bench-docs.py --check` to verify the catalog hashes and generated synthetic report, or omit `--check` to regenerate its outputs.
