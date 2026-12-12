---
description: Published Sparkles results on the 28-query synthetic SPARQL suite over generated people, organisations and documents.
---

# Synthetic suite results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup and answer checks](../reference/README.md)

## Summary

The published comparison used 28 queries over generated data at 1.05 million and 10.5 million
triples. Medians are over the queries each engine completes.

| | 1.05M triples | 10.5M triples |
|---|---|---|
| Bulk load | **0.47 s** (QLever 1.36, Fluree 1.38, Oxigraph 4.42, TDB2 4.80) | **3.67 s** (QLever 9.35, Fluree 10.20, Oxigraph 18.22, TDB2 45.70) |
| Lowest native endpoint mean | 27 of 28 queries | 27 of 28 queries |
| Clear losses | none | none |
| Ties within 10% | Fluree on `count-all`, `distinct-obj`, `star-lookup` and `employee-docs`, Oxigraph on `path-plus` | Fluree on `count-all` and `distinct-obj`, Oxigraph on `path-plus` and `values-star` |
| Against QLever | Faster on 28 of 28, median 2.9× | Faster on 28 of 28, median 3.8× |
| Against Fluree | Lower native endpoint mean on 27 of 28; encoding differs | 13 of 27 timings have checked answers. The recovered `count-all` and `distinct-obj` are within 10%. |
| Against Fuseki | Faster on all 28 completed | Faster on all 28 completed |
| Against Oxigraph | Faster on all 28, median 24× | Faster on all 28, median 100× |
| Throughput, 16 clients | **1,205 q/s** (QLever 475, Fluree 241, Fuseki 114, Oxigraph 25) | **239 q/s** (QLever 90, Fluree 22, Fuseki 12, Oxigraph 1.7) |
| Server RSS after the run | 408 MiB (**QLever 310**, Oxigraph 1,231, Fuseki 1,882, Fluree 3,077) | **780 MiB** (QLever 795, Oxigraph 2,074, Fluree 2,357, Fuseki 4,923) |
| Server RSS less the block cache | 345 MiB | 401 MiB |

## Synthetic suite

The [reference setup](../reference/README.md#setup) describes the data and
timing procedure for `mise run bench`. Bold marks the fastest mean. At 1.05M,
most query times are close to the 3.5 ms cost of `curl` startup and the round trip. Times are mean ± σ in ms over 10 runs after 2 warm-ups.

The recovered Jena `knows-reach` cells use an explicit 256 MiB JVM thread stack with
an 8 GiB heap under the same 12 GiB server cap. The recovered Fluree `count-all` cell
uses a fresh isolated server. The [raw records and source-oracle receipt](runs/2026-10-25-error-recovery-forge/validation.json)
retain ten timed requests after two warm-ups and bind each query to its exact generated
source. Independent graph traversal verifies 89,090 reachable nodes at 1.05M and 892,556
at 10.5M. A source triple-set count verifies Fluree's 10,527,319 distinct triples. Raw
`agrees=null` values remain unchanged; these checks use source reconstruction rather
than a majority vote. The Fluree and Sparkles `count-all` means differ by less than 10%.

SELECT timers request TSV. Fluree returns a plain TSV dialect while its typed answer
checks use JSON, so these are native endpoint times with different serialization costs.
Fluree figures do not establish format-matched latency ratios.

### Synthetic suite at 1.05M triples

| query | sparkles (ms) | jena-fuseki (ms) | qlever (ms) | fluree (ms) | oxigraph (ms) |
|---|---:|---:|---:|---:|---:|
| count-all | **3.5 ± 0.1** | 170.1 ± 28.1 | 12.0 ± 1.0 ‡ | 3.6 ± 0.3 | 256.4 ± 3.1 |
| types-grouped | **3.6 ± 0.1** | 79.3 ± 6.7 | 5.4 ± 0.1 ‡ | 18.0 ± 1.9 | 43.5 ± 2.2 |
| star-join | **7.3 ± 0.3** | 30.9 ± 1.4 | 32.9 ± 5.5 ‡ | 18.3 ± 0.3 | 400.6 ± 18.5 |
| two-hop-count | **5.1 ± 0.2** | 386.8 ± 0.5 | 21.6 ± 2.9 ‡ | 7.0 ± 0.2 | 836.2 ± 6.5 |
| range-topk | **4.3 ± 0.1** ‡ | 95.2 ± 1.8 | 6.2 ± 0.2 | 20.0 ± 1.0 | 59.9 ± 3.0 |
| optional-count | **4.1 ± 0.2** | 81.7 ± 2.6 | 10.0 ± 0.5 ‡ | 13.8 ± 0.1 | 105.5 ± 8.6 |
| contains | **4.2 ± 0.2** | 42.7 ± 1.8 | 74.1 ± 3.4 ‡ | 8.7 ± 0.3 | 143.9 ± 3.6 |
| group-avg | **8.9 ± 0.1** | 210.1 ± 2.7 ‡ | 16.3 ± 1.6 ‡ | 56.1 ± 1.4 ‡ | 314.9 ± 5.6 |
| path-plus | **3.5 ± 0.1** | 6.3 ± 0.7 | 6.3 ± 0.3 ‡ | 7.3 ± 0.2 | 3.7 ± 0.3 |
| distinct-obj | 3.7 ± 0.1 | 92.1 ± 2.0 | 17.6 ± 2.6 ‡ | **3.6 ± 0.1** | 70.2 ± 1.5 |
| export-500k | **78.0 ± 1.6** | 500.5 ± 16.8 | 792.4 ± 17.1 | 219.9 ± 13.8 | 1738.4 ± 26.6 |
| predicate-counts | **3.5 ± 0.1** | 336.0 ± 2.8 | 15.1 ± 0.6 ‡ | 65.5 ± 0.6 | 288.5 ± 3.4 |
| order-by-full | **46.4 ± 6.1** | 540.2 ± 5.4 | 141.2 ± 3.1 | 105.4 ± 0.5 | 3852.4 ± 59.5 |
| optional-chain | **14.9 ± 0.5** | 228.3 ± 1.7 | 67.0 ± 6.7 | 1773.6 ± 88.9 | 358.6 ± 7.4 |
| minus | **3.8 ± 0.2** | 41.4 ± 1.3 | 7.2 ± 0.2 ‡ | 9.9 ± 0.3 | 32.6 ± 1.9 |
| not-exists | **4.6 ± 0.2** | 57.8 ± 1.0 | 7.2 ± 0.4 ‡ | 16.7 ± 0.9 | 113.9 ± 8.8 |
| exists-join | **5.0 ± 0.2** | 152.0 ± 1.0 | 9.9 ± 0.3 ‡ | 30.5 ± 6.3 | 1451.6 ± 21.6 |
| subquery-agg | **3.7 ± 0.3** | 52.3 ± 1.3 | 4.9 ± 0.1 ‡ | 25.7 ± 16.5 | 27.7 ± 4.4 |
| regex-iri | **4.3 ± 0.2** | 56.6 ± 2.0 | 72.8 ± 3.8 ‡ | 77.5 ± 0.7 | 171.7 ± 7.3 |
| knows-reach | **16.1 ± 0.2** | 364.1 ± 35.9 | 60.5 ± 6.1 ‡ | 58.2 ± 0.4 | 346.5 ± 4.0 |
| distinct-join | **8.2 ± 0.2** | 423.4 ± 1.4 | 25.9 ± 4.7 | 90.8 ± 3.5 | 679.6 ± 14.0 |
| lang-filter | **4.2 ± 0.2** | 32.3 ± 1.5 | 44.1 ± 3.8 ‡ | 6.3 ± 0.2 | 81.6 ± 6.1 |
| star-lookup | **3.7 ± 0.2** ‡ | 6.0 ± 0.4 ‡ | 10.5 ± 0.5 ‡ | 3.7 ± 0.1 | 4.7 ± 0.3 |
| values-star | **3.6 ± 0.2** | 6.5 ± 0.5 | 11.1 ± 0.7 ‡ | 4.0 ± 0.1 | 4.0 ± 0.1 |
| employee-docs | **3.6 ± 0.1** | 6.6 ± 0.2 | 6.4 ± 0.2 | 3.8 ± 0.1 | 4.3 ± 0.1 |
| expr-bind-group | **4.5 ± 0.3** | 49.8 ± 2.0 ‡ | 7.4 ± 0.2 ‡ | 45.2 ± 0.2 | 42.1 ± 4.9 |
| expr-order-key | **5.1 ± 0.2** | 93.6 ± 3.1 | 13.7 ± 1.1 ‡ | 115.0 ± 1.0 | 2660.9 ± 15.5 |
| expr-agg-arg | **8.3 ± 0.5** | 172.6 ± 1.5 | 15.5 ± 2.2 ‡ | 74.3 ± 3.2 | 300.0 ± 5.6 |
| **throughput** star-join, 16 clients (queries/s) | **1205** | 114 | 475 | 241 | 25 |

*Measured on Forge; commit revisions, dates and the 1.05M suite record appear in
[Run environment](#run-environment).*

### Synthetic suite at 10.5M triples

| query | sparkles (ms) | jena-fuseki (ms) | qlever (ms) | fluree (ms) | oxigraph (ms) |
|---|---:|---:|---:|---:|---:|
| count-all | 3.6 ± 0.2 | 1855.8 ± 6.6 | 51.7 ± 3.3 ‡ | **3.5 ± 0.1** | 2515.5 ± 18.0 |
| types-grouped | **3.6 ± 0.2** | 3722.1 ± 792.9 | 6.1 ± 0.3 ‡ | 110.6 ± 0.9 | 386.4 ± 7.7 |
| star-join | **36.7 ± 4.2** | 327.2 ± 136.4 | 118.5 ± 10.5 ‡ | 140.9 ± 3.3 | 4789.6 ± 32.7 |
| two-hop-count | **17.5 ± 1.0** | 3954.2 ± 30.2 | 66.9 ± 6.4 ‡ | 35.9 ± 0.2 | 8294.6 ± 71.1 |
| range-topk | **6.6 ± 0.4** | 882.2 ± 3.5 | 21.7 ± 3.5 | 153.1 ± 0.5 | 595.3 ± 6.6 |
| optional-count | **10.6 ± 1.4** | 1102.5 ± 129.9 | 46.2 ± 3.2 ‡ | 113.1 ± 0.7 | 997.2 ± 16.5 |
| contains | **7.0 ± 0.2** | 2669.0 ± 880.1 | 689.3 ± 3.6 ‡ | 18.0 ± 1.0 | 1537.5 ± 19.1 |
| group-avg | **47.7 ± 0.4** | 3759.1 ± 620.2 ‡ | 93.8 ± 8.5 ‡ | 547.9 ± 9.3 ‡ | 4223.8 ± 47.2 |
| path-plus | **3.5 ± 0.1** | 6.7 ± 0.8 | 9.9 ± 1.4 ‡ | 50.5 ± 0.8 | 3.7 ± 0.1 |
| distinct-obj | **3.5 ± 0.1** | 1387.0 ± 58.1 | 205.8 ± 4.9 ‡ | 3.7 ± 0.1 | 748.3 ± 3.4 |
| export-500k | **78.4 ± 0.6** | 535.7 ± 15.9 | 674.4 ± 5.4 | 289.5 ± 1.0 | 2113.7 ± 15.2 |
| predicate-counts | **3.5 ± 0.1** | 3203.1 ± 62.9 | 72.4 ± 2.9 ‡ | 597.2 ± 18.3 | 2821.0 ± 18.4 |
| order-by-full | **367.4 ± 12.8** | 16333.8 ± 370.2 | 1379.5 ± 9.7 | 1848.2 ± 54.3 | 55652.5 ± 120.9 |
| optional-chain | **82.0 ± 5.2** | 2906.7 ± 61.5 | 558.9 ± 9.4 | error | 4917.9 ± 21.7 |
| minus | **7.6 ± 0.4** | 543.8 ± 24.4 | 19.4 ± 1.9 ‡ | 52.1 ± 2.5 § | 354.0 ± 2.4 |
| not-exists | **15.0 ± 1.1** | 569.5 ± 150.3 | 25.7 ± 2.9 ‡ | 147.5 ± 1.4 § | 1042.3 ± 13.1 |
| exists-join | **15.3 ± 1.3** | 1582.9 ± 26.2 | 61.6 ± 3.6 ‡ | 263.2 ± 4.7 § | 122805.6 ± 269.9 |
| subquery-agg | **4.6 ± 0.1** | 593.1 ± 9.4 | 14.8 ± 0.7 ‡ | 140.4 ± 3.0 § | 182.8 ± 1.6 |
| regex-iri | **8.3 ± 0.1** | 4029.7 ± 119.8 | 660.3 ± 4.9 ‡ | 742.4 ± 2.4 § | 2701.9 ± 8.4 |
| knows-reach | **145.5 ± 0.7** | 6287.4 ± 267.0 | 1142.2 ± 44.2 ‡ | 639.3 ± 6.4 § | 4952.2 ± 27.4 |
| distinct-join | **49.0 ± 0.8** | 4415.9 ± 9.7 | 155.2 ± 6.6 | 1196.9 ± 10.2 § | 6666.6 ± 25.4 |
| lang-filter | **6.2 ± 0.2** | 1683.5 ± 1324.2 | 385.8 ± 1.9 ‡ | 29.3 ± 0.5 § | 855.0 ± 10.2 |
| star-lookup | **3.7 ± 0.1** ‡ | 7.1 ± 0.7 | 24.9 ± 3.2 ‡ | 4.1 ± 0.2 § | 5.1 ± 0.2 |
| values-star | **3.9 ± 0.5** | 8.0 ± 0.5 | 10.8 ± 0.6 ‡ | 4.2 ± 0.2 § | 4.0 ± 0.2 |
| employee-docs | **3.6 ± 0.1** | 7.1 ± 0.6 | 13.6 ± 1.4 | 4.4 ± 0.1 § | 4.5 ± 0.3 |
| expr-bind-group | **9.6 ± 0.8** | 421.7 ± 13.6 ‡ | 34.2 ± 4.2 ‡ | 386.3 ± 1.7 § | 352.8 ± 4.9 |
| expr-order-key | **16.5 ± 2.0** | 877.1 ± 13.1 | 108.9 ± 2.6 ‡ | 1090.7 ± 6.6 § | 38261.1 ± 72.7 |
| expr-agg-arg | **27.1 ± 0.9** | 1805.7 ± 27.6 | 92.9 ± 9.0 ‡ | 737.6 ± 6.9 § | 4056.5 ± 46.5 |
| **throughput** star-join, 16 clients (queries/s) | **239** | 12 | 90 | 22 | 1.7 |

*Measured on Forge; commit revisions, dates and the 10.5M suite record appear in
[Run environment](#run-environment).*

‡ Same values as different RDF terms. QLever returns integers such as counts and ages as
`xsd:int`, where the data and the other engines use `xsd:integer`. Sparkles writes
`xsd:decimal` values in XSD 1.1 canonical form, so the data's `"175000.50"` comes back as
`"175000.5"`. In `group-avg` the averages agree to 12 significant digits.

§ Timed, but the answer was not checked, because the server had been killed earlier in the
answer check. Such a time is not ranked.

Fuseki 5.1 fails `knows-reach` (`<person/0> foaf:knows* ?x`) with a `StackOverflowError`
in its property path engine and answers HTTP 500 at both sizes. Fluree's `optional-chain`
at 10.5M grows past the 12 GiB memory limit and the kernel kills the server, both in the
answer check and in the warm-up pass before the timings. The answer check therefore has no
Fluree answers for the 14 queries after `optional-chain`, and Fluree's `count-all` is an
error because the server was not running when that query was timed. The harness restarts
a server that has stopped before it times the next query.

### Request latency without client startup

Starting `curl` costs more than most small queries take, so this Sparkles-only run times
requests from a persistent client instead. Each query had 30 warm-ups and 20 timed
requests in each of two fresh server processes, and the table gives the pooled median of
the 40 samples in milliseconds, including HTTP and the full TSV response. The client ran
on CPU 11 and the server on CPUs 0–9, with the result cache off.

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

Cold mode restarts the server and evicts its files from the OS page cache before each
query, three times per query, and reports the median request time without process
startup. Eviction does not guarantee that the device itself is cold. A Sparkles server is
ready 0.09 s after a restart at both scales. Against Fluree at 1.05M,
[Cold against Fluree at 1.05M](#cold-against-fluree-at-105m) gives the current figures.
Against the other engines, the run of all 28 queries found these cold losses:

Jena also completes `knows-reach` with the larger stack after three process restarts
and file-cache evictions at each scale. Its median request times are 1,417.885 ms and
20,563.924 ms, with readiness recorded separately. The [cold records](runs/2026-10-25-error-recovery-forge/validation.json)
retain every request and the source-verified answer fingerprints. Changed-store cells
keep their own measurements; a loaded-store recovery does not establish a changed-store
result.

| Query, cold | Faster engine | 1.05M | 10.5M |
|---|---|---|---|
| `path-plus` | Oxigraph | 2.95× (6.5 against 2.2 ms) | 2.94× (4.7 against 1.6 ms) |
| `star-lookup` | Oxigraph at 10.5M | — | 1.31× (20.1 against 15.4 ms) |
| `values-star` | Oxigraph | 1.51× (8.0 against 5.3 ms) | 1.50× (8.1 against 5.4 ms) |
| `employee-docs` | Oxigraph at 10.5M | — | 1.07× (14.7 against 13.7 ms) |

*Measured on Forge (see [Run environment](#run-environment)). Medians of three restarts
are noisy at these sizes.*

#### Cold against Fluree at 1.05M

Sparkles and Fluree 4.2.2 from the repository's pinned package were measured in one run on
Forge, each loaded fresh from the same data. The cold mode of `bench.sh` ran 7 restarts
per engine and query in each of three rounds, with the engines in the orders Sparkles then
Fluree, Fluree then Sparkles, and Sparkles then Fluree. Both engines give the same answers
to all eight queries. Each cell is the median of 21 samples, followed by the fastest and
the slowest.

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

Fluree answers its readiness check 0.02 s after most restarts, against 0.09 s for
Sparkles, and its first request then takes 14 to 55 ms. On 28 of the 168 restarts its check
answered only on the harness's second poll, 0.05 s or more after the start, and the first
request was faster, with medians of 1.8 ms on `count-all`, 2.1 ms on `distinct-obj` and
15.1 ms on `employee-docs`. A Fluree store of the same data loaded earlier behaves the same
way.

The harness sends the timed request as soon as the server answers its readiness check. A
second run of the same rounds waited 1 s between the readiness check and the request, in a
copy of the harness with that one change.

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

After the pause Fluree leads `count-all` 3.6 times, and `distinct-obj` is within 10%.
Every Sparkles query takes 8 to 11 ms longer than without the pause. In the server's own
`profile=io` timings, `count-all` reads no index block and one vocabulary page, for the
`rdf:type` lookup of the planner's characteristic sets. That lookup takes 0.2 ms right
after the readiness check and 7.5 to 8.4 ms after a 1 s pause, while parsing, execution
and serialization do not change. Pauses of 0.2, 0.5 and 3 s cost the request as much.
Single direct 4 KiB reads on forge's NVMe drive take 0.1 to 0.5 ms within 50 ms of the
previous read, while after 0.2 to 1 s without reads some of them take about 8 ms. That is
consistent with the drive leaving a low-power state, which was not measured directly. The
harness's cold rows on this page were taken right after a restart, when the drive had just
been read.

Cold `contains` spends 3.9 to 6.4 ms of its 11 to 14 ms in the server on planning, where
the selectivity sample of its filter decodes four PSO columns. Every sample, harness
patch, server timing and drive probe is retained in [Run environment](#run-environment).

Sparse point lookups and several small scans lose because warm execution hides their
first-use reads and block decoding. Sparkles memory-maps its index and vocabulary, and
these features limit what a cold lookup reads:

* Random-access mappings and explicit read-ahead request only the columns or term ranges
  a query reads. `SPARKLES_IO_HINTS=off` disables them.
* A sparse vocabulary index, `vocab.idx`, holds the first key of every 128th front-coded
  block. It narrows a lookup to one range of offsets and data, and costs 66 KB at 10.5M and
  8.4 MB of memory at 1.01B quads. The historical ablation disabled it with
  `SPARKLES_SPARSE_VOCAB=off` on the measured revision.
* An index join with up to 16,384 keys requests its blocks before it decodes the first, so
  their reads overlap.
* A filter, sort or aggregate over non-canonical numeric literals reads 8-byte values from
  the [numeric column](../dbpedia/RESULTS.md#numeric-literals-in-the-vocabulary) instead of decoding each key
  from the vocabulary.

Random-access mappings give up the kernel's automatic read-ahead, and the read windows
described below request it again per scan pass, so dense scans are faster with the
features than without them as well. These cold medians switch the first two features
together.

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

*The 1.01B rows are medians of 14 cold samples on a format 3 store measured on Forge with
`bench-regressions.py --cold`, and the 10.5M rows are older medians of three restarts (see
[Run environment](#run-environment)).* [The cold-read study](../../specs/X07-cold-sparse-reads.md#dense-reads-at-101b) also
compares read windows of 1, 4 and 16 MiB at 1.01B, which are within the noise of each
other except on `label-regex`.

[The cold-read study](../../specs/X07-cold-sparse-reads.md#remaining-cold-gaps) adds one read window per scan
pass, batched hints for a query's constants and first-scan prefetch, and profiles the
remaining cold time.

Before reporting ready, `sparkles serve` runs a query over an empty in-memory
dataset and maps its code into memory. Shared file pages add about 100 MB to
the resident set. The harness checks `/$/ready` for Sparkles and runs `ASK{}`
for Oxigraph, exercising its query path. Sparkles led on all five queries in
two rounds of five restarts per engine and query.

| Cold, `bench.sh`, median of 10, ms | Oxigraph 1.05M | Sparkles 1.05M | Oxigraph 10.5M | Sparkles 10.5M |
|---|---:|---:|---:|---:|
| `star-lookup` | 20.26 | **10.69** | 20.02 | **9.15** |
| `values-star` | 7.52 | **4.68** | 6.94 | **3.95** |
| `employee-docs` | 19.16 | **7.99** | 18.37 | **8.73** |
| `path-plus` | 2.54 | **2.49** | 2.25 | **1.80** |
| `star-join` | 1,189.0 | **19.0** | 12,466.8 | **78.6** |

*Measured on Forge with Oxigraph from the repository's pinned packages (revisions in
[Run environment](#run-environment)). This [first-request run](../../specs/X07-cold-sparse-reads.md#first-request-after-a-start)
supersedes the five corresponding rows in the 28-query comparison.*

`serve --prewarm` restarts with the blocks and pages that the last run used. Each sample
below starts a fresh server on an evicted store with the list that a warm pass of the same
query recorded, and waits for the background read to finish before it sends the query.
The time to ready stays at 52 ms with and without the prewarm.

| Cold, forge, median ms | 1.05M off | 1.05M on | Prewarm read | 10.5M off | 10.5M on | Prewarm read |
|---|---:|---:|---:|---:|---:|---:|
| `star-lookup` | 12.7 | **3.5** | 18.8 | 11.4 | **3.3** | 15.3 |
| `values-star` | 7.2 | **3.9** | 5.7 | 7.3 | **3.7** | 5.7 |
| `employee-docs` | 9.2 | **3.6** | 9.2 | 10.5 | **3.2** | 12.3 |
| `path-plus` | 3.7 | 3.5 | 2.7 | 3.4 | 3.3 | 2.8 |
| `star-join` | 21.5 | **11.4** | 18.5 | 77.9 | **33.4** | 71.1 |

## Separate Wally optional-chain profile

The unchanged `optional-chain` query at 10.5M triples was also checked on the Wally
profile with a 26 GiB server cap. Jena uses a 16 GiB heap and 256 MiB stack, and QLever's
query allowance is 20 GiB. The generated source SHA-256 exactly matches the Forge corpus.
An independent relation-based oracle reconstructs both nested OPTIONAL joins, preserving
projected duplicates and unbound fields. All five engines' complete typed JSON answers
match its 300,191 rows and exact and value fingerprints.

| Engine | Native request mean ± σ ms | Answer and timing disposition |
|---|---:|---|
| Sparkles `6b7f32ce` | 90.3 ± 2.9 | Complete source-oracle match. |
| Jena | 2878.8 ± 26.5 | Complete source-oracle match. |
| QLever | 583.2 ± 14.5 | Complete source-oracle match. |
| Fluree | unavailable | One complete correct answer succeeds. Repeated warm requests exceed the 26 GiB memory-cgroup cap. |
| Oxigraph | 5448.8 ± 30.7 | Complete source-oracle match. |

The validation receipt retains two warm-ups and three valid timed samples for each of the
four completed timing cells (see [Run environment](#run-environment)). Fluree's failed
fast samples are discarded, and its correct single answer does not establish a warm mean.
Its first answer peaks at 12,067 MiB RSS. Kernel events bind the later failure to the
memory cgroup. These results remain separate from Forge and do not replace its missing
Fluree latency. The recovery inventory names the remaining changed-store and
resource-limited comparisons without inferring success from this run.

## Eager-against-cursor matrix

`mise run bench:executors` compares eager and streaming execution, as
[BENCHMARKING.md](../../BENCHMARKING.md#the-eager-against-cursor-matrix) describes. Its
baseline ran on Forge alone, exercising the 31 queries of `scripts/bench.sh` with
`execution=eager` and with `execution=streaming` at 1.05M and 10.5M triples, with 12 Rayon
threads and with one. In every cell the two modes returned the same answer to every query,
and every timed answer of every server process had the digest of that answer. For
`export-500k`, a LIMIT without ORDER BY, both modes returned the same number of distinct
rows, all of them triples of the input. Revisions, summaries and raw results appear in
[Run environment](#run-environment).

The table gives each query's median eager wall time in milliseconds and the ratio of the
streaming wall time to it, so a ratio above 1 means streaming execution was slower.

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
| **geometric mean** | | 1.23 | | 1.04 | | 1.15 | | 0.99 |

With 12 threads, a streamed response costs about 0.3 ms more wall time than an eager one
on the shortest queries, such as `count-all`, `distinct-obj` and `predicate-counts`,
while the server's execution times of the two modes differ by hundredths of a
millisecond. The geometric mean of the execution-time ratios is between 0.94 and 1.02 in
every cell. The one-thread cells hide the fixed cost under their wall-time floor of about
2 ms, and their shortest queries sometimes come in under that floor, which gives ratios
such as 1.71 for `count-all` and 0.70 for `path-plus` at 1.05M triples that say nothing
about the execution modes. Streaming is also slower end to end on the large answers of
`export-500k`, `optional-chain`, `star-join` and `order-by-full`, by 8% to 51%, where much
of the time goes to writing the rows. It is faster on the grouped aggregates
`expr-agg-arg` and `group-avg` in every cell, on `expr-bind-group` in every cell with 12
threads and at 10.5M triples on `minus` and `not-exists`.

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| Synthetic 1.05M and 10.5M 5-engine suites and cold starts | `forge` (12 GiB cap) | Sparkles `6699f27d` (2026-10-23); peers 2026-10-18 to 2026-10-19 | [1.05M](../2026-10-23-synthetic-1.05m-forge.json), [10.5M](../2026-10-23-synthetic-10.5m-forge.json) |
| Error recovery (Jena `knows-reach`, Fluree `count-all`) | `forge` (12 GiB cap) | Source-oracle recovery, 2026-10-25 | [validation.json](runs/2026-10-25-error-recovery-forge/validation.json) |
| Cold against Fluree at 1.05M (immediate and 1 s pause) | `forge` | Sparkles `b47b582b` vs. Fluree 4.2.2, 2026-11-21 | [2026-11-21-cold-fluree-forge-b47b582b](runs/2026-11-21-cold-fluree-forge-b47b582b/README.md) |
| Cold read hints, sparse vocabulary and prewarm | `forge` | Hints `6d518b71`; format 3 `e86a371a` (2026-10-23); lookahead `72d85c7f`, `04d49b57`, `38deb1e8`, `cd46d9c3` (2026-11-01) | [2026-11-01-cold-lookups-forge](runs/2026-11-01-cold-lookups-forge/validation.json) |
| Cold first-request warm-up vs. Oxigraph | `forge` | Sparkles `b1f206b9`, 2026-11-02 | [2026-11-02-first-request-forge](runs/2026-11-02-first-request-forge/validation.json) |
| Separate Wally `optional-chain` profile (10.5M) | `wally` (Core i7-12800H, 26 GiB cap) | Sparkles `6b7f32ce`, 2026-10-25 | [validation.json](runs/2026-10-25-error-recovery-wally-optional-chain/validation.json), [recovery inventory](../2026-10-25-query-error-recovery-inventory.json) |
| Eager-against-cursor matrix baseline | `forge` | Engine `04d49b57`, scripts `6cd4b67e`, 2026-11-01 | [record.json](runs/2026-11-01-executor-matrix-forge-6cd4b67e/record.json), [summary.md](runs/2026-11-01-executor-matrix-forge-6cd4b67e/summary.md), [run.sh.txt](runs/2026-11-01-executor-matrix-forge-6cd4b67e/run.sh.txt) |

<!-- Immutable run records link to these historical fragments. -->

Archived analysis · <a id="horn-classification-and-kept-frame-screen-leads"></a>[Horn classification](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#horn-classification-and-kept-frame-screen-leads) ·
<a id="isolated-confirmation-of-fbe62c12-against-5369883f"></a>[Isolated timings](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#isolated-confirmation-of-fbe62c12-against-5369883f) ·
<a id="isolated-cursor-bind-reuse-confirmation-of-ffac23471-against-944f62c4f"></a>[Cursor reuse](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#isolated-cursor-bind-reuse-confirmation-of-ffac23471-against-944f62c4f) ·
<a id="leaf-cursors"></a>[Leaf cursors](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#leaf-cursors) ·
<a id="matrix-flags-at-batches-49-and-50"></a>[Flagged queries](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#matrix-flags-at-batches-49-and-50) ·
<a id="pinned-checks-and-drift-at-batch-37"></a>[Timing drift](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#pinned-checks-and-drift-at-batch-37) ·
<a id="streamed-response-hand-off-on-atlas"></a>[Response streaming](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#streamed-response-hand-off-on-atlas) ·
<a id="sub-03-ms-intel-gate-and-12-thread-diagnostic-for-fbe62c12"></a>[Short queries and concurrency](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#sub-03-ms-intel-gate-and-12-thread-diagnostic-for-fbe62c12)
