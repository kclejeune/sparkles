---
description: Index of Sparkles benchmark workloads, linking each suite's methodology, published results, generated charts and raw run catalogs.
---

# Benchmarks

This directory collects the methodology pages, result reports, charts, and immutable run catalogs for Sparkles. Start with the [benchmark summary](../BENCHMARKS.md) for executive takeaways, measurement coverage, and [known tradeoffs](../BENCHMARKS.md#known-tradeoffs), or inspect the [reference setup](reference/README.md) for shared hardware, engine versions, timing contracts, and answer verification rules.

```mermaid
flowchart LR
    runs["Raw Run Records (runs/<id>/record.json)"] --> catalog["Immutable SHA-256 Catalog (RUNS.json)"]
    catalog --> check["bench-docs.py --check Verification"]
    check --> generated["Generated Record Tables and Charts (RECORDS.md)"]
    catalog --> manual["Manually Maintained Reports (RESULTS.md)"]
```

| Evaluation goal | Start here |
|---|---|
| Standard SPARQL query latency and scale (1M to 1.24B triples) | [Core SPARQL suites](#core-sparql-suites) |
| OWL 2 RL materialization, OWL 2 EL, and native DL classification | [Reasoning and ontologies](#reasoning-and-ontologies) |
| Full-text, typeahead entity, vector, GeoSPARQL, and shortest-path queries | [Search, spatial and graph](#search-spatial-and-graph) |
| Bulk loading, durable writes, memory use, bindings, Ask, and Web UI scale | [Storage, writes, bindings and UI](#storage-writes-bindings-and-ui) |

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
| LUBM and reasoning | Materialized OWL 2 RL query times, Nemo materialization comparisons, and query-time reasoning. | [Methodology](reasoning/README.md) | [Results](reasoning/RESULTS.md) |
| OWL 2 EL and native DL classification | GO, ChEBI lite, ORE 2015, and generated fixtures covering ELK/Konclude parity, incremental edits, and restart reload. | [Methodology](el-classification/README.md) | [Results](el-classification/RESULTS.md) |

### Search, spatial and graph

| Workload | Scope | Methodology | Results |
|---|---|---|---|
| Full-text search | BM25 `text:query` comparisons against Fuseki jena-text and QLever. | [Methodology](full-text/README.md) | [Results](full-text/RESULTS.md) |
| Ontology entity search | Typeahead prefix and typo-tolerant search over GO and ChEBI lite. | [Methodology](entity-search/README.md) | [Results](entity-search/RESULTS.md) |
| Vector search | Exact and HNSW approximate recall and latency. | [Methodology](vector/README.md) | [Results](vector/RESULTS.md) |
| Spatial queries | Indexed GeoSPARQL queries and GeoSPARQL compliance coverage. | [Methodology](spatial/README.md) | [Results](spatial/RESULTS.md) |
| Paths and graph algorithms | Shortest-path, weighted-pair, and graph algorithm timings. | [Methodology](graph/README.md) | [Results](graph/RESULTS.md) |

### Storage, writes, bindings and UI

| Workload | Scope | Methodology | Results |
|---|---|---|---|
| Engine features and overheads | Focused execution, planning, serialization, and rewrite-gate baselines. | [Methodology](engine/README.md) | [Results](engine/RESULTS.md) |
| Loading and index builds | Bulk loads across suites, compressed inputs, and compaction. | [Methodology](loading/README.md) | [Results](loading/RESULTS.md) |
| Writes and updates | Durable commits, group commit, mixed read/write load, and incremental views. | [Methodology](writes/README.md) | [Results](writes/RESULTS.md) |
| Language bindings | Embedded JVM (Jena), Python, and Node.js API comparisons. | [Methodology](bindings/README.md) | [Results](bindings/RESULTS.md) |
| Natural-language questions | Offline and model-assisted SPARQL generation accuracy and latency. | [Methodology](natural-language/README.md) | [Results](natural-language/RESULTS.md) |
| Memory and disk | Server RSS, index sizes, block-cache tradeoffs, and spill records. | [Methodology](memory/README.md) | [Results](memory/RESULTS.md) |
| Web UI at scale | Browser startup, tree scrolling, Explore graph growth, and individuals paging. | [Methodology](web-ui-scale/README.md) | [Results](web-ui-scale/RESULTS.md) |

## Evidence and generated reports

| Artifact | Role and verification contract |
|---|---|
| Manual `RESULTS.md` reports | Retain original statistics, footnotes, and timing contracts unless marked generated. Claims missing a build revision, host detail, durability class, or answer check require a fresh run. |
| Immutable `RUNS.json` catalogs | Index raw runs by SHA-256 of the record bytes. Legacy records stay at existing paths; new runs live under `<workload>/runs/<run-id>/record.json` beside their manifest and raw outputs. |
| Generated tables and charts | [Synthetic record tables](synthetic/RECORDS.md) and charts cite explicit source hashes, eligibility rules, and carried-over numbers in [report.json](synthetic/report.json), supplementing manual reports without replacing their contracts. |

Running `python3 scripts/bench-docs.py --check` verifies every catalog hash and generated artifact, and running `python3 scripts/bench-docs.py` without `--check` regenerates selected tables and charts; any hash mismatch halts both modes.
