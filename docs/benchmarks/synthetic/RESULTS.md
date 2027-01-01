---
description: Published Sparkles results on the 28-query synthetic SPARQL suite over generated people, organisations and documents.
---

# Synthetic suite results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup](../reference/README.md)

## Summary

These 28 queries cover scans, counts, joins, OPTIONAL, paths, subqueries, grouping,
sorting, expressions and lookups over generated data at 1.05M and 10.5M triples. Medians
cover queries each engine completes.

| | 1.05M triples | 10.5M triples |
|---|---|---|
| Bulk load | **0.50 s** (QLever 1.36, Fluree 1.38, Oxigraph 4.42, TDB2 4.80) | **3.00 s** (QLever 9.35, Fluree 10.20, Oxigraph 18.22, TDB2 45.70) |
| Lowest native endpoint mean | 27 of 28 queries (Fluree leads `star-lookup` 3.7 vs 3.9 ms, within 6%) | 28 of 28 queries |
| Clear losses | none | none |
| Ties within 10% | Fluree on `count-all`, `distinct-obj`, `star-lookup` and `employee-docs`, Oxigraph on `path-plus` | Fluree on `count-all` and `distinct-obj`, Oxigraph on `path-plus` and `values-star` |
| Against QLever | Faster on 28 of 28, median 2.9× | Faster on 28 of 28, median 5.8× |
| Against Fluree | Lower or tied native endpoint mean on 28 of 28; encoding differs | 13 of 27 timings have checked answers. `count-all` and `distinct-obj` are within 10%. |
| Against Fuseki | Faster on all 28 completed | Faster on all 28 completed |
| Against Oxigraph | Faster on all 28, median 32× | Faster on all 28, median 152× |
| Throughput, 16 clients | **1,188 q/s** (QLever 475, Fluree 241, Fuseki 114, Oxigraph 25) | **222 q/s** (QLever 90, Fluree 22, Fuseki 12, Oxigraph 1.7) |
| Server RSS after the run | 448 MiB (**QLever 310**, Oxigraph 1,231, Fuseki 1,882, Fluree 3,077) | **697 MiB** (QLever 795, Oxigraph 2,074, Fluree 2,357, Fuseki 4,923) |
| Server RSS less the block cache | 389 MiB | 409 MiB |

## Synthetic suite

Times use the [reference setup](../reference/README.md#setup) ($\text{mean} \pm \sigma$ in ms, including
~3.5 ms `curl` overhead, Fluree plain TSV not format-matched). Bold marks the lowest mean.
Recovered Jena `knows-reach` cells use a 256 MiB JVM stack instead of Fuseki's default
(which throws `StackOverflowError`), and Fluree's 10.5M `count-all` uses an isolated
server, both verified by source reconstruction ([receipt](runs/2026-10-25-error-recovery-forge/validation.json)).
See [Run environment](#run-environment) for revisions and records.

### Synthetic suite at 1.05M triples

| query | sparkles (ms) | jena-fuseki (ms) | qlever (ms) | fluree (ms) | oxigraph (ms) |
|---|---:|---:|---:|---:|---:|
| count-all | **3.4 ± 0.1** | 170.1 ± 28.1 | 12.0 ± 1.0 ‡ | 3.6 ± 0.3 | 256.4 ± 3.1 |
| types-grouped | **3.5 ± 0.1** | 79.3 ± 6.7 | 5.4 ± 0.1 ‡ | 18.0 ± 1.9 | 43.5 ± 2.2 |
| star-join | **8.3 ± 3.8** | 30.9 ± 1.4 | 32.9 ± 5.5 ‡ | 18.3 ± 0.3 | 400.6 ± 18.5 |
| two-hop-count | **4.8 ± 0.1** | 386.8 ± 0.5 | 21.6 ± 2.9 ‡ | 7.0 ± 0.2 | 836.2 ± 6.5 |
| range-topk | **4.6 ± 0.1** ‡ | 95.2 ± 1.8 | 6.2 ± 0.2 | 20.0 ± 1.0 | 59.9 ± 3.0 |
| optional-count | **3.8 ± 0.2** | 81.7 ± 2.6 | 10.0 ± 0.5 ‡ | 13.8 ± 0.1 | 105.5 ± 8.6 |
| contains | **4.1 ± 0.1** | 42.7 ± 1.8 | 74.1 ± 3.4 ‡ | 8.7 ± 0.3 | 143.9 ± 3.6 |
| group-avg | **7.3 ± 0.1** | 210.1 ± 2.7 ‡ | 16.3 ± 1.6 ‡ | 56.1 ± 1.4 ‡ | 314.9 ± 5.6 |
| path-plus | **3.5 ± 0.2** | 6.3 ± 0.7 | 6.3 ± 0.3 ‡ | 7.3 ± 0.2 | 3.7 ± 0.3 |
| distinct-obj | **3.4 ± 0.1** | 92.1 ± 2.0 | 17.6 ± 2.6 ‡ | 3.6 ± 0.1 | 70.2 ± 1.5 |
| export-500k | **25.1 ± 5.4** | 500.5 ± 16.8 | 792.4 ± 17.1 | 219.9 ± 13.8 | 1738.4 ± 26.6 |
| predicate-counts | **3.5 ± 0.2** | 336.0 ± 2.8 | 15.1 ± 0.6 ‡ | 65.5 ± 0.6 | 288.5 ± 3.4 |
| order-by-full | **19.8 ± 6.0** | 540.2 ± 5.4 | 141.2 ± 3.1 | 105.4 ± 0.5 | 3852.4 ± 59.5 |
| optional-chain | **8.7 ± 0.2** | 228.3 ± 1.7 | 67.0 ± 6.7 | 1773.6 ± 88.9 | 358.6 ± 7.4 |
| minus | **3.9 ± 0.2** | 41.4 ± 1.3 | 7.2 ± 0.2 ‡ | 9.9 ± 0.3 | 32.6 ± 1.9 |
| not-exists | **3.8 ± 0.2** | 57.8 ± 1.0 | 7.2 ± 0.4 ‡ | 16.7 ± 0.9 | 113.9 ± 8.8 |
| exists-join | **4.9 ± 0.1** | 152.0 ± 1.0 | 9.9 ± 0.3 ‡ | 30.5 ± 6.3 | 1451.6 ± 21.6 |
| subquery-agg | **3.7 ± 0.1** | 52.3 ± 1.3 | 4.9 ± 0.1 ‡ | 25.7 ± 16.5 | 27.7 ± 4.4 |
| regex-iri | **4.3 ± 0.2** | 56.6 ± 2.0 | 72.8 ± 3.8 ‡ | 77.5 ± 0.7 | 171.7 ± 7.3 |
| knows-reach | **14.7 ± 0.1** | 364.1 ± 35.9 | 60.5 ± 6.1 ‡ | 58.2 ± 0.4 | 346.5 ± 4.0 |
| distinct-join | **5.7 ± 0.5** | 423.4 ± 1.4 | 25.9 ± 4.7 | 90.8 ± 3.5 | 679.6 ± 14.0 |
| lang-filter | **4.0 ± 0.2** | 32.3 ± 1.5 | 44.1 ± 3.8 ‡ | 6.3 ± 0.2 | 81.6 ± 6.1 |
| star-lookup | 3.9 ± 0.2 ‡ | 6.0 ± 0.4 ‡ | 10.5 ± 0.5 ‡ | **3.7 ± 0.1** | 4.7 ± 0.3 |
| values-star | **3.6 ± 0.2** | 6.5 ± 0.5 | 11.1 ± 0.7 ‡ | 4.0 ± 0.1 | 4.0 ± 0.1 |
| employee-docs | **3.7 ± 0.2** | 6.6 ± 0.2 | 6.4 ± 0.2 | 3.8 ± 0.1 | 4.3 ± 0.1 |
| expr-bind-group | **4.0 ± 0.1** | 49.8 ± 2.0 ‡ | 7.4 ± 0.2 ‡ | 45.2 ± 0.2 | 42.1 ± 4.9 |
| expr-order-key | **4.9 ± 0.3** | 93.6 ± 3.1 | 13.7 ± 1.1 ‡ | 115.0 ± 1.0 | 2660.9 ± 15.5 |
| expr-agg-arg | **6.0 ± 0.2** | 172.6 ± 1.5 | 15.5 ± 2.2 ‡ | 74.3 ± 3.2 | 300.0 ± 5.6 |
| **throughput** star-join, 16 clients (queries/s) | **1188** | 114 | 475 | 241 | 25 |

### Synthetic suite at 10.5M triples

| query | sparkles (ms) | jena-fuseki (ms) | qlever (ms) | fluree (ms) | oxigraph (ms) |
|---|---:|---:|---:|---:|---:|
| count-all | **3.4 ± 0.1** | 1855.8 ± 6.6 | 51.7 ± 3.3 ‡ | 3.5 ± 0.1 | 2515.5 ± 18.0 |
| types-grouped | **3.6 ± 0.1** | 3722.1 ± 792.9 | 6.1 ± 0.3 ‡ | 110.6 ± 0.9 | 386.4 ± 7.7 |
| star-join | **25.4 ± 3.3** | 327.2 ± 136.4 | 118.5 ± 10.5 ‡ | 140.9 ± 3.3 | 4789.6 ± 32.7 |
| two-hop-count | **13.1 ± 0.7** | 3954.2 ± 30.2 | 66.9 ± 6.4 ‡ | 35.9 ± 0.2 | 8294.6 ± 71.1 |
| range-topk | **6.5 ± 0.4** | 882.2 ± 3.5 | 21.7 ± 3.5 | 153.1 ± 0.5 | 595.3 ± 6.6 |
| optional-count | **5.5 ± 0.2** | 1102.5 ± 129.9 | 46.2 ± 3.2 ‡ | 113.1 ± 0.7 | 997.2 ± 16.5 |
| contains | **5.5 ± 0.1** | 2669.0 ± 880.1 | 689.3 ± 3.6 ‡ | 18.0 ± 1.0 | 1537.5 ± 19.1 |
| group-avg | **39.9 ± 0.4** | 3759.1 ± 620.2 ‡ | 93.8 ± 8.5 ‡ | 547.9 ± 9.3 ‡ | 4223.8 ± 47.2 |
| path-plus | **3.6 ± 0.1** | 6.7 ± 0.8 | 9.9 ± 1.4 ‡ | 50.5 ± 0.8 | 3.7 ± 0.1 |
| distinct-obj | **3.4 ± 0.1** | 1387.0 ± 58.1 | 205.8 ± 4.9 ‡ | 3.7 ± 0.1 | 748.3 ± 3.4 |
| export-500k | **29.7 ± 7.3** | 535.7 ± 15.9 | 674.4 ± 5.4 | 289.5 ± 1.0 | 2113.7 ± 15.2 |
| predicate-counts | **3.6 ± 0.4** | 3203.1 ± 62.9 | 72.4 ± 2.9 ‡ | 597.2 ± 18.3 | 2821.0 ± 18.4 |
| order-by-full | **136.6 ± 30.9** | 16333.8 ± 370.2 | 1379.5 ± 9.7 | 1848.2 ± 54.3 | 55652.5 ± 120.9 |
| optional-chain | **46.8 ± 2.6** | 2906.7 ± 61.5 | 558.9 ± 9.4 | error | 4917.9 ± 21.7 |
| minus | **6.6 ± 0.4** | 543.8 ± 24.4 | 19.4 ± 1.9 ‡ | 52.1 ± 2.5 § | 354.0 ± 2.4 |
| not-exists | **6.7 ± 0.2** | 569.5 ± 150.3 | 25.7 ± 2.9 ‡ | 147.5 ± 1.4 § | 1042.3 ± 13.1 |
| exists-join | **14.2 ± 2.0** | 1582.9 ± 26.2 | 61.6 ± 3.6 ‡ | 263.2 ± 4.7 § | 122805.6 ± 269.9 |
| subquery-agg | **5.2 ± 0.2** | 593.1 ± 9.4 | 14.8 ± 0.7 ‡ | 140.4 ± 3.0 § | 182.8 ± 1.6 |
| regex-iri | **7.4 ± 0.3** | 4029.7 ± 119.8 | 660.3 ± 4.9 ‡ | 742.4 ± 2.4 § | 2701.9 ± 8.4 |
| knows-reach | **139.2 ± 1.3** | 6287.4 ± 267.0 | 1142.2 ± 44.2 ‡ | 639.3 ± 6.4 § | 4952.2 ± 27.4 |
| distinct-join | **21.1 ± 0.9** | 4415.9 ± 9.7 | 155.2 ± 6.6 | 1196.9 ± 10.2 § | 6666.6 ± 25.4 |
| lang-filter | **5.8 ± 0.1** | 1683.5 ± 1324.2 | 385.8 ± 1.9 ‡ | 29.3 ± 0.5 § | 855.0 ± 10.2 |
| star-lookup | **3.8 ± 0.2** ‡ | 7.1 ± 0.7 | 24.9 ± 3.2 ‡ | 4.1 ± 0.2 § | 5.1 ± 0.2 |
| values-star | **3.8 ± 0.1** | 8.0 ± 0.5 | 10.8 ± 0.6 ‡ | 4.2 ± 0.2 § | 4.0 ± 0.2 |
| employee-docs | **3.6 ± 0.2** | 7.1 ± 0.6 | 13.6 ± 1.4 | 4.4 ± 0.1 § | 4.5 ± 0.3 |
| expr-bind-group | **6.7 ± 0.2** | 421.7 ± 13.6 ‡ | 34.2 ± 4.2 ‡ | 386.3 ± 1.7 § | 352.8 ± 4.9 |
| expr-order-key | **12.7 ± 1.4** | 877.1 ± 13.1 | 108.9 ± 2.6 ‡ | 1090.7 ± 6.6 § | 38261.1 ± 72.7 |
| expr-agg-arg | **25.3 ± 0.5** | 1805.7 ± 27.6 | 92.9 ± 9.0 ‡ | 737.6 ± 6.9 § | 4056.5 ± 46.5 |
| **throughput** star-join, 16 clients (queries/s) | **222** | 12 | 90 | 22 | 1.7 |

‡ Same values as different RDF terms (QLever `xsd:int`, Sparkles canonical `xsd:decimal`,
or `group-avg` matching to 12 digits).
§ Fluree was OOM-killed on `optional-chain` at 10.5M under the 12 GiB cap during answer
checking, leaving the 14 subsequent Fluree timings unchecked and unranked.

### Request latency without client startup

This Sparkles-only run uses a persistent client (pooled median of 40 timed requests across
two fresh server processes, including HTTP and TSV delivery) to remove `curl` startup cost.

| Query | 1.05M (ms) | 10.5M (ms) |
|---|---:|---:|
| `contains` | 0.879 | 4.853 |
| `count-all` | 0.200 | 0.200 |
| `distinct-join` | 4.251 | 43.712 |
| `distinct-obj` | 0.236 | 0.208 |
| `employee-docs` | 0.412 | 0.476 |
| `exists-join` | 2.386 | 8.996 |
| `export-500k` | 114.668 | 114.259 |
| `expr-agg-arg` | 4.194 | 43.005 |
| `expr-bind-group` | 1.484 | 5.073 |
| `expr-order-key` | 1.995 | 15.748 |
| `group-avg` | 4.484 | 49.517 |
| `knows-reach` | 11.358 | 140.175 |
| `lang-filter` | 0.822 | 3.390 |
| `minus` | 0.749 | 4.543 |
| `not-exists` | 1.894 | 9.663 |
| `optional-chain` | 10.040 | 75.501 |
| `optional-count` | 0.827 | 6.862 |
| `order-by-full` | 36.660 | 405.727 |
| `path-plus` | 0.219 | 0.204 |
| `predicate-counts` | 0.232 | 0.230 |
| `range-topk` | 3.346 | 9.093 |
| `regex-iri` | 1.200 | 7.338 |
| `star-join` | 3.567 | 26.918 |
| `star-lookup` | 0.639 | 0.362 |
| `subquery-agg` | 0.880 | 0.793 |
| `two-hop-count` | 1.274 | 11.563 |
| `types-grouped` | 0.222 | 0.225 |
| `values-star` | 0.587 | 0.296 |

### Cold starts

Cold runs restart the server and evict its files from the OS page cache before each query
(median of three restarts, excluding process startup). Sparkles reaches ready in 0.09 s.
Jena with the 256 MiB stack completed cold `knows-reach` in 1,417.9 ms (1.05M) and
20,563.9 ms (10.5M) ([record](runs/2026-10-25-error-recovery-forge/validation.json)).
In the initial 28-query cold run, only Oxigraph led Sparkles on sparse lookups (superseded
by the first-request run below). See [Cold against Fluree at 1.05M](#cold-against-fluree-at-105m)
for Fluree.

| Query, cold | Faster engine | 1.05M | 10.5M |
|---|---|---|---|
| `path-plus` | Oxigraph | 2.95× (6.5 against 2.2 ms) | 2.94× (4.7 against 1.6 ms) |
| `star-lookup` | Oxigraph at 10.5M | — | 1.31× (20.1 against 15.4 ms) |
| `values-star` | Oxigraph | 1.51× (8.0 against 5.3 ms) | 1.50× (8.1 against 5.4 ms) |
| `employee-docs` | Oxigraph at 10.5M | — | 1.07× (14.7 against 13.7 ms) |

#### Cold count on a shared store

One second after readiness, `count-all` took a median of 1.258 ms on `v0.1.0`
at `2c792011d5` and 1.0245 ms on `cd7a5d64d1`. Each request counted 1,052,801
triples. Both builds met the 2.8 ms target, and neither led in every pair.

The [six pairs](runs/sha256-a388b25fe1fb720081c4c3d9d3e1bd956f05a30d33b54e78dc3fde75c35f7c39/record.json) alternate build order on the reference Core i5-13500
under a 12 GiB cap. Each HTTP request ran on a fresh server after eviction of
the store files. The medians exclude the same-binary control.

#### Cold against Fluree at 1.05M

Three alternating rounds (21 restarts per query and engine, answers identical) timed the
first request right after readiness and again after a 1 s pause. Each cell shows median
(min to max) in ms.

| Cold, ms | Sparkles | Fluree |
|---|---:|---:|
| `count-all` | **2.1** (1.5 to 2.5) | 19.2 (1.5 to 27.4) |
| `two-hop-count` | **13.0** (11.5 to 15.5) | 36.4 (21.8 to 49.5) |
| `contains` | **11.9** (10.6 to 13.2) | 29.0 (25.2 to 33.7) |
| `distinct-obj` | **1.8** (1.1 to 2.6) | 19.3 (2.0 to 27.2) |
| `employee-docs` | **7.4** (5.7 to 8.3) | 29.5 (14.2 to 36.5) |
| `star-lookup` | **10.1** (6.6 to 11.0) | 44.8 (35.7 to 54.4) |
| `values-star` | **5.2** (3.4 to 6.0) | 36.5 (27.0 to 44.4) |
| `path-plus` | **2.5** (1.5 to 3.2) | 29.1 (22.9 to 36.7) |

| Cold after a 1 s pause, ms | Sparkles | Fluree |
|---|---:|---:|
| `count-all` | 10.1 (9.2 to 11.4) | **2.8** (1.1 to 3.3) |
| `two-hop-count` | **22.9** (14.7 to 25.1) | 43.7 (34.1 to 52.8) |
| `contains` | **22.3** (20.2 to 25.0) | 34.3 (26.6 to 37.6) |
| `distinct-obj` | **9.9** (8.7 to 10.9) | 10.8 (2.3 to 12.6) |
| `employee-docs` | **17.7** (16.4 to 19.4) | 29.3 (16.6 to 36.1) |
| `star-lookup` | **20.7** (19.0 to 23.5) | 54.2 (45.0 to 73.7) |
| `values-star` | **14.7** (7.5 to 16.5) | 45.9 (36.7 to 58.9) |
| `path-plus` | **11.0** (9.2 to 12.1) | 36.4 (32.4 to 41.5) |

Right after restart, Fluree reports ready in 0.02 s vs Sparkles' 0.09 s, pushing
initialization into its first request. After a 0.2–3 s pause, every Sparkles query adds
8–11 ms on a single vocabulary page read (consistent with NVMe low-power wake latency),
putting Fluree ahead on `count-all` and within 10% on `distinct-obj`.

Turning off Sparkles' random-access I/O hints (`SPARKLES_IO_HINTS=off`) and sparse
vocabulary index (`vocab.idx`, 66 KB at 10.5M and 8.4 MB at 1.01B) slows both sparse
lookups and dense scans (medians of 14 samples at 1.01B and 3 at 10.5M,
[cold-read study](../../specs/X07-cold-sparse-reads.md#remaining-cold-gaps)):

| Cold, median, ms | Both off | Both on (default) |
|---|---:|---:|
| 10.5M `star-lookup` | 69.3 | **46.7** |
| 10.5M `star-join` | 99.9 | **93.3** |
| 10.5M `contains` | 82.4 | **33.5** |
| 10.5M `regex-iri` | 55.2 | **31.3** |
| 10.5M `lang-filter` | 36.1 | **27.9** |
| 1.01B `entity-facts-1` | 84.1 | **8.7** |
| 1.01B `entity-summary-1` | 67.9 | **7.3** |
| 1.01B `label-regex` | 137.1 | **39.4** |
| 1.01B `abstract-contains` | 846 | **523** |
| 1.01B `export-1m` | 22,108 | **1,293** |

Pre-warming executable code pages on startup (adding ~100 MB of shared file pages) closed
the earlier five cold losses against Oxigraph in two five-restart rounds
([first-request study](../../specs/X07-cold-sparse-reads.md#first-request-after-a-start)):

| Cold, `bench.sh`, median of 10, ms | Oxigraph 1.05M | Sparkles 1.05M | Oxigraph 10.5M | Sparkles 10.5M |
|---|---:|---:|---:|---:|
| `star-lookup` | 20.26 | **10.69** | 20.02 | **9.15** |
| `values-star` | 7.52 | **4.68** | 6.94 | **3.95** |
| `employee-docs` | 19.16 | **7.99** | 18.37 | **8.73** |
| `path-plus` | 2.54 | **2.49** | 2.25 | **1.80** |
| `star-join` | 1,189.0 | **19.0** | 12,466.8 | **78.6** |

`serve --prewarm` replays recorded pages in the background without delaying the 52 ms
time-to-ready:

| Cold, forge, median ms | 1.05M off | 1.05M on | Prewarm read | 10.5M off | 10.5M on | Prewarm read |
|---|---:|---:|---:|---:|---:|---:|
| `star-lookup` | 12.7 | **3.5** | 18.8 | 11.4 | **3.3** | 15.3 |
| `values-star` | 7.2 | **3.9** | 5.7 | 7.3 | **3.7** | 5.7 |
| `employee-docs` | 9.2 | **3.6** | 9.2 | 10.5 | **3.2** | 12.3 |
| `path-plus` | 3.7 | **3.5** | 2.7 | 3.4 | **3.3** | 2.8 |
| `star-join` | 21.5 | **11.4** | 18.5 | 77.9 | **33.4** | 71.1 |

## Separate Wally optional-chain profile

On Wally (26 GiB cap, Jena 16 GiB heap and 256 MiB stack, QLever 20 GiB budget), all five
engines matched an independent 300,191-row source oracle on 10.5M `optional-chain`. Fluree
peaked at 12,067 MiB on its first answer and OOM-killed under repeated warm requests, so
it has no warm mean. These results remain separate from Forge.

| Engine | Native request mean ± σ ms | Answer and timing disposition |
|---|---:|---|
| Sparkles `6b7f32ce` | **90.3 ± 2.9** | Complete source-oracle match. |
| Jena | 2878.8 ± 26.5 | Complete source-oracle match. |
| QLever | 583.2 ± 14.5 | Complete source-oracle match. |
| Fluree | unavailable | One complete correct answer succeeds. Repeated warm requests exceed the 26 GiB memory-cgroup cap. |
| Oxigraph | 5448.8 ± 30.7 | Complete source-oracle match. |

## Eager-against-cursor matrix

This [rewrite gate](../../BENCHMARKING.md#the-eager-against-cursor-matrix) baseline
compares `execution=eager` and `execution=streaming` across 31 queries at 1.05M and 10.5M
triples (1 and 12 Rayon threads). All cells returned identical answers (distinct input-row
count for `export-500k`). Columns show eager median wall time (ms) and streaming/eager
ratio (above 1 means streaming was slower).

| Query | 1.05M, 12 threads | ratio | 1.05M, 1 thread | ratio | 10.5M, 12 threads | ratio | 10.5M, 1 thread | ratio |
|---|--:|--:|--:|--:|--:|--:|--:|--:|
| class-predicate-list | 1.67 | 1.18 | 2.79 | 1.00 | 11.3 | 1.05 | 11.3 | 1.04 |
| class-predicates | 1.69 | 1.17 | 2.80 | 1.00 | 11.3 | 1.06 | 11.3 | 1.04 |
| contains | 1.44 | 1.10 | 3.60 | 1.02 | 4.79 | 1.08 | 25.0 | 1.01 |
| count-all | 0.483 | 1.60 | 1.15 | 1.71 | 0.469 | 1.60 | 1.89 | 0.86 |
| distinct-join | 4.85 | 1.17 | 5.05 | 1.10 | 44.6 | 1.01 | 44.5 | 1.04 |
| distinct-obj | 0.496 | 1.54 | 1.89 | 1.04 | 0.476 | 1.58 | 1.92 | 1.01 |
| employee-docs | 0.658 | 1.38 | 1.98 | 1.00 | 0.695 | 1.43 | 1.98 | 1.00 |
| exists-join | 1.84 | 1.16 | 2.80 | 1.00 | 9.95 | 1.01 | 9.92 | 1.00 |
| export-500k | 247 | 1.21 | 265 | 1.40 | 254 | 1.16 | 272 | 1.36 |
| expr-agg-arg | 3.83 | 0.79 | 3.86 | 0.83 | 29.5 | 0.83 | 30.7 | 0.78 |
| expr-bind-group | 1.47 | 0.92 | 1.97 | 1.00 | 5.54 | 0.82 | 6.83 | 0.67 |
| expr-order-key | 2.03 | 1.07 | 2.80 | 1.00 | 12.1 | 0.98 | 13.9 | 0.83 |
| group-avg | 5.19 | 0.91 | 5.85 | 0.82 | 49.6 | 0.84 | 48.8 | 0.84 |
| knows-reach | 12.9 | 0.98 | 12.8 | 0.99 | 142 | 0.99 | 140 | 0.99 |
| lang-filter | 1.36 | 1.18 | 2.80 | 1.00 | 3.61 | 1.09 | 17.1 | 1.00 |
| minus | 0.978 | 1.18 | 1.97 | 1.00 | 4.08 | 0.88 | 4.49 | 0.82 |
| not-exists | 1.54 | 1.11 | 1.97 | 1.00 | 10.6 | 0.95 | 10.7 | 0.92 |
| optional-chain | 14.8 | 1.27 | 15.1 | 1.46 | 140 | 1.21 | 145 | 1.51 |
| optional-count | 1.24 | 1.15 | 1.97 | 1.00 | 6.22 | 1.00 | 6.58 | 0.95 |
| order-by-full | 48.8 | 1.17 | 85.5 | 1.19 | 518 | 1.08 | 1,036 | 1.08 |
| path-plus | 0.509 | 1.61 | 1.96 | 0.70 | 0.482 | 1.65 | 1.97 | 1.00 |
| predicate-counts | 0.48 | 1.77 | 1.30 | 1.52 | 0.494 | 1.63 | 1.97 | 1.01 |
| predicate-subjects | 0.465 | 1.80 | 1.97 | 0.83 | 0.467 | 1.70 | 1.94 | 1.02 |
| range-topk | 1.51 | 1.08 | 1.97 | 1.00 | 3.15 | 1.10 | 7.17 | 0.89 |
| regex-iri | 1.65 | 1.23 | 4.74 | 1.04 | 6.74 | 1.08 | 37.2 | 1.02 |
| star-join | 4.96 | 1.34 | 5.00 | 1.28 | 33.6 | 1.30 | 36.1 | 1.44 |
| star-lookup | 0.818 | 1.33 | 1.98 | 1.00 | 0.781 | 1.32 | 1.98 | 1.00 |
| subquery-agg | 0.84 | 1.27 | 1.97 | 1.00 | 1.46 | 1.35 | 2.84 | 1.02 |
| two-hop-count | 2.03 | 1.17 | 3.85 | 1.01 | 12.4 | 1.01 | 29.0 | 1.00 |
| types-grouped | 0.558 | 1.47 | 1.96 | 1.01 | 0.571 | 1.41 | 1.95 | 1.01 |
| values-star | 0.676 | 1.40 | 1.98 | 1.00 | 0.663 | 1.34 | 1.98 | 1.00 |
| **geometric mean** | | 1.23 | | 1.04 | | 1.15 | | **0.99** |

Server execution times are nearly identical across modes (geometric mean ratio 0.94–1.02).
On 12 threads, streaming adds ~0.3 ms of response-hand-off wall time on sub-millisecond
queries and 8–51% on large row exports (`export-500k`, `optional-chain`, `star-join`,
`order-by-full`), while running faster on grouped aggregates and 10.5M `minus`/`not-exists`.
One-thread short-query ratios reflect a ~2 ms client wall floor rather than executor cost.

## Pre-Wave D quiet Intel baseline

The archived Step 4 records under
[step4-baseline-b6365e2e8](records/step4-baseline-b6365e2e8/README.md) qualify
`forge` and `atlas` separately. Timings are never pooled or compared across
hosts.

### Quiet forge executor matrix

On `forge` (Intel Core i5-13500, kernel `7.3.3`), commit `b6365e2e8` ran the 31-query
eager-against-streaming matrix at 1.05M and 10.5M triples (1 and 12 Rayon threads, two
A,B,B,A rounds, 3 warm-up and 10 timed requests per server). All 248 answer checks
matched.

| Cell | Queries | Streaming / eager geometric mean | Raw record |
|---|---:|---:|---|
| 1.05M triples, 1 thread | 31 | 1.042 | [forge-executors-summary.md](records/step4-baseline-b6365e2e8/forge-executors-summary.md) |
| 1.05M triples, 12 threads | 31 | 1.049 | [forge-executors-summary.md](records/step4-baseline-b6365e2e8/forge-executors-summary.md) |
| 10.5M triples, 1 thread | 31 | 1.027 | [forge-executors-summary.md](records/step4-baseline-b6365e2e8/forge-executors-summary.md) |
| 10.5M triples, 12 threads | 31 | 1.033 | [forge-executors-summary.md](records/step4-baseline-b6365e2e8/forge-executors-summary.md) |

At 12 threads, streaming leads on large row transfers and joins such as
`export-500k` at 0.528 and 0.507, `optional-count` at 0.774 and 0.433,
`optional-chain` at 0.702 and 0.726, `order-by-full` at 0.762 and 0.789, and
`star-join` at 0.870 and 0.836 across the 1.05M and 10.5M scales. Short
sub-millisecond queries carry response-hand-off wall overhead, and `group-avg`
runs slower in streaming at 1.350 and 1.697. The full per-query table, manifest
and check fingerprints live in
[forge-executors-summary.md](records/step4-baseline-b6365e2e8/forge-executors-summary.md)
and
[forge-executors-record.json](records/step4-baseline-b6365e2e8/forge-executors-record.json).

### Quiet forge matched two-revision query gate

On `forge` (same setup, 0.00% CPU steal), a four-arm gate compared `55cfccef0`
(`base-eager`, `base-streaming`) against `b6365e2e8` (`tip-default`, `tip-streaming`)
across 31 queries at 1.05M triples (1 and 12 threads, two rounds `A,B,C,D,D,C,B,A` and
`B,A,D,C,C,D,A,B`, 3 warm-up and 10 timed requests). All 124 answer checks passed (0
failed, 0 missing, 0 changed fingerprints).

| Cell | Queries | `tip-streaming` / `base-streaming` exec geomean | `tip-streaming` / `base-streaming` wall geomean | `>= 0.3 ms` exec regressions | Sub-0.02 ms metadata exec delta | Raw record |
|---|---:|---:|---:|---:|---|---|
| 1.05M triples, 1 thread | 31 | 0.974 | 1.006 | 0 | -1.9 to +0.1 µs | [forge-ab-55cfccef0-b6365e2e8-summary.md](records/step4-baseline-b6365e2e8/forge-ab-55cfccef0-b6365e2e8-summary.md) |
| 1.05M triples, 12 threads | 31 | 0.993 | 0.999 | 0 | -2.2 to +0.5 µs | [forge-ab-55cfccef0-b6365e2e8-summary.md](records/step4-baseline-b6365e2e8/forge-ab-55cfccef0-b6365e2e8-summary.md) |

On matched `base-streaming` vs `tip-streaming`
(`bench-gate.py compare --best-of base-streaming --arms tip-streaming`, 124
metrics compared, 18 flagged, 0 failed checks, 0 missing checks, 0 changed
fingerprints), zero queries at or above 0.3 ms execution time regressed past
the 5% gate threshold, and every sub-0.02 ms metadata query
(`class-predicate-list`, `class-predicates`, `count-all`, `distinct-obj`,
`path-plus`, `predicate-counts`, `predicate-subjects` and `types-grouped`)
stayed within the 0.5 µs Intel noise floor across both thread counts.
`knows-reach` dropped from 12.412 to 10.063 ms execution at 1 thread (0.811)
and 12.633 to 10.290 ms at 12 threads (0.815), while `order-by-full` moved from
16.198 to 16.180 ms at 1 thread and 7.239 to 6.968 ms at 12 threads. By
comparison, scoring both tip arms against the faster of `base-eager` and
`base-streaming` (`--best-of base-eager,base-streaming`, 248 metrics compared,
112 flagged, 0 failed checks, 0 missing checks, 0 changed fingerprints) yields
wall geometric means of 1.038 at 1 thread and 1.080 at 12 threads for
`tip-default` and 1.059 and 1.118 for `tip-streaming`, where cross-mode flags
reflect the existing eager-against-streaming difference on sub-millisecond wall
times and `group-avg` (3.351 vs 4.769 ms at 1 thread and 3.308 vs 4.243 ms at
12 threads) rather than a revision slowdown.

The 18 matched `base-streaming` vs `tip-streaming` flags comprise 13 sub-0.3 ms execution
flags (0% short-query threshold) and 5 wall-time flags (`>= 0.3 ms`):

- 1T sub-0.3 ms exec (3): `count-all`, `not-exists`, `subquery-agg` (all qualified below).
- 12T sub-0.3 ms exec (10): `class-predicate-list`, `class-predicates`, `count-all`,
  `distinct-obj`, `minus`, `not-exists`, `optional-count`, `predicate-counts`,
  `star-lookup`, `subquery-agg` (including `subquery-agg` 1.090 / +13.6 µs, `not-exists`
  1.012 / +3.2 µs).
- 1T wall (2): `exists-join` (2.457 to 2.808 ms, 1.143; flat `execMs` 0.766 to 0.772 ms;
  `base-streaming` is the low outlier beside `base-eager` 2.795 and `tip-default` 2.806)
  and `expr-agg-arg` (3.268 to 3.812 ms, 1.166; flat `execMs` 1.926 to 1.934 ms;
  `tip-streaming` is the client-side outlier beside `base-eager` 3.397 and `tip-default`
  3.226).
- 12T wall (3): `count-all` (1.127), `subquery-agg` (1.080), `class-predicates` (1.067).

All 10 sub-0.3 ms 1T queries are qualified below; the 10 12T exec cells and 3 12T wall
flags are pending 12T confirmation in
[item 1754](../../ROADMAP-DETAILS.md#query-costs-in-item-1754). Full tables and 124
fingerprints live in
[forge-ab-55cfccef0-b6365e2e8-summary.md](records/step4-baseline-b6365e2e8/forge-ab-55cfccef0-b6365e2e8-summary.md)
and
[forge-ab-55cfccef0-b6365e2e8-record.json](records/step4-baseline-b6365e2e8/forge-ab-55cfccef0-b6365e2e8-record.json).

#### Quiet forge position-corrected sub-0.3 ms latency gate

On `forge`, `scripts/x08-gates/latency.sh` (`RAYON_THREADS=1`) compared
`55cfccef0` against `b6365e2e8` in streaming mode on a shared store
(`SHARE_STORE=1`) across opposite-order `tip-second` and `tip-first` runs plus
a `same`-build control, with 20 rounds and 300 timed requests per query. Nine
queries ran in the first invocation (`forge-x08-sub03-gate.log`) and
`not-exists` ran in a matching follow-up invocation
(`forge-x08-not-exists-gate.log`), qualifying all ten sub-0.3 ms queries at
`RAYON_THREADS=1`. All answers agreed and all ten queries passed (`the latency
gate passes` in both logs).

| Query | Base (ms) | Tip / base | 95% interval | Added (µs) | Same-build ratio | Gate |
|---|---:|---:|---|---:|---:|---|
| `class-predicate-list` | 0.0040 | **0.9810** | 0.9608–0.9920 | -0.08 | 0.9674 | pass |
| `class-predicates` | 0.0059 | 0.9939 | 0.9802–1.0015 | -0.04 | 0.9994 | pass |
| `count-all` | 0.0057 | 1.0097 | 0.9967–1.0195 | +0.06 | 1.0161 | pass |
| `distinct-obj` | 0.0048 | **0.9650** | 0.9537–0.9762 | -0.17 | 1.0354 | pass |
| `minus` | 0.2362 | 1.0008 | 0.9994–1.0025 | +0.20 | 1.0006 | pass |
| `not-exists` | 0.2549 | **0.9976** | 0.9965–0.9986 | -0.61 | 0.9990 | pass |
| `optional-count` | 0.1311 | 1.0010 | 0.9990–1.0026 | +0.13 | 1.0022 | pass |
| `predicate-counts` | 0.0057 | 0.9998 | 0.9855–1.0107 | -0.00 | 1.0166 | pass |
| `star-lookup` | 0.0697 | **0.9874** | 0.9797–0.9935 | -0.88 | 0.9975 | pass |
| `subquery-agg` | 0.1606 | 1.0072 | 1.0025–1.0139 | +1.16 | 0.9998 | pass |

Nine of the ten queries are faster or within the 0.5 µs Intel noise floor at
`RAYON_THREADS=1`. `subquery-agg` passes the 2% gate as the sole small real
cost above 0.5 µs (+0.72%, +1.16 µs, 95% interval 1.0025–1.0139), recorded on
its own `forge` line in
[item 1754](../../ROADMAP-DETAILS.md#query-costs-in-item-1754) alongside the
pending 12-thread sub-0.3 ms cells. Raw gate outputs and build provenance live
in
[forge-x08-sub03-gate.log](records/step4-baseline-b6365e2e8/forge-x08-sub03-gate.log),
[forge-x08-sub03-runs-manifest.txt](records/step4-baseline-b6365e2e8/forge-x08-sub03-runs-manifest.txt),
[forge-x08-not-exists-gate.log](records/step4-baseline-b6365e2e8/forge-x08-not-exists-gate.log)
and
[forge-x08-not-exists-runs-manifest.txt](records/step4-baseline-b6365e2e8/forge-x08-not-exists-runs-manifest.txt).

### Quiet atlas instruction counts and external sort timings

On `atlas`, a 13th Gen Intel Core i5-13500 running kernel `7.3.3` with the
server pinned to CPU 2, the client pinned to CPU 3, `RAYON_NUM_THREADS=1` and
spinners enabled, six A,B,B,A rounds compared `55cfccef0` as A against
`b6365e2e8` as B. The unbounded screen ran 5 warm-up and 30 counted requests
per query and process, and the 2 MiB spilled external sort screen ran 5 warm-up
and 15 counted requests per query and process.

| Query | Mode | A instr/req | B instr/req | B/A | 95% interval | CPU-time B/A |
|---|---|---:|---:|---:|---|---:|
| `order-by-expr-spill` (2 MiB spill) | streaming | 2.979G | **2.973G** | **0.9982** | 0.9981–0.9983 | 1.016 |
| `order-by-few-keys` (2 MiB spill) | streaming | 3.955G | **3.581G** | **0.9054** | 0.9053–0.9054 | **0.876** |
| `order-by-many-keys` (2 MiB spill) | streaming | 2.392G | **1.764G** | **0.7372** | 0.7371–0.7373 | **0.715** |
| `knows-reach` (unbounded) | auto | 90.295M | **63.125M** | **0.6991** | 0.6990–0.6991 | **0.782** |
| `knows-reach` (unbounded) | streaming | 90.303M | **63.145M** | **0.6993** | 0.6992–0.6993 | **0.786** |

Across `55cfccef0..b6365e2e8` under the 2 MiB spill cap, `order-by-few-keys`
drops 9.5% in instructions and 12.4% in CPU time, `order-by-many-keys` drops
26.3% in instructions and 28.5% in CPU time, and `order-by-expr-spill` stays
within the instruction noise floor at 0.9982. This qualifies the spilled
`ORDER BY` workload, including few distinct dictionary keys, on quiet `atlas`.

On the paired unbounded screen across `55cfccef0..b6365e2e8`, `knows-reach`
drops 30.1% in instructions and 21.8% in auto CPU time or 21.4% in streaming
CPU time. Unbounded `expr-order-key`, `group-avg`, `range-topk`,
`two-hop-count`, auto `distinct-join` and auto `distinct-obj` stay within the
instruction noise floor. Seven query-mode pairs across four queries flag higher
across the combined range: `order-by-full` rises 2.22% in auto and 2.21% in
streaming instructions with 1.060 CPU time, `star-join` rises 1.27% in auto and
1.33% in streaming instructions with 1.008 and 1.021 CPU time, `optional-chain`
rises 0.95% in auto and 0.94% in streaming instructions with 1.068 and 1.064
CPU time, and streaming `distinct-join` rises 0.23% in instructions with 1.014
CPU time. Streaming `distinct-obj` has ratio 0.9934 with a 95% interval of
0.9801–1.0028 spanning 1.0, so it flags for its wide interval rather than a
measured drop.

A three-pair isolating bisect on quiet `atlas` (four A,B,B,A rounds, 5 warm-up
and 20 counted requests per query and process over `distinct-join`,
`optional-chain`, `order-by-full` and `star-join` in `auto` and `streaming`
modes) separated the Step 4 range into Batch 20B, Batch 20A (item 1193) and
post-Batch 20A.

| Bisect pair | Scope | Flagged | `order-by-full` B/A (auto / streaming) | `distinct-join` B/A (auto / streaming) | Raw record |
|---|---|---|---:|---:|---|
| `55cfccef0` vs `b802e9941` | Batch 20B (`Vocab::decode_block_with` in `d9aa59fdc` leading candidate) | 7 of 8 (`flagged`) | 1.0223 / 1.0224 | 1.0021 / 1.0029 | [atlas-bisect-1-batch20b-summary.md](records/step4-baseline-b6365e2e8/atlas-bisect-1-batch20b-summary.md) |
| `b802e9941` vs `3d6b3da29` | Batch 20A (item 1193) | 0 of 8 (`clean`) | 0.9997 / 0.9996 | 1.0000 / 0.9991 | [atlas-bisect-2-batch20a-1193-summary.md](records/step4-baseline-b6365e2e8/atlas-bisect-2-batch20a-1193-summary.md) |
| `3d6b3da29` vs `b6365e2e8` | Post-Batch 20A | 0 of 8 (`clean`) | 1.0000 / 1.0000 | 1.0000 / 1.0001 | [atlas-bisect-3-post-20a-summary.md](records/step4-baseline-b6365e2e8/atlas-bisect-3-post-20a-summary.md) |

The bisect isolates all four flagged unbounded queries to Batch 20B
(`55cfccef0..b802e9941`, with `Vocab::decode_block_with` in `d9aa59fdc` as the
leading candidate, tracked under item 1754) and reports zero flags within the
instruction noise floor (`0 of 8 flagged`, `verdict: clean`) for both item 1193
(`b802e9941..3d6b3da29`) and post-Batch 20A (`3d6b3da29..b6365e2e8`).

An isolated interleaved elapsed-time A/B on quiet `atlas` comparing `b802e9941`
as A against `3d6b3da29` as B (four A,B,B,A rounds, 20 timed requests per query
and server process, user busy loops, valid with 2.8% same-binary spread and
0.00% CPU steal, identical sorted TSV answers) confirms X19 criterion 4 in
server execution and wall time: `distinct-join` runs in 1.279 to 1.276 ms
`execMs` (0.998, -0.2%, per-round B/A 1.000, 0.998, 0.995, 0.998) and 2.904 to
2.901 ms wall (0.999, per-round B/A 0.995, 0.998, 1.001, 1.001),
`order-by-full` runs in 15.928 to 15.710 ms `execMs` (0.986, -1.4%, per-round
B/A 0.954, 1.012, 0.983, 0.996) and 49.240 to 49.225 ms wall (1.000, per-round
B/A 0.981, 0.998, 1.004, 1.001), and geometric means are 0.992 (-0.8%) `execMs`
and 0.999 (-0.1%) wall. Together with the
2 MiB spilled `ORDER BY` qualification and the clean instruction-count bisect,
these elapsed-time runs close item 1193 and X19 criterion 4 for the external
sort. The first recovery attempt for item 1754 (`a7de39ac7`, reverted in
`25ab01a58` and recorded in
[Performance experiments not adopted](../../PERFORMANCE-EXPERIMENTS.md#storage-and-indexes))
is archived in
[atlas-verify-1754-a7de39ac7-summary.md](records/step4-baseline-b6365e2e8/atlas-verify-1754-a7de39ac7-summary.md),
alongside the isolated elapsed-time records
[atlas-1193-elapsed-summary.md](records/step4-baseline-b6365e2e8/atlas-1193-elapsed-summary.md),
[atlas-1193-elapsed-samples.tsv](records/step4-baseline-b6365e2e8/atlas-1193-elapsed-samples.tsv)
and
[atlas-1193-elapsed-binaries.sha256](records/step4-baseline-b6365e2e8/atlas-1193-elapsed-binaries.sha256),
and the full-range tables in
[atlas-1193-unbounded-summary.md](records/step4-baseline-b6365e2e8/atlas-1193-unbounded-summary.md)
and
[atlas-1193-spilled-summary.md](records/step4-baseline-b6365e2e8/atlas-1193-spilled-summary.md).

### Quiet atlas write screen and reopen durability

On `atlas`, two A,B,B,A rounds ran 4 runs per revision (8 runs total) of 500
single-triple churn commits comparing `55cfccef0` against `0048fc62e`, with
zero write errors across all eight runs and one cold reopen check per revision
after runs 1 and 2 of the first A,B,B,A round returning exactly `1,053,001`
quads.

| Revision | Runs | Throughput range (commits/s) | Median commits/s | p50 range (ms) | Median p50 (ms) | p99 range (ms) | Cold reopen quads |
|---|---:|---|---:|---|---:|---|---:|
| `55cfccef0` | 4 | 1,421.9–1,480.7 | 1,460.5 | 0.644–0.652 | 0.648 | 1.108–1.796 | 1,053,001 (run 1) |
| `0048fc62e` | 4 | 1,382.5–1,478.4 | 1,443.1 | 0.645–0.653 | 0.651 | 0.974–1.824 | 1,053,001 (run 2) |

Throughput and p50 latency ranges overlap across the two revisions, indicating
no material serial write regression. Raw per-round lines and provenance live in
[atlas-writes-results.txt](records/step4-baseline-b6365e2e8/atlas-writes-results.txt)
and [README.md](records/step4-baseline-b6365e2e8/README.md).

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| Synthetic 1.05M and 10.5M Sparkles refresh (post-perf build; warm, cold, mixed, updates, RSS) | `forge` (Intel Core i5-13500, Linux `7.3.3`, quiet single-job) | Sparkles `eeff6c3c50d1eb31d43e346b0e168a48d8754e15` (binary SHA-256 `9dbbeaf02ff573f7585cc7a7dcc6041d8cce3b25c7bb738e75705fa7c12dca21`) | [1.05m-record.json](runs/2026-12-29-forge-eeff6c3/1.05m-record.json), [10.5m-record.json](runs/2026-12-29-forge-eeff6c3/10.5m-record.json) |
| Synthetic 1.05M and 10.5M Sparkles `27b2cd3` refresh (warm, cold, mixed, updates, RSS) | `forge` (Intel Core i5-13500, Linux `7.3.3`, quiet single-job) | Sparkles `27b2cd3aaa2c44c412de06d94f51e8ede3aa3305` (SHA-256 `891de77f9dbc8f44775d99195c8eb906120bbc143e510f9072b9091202eb8298`) | [1.05m-record.json](runs/2026-12-28-forge-27b2cd3/1.05m-record.json), [10.5m-record.json](runs/2026-12-28-forge-27b2cd3/10.5m-record.json) |
| Synthetic 1.05M and 10.5M 5-engine peer baselines and cold starts | `forge` (12 GiB cap) | Sparkles `6699f27d` (2026-10-23); peers 2026-10-18 to 2026-10-19 | [1.05M](../2026-10-23-synthetic-1.05m-forge.json), [10.5M](../2026-10-23-synthetic-10.5m-forge.json) |
| Error recovery (Jena `knows-reach`, Fluree `count-all`) | `forge` (12 GiB cap) | Source-oracle recovery, 2026-10-25 | [validation.json](runs/2026-10-25-error-recovery-forge/validation.json) |
| Cold against Fluree at 1.05M (immediate and 1 s pause) | `forge` | Sparkles `b47b582b` vs. Fluree 4.2.2, 2026-11-21 | [2026-11-21-cold-fluree-forge-b47b582b](runs/2026-11-21-cold-fluree-forge-b47b582b/README.md) |
| Cold read hints, sparse vocabulary and prewarm | `forge` | Hints `6d518b71`; format 3 `e86a371a` (2026-10-23); lookahead `72d85c7f`, `04d49b57`, `38deb1e8`, `cd46d9c3` (2026-11-01) | [2026-11-01-cold-lookups-forge](runs/2026-11-01-cold-lookups-forge/validation.json) |
| Cold first-request warm-up vs. Oxigraph | `forge` | Sparkles `b1f206b9`, 2026-11-02 | [2026-11-02-first-request-forge](runs/2026-11-02-first-request-forge/validation.json) |
| Separate Wally `optional-chain` profile (10.5M) | `wally` (Core i7-12800H, 26 GiB cap) | Sparkles `6b7f32ce`, 2026-10-25 | [validation.json](runs/2026-10-25-error-recovery-wally-optional-chain/validation.json), [recovery inventory](../2026-10-25-query-error-recovery-inventory.json) |
| Eager-against-cursor matrix baseline | `forge` | Engine `04d49b57`, scripts `6cd4b67e`, 2026-11-01 | [record.json](runs/2026-11-01-executor-matrix-forge-6cd4b67e/record.json), [summary.md](runs/2026-11-01-executor-matrix-forge-6cd4b67e/summary.md), [run.sh.txt](runs/2026-11-01-executor-matrix-forge-6cd4b67e/run.sh.txt) |
| Pre-Wave D eager-against-streaming matrix | `forge` (Intel Core i5-13500, kernel `7.3.3`) | Sparkles `b6365e2e8`, 31 queries × 1.05M and 10.5M × 1 and 12 threads, 2 A,B,B,A rounds | [README.md](records/step4-baseline-b6365e2e8/README.md), [forge-executors-summary.md](records/step4-baseline-b6365e2e8/forge-executors-summary.md), [forge-executors-record.json](records/step4-baseline-b6365e2e8/forge-executors-record.json) |
| Pre-Wave D matched two-revision four-arm query gate | `forge` (Intel Core i5-13500, kernel `7.3.3`) | Sparkles `55cfccef0` vs `b6365e2e8`, 31 queries × 1.05M × 1 and 12 threads, 2 rounds, 124 checks | [README.md](records/step4-baseline-b6365e2e8/README.md), [forge-ab-55cfccef0-b6365e2e8-summary.md](records/step4-baseline-b6365e2e8/forge-ab-55cfccef0-b6365e2e8-summary.md), [forge-ab-55cfccef0-b6365e2e8-record.json](records/step4-baseline-b6365e2e8/forge-ab-55cfccef0-b6365e2e8-record.json) |
| Pre-Wave D position-corrected sub-0.3 ms latency gate | `forge` (Intel Core i5-13500, kernel `7.3.3`, `RAYON_THREADS=1`) | Sparkles `55cfccef0` vs `b6365e2e8`, streaming shared store, 10 queries (9 + `not-exists`), 20 rounds × 300 timed requests | [README.md](records/step4-baseline-b6365e2e8/README.md), [forge-x08-sub03-gate.log](records/step4-baseline-b6365e2e8/forge-x08-sub03-gate.log), [forge-x08-sub03-runs-manifest.txt](records/step4-baseline-b6365e2e8/forge-x08-sub03-runs-manifest.txt), [forge-x08-not-exists-gate.log](records/step4-baseline-b6365e2e8/forge-x08-not-exists-gate.log), [forge-x08-not-exists-runs-manifest.txt](records/step4-baseline-b6365e2e8/forge-x08-not-exists-runs-manifest.txt) |
| Pre-Wave D unbounded and 2 MiB spilled external sort screen | `atlas` (Intel Core i5-13500, kernel `7.3.3`, CPU 2/3 pinned, 1 thread) | Sparkles `55cfccef0` vs `b6365e2e8`, 6 A,B,B,A rounds | [README.md](records/step4-baseline-b6365e2e8/README.md), [atlas-1193-unbounded-summary.md](records/step4-baseline-b6365e2e8/atlas-1193-unbounded-summary.md), [atlas-1193-spilled-summary.md](records/step4-baseline-b6365e2e8/atlas-1193-spilled-summary.md) |
| Pre-Wave D three-pair isolating bisect and reverted `a7de39ac7` measurement | `atlas` (Intel Core i5-13500, kernel `7.3.3`, CPU 2/3 pinned, 1 thread) | Sparkles `55cfccef0` -> `b802e9941` -> `3d6b3da29` -> `b6365e2e8` (4 A,B,B,A rounds) and `55cfccef0` vs `a7de39ac7` (6 A,B,B,A rounds) | [atlas-bisect-1-batch20b-summary.md](records/step4-baseline-b6365e2e8/atlas-bisect-1-batch20b-summary.md), [atlas-bisect-2-batch20a-1193-summary.md](records/step4-baseline-b6365e2e8/atlas-bisect-2-batch20a-1193-summary.md), [atlas-bisect-3-post-20a-summary.md](records/step4-baseline-b6365e2e8/atlas-bisect-3-post-20a-summary.md), [atlas-verify-1754-a7de39ac7-summary.md](records/step4-baseline-b6365e2e8/atlas-verify-1754-a7de39ac7-summary.md) |
| Pre-Wave D isolated external sort elapsed-time A/B | `atlas` (Intel Core i5-13500, kernel `7.3.3`, user busy loops, 0.00% steal) | Sparkles `b802e9941` vs `3d6b3da29`, 4 A,B,B,A rounds, 20 timed requests on `distinct-join` and `order-by-full` | [README.md](records/step4-baseline-b6365e2e8/README.md), [atlas-1193-elapsed-summary.md](records/step4-baseline-b6365e2e8/atlas-1193-elapsed-summary.md), [atlas-1193-elapsed-samples.tsv](records/step4-baseline-b6365e2e8/atlas-1193-elapsed-samples.tsv), [atlas-1193-elapsed-binaries.sha256](records/step4-baseline-b6365e2e8/atlas-1193-elapsed-binaries.sha256) |
| Pre-Wave D write churn screen and cold reopen check | `atlas` (quiet Intel host) | Sparkles `55cfccef0` vs `0048fc62e`, 4 runs per revision across 2 A,B,B,A rounds of 500 commits, 1 cold reopen check per revision after runs 1 and 2 | [README.md](records/step4-baseline-b6365e2e8/README.md), [atlas-writes-results.txt](records/step4-baseline-b6365e2e8/atlas-writes-results.txt) |

<!-- Immutable run records link to these historical fragments. -->

Archived analysis · <a id="horn-classification-and-kept-frame-screen-leads"></a>[Horn classification](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#horn-classification-and-kept-frame-screen-leads) ·
<a id="isolated-confirmation-of-fbe62c12-against-5369883f"></a>[Isolated timings](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#isolated-confirmation-of-fbe62c12-against-5369883f) ·
<a id="isolated-cursor-bind-reuse-confirmation-of-ffac23471-against-944f62c4f"></a>[Cursor reuse](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#isolated-cursor-bind-reuse-confirmation-of-ffac23471-against-944f62c4f) ·
<a id="leaf-cursors"></a>[Leaf cursors](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#leaf-cursors) ·
<a id="matrix-flags-at-batches-49-and-50"></a>[Flagged queries](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#matrix-flags-at-batches-49-and-50) ·
<a id="pinned-checks-and-drift-at-batch-37"></a>[Timing drift](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#pinned-checks-and-drift-at-batch-37) ·
<a id="streamed-response-hand-off-on-atlas"></a>[Response streaming](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#streamed-response-hand-off-on-atlas) ·
<a id="sub-03-ms-intel-gate-and-12-thread-diagnostic-for-fbe62c12"></a>[Short queries and concurrency](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#sub-03-ms-intel-gate-and-12-thread-diagnostic-for-fbe62c12)
