---
description: Published full-text SPARQL query and text index cost results for Sparkles.
---

# Full-text search results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup](../reference/README.md)

## Comparison summary

Seven queries test how term frequency and result size affect search time.
Sparkles leads Fuseki across all seven queries at 1.05M and 10.5M triples, leads QLever on six of seven queries at 1.05M (QLever returns unhighlighted text for `highlight`), and leads QLever on `rare-top10`, `common-top10`, `conjunction` and `stemmed` at 10.5M while tying QLever on `text-join` within 3%.

## Full-text search

HTTP TSV means ± σ in ms under the [reference setup](../reference/README.md#setup)
(see [Run environment](#run-environment)).
Sparkles and Fuseki index three predicates while QLever indexes all literals and returns
unhighlighted text for `highlight`. `common-top10` and `highlight` verify counts only.

| query | sparkles 1.05M | jena-fuseki 1.05M | qlever 1.05M | sparkles 10.5M | jena-fuseki 10.5M | qlever 10.5M |
|---|---:|---:|---:|---:|---:|---:|
| rare-top10 | **4.2 ± 0.0** | 13.1 ± 1.0 | 6.8 ± 0.4 | **5.2 ± 0.4** | 15.0 ± 1.9 | 7.8 ± 0.5 |
| common-top10 | **4.5 ± 0.1** | 11.1 ± 1.2 | 7.4 ± 0.6 | **7.0 ± 0.2** | 14.9 ± 2.8 | 17.5 ± 2.7 |
| common-count | **5.4 ± 0.5** | 54.7 ± 3.2 | 7.2 ± 0.5 | 33.1 ± 0.5 | 406.9 ± 4.3 | **13.5 ± 1.1** |
| text-join | **6.3 ± 0.1** | 70.7 ± 5.2 | 11.9 ± 1.2 | 48.0 ± 0.7 | 585.4 ± 5.1 | **46.6 ± 7.6** |
| conjunction | **4.4 ± 0.1** | 15.0 ± 1.8 | 7.2 ± 0.3 | **10.7 ± 0.3** | 80.7 ± 0.8 | 14.3 ± 1.0 |
| highlight | 16.7 ± 1.8 | 103.7 ± 10.1 | **15.0 ± 1.9** | 124.0 ± 0.4 | 841.8 ± 46.2 | **94.8 ± 6.5** |
| stemmed | **4.2 ± 0.2** | 11.1 ± 1.3 | 6.2 ± 0.3 | **5.5 ± 0.2** | 53.5 ± 0.9 | 18.6 ± 2.6 |

Index build times and disk sizes appear in [Index builds](../loading/RESULTS.md#index-builds).

### Full-text index and observability, 10.5M triples

The full-text index commits staged documents on text queries, every ~1 s or at ~16,000
changes, syncing at most once per second with WAL replay on crash so writes do not block.
Default access logging and Prometheus metrics left the 28-query sum unchanged (1,027 ms vs
1,031 ms with `--no-access-log --no-metrics`) and measured 225 vs 239 star joins/s under
16 clients in a single pair of runs.

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| Full-text 1.05M and 10.5M Sparkles refresh | `forge` (Intel Core i5-13500, Linux `7.3.3`, quiet single-job) | Sparkles `27b2cd3aaa2c44c412de06d94f51e8ede3aa3305` (SHA-256 `891de77f9dbc8f44775d99195c8eb906120bbc143e510f9072b9091202eb8298`) | [1.05m-record.json](runs/2026-12-28-forge-27b2cd3/1.05m-record.json), [10.5m-record.json](runs/2026-12-28-forge-27b2cd3/10.5m-record.json) |
| Full-text 1.05M peer baselines | `forge` (12 GiB limit, clients pinned to CPU 11) | Sparkles `6699f27d` (2026-10-23); peer engines 2026-10-20 | [2026-10-23-text-1.05m-forge.json](../2026-10-23-text-1.05m-forge.json) |
| Full-text 10.5M peer baselines | `forge` (without CPU/cgroup isolation) | 2026-10-03 to 2026-10-09 | Summary table above |
