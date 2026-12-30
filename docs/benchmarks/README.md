---
description: Index of Sparkles benchmark workloads, linking each suite's methodology, published results, generated charts and raw run catalogs.
---

# Benchmarks

See the [headline benchmark overview](../BENCHMARKS.md) for cross-suite results and the [reference setup](reference/README.md) for shared hardware, timing, and verification rules.

## Workloads

### Core SPARQL suites

| Workload | Scope |
|---|---|
| [Synthetic suite](synthetic/README.md) | 28 HTTP queries over generated people, organizations, and documents at 1.05M and 10.5M triples. |
| [WatDiv](watdiv/README.md) | 20 e-commerce templates (88 queries) covering linear, star, snowflake, and complex joins at 10.97M triples. |
| [SP²Bench](sp2bench/README.md) | DBLP-style bibliographic queries stressing OPTIONAL, FILTER, UNION, and large joins at 10M triples. |
| [DBpedia](dbpedia/README.md) | Wikipedia-derived RDF across a 50M slice and the 1.24B-line English release. |
| [BSBM](bsbm/README.md) | E-commerce Explore and BI queries under single and concurrent clients at 10M triples. |

### Reasoning and ontologies

| Workload | Scope |
|---|---|
| [OWL 2 EL classification](owl-el.md) | GO, ChEBI lite, and 298 ORE EL ontologies against ELK, Konclude, Whelk, HermiT, and ROBOT. |
| [OWL 2 DL classification](owl-dl.md) | 591 ORE 2015 DL ontologies against Konclude and HermiT, plus incremental edits and reload. |
| [OWL 2 RL and QL](owl-rl-ql.md) | RL closure against Nemo and QL rewriting against Ontop on LUBM, OWL2Bench, and NPD. |

### Search, spatial and graph

| Workload | Scope |
|---|---|
| [Full-text search](full-text/README.md) | BM25 `text:query` comparisons against Fuseki jena-text and QLever. |
| [Ontology entity search](entity-search/README.md) | Typeahead prefix and typo-tolerant search over GO and ChEBI lite. |
| [Vector search](vector/README.md) | Exact and HNSW approximate recall and latency. |
| [Spatial queries](spatial/README.md) | Indexed GeoSPARQL queries and compliance coverage. |
| [Paths and graph algorithms](graph/README.md) | Shortest-path, weighted-pair, and graph algorithm timings. |

### Storage, writes and applications

| Workload | Scope |
|---|---|
| [Loading and index builds](loading/README.md) | Bulk loads across suites, compressed inputs, and compaction. |
| [Writes and updates](writes/README.md) | Durable commits, group commit, mixed load, and incremental views. |
| [Memory and disk](memory/README.md) | Server RSS, index sizes, block-cache tradeoffs, and spill records. |
| [Engine features and overheads](engine/README.md) | Query optimizer switches, serialization overhead, and per-request instruction counts. |
| [Language bindings](bindings/README.md) | Embedded JVM (Jena), Python, and Node.js API comparisons. |
| [Natural-language questions](natural-language/README.md) | Offline schema grounding, model-assisted SPARQL generation, and GraphRAG answer quality. |
| [Web UI at scale](web-ui-scale/README.md) | Browser benchmarks for Workbench trees, individuals paging, and Explore graphs. |
| [Recovery and startup](recovery/README.md) | Catalog restore, application replays, embedded and HTTP startup, and ontology previews. |

## Evidence and generated reports

- **Manual reports:** `RESULTS.md` pages retain original statistics, footnotes, and timing contracts unless marked generated. Claims lacking revision, host, durability, or answer checks need a fresh run.
- **Run catalogs:** immutable `RUNS.json` catalogs index raw runs by the SHA-256 of the record bytes. Legacy records stay in place, and new runs live under `<workload>/runs/<run-id>/record.json`.
- **Generated reports:** [synthetic record tables](synthetic/RECORDS.md) and charts cite explicit hashes and carried-over numbers in [report.json](synthetic/report.json) without replacing manual reports.

Run `python3 scripts/bench-docs.py --check` to verify catalog hashes and generated output.
