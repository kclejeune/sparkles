---
description: Published Sparkles results on the 28-query synthetic SPARQL suite over generated people, organisations and documents.
---

# Synthetic suite results

This is a [manual report](../README.md#evidence-and-generated-reports). Read the
[reference setup and answer rules](../reference/README.md) with each result.

## Retained-memory and optional-feature comparison

The manual source-pair comparison contrasts the baseline and candidate builds at 1.05M
triples, with one query thread and result caching disabled. Its Namespace rerun retains a
`distinct-obj` execution ratio of 1.176406. The exact same binaries on Forge read 1.092276
in the forward source order and 1.029931 in the reversed order, after orienting both as
later source over baseline. Intel’s `count-all` execution ratio is 1.119036 forward and
1.014420 reversed. No aggregate execution increase reaches 10% in both Intel source
orders, and no aggregate wall increase reaches 10% in either order. The failed Namespace
screen remains distinct.

All 90,880 Intel timed samples and all 30+30+11 paired sorted TSV references are retained.
The reference checks do not cover every timed native response. Fresh-process spreads
and per-round ratios remain visible for every query and both metrics. Item 759 tracks
all positive and tiny-query leads, whose union covers all 30 queries, without claiming
that they are all confirmed costs or all noise. The record does not authorize publication
or establish the performance of a different source or build (revisions and run record in
[Run environment](#run-environment)).

## Horn classification and kept-frame screen leads

The matched-compiler Namespace screen of the Horn classification and kept-frame
integration returns the same sorted TSV answers for all 30 synthetic queries at 100,000
generated people. Both binaries were built on Atlas and ran on one Namespace instance with
one Rayon thread, four A,B,B,A rounds, three warm-ups and 20 timed requests per query and
server process. No median execution or client-wall ratio reaches 1.10. These are
observations about this source pair, not measurements of another build or confirmation
that the integration has no query cost.

Eight queries have a higher median in at least one measure. Ratios below divide
the candidate median by the base median and retain both measures for each lead.

| Query | Server execution B/A | HTTP wall time B/A |
|---|---:|---:|
| `class-predicate-list` | 1.0949 | 1.0794 |
| `class-predicates` | 1.0854 | 1.0325 |
| `count-all` | 1.0051 | 0.9615 |
| `distinct-obj` | 1.0250 | 1.0675 |
| `employee-docs` | 1.0113 | 1.0067 |
| `lang-filter` | 0.9859 | 1.0152 |
| `minus` | 1.0270 | 1.0414 |
| `optional-count` | 1.0175 | 0.8773 |

The manual run record preserves exact revisions, binary hashes, compiler identities,
inputs, answers and samples (see [Run environment](#run-environment)). Namespace process
spreads are larger than these differences and do not establish a cause or a cost on Intel.
Item 752 retains every lead, including client-only and microsecond changes, for a quiet
pinned Intel comparison of the exact accepted integration against its base. Any additional
positive medians accepted from that build's own screen belong to the same follow-up.
Confirmed costs require attribution across the integration before selecting a repair.

## Expression sort-key cost after the dependency refresh

A matched-build control on Forge compares the pre-refresh baseline with the refreshed
candidate at 1.05M triples, with one query thread and result caching disabled. The
`expr-order-key` execution median rises from 1.104797 to 1.120524 ms, a consistent
1.4235% cost of about 15.73 microseconds. The paired-round 95% ratio interval is
1.011584 to 1.016480. Complete HTTP wall time remains 2.804 against 2.803 ms, with an
interval that includes equal time. The standard TSV references and all 1,280 native
answer checks agree within their respective fingerprint formats.

The manual run record retains the query, raw samples, build and input receipts, controls
and reproducible analysis (see [Run environment](#run-environment)). The comparison
includes the dependency and numeric correctness repairs, rendering preferences and
documentation changes, so it does not identify a single cause. The cost is accepted while
retaining the correctness repairs, and roadmap item 748 tracks attribution and recovery.
It is not classified as noise.

## Query layout after the classification batch

A pinned counter comparison on Forge, at 1.05M quads on one thread, reproduces the
`regex-iri` loss at 1.062 of the base's server time, with a 95% interval of 1.061 to
1.063. The base takes 3.467 ms and the candidate 3.682 ms. Both execute 75.202 million
user instructions per HTTP request, while the candidate uses 1.059 times the cycles. The
same-binary control reads 1.001, with an interval of 0.999 to 1.002.

The cached midpoint reads 0.999 of the base, so the loss appears after the UI merge. All
six checked queries keep their plans and answers. Four selected hot regex and key-filter
functions keep their machine instructions while their linked addresses move. This
supports a layout explanation, without identifying a particular cache or branch conflict.
Generic cache misses do not establish an increase. The small `types-grouped` loss does
not reproduce in this diagnostic, where its candidate time reads 0.981 of the base.

Later checks with a compiler-matched build of the classifier merge keep the instruction
counts, but do not repeat the full initial contrast. With the six-query mix the original
candidate reads 1.015 of the base and the rebuilt merge 1.014, while the unchanged base
itself takes longer. The responsible cache or process state and a stable latency
attribution to the merge remain unconfirmed.

The manual run record retains both comparison orders, the same-binary control, original
compressed samples, counter coverage, compiler identities and method limitations (see
[Run environment](#run-environment)). The investigation does not change the engine or
recover the measured regex cost. Its recovery remains a roadmap follow-up.

## Summary

The [query-layout diagnostic](#query-layout-after-the-classification-batch)
qualifies the warm regex cost of a historical classification batch independently
of the peer comparison tables.

The synthetic suite has 28 queries over generated data at 1.05 million and 10.5 million
triples. Medians are over the queries each engine completes.

| | 1.05M triples | 10.5M triples |
|---|---|---|
| Bulk load | **0.47 s** (QLever 1.36, Fluree 1.38, Oxigraph 4.42, TDB2 4.80) | **3.67 s** (QLever 9.35, Fluree 10.20, Oxigraph 18.22, TDB2 45.70) |
| Lowest native endpoint mean | 27 of 28 queries | 27 of 28 queries |
| Clear losses | none | none |
| Ties within 10% | Fluree on `count-all`, `distinct-obj`, `star-lookup` and `employee-docs`, Oxigraph on `path-plus` | Fluree on `count-all` and `distinct-obj`, Oxigraph on `path-plus` and `values-star` |
| Against QLever | Faster on 28 of 28, median 2.9× | Faster on 28 of 28, median 3.8× |
| Against Fluree | Lower native endpoint mean on 27 of 28; encoding differs | Faster on 26 of 27 completed; `count-all` is within 10% |
| Against Fuseki | Faster on all 28 completed | Faster on all 28 completed |
| Against Oxigraph | Faster on all 28, median 24× | Faster on all 28, median 100× |
| Throughput, 16 clients | **1,205 q/s** (QLever 475, Fluree 241, Fuseki 114, Oxigraph 25) | **239 q/s** (QLever 90, Fluree 22, Fuseki 12, Oxigraph 1.7) |
| Server RSS after the run | 408 MiB (**QLever 310**, Oxigraph 1,231, Fuseki 1,882, Fluree 3,077) | **780 MiB** (QLever 795, Oxigraph 2,074, Fluree 2,357, Fuseki 4,923) |
| Server RSS less the block cache | 345 MiB | 401 MiB |

## Synthetic suite

`scripts/gen-data.py` generates people, organisations, documents, typed literals,
`foaf:knows` and citation graphs, and the 28 queries of `scripts/bench.sh` cover scans,
counts, joins, OPTIONAL, property paths, subqueries, grouping, sorting, point lookups and
expressions. Queries are SPARQL protocol POSTs with TSV results, timed by hyperfine
around `curl`, so each time includes about 3.5 ms of process start and round trip. Times
are mean ± σ in ms over 10 runs after 2 warm-ups, and bold marks the fastest engine. Most
queries at 1.05M are close to the cost of starting curl and making the request.
`mise run bench` reproduces these tables.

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
[Run environment](#run-environment)).* [X07](../../specs/X07-cold-sparse-reads.md#dense-reads-at-101b) also
compares read windows of 1, 4 and 16 MiB at 1.01B, which are within the noise of each
other except on `label-regex`.

[X07](../../specs/X07-cold-sparse-reads.md#remaining-cold-gaps) adds one read window per scan
pass, batched hints for a query's constants and first-scan prefetch, and profiles the
remaining cold time.

Index format 3 splits each column of a block into frames of 2,048 rows, so a point lookup
decodes a sixteenth of a column. This table compares stores in format 3 with stores whose
blocks are not segmented, each loaded by its own build. Each 10.5M cell is the median of
four interleaved rounds of 11 samples timed by `bench-regressions.py --cold`, and each
1.05M cell the median of two. These times come from a Python client and are not
comparable with the `bench.sh` times above.

| Cold, forge, median ms | 1.05M unsegmented | 1.05M format 3 | 10.5M unsegmented | 10.5M format 3 |
|---|---:|---:|---:|---:|
| `star-lookup` | 15.4 | **14.9** | 20.4 | **12.7** |
| `employee-docs` | 13.2 | **11.7** | 16.8 | **12.2** |
| `values-star` | 9.8 | **7.7** | 10.1 | **7.6** |
| `path-plus` | 8.0 | **5.0** | 6.7 | **4.7** |
| `knows-reach` | 33.5 | **32.1** | 198.9 | **197.4** |
| `star-join` | 27.8 | **25.8** | **82.7** | 89.2 |
| `export-500k` | 121.8 | **120.4** | 129.8 | **127.7** |

*Measured on Forge (see [Run environment](#run-environment)).*

In the build that introduced format 3, `star-join` at 10.5M was 6% to 8% slower than on
unsegmented blocks, because its index join read up to a quarter of a block's segments one
by one before it read the block whole. The join now looks ahead over its ranges at the
first cold segment of a block and reads the block whole at once when they span more than
a quarter of it. Warm instruction counts per request stay within 0.969 to 1.024 of
unsegmented blocks, and a warm pass makes no read hint. The store at 10.5M grows by 3.0%,
from 300.6 MB to 309.7 MB, and the load takes 3.7 seconds with a peak of about 2.05 GB
either way.

| Cold, forge, 10.5M, median ms | Unsegmented | Format 3 before the lookahead | Format 3 with it |
|---|---:|---:|---:|
| `star-join` | 77.8 | 83.8 to 85.7 | 76.9 to 78.5 |
| `star-lookup` | 20.9 | 11.1 to 11.8 | 10.9 to 11.6 |
| `employee-docs` | 15.0 | 10.3 to 11.0 | 10.1 to 10.6 |
| `knows-reach` | 215.2 | 201.2 to 202.0 | 199.5 to 201.4 |

*Measured on Forge with `bench-regressions.py --cold`, 7 or 11 samples in interleaved
rounds of A, B, B and A; revisions for the unsegmented and format 3 builds appear in
[Run environment](#run-environment).*

Before it reports ready, `sparkles serve` now runs one query that reads no data on a
scratch in-memory dataset and maps its own code into memory, which costs about 100 MB of
shared file pages in the resident set. This improves the server's first request after a
start, which is what a cold row measures. The harness is unchanged. It still waits for
Oxigraph with the query `ASK{}`, which runs Oxigraph's query path once before the timed
request, and for Sparkles on `/$/ready`, and both engines answer the same timed queries as
before, so the comparison stays fair. The cold rows of `bench.sh` against Oxigraph, in two
rounds of five restarts per engine and query, show Sparkles ahead on all five queries.

| Cold, `bench.sh`, median of 10, ms | Oxigraph 1.05M | Sparkles 1.05M | Oxigraph 10.5M | Sparkles 10.5M |
|---|---:|---:|---:|---:|
| `star-lookup` | 20.26 | **10.69** | 20.02 | **9.15** |
| `values-star` | 7.52 | **4.68** | 6.94 | **3.95** |
| `employee-docs` | 19.16 | **7.99** | 18.37 | **8.73** |
| `path-plus` | 2.54 | **2.49** | 2.25 | **1.80** |
| `star-join` | 1,189.0 | **19.0** | 12,466.8 | **78.6** |

*Measured on Forge with Oxigraph from the repository's pinned packages (revisions in
[Run environment](#run-environment)). The build before the warm-up took 4.15 and 3.52 ms
on `path-plus` in the same rounds. These rows come from a separate run from the 28-query
table above, and they supersede its rows for these five queries.*

Across all 31 queries of `bench-regressions.py --cold`, the warm-up build ran every query
faster than the pre-warmup build, with a geometric mean ratio of 0.822 at 10.5M and 0.786
at 1.05M. [X07](../../specs/X07-cold-sparse-reads.md#first-request-after-a-start) has the
per-query numbers and the warm comparison, and the run record appears in
[Run environment](#run-environment).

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

The final build runs `group-avg` and `expr-agg-arg` at 10.5M within 0.5% of main warm and
no slower cold, with the instructions and cycles of main. Warm point lookups run 1.6% to 2.5%
more instructions for the check of cold segments, which
[item 516](../../ROADMAP-DETAILS.md#performance-follow-ups) covers. Revisions, binary hashes,
scripts and compressed samples appear in [Run environment](#run-environment).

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


## Short-query integration control

A quiet Intel control compares matched public builds after three queries crossed the
initial Namespace screen threshold. Ten longer Namespace rounds brought each below 10%.
Twelve interleaved Forge rounds with 200 timed requests per process then measured server
execution changes of −0.7% for `minus`, −0.3% for `star-lookup` and +2.8% for
`values-star`. Client time changed by −0.8%, +0.2% and −0.5%. The small `values-star`
change is about 0.4 microseconds at a 14-microsecond baseline and remains under roadmap
item 328.

These are internal comparisons on 1.05 million generated triples. They do not replace
the cross-engine tables. Both builds use identical compilers, run alone on Forge with
pinned server and client cores, and return matching sorted TSV answers for all three
queries (see [Run environment](#run-environment) for revisions and samples).

## Short-query check of the startup and credential changes

A Namespace screen of the batch that added bind-before-open startup and credential
expiry measured `values-star` about 16% slower in server time, 0.021 against 0.025 ms.
A pinned check on Forge did not reproduce a cost of that size. It built the common parent
of both changes, the flagged batch and the current head on the host with identical
compilers. The base then ran against each of the other two for 24 interleaved rounds of A,
B, B and A, with 200 timed requests per query and server process over 1.05 million
generated triples. Each side loaded its own store. The server and the client ran on
separate cores under the host's benchmark locks, and steal time was zero.

| query | base (ms) | `65e369db` (ms) | ratio | base (ms) | `1acdc38a` (ms) | ratio |
|---|---:|---:|---:|---:|---:|---:|
| `values-star` | 0.0143 | 0.0137 | 0.959 | 0.0140 | 0.0143 | 1.019 |
| `count-all` | 0.0041 | 0.0041 | 0.995 | 0.0042 | 0.0040 | 0.967 |
| `star-lookup` | 0.0579 | 0.0558 | 0.964 | 0.0579 | 0.0570 | 0.984 |
| `employee-docs` | 0.0315 | 0.0316 | 1.005 | 0.0314 | 0.0319 | 1.016 |
| `minus` | 0.2954 | 0.2951 | 0.999 | 0.2948 | 0.2964 | 1.006 |
| `path-plus` | 0.0091 | 0.0086 | 0.945 | 0.0091 | 0.0094 | 1.026 |
| `star-join` | 1.486 | 1.366 | 0.919 | 1.488 | 1.363 | 0.916 |

Each cell is the median server execution time over every sample of a side. The flagged
batch ran `values-star` 4.1% faster than the base and was slower in one round of 24. The
head ran it 1.9% slower, which is about 0.3 microseconds, and was slower in 18 rounds of
24 with round ratios from 0.939 to 1.065. The medians of the server processes of one
build spanned 10% to 13% of their own median, which is more than either change. Client
time is dominated by 2 ms of curl process start, and it moved by 0.4% or less on
`values-star`. All sorted answers match across the three builds.

The flagged batch is therefore not slower on Forge. The later drift is about the 2.8%
that the earlier [integration control](#short-query-integration-control) accepted under
roadmap item 328. The builds differ in both directions on the queries that take a few
microseconds, which matches code placement better than added work. `star-join` is 8%
faster in both builds. Revisions, binary hashes and compressed request samples appear in
[Run environment](#run-environment). These are internal comparisons and make no
cross-engine claim.

## Pinned checks of the screen flags of batches 19 to 29

Namespace screens of batches 19 to 29 flagged `path-plus`, `star-lookup`, `minus` and
`distinct-obj` on short queries, and item 856 measured a fixed cost on the four queries
under 0.01 ms. A pinned check on Forge ran each flag's pre-flag base against the main
branch at batch 30 for 24 interleaved rounds of A, B, B and A with 200 timed requests per
query and server process. Both builds of a pair loaded the same 1,052,807 generated
triples. The server ran on CPU 2 with one Rayon thread and the client on CPU 4, with
spinners on both, the host's benchmark locks held and zero steal time. Execution was the
server's default. All builds came from `scripts/nsc-build.sh` on the laptop with the same
compilers, and every answer matched across each pair.

A query under 0.3 ms passes when the upper end of the 95% interval of its ratio is at most
1.02 or its median added server time is at most 0.5 µs, the rule of the
[X14 acceptance gates](../../specs/X14-unified-executor/SPEC.md#acceptance-gates). The
interval is the t interval of the mean log round ratio over the 24 rounds. Each query is
judged on the pair of its own flag.

| query | base | base ms | 8baa5686 ms | ratio | 95% interval | added µs | slower rounds | result |
|---|---|--:|--:|--:|---|--:|--:|---|
| `path-plus` | 06ca04ef | 0.00982 | 0.01028 | 1.046 | 1.028 to 1.058 | 0.46 | 23 of 24 | pass |
| `star-lookup` | c2b5d7cf | 0.06188 | 0.06125 | 0.990 | 0.951 to 1.006 | −0.64 | 7 of 24 | pass |
| `distinct-obj` | f854145b | 0.00363 | 0.00413 | 1.137 | 1.121 to 1.160 | 0.50 | 24 of 24 | pass |
| `count-all` | 321508fe | 0.00431 | 0.00458 | 1.064 | 1.049 to 1.085 | 0.28 | 22 of 24 | pass |
| `distinct-obj` | 321508fe | 0.00376 | 0.00402 | 1.069 | 1.054 to 1.085 | 0.26 | 23 of 24 | pass |
| `predicate-counts` | 321508fe | 0.00430 | 0.00466 | 1.082 | 1.069 to 1.094 | 0.35 | 24 of 24 | pass |
| `predicate-subjects` | 321508fe | 0.00625 | 0.00652 | 1.043 | 1.034 to 1.052 | 0.27 | 24 of 24 | pass |

The `path-plus` and `distinct-obj` flags pass on added time alone, and `distinct-obj`
passes at 0.499 µs, at the limit of the rule. Its cost against its pre-flag base is real,
since all 24 rounds are slower, and it is of the same kind as item 856's. Against the
main branch before item 825, the four queries of item 856 are 0.26 to 0.35 µs slower with
nearly every round agreeing, which confirms the item's measurement at the batch 30 build.
Cross-checks in the same runs put `path-plus` 0.80 µs and `star-lookup` 2.5 µs slower
than that pre-item-825 base, 1.085 and 1.043 of its time.

`minus` takes one of two speeds for the life of each server process, about 0.25 ms or about
0.40 ms, in both builds of every pair. The two speeds match its cursor and eager execution
times in the [forge matrix](#forge-record-at-batch-30-against-cc94ac7f), so this is the
history of quick texts settling on one mode per process, as
[the execution mode of quick texts](#execution-mode-of-quick-texts-in-fresh-servers)
describes, and the pooled median depends on how many processes settle eagerly. Within each
mode, the batch 30 build runs `minus` at 0.2537 ms against 0.2530 ms for the pre-batch-21
base and at 0.4022 ms against 0.4048 ms, so the flags of batches 21 and 22 are not costs.
On the pre-item-825 base the slow mode takes 0.302 ms and on the item 825 merge build
0.402 ms, each in its own pair against the batch 30 build. The query-path changes between
those two commits are item 825's, and the rest are reasoner changes, so the eager mode of
`minus` most likely became about 0.10 ms slower with item 825. The matrix measures that
cost in every cell.

Binary hashes, per-mode medians of `minus` and compressed request samples are linked in
[Run environment](#run-environment). These are internal comparisons and make no
cross-engine claim.

## Eager-against-cursor matrix

`mise run bench:executors` is the rewrite gate of the executor paths and the oracle of
the unified executor, roadmap item 453, as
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
threads and at 10.5M triples on `minus` and `not-exists`. Item 534 covers the
streamed response's fixed cost, which the merged executor must not inherit. With item
240's buffered writers, separate atlas measurements at 1.05M triples with 12 threads show
streamed responses faster than eager ones on these four queries, as the
[engine results](../engine/RESULTS.md) record.

### Forge record after stages 1 and 3

Items 474 to 478 and 480 to 483 were screened on Namespace only, so the matrix ran again
on Forge alone after stages 1 and 3, serving as the baseline for stage 4. Both modes
returned the same answers in every cell, and no answer fingerprint changed against the
initial baseline. The comparison of execution times with `bench-gate.py compare` flagged
70 of 248 metrics at the 5% threshold. Sixty-one of them are queries under 0.3 ms, which
a single matrix cannot time to that precision, and item 524 measures them with the latency
harness of X14's decision D4.

Interleaved Forge A/Bs of the two builds reran the flags above 0.3 ms in eight or ten
rounds of A,B,B,A in each order. `order-by-full` at 10.5M triples with 12 threads read
1.012 in eager execution time and 0.956 in wall time, and 1.000 and 0.994 when streamed.
`expr-bind-group` and `lang-filter` at 1.05M read 0.988 and 0.997, `range-topk` and
`subquery-agg` at 10.5M read 1.005 and 1.011, and `optional-chain` at 10.5M with one
thread read 0.978. The flags were therefore noise of the single matrix run.

### Forge record after stage 4

The 12-thread cells of the matrix ran again on Forge alone with stage 4's mode-neutral
kernels. Both modes returned the same answers in every cell, and no answer fingerprint
changed. Against the stages 1 and 3 record, `bench-gate.py compare` flagged 34 of 124
execution times. Twenty-seven of them are queries under 0.3 ms. The other seven are eager
`lang-filter`, `regex-iri`, `star-join` and `subquery-agg` and streamed `lang-filter` at
10.5M triples, and six wall times of large eager answers, such as `export-500k` at 1.13.

Interleaved A/Bs on Forge then compared the stage with main at the merge commit in rounds
of A,B,B,A in each order with 12 threads. They traced the flags to three costs, which the
stage removed. The `application/x-sparkles+json` writer rebuilt each eager cell's key on
the checked path, which made eager `export-500k` 1.248 times as slow in wall time. Each
key of a regular-expression filter looked up its thread's copy of the program, which made
eager `regex-iri` at 1.05M triples 1.058 times as slow. A parallel map took pieces of at
least 4,096 rows, which left the FILTER of eager `subquery-agg` at 10.5M triples on five
of twelve threads and made it 1.12 times as slow. After the fixes, eager `export-500k`
read 1.0085 in wall time, and eager execution at 10.5M triples read 1.029 for
`subquery-agg`, 1.023 for `expr-bind-group`, 1.020 for `regex-iri`, 1.011 for
`lang-filter`, 0.995 for `expr-agg-arg` and 0.998 for `group-avg`. The same queries read
at most 1.011 when streamed at 10.5M triples, and with `star-join` at most 1.02 in both
modes at 1.05M triples. Item 682 holds the costs of 1% to 3% that remain in eager
execution at 10.5M triples. The latency harness of X14's decision D4 passed every query
under 0.3 ms except `star-lookup` at 1.019 in eager execution and 1.017 when streamed, and
eager `types-grouped` at 1.186, about 1.1 and 1.3 µs, which the
[per-query costs after stage 4](#per-query-costs-after-stage-4) follow up. Streamed
`expr-order-key` at 10.5M triples read 1.045 against the build before the mode-neutral
kernels, which item 680 investigates.

### Per-query costs after stage 4

The Forge check after stage 4 merged found the shortest queries 0.5 to 1.0 µs slower with
one thread than the main build before it, and eager `order-by-full` 3% slower with 12
threads. [X14's outcome](../../specs/X14-unified-executor/SPEC.md#per-query-costs-after-stage-4)
describes the five costs behind them and their fixes.

With one thread at 1.05M triples, in the latency harness of X14's decision D4, the fixed
build ran `count-all` at 0.924 of the pre-stage-4 base, `distinct-obj` at 0.948,
`path-plus` at 0.941, `predicate-counts` at 0.978 and `predicate-subjects` at 0.967.
`types-grouped` read 1.054, 0.38 µs more, which passes the D4 rule. `star-lookup` read
1.019 in two runs, 1.1 µs more with an upper bound of 1.026, against 0.988 for the build
before the last change, and item 696 follows the search loop whose alignment moved it.
With 12 threads at 1.05M triples, the fixed build ran the 30 queries at a geometric mean
of 0.959 of the stage-4 merge build, with eager `order-by-full` at 0.643, 8.8 ms against
13.7 ms, and every other query within 1.02 except `distinct-join` at 1.036, which item
696 follows. At 10.5M triples the eager costs of 2% to 4% that item 682 holds remained,
with `subquery-agg` at 1.040 of the pre-stage-4 base, `lang-filter` at 1.026, `regex-iri`
at 1.021 and `expr-bind-group` at 1.020.

The batch that followed changed no executor code. With one thread at 1.05M triples it ran
`count-all` at 0.966 of the stage-4 merge build, `distinct-obj` at 0.996,
`predicate-counts` at 0.958, `types-grouped` at 0.964 and `path-plus` at 1.020, 0.21 µs
more, so it added no cost to the short queries that the Namespace screen flagged.

### Grouping operator

The grouping operator of item 826 was compared with its base on Forge alone in an
interleaved A/B of release builds made on Wally with the same compilers, at 1.05M triples
with one thread, in twelve rounds of A,B,B,A with 200 timed requests per query and
server. Both builds returned the same answers to all six queries in both modes, and steal
was zero.

Eager `expr-bind-group` read 0.839 of the base, 0.50 ms against 0.60 ms, `expr-agg-arg`
0.888 and `group-avg` 0.906, with every round within 0.02 of those ratios. Eager
`expr-agg-arg` now keeps a running sum per group instead of collecting each group's rows,
and EXPLAIN marks it `[incremental]`. `group-avg` and `expr-bind-group` kept running state
in the base as well. Streamed, the same queries read 0.975, 1.004 and 0.980.
`types-grouped`, `predicate-counts` and `subquery-agg` keep their count plans and read
0.955 to 1.021 in both modes, within the spread of the base. Eager `subquery-agg` read
1.009 and streamed `predicate-counts` read 1.021. Eager `types-grouped` read 1.003, a
median of 0.02 µs more in this order of the A/B, under the 0.5 µs bound of the Intel rule.
The 12-thread cells of these queries come from the Forge matrix. Roadmap item 1067 follows
these small deltas.

An eager aggregate whose argument compares a variable with a constant IRI or holds an
EXISTS decoded that variable's column before it ran, and item 1098 removed that decode.
Its fix was compared on Forge with main and with the main build before the grouping
operator at 10.5M triples with one thread. Each pair ran three rounds of A,B,B,A with 42
timed requests per arm and mode, from builds made on Forge with the same compilers, and
every query returned the same answer in every server (revisions and run records in
[Run environment](#run-environment)).

| Query | Main | Fix | Fix/main | Before 826 | Fix/before |
|---|--:|--:|--:|--:|--:|
| Eager `SUM(IF(?p = ex:nobody, 1, 0))` | 60.06 ms | 15.05 ms | 0.251 | 16.10 ms | 0.942 |
| Eager BIND of the same `IF` and `SUM` | 60.94 ms | 15.21 ms | 0.250 | 59.97 ms | 0.253 |
| Eager `SUM(IF(EXISTS { ?p ex:authorOf ?d }, 1, 0))` | 917.92 ms | 866.92 ms | 0.944 | 870.70 ms | 0.998 |

The fix column comes from the pair with main. The ratios against the build before item
826 divide the other pair's fix medians, 15.16, 15.20 and 868.90 ms. Every round read
within 0.02 of these ratios except those of the first query against the
build before item 826, which read 0.988, 0.701 and 0.981. The fix leaves the queries that
read values within 0.99 to 1.01 of main, such as `SUM(STRLEN(?n))`, `SUM(?s * 2)` and
`expr-agg-arg`, and every streamed query above 0.3 ms within 0.98 to 1.01 of main. Streamed `sum-if` and the streamed
BIND form take about 13.5 ms in most server processes and 17 to 22 ms in some, in all
three builds, so the second pair's streamed ratios of 1.35 and 1.32 are noise that a round
below 1.0 shows. Against the build before item 826, eager `SUM(STRLEN(?n))` grouped by
employer reads 0.784, and eager `SUM(?s * 2)` reads 1.163, 57.9 ms against 49.7 ms, which
roadmap item 1099 follows. With one thread at 10.5M triples, the same pair reads 1.039 for
streamed `SUM(STRLEN(STR(?o)))`, 1.074 for streamed `expr-agg-arg`, 1.013 for streamed
`SUM(?s * 2)` and 1.008 for streamed `SUM(STRLEN(?n))`. The fix is slower in all three
rounds for each query. Item 1067 holds these costs and the 12-thread `group-avg` follow-up
from the [pinned forge comparison](#pinned-checks-and-drift-at-batch-37).

### Leaf cursors

The first part of item 829 was compared with its base on Forge alone, under the host's
heavy lock, comparing main (A) against the part-1 leaf-cursor build (B) before a cursor
returned the count on two variables to the eager kernel, using matched release builds made
on Stanley. A first pass ran the 31-query matrix at 1.05M triples with one thread in eight
rounds of A,B,B,A in each mode, and the text, geo and vector scripts in one A,B,B,A round
per mode with 12 threads and with one. A confirmation then ran the synthetic queries under
0.3 ms, the ones over it that the first pass flagged and the vector queries in twelve
rounds of A,B,B,A in both orders, with 200 timed requests per query and server for the
synthetic queries and 50 for the vector queries, and `scripts/x08-gates/combine.py`
removed the position bias. Every server returned the same answers in every run.

`mise run bench:request-insn` counted the instructions per request of the same two
binaries on stanley, in eight rounds of A,B,B,A with 50 requests per query and server.
Streamed `distinct-join`, `employee-docs`, `expr-bind-group`, `values-star` and
`star-lookup` run 0.6% to 1.9% more instructions, and every other counted query runs
the same count within the host's noise floor. Eager execution runs the same count as the
base on every counted query.

The confirmation's real costs in server time are these, where the item column names the
roadmap item that holds each one. Costs under 0.3 ms within the cap of item 1074, with both modes of a
query counted together, are its lines, each a kept-path cost without a profile. Instructions are the stanley ratio, and
the vector store was not counted.

| Query | Mode | Base | Tip/base | 95% interval | Added | Instructions | Item |
|---|---|--:|--:|---|--:|--:|---|
| `distinct-join` | streaming | 3.75 ms | 1.035 | 1.035–1.036 | 131 µs | 1.011 | 1160 |
| `distinct-join` | eager | 3.57 ms | 1.022 | 1.021–1.023 | 78 µs | 1.000 | 1161 |
| `lang-filter` | streaming | 1.79 ms | 1.028 | 1.027–1.029 | 50 µs | 1.000 | 1161 |
| `lang-filter` | eager | 1.79 ms | 1.027 | 1.026–1.028 | 48 µs | 1.000 | 1161 |
| `star-join` | eager | 1.39 ms | 1.019 | 1.016–1.022 | 27 µs | 1.000 | 1161 |
| `star-join` | streaming | 1.41 ms | 1.013 | 1.010–1.016 | 18 µs | 1.001 | 1160 |
| `regex-iri` | eager | 3.72 ms | 1.011 | 1.009–1.011 | 39 µs | 1.000 | 1161 |
| `regex-iri` | streaming | 3.72 ms | 1.010 | 1.008–1.010 | 36 µs | 1.000 | 1161 |
| `contains` | eager | 2.53 ms | 1.006 | 1.006–1.007 | 16 µs | 1.000 | 1161 |
| `contains` | streaming | 2.53 ms | 1.006 | 1.006–1.007 | 16 µs | 1.000 | 1161 |
| `minus` | eager | 0.36 ms | 1.008 | 1.003–1.010 | 2.7 µs | 1.000 | 1161 |
| `expr-bind-group` | streaming | 0.36 ms | 1.013 | 1.009–1.015 | 4.7 µs | 1.013 | 1160 |
| `employee-docs` | streaming | 0.041 ms | 1.039 | 1.030–1.053 | 1.6 µs | 1.019 | 1160 |
| `star-lookup` | streaming | 0.063 ms | 1.032 | 1.027–1.037 | 2.0 µs | 1.006 | 1160 |
| `star-lookup` | eager | 0.059 ms | 1.018 | 1.012–1.026 | 1.0 µs | 1.000 | 1161 |
| `values-star` | streaming | 0.020 ms | 1.052 | 1.041–1.063 | 1.0 µs | 1.010 | 1160 |
| `q-ef-256` | streaming | 0.57 ms | 1.006 | 1.001–1.009 | 3.2 µs | | 1162 |
| `q-exact-true` | eager | 10.8 ms | 1.001 | 1.000–1.002 | 13 µs | | 1162 |
| `q-ef-128` | eager | 0.22 ms | 1.006 | 1.003–1.010 | 1.3 µs | | 1074, 1162 |
| `q-ef-128` | streaming | 0.23 ms | 1.007 | 1.002–1.012 | 1.6 µs | | 1074, 1162 |
| `q-ef-64` | eager | 0.11 ms | 1.012 | 1.007–1.018 | 1.3 µs | | 1162 |
| `q-ef-64` | streaming | 0.11 ms | 1.011 | 1.004–1.016 | 1.3 µs | | 1162 |
| `q-ef-32` | eager | 0.071 ms | 1.009 | 1.006–1.020 | 0.65 µs | | 1162 |
| `q-ef-32` | streaming | 0.075 ms | 1.013 | 1.008–1.022 | 0.99 µs | | 1162 |
| `q-ef-16` | eager | 0.053 ms | 1.012 | 1.003–1.017 | 0.61 µs | | 1162 |
| `q-ef-16` | streaming | 0.056 ms | 1.016 | 1.010–1.030 | 0.91 µs | | 1162 |

The other confirmed queries read as noise by the Intel rule, with an interval that
reaches 1.0 or a median added time of at most 0.5 µs, and `subquery-agg` reads 0.988
eager and 0.996 streamed. The confirmation's wall times are curl's transfer times, which split between
about 1 and 2 ms for many of the short queries, so their medians can move by a whole
step between servers. Over that column, every vector query reads within 1.0006 of the
base, and five synthetic queries read as real costs, which item 1161 holds beside their
server time.

| Query | Mode | Base wall | Tip/base | 95% interval | Added | Item |
|---|---|--:|--:|---|--:|---|
| `predicate-counts` | streaming | 1.78 ms | 1.160 | 1.028–1.359 | 285 µs | 1161 |
| `distinct-join` | eager | 5.23 ms | 1.018 | 1.014–1.023 | 92 µs | 1161 |
| `regex-iri` | streaming | 4.91 ms | 1.009 | 1.001–1.012 | 43 µs | 1161 |
| `contains` | streaming | 3.75 ms | 1.007 | 1.0001–1.0121 | 26 µs | 1161 |
| `contains` | eager | 3.70 ms | 1.005 | 1.004–1.013 | 20 µs | 1161 |

Streamed `predicate-counts` reads as noise in server time and runs the same instructions
as the base, and between 35% and 72% of the requests to each of its servers took the
upper step, so its wall-time cost waits for a rerun that separates the step from the
build.

The script rerun timed the text, geo and vector scripts again on Forge with the same two
binaries, in three rounds of A,B,B,A, B,A,A,B and A,B,B,A over one store per script,
which gives six pairs per query. The ratios are of client wall time, which includes the
start of a curl process per request, and a configuration is slower when every pair is
above 1. Of the 88 configurations, 80 read as noise, 5 as faster and 3 as slower, and
every server returned the same answers. Two of the slower ones are real costs that item
1162 holds.

| Script | Query | Mode | Threads | Base | Tip/base | Pairs | Same-binary spread | Item |
|---|---|---|--:|--:|--:|---|--:|---|
| geo | `q6-touching-counties` | eager | 1 | 1,937 ms | 1.012 | 1.000 to 1.019 | 0.8% | 1162 |
| vector | `q-ef-64` | eager | 1 | 9.85 ms | 1.080 | 1.013 to 1.737 | 78% | 1162 |

The wall times of eager `q-ef-64` with one thread are bimodal within a server, so its
ratio is unsteady, and the confirmation above measured 1.2% more server time for it. The
third slower configuration is streamed geo `q9-star` with 12 threads, which read 1.144
pooled, with pairs from 1.002 to 1.504 and a same-binary spread of 13.9%.

A `q9-star` rerun then timed that query alone on Forge at 12 threads for three builds:
the earlier base, current main and the tip of item 829's first part on that main. It ran
six rounds in which the builds rotate through the positions, with 25 timed requests for
each of 12 server processes per build and mode. Its ratios have a 95% bootstrap interval
over server processes. The tip against main, item 829's own cost, reads 0.966 streamed,
with an interval of 0.944 to 0.991, and 1.006 eager, with an interval of 0.975 to 1.044,
so the item adds no cost to the query. The server without the spatial rewrites runs the
same plan and reads 0.971 and 0.982.

Main against the earlier base reads 1.078 streamed, with an interval of 1.011 to 1.134
that excludes 1.0, so main's changes since the base slow the streamed query, and item 1235
investigates it. The requests of every build split between a fast mode under 22 ms and
a slow mode of 26 to 30 ms. Streamed, 70 of the base's 300 requests take the fast mode
against 22 of main's, and the base's servers differ from each other by up to 40.7%.
Within the slow mode alone main reads 1.031 of the base, with an interval of 0.993 to
1.080, so most of the difference is how often main's servers reach the fast mode. The
run's CPU samples show no correlation between a server's median and its share of P
cores, though with one indexed streamed server whose median is under 22 ms they cannot
rule out placement of single requests, so the cause of the fast mode is open. The tip
against the base reads 1.042 streamed, with pairs from 0.834 to 1.376, and 0.997 eager.

The same confirmation compared the tip's eager and streamed `CountJoin` in both orders.
The streamed count of `{ ?a foaf:knows ?b . ?b foaf:knows ?a }`, a merge join on two
variables, took 1.813 of the eager time, 9.58 ms against 5.28 ms, with an interval of
1.807 to 1.815, and it runs 2.26 times the instructions of the base, which counted it
eagerly in both modes. Item 1129 follows it, and until it lands a cursor runs the eager
kernel for a count over a merge join on two or more variables, so streamed execution no
longer takes the path measured here. The streamed count of
`?a foaf:knows ?b FILTER(?a != ?b) ?b ex:worksFor ?o` took 0.151 of the eager time, 8.4 ms
against 55.3 ms, and `two-hop-count`, which counts from key runs in both modes, read
0.991. Automatic execution kept both counts eager when this was measured and has
streamed both since it streams every query, and the record keeps the plans of both
queries in each mode.

### Per-query floor cache

The shared floor cache of item 1069 was compared on Forge with its base, with a probe
build of the direct comparison of two string keys on that base, and with an earlier build
of the item that gave each worker a map of its own. The cells were interleaved A/Bs of
release builds made on Forge with the same compilers, at 1.05M triples in five A,B,B,A
rounds of ten timed requests per query and server. Every cell returned the same answers
from both builds, and steal was zero. The table gives server execution time as a ratio of
the shared-table build to the comparison build.

| Cell | `str-pair-lt` | `str-pair-names` | `str-pair-colleague` |
|---|--:|--:|--:|
| Streaming against the base, one thread | 0.815 | 0.517 | 1.042 |
| Eager against the direct comparison, one thread | 0.778 | 0.512 | 0.991 |
| Streaming against the base, 12 threads | 0.935 | 0.777 | 1.065 |
| Eager against the base, 12 threads | 0.843 | 0.636 | 0.802 |
| Streaming against the per-worker maps, one thread | 0.907 | 1.053 | 0.952 |
| Eager against the per-worker maps, one thread | 0.908 | 1.097 | 0.931 |

In every cell, each round of these three queries agreed in direction with its median. Streaming `str-pair-names`
took 29.8 ms against the base's 57.7 ms with one thread and 24.5 ms against 31.6 ms with
12 threads. `str-filter-two`, which the floors do not reach, read 1.000 in streaming and
0.999 in eager execution with one thread, and 1.014 in streaming execution with 12 threads
in all five rounds. `bind-two` and `order-lcase` at 12 threads read 0.992 to 1.037 with
rounds on both sides of 1 and spreads of 8% to 94%.

The 37-query screens compared the per-worker-maps build with its base and have not been
run on the shared-table build, alongside item 678's paired layout check (revisions and
summaries in [Run environment](#run-environment)). The screens against the base ran three
rounds and read a geometric mean of 0.980 in streaming and 0.970 in automatic execution,
with no query 10% slower, and automatic `str-pair-colleague` read 0.777. Roadmap item
1088 follows the streaming cost of `str-pair-colleague`, whose names rarely repeat, and
item 1089 follows the 12-thread cost of `str-filter-two` and the costs of 0.2% to 2.8%
that the screens found in queries the floors do not reach, together with item 678's costs
on `lang-filter`, `str-filter-two` and `distinct-join` of 1.8% to 2.9%. Automatic
`str-filter-two` spread by 22% to 23% between server processes of one build, which item
1087 follows.

Item 1140 shipped sample-based initial sizing and direct entry migration on growth for
the shared floor table, leaving the Forge table above as historical evidence for the
earlier builds. On `atlas` at 1.05M triples in twelve alternating ABBA and BAAB rounds of
16 measured requests per query and server process, with four processes per round across
12 rounds, the item 1140 build against its own base returned byte-identical sorted TSV
answers across every cell and control, and the follow-up commit only extracted an inline
stratum-bounds helper and tightened a unit test. Both one-thread A/B cells stayed within
the 3% spread limit at 1.79% in streaming execution and 1.77% in eager execution, whereas
the separate six-round, 12-request-per-process `streaming-1t` A/A control failed at 4.55%
and `eager-1t` A/A passed at 1.45%. Against its base, `str-pair-names` improved by 3.0%
in streaming execution at 0.970×, 27.40 against 28.23 ms with a 95% interval of 0.966 to
0.974 and 0.975× instructions, and by 10.0% in eager execution at 0.900×, 24.95 against
27.68 ms with a pooled ratio of 0.901×, a 95% interval of 0.896 to 0.903 and 0.918×
instructions, faster in all twelve rounds in both modes. Eager `str-pair-lt` stayed flat
at 1.000× and streaming `str-filter-two` crossed 1.0 at 1.002×. That Atlas comparison
qualifies only the item 1140 range on `atlas` and does not establish recovery of the
separate Forge gap against the per-worker-maps build. Both 12-thread cells failed the 3%
spread diagnostic without a repeat run, with A/B spreads of 7.19% in streaming and 40.50%
in eager execution against 9.37% and 25.30% in their A/A controls, leaving their ratios,
such as eager `str-pair-names` at 0.954×, as observations from cells that failed the
diagnostic. Six small one-thread observations whose added time under
`pooled base median × (order-balanced ratio − 1)` and on paired round medians exceeded
0.5 µs despite unchanged or lower instruction counts move to item 1089. Eager
`str-pair-colleague`, at +36.6 µs against its valid A/A control's +22.6 µs with
overlapping 95% intervals, awaits confirmation, and the
[X14 Outcome](../../specs/X14-unified-executor/SPEC.md#outcome) lists each line.

### Forge record at batch 30 against cc94ac7f

The matrix ran on Forge alone for the fixed pre-item-825 baseline that the
[X14 acceptance gates](../../specs/X14-unified-executor/SPEC.md#acceptance-gates) compare
every later main branch with, and then for the main branch at batch 30. Both runs used
the same scripts, data and matched release builds made on the laptop and copied to Forge.
Both modes returned the same answers in every cell of both runs, and no answer
fingerprint changed.

Against the fixed baseline, `bench-gate.py compare` flagged 67 of 248 execution times
(comparisons and run records in [Run environment](#run-environment)). Forty-three of them
are queries under 0.3 ms, which the matrix's ten timed requests per server cannot
resolve. The flags above 0.3 ms are the drift of batches 17 to 30 from the baseline.

| query | mode | cells | ratio to cc94ac7f | cc94ac7f ms | 8baa5686 ms |
|---|---|---|--:|--:|--:|
| `minus` | eager | all four | 1.30 to 1.42 | 0.31 to 3.30 | 0.41 to 4.30 |
| `lang-filter` | both | one thread | 1.12 to 1.13 | 1.64 and 16.0 | 1.83 and 18.0 |
| `lang-filter` | either | 12 threads | 1.07 to 1.11 | 0.73 and 2.91 | 0.81 and 3.12 |
| `regex-iri` | both | one thread | 1.09 to 1.11 | 3.48 and 34.5 | 3.80 and 38.2 |
| `optional-chain` | streaming | three of four | 1.06 to 1.12 | 1.95 to 22.5 | 2.06 to 25.3 |
| `optional-count` | streaming | three of four | 1.05 to 1.06 | 0.52 to 5.18 | 0.54 to 5.45 |
| `distinct-join` | both | 1.05M, 12 threads | 1.05 and 1.07 | 3.58 and 3.77 | 3.76 and 4.02 |

Every server process of a cell agrees on `minus`, and with one thread on `regex-iri`,
`lang-filter` and streamed `optional-chain`. With 12 threads the process medians of the two
builds overlap for `lang-filter` and streamed `optional-chain`. Eager `minus` took 0.31 ms
in each process of the fixed baseline at 1.05M triples with one thread and 0.41 ms in each
process at batch 30, and the pinned checks place this cost in the range of item 825. The
same cells are faster at 10.5M triples with 12 threads, where `order-by-full` takes 0.56
to 0.58 of its time in both modes and eager `optional-chain` 0.56, and four of the eight
cells and modes of `export-500k` are 7% to 15% faster in execution. Eager `optional-chain`
at that size varied from 38.6 to 47.6 ms between processes of the baseline. The earlier
stages 1 and 3 record took 28.5 ms there, but its compilers differ, so that ratio is not a
measurement of the code. In wall time, streamed `export-500k` is 5% to 6% slower in all
four cells and `lang-filter` and `regex-iri` 10% to 12% slower at 10.5M triples with one
thread.

### Forge record at batch 33 against cc94ac7f

The matrix ran on Forge alone for the main branch after batches 32 and 33, and then for
the main branch before batch 32. Both runs used the scripts and data of the batch-30 runs
and matched release builds made on the laptop. The engine before batch 32 differs from
batch 30 only in the OWL classifier, which no synthetic query runs, so their ratios show
how far two Forge runs of the same query code differ on different days. Both modes
returned the same answers in every cell of both runs, and every answer fingerprint equals
that of the fixed baseline. These are separate runs, not interleaved pairs, so their
ratios locate candidates and do not measure costs.

Between the two runs of the same query code, every one-thread execution time above 0.3 ms
read 0.98 to 1.02, apart from eager `export-500k`, whose 2 ms of execution inside a 230 ms
request read 0.94 and 1.10. With 12 threads, eight of the 85 cell times above 0.3 ms read
1.05 or more, up to 1.17 for streamed `order-by-full` at 10.5M triples. The streamed wall
times of `export-500k`, `optional-chain` and `order-by-full` in the pre-batch-32 run were
2% to 6% lower than in the batch-30 run in every cell.

Against the pre-batch-32 run, batch 33 ran several eager grouping queries faster with one
thread. Eager `expr-bind-group` read 0.84 and 0.85, eager `optional-count` 0.86,
`group-avg` 0.89 and 0.93, `expr-agg-arg` 0.89 and 0.90 and eager `minus` 0.89. The table
lists every time above 0.3 ms that batch 33 ran at least 2% slower than both runs of the
earlier code, with each of its four server processes slower than every process of those
two runs.

| query | mode | cell | 8baa5686 | eda22fce | bccc5f7b | ratio to eda22fce |
|---|---|---|--:|--:|--:|--:|
| `order-by-full` | eager | 10.5M, 12 threads | 108.7 ms | 121.7 ms | 146.4 ms | 1.203 |
| `order-by-full` | eager | 1.05M, 12 threads | 8.77 ms | 8.75 ms | 9.42 ms | 1.076 |
| `class-predicates` | streaming | 1.05M, 12 threads | 1.020 ms | 1.006 ms | 1.052 ms | 1.046 |
| `group-avg` | streaming | 10.5M, 12 threads | 37.72 ms | 37.88 ms | 39.08 ms | 1.032 |
| `group-avg` | streaming | 10.5M, one thread | 37.23 ms | 36.93 ms | 37.98 ms | 1.029 |
| `export-500k` | streaming | 10.5M, one thread | 0.400 ms | 0.404 ms | 0.418 ms | 1.035 |
| `export-500k` | streaming | 1.05M, one thread | 0.395 ms | 0.393 ms | 0.403 ms | 1.024 |
| `not-exists` | streaming | 1.05M, 12 threads | 0.793 ms | 0.797 ms | 0.813 ms | 1.021 |
| `expr-order-key` | streaming | 10.5M, 12 threads | 10.96 ms | 11.04 ms | 11.27 ms | 1.021 |

In wall time the same test selects streamed `order-by-full` at 10.5M triples with 12
threads, 1.151 of the pre-batch-32 build, eager `order-by-full` there, 1.063, streamed
`group-avg` there, 1.035, and streamed `optional-chain` there, 1.072. Streamed
`export-500k` read 1.049 to 1.085 of pre-batch-32 in wall time in all four cells and
1.017 to 1.021 of batch 30, and in three of the four cells every server process of batch
33 was slower than every process of both runs. Row 1063 puts the cost of item 1039, which
batch 32 merged, at about 3% of streamed `export-500k` execution time with wall time
unchanged, and row 1067 holds small streamed grouping costs. An interleaved Forge A/B of
the pre-batch-32 and batch-33 builds decides which of these differences are costs of the
code.

Against the fixed baseline, `bench-gate.py compare` flagged 75 of 248 execution times, 51
of them under 0.3 ms (comparison files in [Run environment](#run-environment)). The table
lists all 24 flags above 0.3 ms.

| query | mode | cells | ratio to cc94ac7f | cc94ac7f ms | bccc5f7b ms |
|---|---|---|--:|--:|--:|
| `minus` | eager | all four | 1.16 to 1.28 | 0.31 to 3.30 | 0.37 to 3.91 |
| `lang-filter` | both | one thread | 1.09 to 1.10 | 1.64 and 16.0 | 1.79 and 17.6 |
| `lang-filter` | streaming | 1.05M, 12 threads | 1.12 | 0.73 | 0.82 |
| `regex-iri` | both | one thread | 1.08 to 1.10 | 3.48 and 34.5 | 3.75 and 37.8 |
| `regex-iri` | streaming | 1.05M, 12 threads | 1.07 | 0.96 | 1.03 |
| `optional-chain` | streaming | three of four | 1.06 to 1.12 | 1.95 to 25.5 | 2.06 to 27.6 |
| `optional-count` | streaming | three of four | 1.06 to 1.08 | 0.56 to 5.18 | 0.60 to 5.52 |
| `class-predicates` | streaming | 1.05M, 12 threads | 1.07 | 0.99 | 1.05 |
| `class-predicate-list` | streaming | 1.05M, 12 threads | 1.05 | 0.98 | 1.03 |
| `order-by-full` | eager | 1.05M, 12 threads | 1.06 | 8.92 | 9.42 |
| `export-500k` | eager | 10.5M, one thread | 1.08 | 2.21 | 2.39 |

Eager `minus` read 1.30 to 1.42 of the baseline in the batch-30 record and 1.16 to 1.28
here. With one thread, every server process of a cell agrees on `lang-filter`, `regex-iri`
and streamed `optional-chain`, and their ratios to the baseline are within 0.04 of those
in the [batch-30 record](#forge-record-at-batch-30-against-cc94ac7f). At batch 33, item
1072 recorded `lang-filter` at about 2.5% slower after item 678. Costs on `regex-iri` and
streamed `optional-chain` and `optional-count` had no rows. The drift of the four queries
from the baseline exceeded the costs that [row 1074](../../ROADMAP-DETAILS.md#performance-follow-ups) counted and
prompted the [pinned interleaved run](#pinned-checks-and-drift-at-batch-37). In wall time,
streamed `export-500k` is 7% to 9% slower than the baseline in all four cells, and
`lang-filter` and `regex-iri` 9% slower at 10.5M triples with one thread.

### Pinned checks and drift at batch 37

Forge ran eleven interleaved pairs alone under its benchmark and build locks, in rounds of
A,B,B,A, with matched release builds of the matrix recipe made on the laptop. For every
pair, the sorted TSV answers of both builds have the same checksums, and the timed
responses were not compared. A query whose arm medians are both under 0.3 ms is judged by
the D4 rule of the pinned checks above. Otherwise a ratio of 1.05 or more fails, and a
lower ratio that is slower in every round is a confirmed cost that needs a roadmap row.
The record's `verdict.txt` applies this rule to the output of `analyze.py`, whose own
verdict field tests only the ratio above 0.3 ms (see [Run environment](#run-environment)
for revisions and run files).

The screen flags of batches 33 and 35 pass. Against the main build before batch 32, batch
33 runs `types-grouped` at 0.984 eager and 0.969 streamed. Under automatic execution it
reads 1.030 with an interval that reaches 1.037, and it passes because the added time is
0.22 µs. Against the main build before batch 35, `subquery-agg` reads 0.997 under
automatic execution and 1.001 streamed, with intervals that reach 1.0.

The pairs of pre-batch-32 and batch-33 builds rerun the candidates above 0.3 ms that the
[batch-33 record](#forge-record-at-batch-33-against-cc94ac7f) listed, apart from streamed
`group-avg` and `export-500k` at 10.5M triples with one thread, which have no pair. Every
ratio is below 1.05, and two are confirmed costs.

| query | mode | cell | ratio | rounds slower |
|---|---|---|--:|--:|
| `export-500k` | streaming | 1.05M, one thread | 1.032 | 12 of 12 |
| `group-avg` | streaming | 10.5M, 12 threads | 1.022 | 8 of 8 |
| `expr-order-key` | streaming | 10.5M, 12 threads | 1.022 | 7 of 8 |
| `order-by-full` | streaming | 10.5M, 12 threads | 1.009 | 7 of 8 |
| `order-by-full` | eager | 10.5M, 12 threads | 1.001 | 4 of 8 |
| `order-by-full` | eager | 1.05M, 12 threads | 1.003 | 6 of 12 |
| `class-predicates` | streaming | 1.05M, 12 threads | 1.006 | 9 of 12 |

Row 1063 holds the `export-500k` cost and row 1067 the `group-avg` cost. The pairs
span batches 32 and 33. Batch 32 merged items 826, 678 and 1039, which are
starting points for investigating `group-avg`. Streamed
`expr-order-key` has an interval from 1.010 to 1.031 but is faster in one of eight rounds,
which the rule above counts as noise. Eager `order-by-full` at 10.5M triples, which the
separate matrix runs read at 1.20, reads 1.001 here with an interval from 0.994 to 1.007.

The pair of the fixed baseline and main at batch 37 measures the drift of streamed
queries since the fixed baseline with one thread at 1.05M triples.

| query | cc94ac7f ms | 71c277b0 ms | ratio | 95% interval | rounds slower | row |
|---|--:|--:|--:|---|--:|---|
| `optional-chain` | 1.940 | 2.096 | 1.081 | 1.076 to 1.085 | 12 of 12 | 1202 |
| `optional-count` | 0.517 | 0.545 | 1.056 | 1.052 to 1.059 | 12 of 12 | 1203 |
| `regex-iri` | 3.476 | 3.593 | 1.034 | 1.031 to 1.038 | 12 of 12 | 1204 |
| `lang-filter` | 1.632 | 1.679 | 1.029 | 1.027 to 1.031 | 12 of 12 | 1204 |
| `export-500k` | 0.417 | 0.398 | 0.956 | 0.952 to 0.959 | 0 of 12 | none |

Each ratio is the whole drift since the fixed baseline. The
[separate timing of item 678](../../specs/X14-unified-executor/SPEC.md#charged-query-state-and-chunked-live-reservations)
compares `lang-filter` against that item's own base. Roadmap item 1089 tracks that cost.
The share of the 1.029 endpoint ratio attributable to item 678 remains unresolved. The
separate matrix runs at batches 30 and 33 read `lang-filter` and `regex-iri` at 1.08 to
1.12 of the fixed baseline in the same cells, against 1.03 here. Their instruction counts
are nearly flat from batch 30 to batch 37, so the gap between the two methods is not
explained. The 10.5M and 12-thread cells of these four queries have no interleaved pair.
In wall time this pair reads 0.650 for `optional-chain` and 0.543 for `export-500k`, over
every change from the fixed baseline to batch 37. The Atlas comparison of the buffered
cursor writer in the
[streamed response section](../../specs/X14-unified-executor/SPEC.md#the-streamed-response-cost)
measures item 240 on its own and does not divide this difference. Server execution time
covers the cursor's batches and leaves out the writer and its term cache.

Attribution counts on the laptop measure instructions per request, streamed with one
Rayon thread at 1.05M triples, comparing consecutive matrix builds from the fixed baseline
to batch 37 and cached screen builds across the earlier window. Counts locate a change in
the code, and only the Forge pair sizes a cost.

- On `optional-count`, the item 825 merge step adds 4.4%, and no other adjacent step in
  the screen ladder adds more than 0.3%. The range holds item 825 and the Horn classifier
  with individuals, which no synthetic query runs.
- On `optional-chain`, the same range adds 0.5% while `export-500k` stays flat. The matrix
  step across batch 35 adds another 0.55% to `optional-chain` and 0.47% to `export-500k`,
  and from the fixed baseline to batch 30 the whole request runs 0.16% fewer instructions.
  Most of this request is the writer, so these totals do not show where the query's own
  instructions changed.
- On `lang-filter` and `regex-iri`, batch 21 adds 1.8% and 1.6%, and no other adjacent
  step in the screen ladder adds more than 0.06%. Item 948 changed the checked vocabulary
  decode in that batch and is a candidate that its own comparison would confirm.

Flat profiles of the fixed baseline and batch 37 on the laptop's performance cores,
sampled on user-space instructions, name the code without isolating the execution window
(attribution records and profiles in [Run environment](#run-environment)). In the fixed
baseline the cursor joined `optional-chain` through its own hash index in
`cursor::binary`. At batch 37 it joins through the `join::hash` kernels that item 825
added, which build a partitioned index. The join symbols, counting the merge bounds and
zipper on both sides, take an estimated 8.9 million instructions per request against 6.9
million. The count of `optional-count` moved from the cursor's grouping count over
`zipper::lower_bounds` to `join::merge::count` and `join::merge::bounds`, and those
symbols with the zipper take an estimated 4.1 million instructions per request against 3.8
million. The merge keeps both kernel families, so both costs are on the kept path. The
filter profiles do not locate the added instructions, so row 1204 is on the kept path by
default. The laptop carried other work, so the cycle profiles are not measurements.

### Execution mode of quick texts in fresh servers

The Namespace screen of the batch that merged items 679 and 454 against the preceding
main flagged `expr-bind-group` at 1.465 in server execution time with identical answers.
Its plan did not change. Each server process answered it either as a cursor in about 0.41
ms of execution or eagerly in about 0.65 ms for its whole life, and more processes of the
batch answered it eagerly. The server's history of quick texts ran a text's first run as
an automatic cursor and its second eagerly, and kept whichever of those two single runs
was faster. The first cursor run is cold, and with item 454 it took about 0.2 ms longer,
so it lost to the eager run in most fresh servers. The history now gives the slower mode a
second run before a quick text settles, as the
[X06 outcome](../../specs/X06-benchmark-coverage.md#query-threads-on-hybrid-cores)
describes.

All runs used one Rayon thread with the server on CPU 2, the client on CPU 4 and spinners
on both, at 1.05M triples. The Atlas runs went through `scripts/nsc-bench-remote.sh` while
an unpinned single-threaded job ran there. The Wally builds used `scripts/nsc-build.sh`,
and the batch server binary matches the merge of item 454 since the batch tip changed only
a Kotlin test (binary hashes and run files in [Run environment](#run-environment)).

| build | commit | built on | sha256 |
|---|---|---|---|
| main, the screen's own binary | 125edd41 | the laptop | 9403375b8dbb728f39b876e085142a6ba289833022e1b5b8435dfb8331093bf1 |
| the batch, the screen's own binary | cf033f12 | the laptop | ce66ebae0524d84c18f3bd02c737cfce5522a102913a746a71580e189d174225 |
| main | 125edd41 | wally | 9af0131fa4215f251b392a561011fae8829dce2140b9ee37495411a3ce1dfba6 |
| the merge of item 679 | 40ca3535 | wally | faeb8132307af95ab96b4ad3be52553e9bb276bb391d172dfc1f5d76e1f6e538 |
| the batch | cf033f12 | wally | 91eff3a9d9f4c862f588ee6a1353aae55206b1765ca90257249ad97f4a7fbcb7 |
| the fix | 6b8f86e6 | wally | dde7a5a390d025dae553cee72258dd50052ccda14ea8d6e316150dda00c07768 |

Five fresh servers of each Wally build each answered six requests of `expr-bind-group`
without a warm-up. A sequence lists each request's mode, `C` for a cursor and `E` for
eager.

| build | first cursor run, median total ms | mode sequences |
|---|--:|---|
| 125edd41 | 0.98 | `CECCCC` four times and `CEEEEE` once |
| 40ca3535 | 1.01 | `CECCCC` four times and `CEEEEE` once |
| cf033f12 | 1.19 | `CEEEEE` four times and `CECCCC` once |
| 6b8f86e6 | 1.20 | `CECECC` five times |

With `SPARKLES_DISABLE_OPTIMIZATIONS` set to the 454 switches `set_remainders`,
`node_sets`, `key_backoff` and `characteristic_sets`, the first cursor run took a median
of 1.18 ms on the batch build and 0.98 ms on the item 679 merge build over eight fresh
servers each. With each build serving a copy of the other's store, main over the batch
store (which holds the `correlations` member) took 0.98 ms and the batch over main's store
(which lacks it) took 1.02 ms, against 0.98 and 1.18 ms over their own stores. The stores'
index files are identical, and only `stats.json`, `meta.json` and `commit.json` differ.
The cost therefore needs both the code of item 454 and its statistics in the store. With
perf attached to a ready server, which changes the timing itself, the first request ran
11.75 million user-space instructions on main and 11.72 to 11.79 million on the batch
build in three servers each, with no more user-space cycles. Item 708 looks for that cold
cost.

The interleaved A/Bs ran 8 rounds of A,B,B,A with 3 warm-ups and 40 timed requests per
query and server process, once with the candidate second and once with it first, and give
the candidate's execution time over the base's as the square root of the two runs' median
per-round ratios, with a 95% bootstrap interval. This is the rule of
`scripts/x08-gates/combine.py` with a minimum of 8 rounds. A process counts as eager when
its median execution time of `expr-bind-group` passed 0.5 ms. Every run's servers returned
the same answer fingerprints.

| base | candidate | query | base ms | ratio | 95% interval | eager processes of the base | eager processes of the candidate |
|---|---|---|--:|--:|---|--:|--:|
| 125edd41, laptop | cf033f12, laptop | `expr-bind-group` | 0.638 | 1.173 | 0.982 to 1.363 | 13 of 32 | 24 of 32 |
| 125edd41, laptop | cf033f12, laptop | `expr-order-key` | 1.331 | 1.004 | 0.975 to 1.025 | | |
| 125edd41, laptop | cf033f12, laptop | `group-avg` | 3.664 | 0.975 | 0.913 to 1.060 | | |
| 125edd41, wally | 6b8f86e6, wally | `expr-bind-group` | 0.652 | 0.620 | 0.618 to 0.664 | 29 of 32 | 0 of 32 |
| 125edd41, wally | 6b8f86e6, wally | `expr-order-key` | 1.241 | 0.988 | 0.984 to 0.994 | | |
| 125edd41, wally | 6b8f86e6, wally | `group-avg` | 3.466 | 1.002 | 0.922 to 1.004 | | |

The share of eager processes of one commit depends on the build and the host, as the two
builds of main show, because its cold cursor run and its first eager run took nearly the
same time. On Namespace, the Wally builds of main and the fix ran in 4 rounds of 20 timed
requests over all 30 queries. The fix ran `expr-bind-group` at 0.852 of main and the 30
queries at a geometric mean of 0.956. The first pass flagged `not-exists` at 1.119 and
`star-lookup` at 1.232, and the rerun in 8 rounds of 40 read them at 1.010 and 0.985.

### Matrix flags at batches 49 and 50

The Forge matrices of batches 49 and 50 ran `order-by-full` and `optional-chain` far
slower than the batch-48 baseline matrix in the 10.5M cell with 12 threads, as the table
shows. The range to batch 49 holds item 1136's admission before construction, and the
range to batch 50 adds batch 50. The batch-50 matrix also flagged eager `export-500k` at
1.94 in that cell. The same matrices flagged these queries above 0.3 ms in the other
cells, as ratios to the batch-48 matrix.

| query | mode | cell | b47b582b | 0779d666 |
|---|---|---|--:|--:|
| `order-by-full` | eager | 10.5M, one thread | 1.145 | 1.260 |
| `order-by-full` | streaming | 10.5M, one thread | 1.119 | 1.283 |
| `optional-chain` | streaming | 10.5M, one thread | | 1.129 |
| `order-by-full` | eager | 1.05M, 12 threads | 1.144 | 1.106 |
| `order-by-full` | streaming | 1.05M, 12 threads | 1.215 | 1.127 |
| `export-500k` | eager | 1.05M, 12 threads | | 1.802 |
| `export-500k` | streaming | 1.05M, 12 threads | | 1.056 |
| `optional-chain` | streaming | 1.05M, 12 threads | 1.065 | 1.086 |
| `expr-bind-group` | streaming | 1.05M, 12 threads | 1.073 | |
| `expr-agg-arg` | streaming | 1.05M, 12 threads | | 1.061 |
| `expr-order-key` | streaming | 1.05M, 12 threads | | 1.087 |
| `regex-iri` | eager | 1.05M, 12 threads | 1.082 | 1.067 |
| `export-500k` | eager | 1.05M, one thread | | 1.081 |

An empty cell is a ratio that the matrix comparison did not flag.

A same-day run of the three matrix binaries reran the 10.5M cell with 12 threads through
the unmodified matrix harness in six mirrored invocations (revisions and record in
[Run environment](#run-environment)). Each build had four eager and four streaming server
epochs of all 31 queries on a shared store, and every invocation returned the same
answers.

| query | mode | 6dbf2a08 matrix ms | b47b582b matrix ms | 0779d666 matrix ms | same-day 6dbf2a08 ms | same-day b47b582b ms | same-day 0779d666 ms |
|---|---|--:|--:|--:|--:|--:|--:|
| `order-by-full` | eager | 124.6 | 181.5 | 195.1 | 108.5 | 103.2 | 103.6 |
| `order-by-full` | streaming | 114.2 | 197.8 | 209.4 | 107.0 | 106.6 | 106.5 |
| `optional-chain` | eager | 26.2 | 37.3 | 42.4 | 25.1 | 24.9 | 25.3 |
| `optional-chain` | streaming | 26.4 | 34.9 | 38.4 | 26.5 | 26.6 | 26.6 |
| `export-500k` | eager | 2.41 | 2.40 | 4.68 | 2.32 | 2.38 | 2.38 |

In the same-day run the three builds agree on these queries within the spread of their
epochs. Every build runs below the times of the batch-48 matrix on four of the five query
and mode pairs. On streamed `optional-chain` the builds take 26.51 to 26.65 ms, 1.005 to
1.010 times the 26.38 ms of that matrix. The flags of this cell therefore did not
reproduce in this run. One run cannot rule out an effect of either range that appears only
under the conditions of the matrices, and the cause of the flags is not known.

The same-day run held the same locks and used the same data as the matrices, with the disk
96% to 97% full, and its throttle counters did not change. In the two slow matrices
`knows-reach` took 1.013 to 1.031 times as long as in the batch-48 matrix, far less than
the flagged queries. The other three cells have no same-day run, and roadmap item 1267
holds their flags. If the next Forge matrix still flags these cells against batch 48, the
next step is a same-day rerun of the batch-48 binary's matrix with host sampling and a
same-day check of the three binaries in the flagged cells.

Paired epoch by epoch with its neighbour in the run order, batch 49 is slower than batch
48 in all four paired epochs of a mode on nine query and mode pairs above 0.3 ms, and
faster in all four on five, so most of these single directions are within what four pairs
give by chance. `class-predicate-list` and `class-predicates` are slower in both modes, by
2.5% to 3.4%. The batch-50 arm reads 1.022 to 1.035 on them, and both matrices read 1.006
to 1.022, so roadmap item 1255 records them as costs of item 1136. In this run batch 49
takes 10.53 and 10.90 ms on `class-predicate-list` and 10.41 and 10.81 ms on
`class-predicates`, eager and streamed, as medians of its four epochs in each mode.

| query | mode | 6dbf2a08 ms | median ratio | lowest ratio |
|---|---|--:|--:|--:|
| `class-predicate-list` | eager | 10.08 | 1.034 | 1.018 |
| `class-predicate-list` | streaming | 10.60 | 1.033 | 1.011 |
| `class-predicates` | eager | 10.13 | 1.026 | 1.018 |
| `class-predicates` | streaming | 10.54 | 1.025 | 1.017 |

The other pairs slower in all four epochs are leads that need an interleaved A/B before
they count as costs. They are eager `not-exists` at 1.032, streamed `expr-bind-group` at
1.034, eager `expr-agg-arg` at 1.016, and `distinct-join` at 1.015 eager and 1.010 streamed,
with lowest ratios of 1.001 to 1.016. Streamed `order-by-full` reads 0.996 here. Queries
under 0.3 ms are not judged from these epochs.

### Streamed response hand-off on atlas

Roadmap item 534 moves a pool-routed cursor's open and serialization into one blocking
task and lets an eligible `execution=auto` cursor drain in place, as the
[X14 outcome](../../specs/X14-unified-executor/SPEC.md#the-streamed-response-cost)
describes. Its hand-off was timed on Atlas at 1.05M triples in native JSON, comparing the
post-handoff tip against the batch just before the hand-off merged. Each build ran in
streaming, default and eager execution. The range holds 852 commits, and item 534 also
changes the result encoders and the write path that eager answers share, so the eager
arms show what changed for eager requests without assigning a cause (revisions and run
record in [Run environment](#run-environment)).

Every cell failed the same-binary spread diagnostic of `scripts/nsc-bench-summary.py`.
The 12-thread cells read spreads of 12% to 25% against a limit of 3%. One base server
process in each 12-thread pass had 13% and 26% lower normalized execution time than the
median process, and the rerun's slowest was 5.9% above it, against a limit of 5%. The
one-thread cell read spreads of 3.7% to 4.6%. The ratios below are therefore observations from cells that
failed the diagnostic, with the class that the Intel rule gives each one. Every arm
returned the same row counts and ORDER BY digests. The builds differ in the values of
`group-avg`, which item 1084 changed to ARQ's precision, and each build returned the same
answers in all three modes.

With 12 threads, the streamed requests of the nine queries under 1 ms took 61 to 89 µs
less wall time at the tip, and the 95% interval of each ratio lies below 1. The streamed
`star-lookup` saved 89 µs as well. A streamed answer still takes 0.08 to 0.20 ms more wall
time than an eager one on the nine queries, against 0.17 to 0.29 ms in the base. The
ratios of `path-plus`, `predicate-counts`, `predicate-subjects`, `subquery-agg` and
`types-grouped` come from the rerun, and the gaps to eager execution from the first pass.

| query | base streamed ms | tip streamed ms | ratio | 95% interval | base gap to eager ms | tip gap to eager ms |
|---|--:|--:|--:|---|--:|--:|
| `count-all` | 0.736 | 0.647 | 0.880 | 0.803 to 0.974 | 0.266 | 0.156 |
| `distinct-obj` | 0.733 | 0.645 | 0.879 | 0.820 to 0.933 | 0.239 | 0.139 |
| `employee-docs` | 0.880 | 0.806 | 0.915 | 0.884 to 0.933 | 0.197 | 0.112 |
| `path-plus` | 0.738 | 0.659 | 0.893 | 0.860 to 0.935 | 0.262 | 0.128 |
| `predicate-counts` | 0.739 | 0.678 | 0.918 | 0.877 to 0.956 | 0.277 | 0.169 |
| `predicate-subjects` | 0.723 | 0.651 | 0.900 | 0.881 to 0.946 | 0.294 | 0.204 |
| `subquery-agg` | 0.958 | 0.896 | 0.935 | 0.920 to 0.953 | 0.175 | 0.080 |
| `types-grouped` | 0.737 | 0.662 | 0.898 | 0.866 to 0.934 | 0.225 | 0.140 |
| `values-star` | 0.867 | 0.786 | 0.906 | 0.878 to 0.943 | 0.194 | 0.104 |
| `star-lookup` | 1.039 | 0.950 | 0.914 | 0.871 to 0.954 | 0.237 | 0.144 |

The geometric mean of the streamed wall-time ratios over the 31 queries is 0.938 with 12
threads, against 0.993 in default execution and 0.995 in eager execution. On the large
answers the streamed `export-500k` took 107.3 against 108.7 ms and `star-join` 4.38
against 4.45 ms, both faster under the rule. The streamed `optional-chain` took 9.84
against 9.75 ms, 1.009 with an interval of 1.001 to 1.021, and `order-by-full` 31.26
against 30.71 ms in the rerun, 1.018 with an interval of 1.014 to 1.022. The streamed
`expr-agg-arg` took 3.10 against 3.04 ms in the rerun, 1.017 with an interval of 1.007 to
1.034 and 53 µs added. The eager wall times of the three queries were lower at the tip, at
0.949, 0.944 and 0.990, so the eager arms do not show these streamed differences. Server
execution of `order-by-full` took 266 µs longer streamed and 195 µs longer eager, so about
half of its streamed wall-time difference lies outside server execution. At the tip the four large answers still finish sooner
streamed than eager, in 107.3 against 190.5 ms, 4.38 against 4.71 ms, 9.84 against 13.0 ms
and 31.3 against 38.1 ms.

Default execution of most queries under 1 ms took the eager arm's time in both builds,
within 6% of it, so it shows no saving against the base. The base has no in-place drain,
so its default requests ran eagerly. At the tip a cursor that drains in place within the
first MiB also answers without a thread hop, so these timings cannot tell an in-place
drain from eager execution, and the server logs do not record the route. On `minus` the tip's default requests took 0.977 ms against 1.104 ms eager and
1.061 ms streamed, while the base's took 1.080 ms against 1.086 ms eager, a ratio of
0.905 with an interval of 0.891 to 0.939. On `expr-bind-group` the tip's default requests
took 1.139 ms against 1.212 ms streamed and 1.380 ms eager, a ratio of 0.898 against the
base. Both fit a cursor that drains in place. Default execution of `export-500k` streamed
in both builds, and of `optional-chain` and `order-by-full` took the eager times in both,
12.9 and 38.2 ms at the tip.

With one thread the wall times sit on the floor of about 2 ms that the matrix describes,
and the streamed `count-all`, `distinct-obj` and `predicate-subjects` fall on both sides
of it, which gives wall-time ratios of 1.44 to 1.47 that say nothing about the hand-off.
Their server execution times were faster or unchanged at the tip, and the geometric mean
of the streamed execution-time ratios is 0.975. The streamed `export-500k`,
`optional-chain`, `order-by-full` and `star-join` read 1.002, 1.012, 1.001 and 1.021, all
noise under the rule.

Several queries were slower at the tip in modes other than streaming. These observations
do not assign a cause, since the range holds item 534's shared writer changes as well as
the other commits and the cells failed the diagnostic. With 12 threads the eager wall time
of `group-avg` read 1.048, `path-plus` 1.049, `contains` 1.035, `regex-iri` 1.034, `subquery-agg` 1.031,
`types-grouped` 1.030, `distinct-join` 1.018, `minus` 1.017, `employee-docs` 1.016,
`class-predicates` 1.014, `class-predicate-list` 1.012, `lang-filter` 1.012 and
`range-topk` 1.005, each with an interval above 1. The default wall time of `path-plus` read
1.043 while its streamed wall time read 0.893. With one thread the eager wall time of
`contains` read 1.055, `regex-iri` 1.052, `expr-agg-arg` 1.037 and `group-avg` 1.032. With
12 threads the server execution time of `expr-agg-arg` read 1.051 streamed and 1.061 in
default execution, while its eager execution time read 0.984. Roadmap item 1680
investigates these observations.

#### Isolated confirmation of fbe62c12 against 5369883f

A second quiet Atlas run isolated item 534 by timing the isolated merge commit against its
first parent (an eight-commit range touching only cursor writers, result encoders, HTTP
hand-off and streaming observability) at 1.05M triples in native JSON. Every arm in every
cell returned identical sorted TSV answers, row counts and ORDER BY digests across the
queries exercised in that cell: all 31 queries in each full-matrix cell, and the 10
exercised queries in `1t-sub300us-streaming` and `12t-rerun` (revisions and record in
[Run environment](#run-environment)).

All three primary one-thread cells (`1t-streaming`, `1t-auto-r2` and `1t-eager`, pinned to
CPU 2 with curl on CPU 4 and user-space idle spinners, ten rounds of 12 to 14 requests)
passed `scripts/nsc-bench-summary.py`'s validity diagnostic with same-binary spreads of
2.3%, 2.6% and 2.8% against the 3% limit and server-process speeds of 0.989 to 1.017,
0.990 to 1.041 and 0.988 to 1.012 against the 5% limit. Their geometric mean ratios were
0.990 execution and 1.002 wall time in streaming, 0.999 execution and 1.002 wall time in
default execution, and 1.000 execution and 0.994 wall time in eager execution. Under the
repository's real-cost classification (lower 95% confidence bound above 1.0 and more than
0.5 µs added), these valid one-thread cells record 28 slower observations across 13 queries
(listed per query under item 1680), plus an initial `subquery-agg` streaming execution
increase and two spinner-floor short wall-time shifts.

The repository's real-cost classification differs from X14's sub-0.3 ms Intel gate, which
requires `scripts/x08-gates/latency.sh`, at least twelve rounds of 200 to 300 requests in
both orders combined through `scripts/x08-gates/combine.py` to cancel position bias, a
same-binary control and matched build configurations, passing when the upper 95% confidence
bound is at most 1.02 or median added time is at most 0.5 µs. Reapplying those numerical
thresholds to the archived one-thread execution intervals gives one miss in primary
`1t-streaming`: `subquery-agg` added 5.5 µs with an upper bound of 1.0468 (`1.0335`,
interval `1.0144 to 1.0468`). As shorter diagnostic evidence, cell `1t-sub300us-streaming`
re-timed ten sub-0.3 ms queries under streaming over twelve rounds of 50 requests
(omitting `predicate-subjects` and carrying `validity: null` because none of its queries
reaches the 0.3 ms spread floor); in that diagnostic sample, `subquery-agg` met the
numerical thresholds (`0.9950`, 95% interval `0.9839 to 1.0079`, −0.8 µs) and the other
nine focused queries ran faster in server execution time (`0.8835 to 0.9889`).
`predicate-subjects` (`0.9549`, upper bound `0.9792`, −0.4 µs in `1t-streaming`) and the
sub-0.3 ms queries in `1t-auto-r2` and `1t-eager` also met the numerical thresholds in the
available samples. Because this archive lacks `latency.sh`'s 200 to 300-request rounds,
position-bias cancellation, same-binary control and paired build-configuration files, the
X14 sub-0.3 ms Intel gate remains open. As in the earlier one-thread run, short one-thread
curl wall times sit on the 2 ms user-spinner floor, producing artificial wall-time shifts
on `count-all` and `predicate-subjects` in `1t-streaming` and on `distinct-obj` and
`path-plus` in `1t-sub300us-streaming`. The `1t-syscall-streaming` cell without that floor
failed the 3% spread diagnostic at 5.1% spread and is therefore invalid; as invalid
diagnostic observations, its short-query wall-time point estimates are 1.1% to 3.4% lower
(`0.9657` to `0.9892`) with varying interval support, including `count-all`, whose 95%
interval reaches 1.0 (`0.9650 to 1.0000`, point estimate 2.35% lower, noise).

As in the earlier full-range run, both 12-thread passes without spinners (`12t` over ten rounds of
ten requests across all 31 queries and `12t-rerun` over twelve rounds of twenty requests
across ten selected queries) failed `nsc-bench-summary.py` validity in every mode.
Same-binary spreads read 12.4% to 14.3% in `12t` and 8.7% to 10.8% in `12t-rerun`, and the
streaming pair also failed the 5% server-process speed bound in both passes (`0.9006`
minimum in `12t`, `1.0661` maximum in `12t-rerun`). Every 12-thread ratio below is
therefore an inconclusive observation from an invalid cell rather than a confirmed latency
saving. Substituting `12t-rerun` for its ten rerun queries (matching `analysis.txt`) gives
invalid-cell 12-thread wall-time geometric means of 0.9414 (−5.9%, 21 faster and zero
slower) in streaming, 0.9875 (−1.3%) in default execution and 1.0005 (+0.05%) in eager
execution; the corresponding pure pass-1 geometric means across all 31 queries are 0.9407
(21 faster and zero slower) in streaming, 0.9873 in default execution and 1.0001 in eager
execution. In these invalid 12-thread streaming observations, the nine queries under 1 ms
had point-estimate differences of 36.5 to 111.0 µs lower in pass 1 (eight of nine with
intervals below 1.0, saving 40.5 to 111.0 µs; `employee-docs` 36.5 µs noise; `subquery-agg`
40.5 µs in pass 1 and 60.5 µs in `12t-rerun`) and `star-lookup` was 108.0 µs lower, with
pass-1 streamed-over-eager gaps moving from 0.17–0.31 ms to 0.12–0.21 ms (`0.146` to
`0.070` ms for `subquery-agg` in `12t-rerun`).

| query | base streamed ms | tip streamed ms | ratio | 95% interval | base gap to eager ms | tip gap to eager ms | source |
|---|--:|--:|--:|---|--:|--:|---|
| `count-all` | 0.692 | 0.584 | 0.844 | 0.700 to 0.961 | 0.250 | 0.139 | pass1 |
| `distinct-obj` | 0.685 | 0.596 | 0.869 | 0.754 to 0.966 | 0.234 | 0.140 | pass1 |
| `employee-docs` | 0.820 | 0.783 | 0.956 | 0.797 to 1.029 | 0.174 | 0.127 | pass1 |
| `path-plus` | 0.717 | 0.631 | 0.879 | 0.801 to 0.963 | 0.218 | 0.142 | pass1 |
| `predicate-counts` | 0.739 | 0.661 | 0.895 | 0.839 to 0.931 | 0.277 | 0.206 | pass1 |
| `predicate-subjects` | 0.724 | 0.613 | 0.847 | 0.786 to 0.882 | 0.314 | 0.211 | pass1 |
| `subquery-agg` | 0.955 | 0.914 | 0.958 | 0.901 to 0.992 | 0.168 | 0.125 | pass1 |
| `subquery-agg` | 0.934 | 0.873 | 0.935 | 0.897 to 0.959 | 0.146 | 0.070 | rerun |
| `types-grouped` | 0.764 | 0.675 | 0.883 | 0.811 to 0.962 | 0.240 | 0.143 | pass1 |
| `values-star` | 0.836 | 0.767 | 0.917 | 0.836 to 0.962 | 0.189 | 0.125 | pass1 |
| `star-lookup` | 1.008 | 0.900 | 0.893 | 0.852 to 0.954 | 0.238 | 0.131 | pass1 |

A separate JSON access-log and HTTP framing probe ran three warm-up and ten steady default
(`execution=auto`) requests per query at one and twelve threads to classify steady-state
routes independently of the timing passes. Because the timing passes did not emit per-request
route tags, the probe documents steady-state route distributions rather than attributing a
specific route to an individual timed request. On both builds at both thread counts, 24
queries ran `eager-whole` in all 10 steady requests (including all nine sub-1 ms queries
and `star-lookup`), two (`optional-chain` and `order-by-full`) ran `eager-streamed` in all
10 steady requests, and `export-500k` ran `cursor-streamed-or-handoff` in all 10 steady
requests. Four queries predominantly moved to `cursor-in-place-whole` on the tip, with
mixed steady-state routes in three of them: `minus` ran 10/10 `cursor-in-place-whole` at
both thread counts (from 10/10 `cursor-pool-whole` on the base), `expr-agg-arg` ran 9/10
`cursor-in-place-whole` and 1/10 `eager-whole` at both thread counts (from 10/10
`cursor-pool-whole`), `group-avg` ran 8/10 `cursor-in-place-whole` and 2/10
`cursor-pool-whole` at 12 threads (from 10/10 `eager-whole`) and 10/10
`cursor-in-place-whole` at one thread (from 10/10 `cursor-pool-whole`), and
`expr-bind-group` ran 10/10 `cursor-in-place-whole` at 12 threads and 9/10
`cursor-in-place-whole` with 1/10 `eager-whole` at one thread (from 9/10
`cursor-pool-whole` and 1/10 `eager-whole` on the base at both thread counts). In the
invalid 12-thread default timing cells, the selected pass-1-plus-rerun observations for
these four queries read 91.5 to 157.0 µs lower in wall time (`expr-agg-arg` `3.011` to
`2.867 ms`, `0.952`, −144.0 µs in `12t-rerun`; `expr-bind-group` `1.248` to `1.091 ms`,
`0.874`, −157.0 µs in pass 1; `group-avg` `4.278` to `4.142 ms`, `0.968`, −135.5 µs in
`12t-rerun` against −172.5 µs in pass 1; `minus` `1.052` to `0.961 ms`, `0.913`, −91.5 µs
in pass 1), which remains inconclusive until a valid 12-thread comparison runs. The
explicit `execution=streaming` probe verified early chunked commit (65,537-byte first
chunk in 1.34 ms on `export-500k`) and cleanup after a client TCP RST: polling `/metrics`
at 50 ms intervals within a 10-second deadline observed the cancelled-query counter
increment (`0.0` to `1.0`), zero active queries, HTTP 499 with `outcome=cancelled` in the
access log (`2,587` rows sent), and a successful follow-up request; no
disconnect-to-cancellation latency was recorded.

For the three streamed leads from the earlier full-range run, the valid one-thread
streaming cell (`1t-streaming`) detected no wall-time cost on `optional-chain` (`1.0059`
wall noise, `0.9969` execution noise), `order-by-full` (`1.0023` wall noise, `1.0043`
execution noise) or `expr-agg-arg` (`1.0014` wall noise), though `1t-streaming` recorded a
real execution-time increase on `expr-agg-arg` (`1.0058`, `+11.1 µs`, tracked under item
1680). In the invalid `12t-rerun` cell, `optional-chain` read `1.0052` wall time (noise)
and `0.9876` execution time (faster), `order-by-full` read `1.0044` wall time and `1.0106`
execution time (both noise), and `expr-agg-arg` read `0.9619` wall time (−115.0 µs,
faster) and `0.9965` execution time (noise); because both 12-thread passes failed validity,
the 12-thread retest of those three leads remains inconclusive and open under item 534.

Per-request hardware counter counts (`scripts/request-insn.py` on atlas across 20 queries
in streaming, default and eager execution, four `A,B,B,A` rounds of 30 requests on one
Rayon thread, with kernel instructions unavailable at `perf_event_paranoid 2`) recorded
zero instruction-increase flags across all 60 cells; `count-all` had small unflagged
user-space instruction increases inside the 1% counter noise band (`1.0009` in default and
`1.0013` in eager, interval `1.0005 to 1.0024`). Five cells triggered unambiguous decrease
flags (`distinct-obj` streaming `0.9782`, `predicate-subjects` streaming `0.9798`, `minus`
default `0.9955` and streaming `0.9963`, and `optional-chain` streaming `0.9976`), and one
cell (`count-all` streaming `0.9740`, interval `0.9702 to 0.9810`) triggered a bimodal
(`B`) downward flag that the counter summary's own rule marks inconclusive pending a rerun.
Single-batch streaming samples typically dropped about two context switches per request
(`7.00` to `5.00`), while multi-batch and larger streaming queries varied, and the four
default queries that moved predominantly to in-place draining dropped 0.50 to 1.50 context
switches per request (`5.00` to `3.53` on `expr-agg-arg`, `5.00` to `3.50` on
`expr-bind-group`, `5.07` to `3.70` on `minus` and `5.02` to `4.52` on `group-avg`). These
one-thread user-space counts support a thread-handoff explanation without proving the cause
of the timing shifts. Item 534 remains open for valid isolated 12-thread timing
confirmation, an adherent X14 sub-0.3 ms Intel gate run, and resolution or acceptance of
the 28 confirmed one-thread slower observations across 13 queries (`class-predicate-list`,
`class-predicates`, `distinct-join`, `group-avg`, `lang-filter`, `two-hop-count`,
`export-500k`, `expr-order-key`, `expr-agg-arg`, `optional-count`, `range-topk`,
`star-join` and `order-by-full`), all of which had zero instruction-increase flags and are
tracked per query alongside unresolved diagnostic and full-range observations in
[item 1680's ledger](../../ROADMAP-DETAILS.md#query-costs-and-observations-in-item-1680).

### Isolated cursor BIND reuse confirmation of ffac23471 against 944f62c4f

An isolated quiet Forge run timed the Wave A merge of roadmap item 293 against its first
parent at 13,320,192 triples generated by `scripts/gen-bind-reuse.py`, with the result
cache off and native JSON responses. This isolates the exact 18-file item 293 diff
without the unrelated Wave A merges between the earlier base and parent. Both stripped
release binaries were built on Wally with matching compilers and ran directly under the
host's heavy lock after a 15-second preflight check at 99.69% idle CPU and 0.00% steal.
Every arm and rerun returned identical sorted TSV answers across every exercised query
with zero errors (revisions, toolchain and raw samples in
[Run environment](#run-environment)).

All three one-thread cells (`one-control`, `one-candidate` and `one-candidate/rerun`, pinned to
server CPU 2 and client CPU 4 with user-space spinners, covering the 84 cheap and 2,048-row
streaming queries) passed `scripts/nsc-bench-summary.py`'s validity diagnostic with same-binary
spreads of 2.46%, 2.64% and 2.01% against the 3% limit and server-process speeds of 0.9967 to
1.0103 against the 5% limit. `one-control` read a 1.0001 execution geometric mean and zero
flagged queries. `one-candidate` read a 1.0400 pass-1 execution geometric mean and flagged 59 of
84 queries for the 12-round × 16-request rerun (`one-candidate/rerun`, geometric mean 1.0639).
All 59 stayed confirmed slower after the valid rerun. Fifteen dense inline integer queries crossed
the 1.10× limit and failed item 293's acceptance gate, while 44 other queries recorded confirmed
small real costs below 1.10×.

| One-thread query group | Count | Ratio range | Median added time | Outcome |
|---|--:|---|---:|---|
| Dense inline integer (`int-*`, excluding `int-sustained-skew-2048`) | 15 | 1.1144× to 1.1595× | +19.8 to +4,619.6 µs | Fails 1.10× gate |
| `date-*` (2,048-row and low-repeat/unique/stride-16) | 14 | 1.0364× to 1.0585× | +5.3 to +8,492.9 µs | Real cost (item 1319) |
| `iri-*` (2,048-row and low-repeat/unique/stride-16) | 14 | 1.0227× to 1.0392× | +2.4 to +5,510.8 µs | Real cost (item 1319) |
| `str-*` and `join-str-unique-*` | 15 | 1.0187× to 1.0329× | +2.8 to +3,044.0 µs | Real cost (item 1319) |
| `sha-sustained-skew-2048` | 1 | 1.0290× | +6.7 µs | Real cost (item 1319) |
| Moderate-repeat and random-60 2,048-row, plus `sha-stride-16-262144` | 9 | 0.9293× to 0.9939× | −1,987.0 to −15.2 µs | Faster |
| Remaining `sha-*`, `join-sha-unique-*`, `int-sustained-skew-2048`, `str-low-repeat-65536` | 16 | 0.9955× to 1.0752× | −1,456.5 to +823.2 µs | Noise |

The 15 one-thread `int-*` regressions span every scale tested: 2,048 rows (`1.1144×` to
`1.1577×`, `+19.8` to `+38.2 µs`), 65,536 rows (`1.1554×` to `1.1595×`, `+1,131.6` to
`+1,156.3 µs`) and 262,144 rows (`1.1555×` to `1.1594×`, `+4,519.1` to `+4,619.6 µs`), with
control ratios between `0.9926×` and `1.0051×`. Fourteen sub-0.3 ms queries in `one-candidate`
also missed X14's numerical threshold (upper 95% bound above 1.02 and more than 0.5 µs added),
and the 44 valid one-thread real costs below 1.10× are listed per query under item 1319 in the
[X14 Outcome](../../specs/X14-unified-executor/SPEC.md#cursor-bind-reuse-admission-item-293).

All four multi-thread `SPIN=0` arms (`all-control`, `all-candidate`, `eager-control` and
`eager-candidate`, running `RAYON_THREADS=default` on CPUs 0–10 and 12–19 with client CPU 11)
failed `nsc-bench-summary.py`'s 3% same-binary spread check (`all-control` 13.57%, `all-candidate`
13.03%, `eager-control` 18.59% and `eager-candidate` 18.09%; `eager-candidate` also drifted
outside the 5% server-process speed bound at 0.9574 to 1.0874). None of the four ran its rerun
under the `--check` gate, so all multi-thread ratios remain inconclusive diagnostic observations
from invalid cells. In those invalid cells, `all-candidate` read a 0.8660 execution geometric
mean across 166 queries with 63 faster observations down to `0.3690×` alongside two
observations at or above 1.10× (`int-global-repeat-2048` `1.1254×`, `int-stride-16-2048`
`1.1818×`) and 35 slower observations, while `eager-candidate` read a 1.0075 execution geometric
mean across 78 queries with one observation above 1.10× (`str-low-repeat-2048` `1.1160×`) and
four slower observations. Item 293 stays open to recover the 15 valid one-thread `int-*`
regressions and obtain valid multi-thread and eager confirmation.
#### Sub-0.3 ms Intel gate and 12-thread diagnostic for fbe62c12

A follow-up quiet Atlas run executed the X14 sub-0.3 ms Intel gate harness for the
isolated item 534 pair and ran a controlled seven-configuration multi-thread spread
diagnostic. Both binaries for the sub-0.3 ms gate were built on Wally inside `nix develop`
with `MBX_LEARNED_INCREMENTAL=false` and stripped of debuginfo while preserving
`.comment`, giving identical compilers and paired build-configuration files (revisions,
toolchain, SHA-256 and preflight reports in [Run environment](#run-environment)).

Each mode (`streaming`, `default` and `eager`) ran unmodified `scripts/x08-gates/latency.sh`
without `--force` over all eleven queries under 0.3 ms in the stage-4 forge baseline
(including `predicate-subjects`), with twelve `A,B,B,A` rounds of 200 timed requests per
server process (three warm-up requests, server on CPU 2, client on CPU 4, one Rayon thread,
user-space spinners on) in both comparison orders (`tip-second` and `tip-first`) plus a
same-binary control (`same`). `scripts/x08-gates/answers.py` verified identical untimed
sorted TSV answers and all 316,800 timed native JSON answer digests per mode across every
sub-run, and `scripts/x08-gates/combine.py --labels base,tip` estimated tip over base with
position bias cancelled against X14's threshold (upper 95% confidence bound at most 1.02
or median added time at most 0.5 µs). One protocol difference from
[X14's Intel rule](../../specs/X14-unified-executor/PLAN.md#the-intel-rule) applies: that
plan specifies the two builds sharing one store, whereas unmodified
`scripts/x08-gates/latency.sh --base --tip` loads separate stores per binary in
`tip-second` and `tip-first` and applies `SHARE_STORE=1` only to `same`. These timings are
retained with that store arrangement disclosed pending reconciliation of the plan and
harness.

Streaming and default execution passed all eleven queries, while eager execution passed
nine and failed two (`path-plus` at `+0.59 µs` and `types-grouped` at `+0.57 µs`). In
streaming execution, every query ran faster at the tip (`0.9045` to `0.9978`, upper 95%
bounds `0.9257` to `1.0044`, −3.25 to −0.12 µs), resolving the earlier short-sample
`1t-streaming` increase on `subquery-agg` (`0.9960`, −0.66 µs) and passing
`predicate-subjects` (`0.9856`, −0.12 µs). In default execution, `minus` dropped to
`0.8080` (−50.18 µs), every query above 15 µs ran faster than the base, and the six
sub-15 µs queries remained within +0.02 to +0.24 µs. In eager execution, `minus` (`0.3661` ms)
passed the X14 gate at `1.0104` (upper bound `1.0136`, +3.82 µs) while meeting the
repository's real-cost classification, whereas `path-plus` (`1.0501`, upper bound `1.0642`,
+0.59 µs) and `types-grouped` (`1.0736`, upper bound `1.0833`, +0.57 µs) exceeded both
bounds with strong order asymmetry between `tip-second` (`1.0057` and `1.0278`) and
`tip-first` (`0.9120` and `0.8917`).

| query | streaming tip/base (95% CI, µs) | streaming | default tip/base (95% CI, µs) | default | eager tip/base (95% CI, µs) | eager |
|---|---:|---|---:|---|---:|---|
| `count-all` | 0.9520 (0.9324–0.9711, −0.30) | pass | 1.0288 (1.0145–1.0418, +0.14) | pass | 1.0274 (1.0094–1.0429, +0.13) | pass |
| `distinct-obj` | 0.9275 (0.9169–0.9379, −0.41) | pass | 1.0169 (0.9962–1.0272, +0.07) | pass | 1.0376 (1.0137–1.0550, +0.16) | pass |
| `employee-docs` | 0.9493 (0.9404–0.9585, −2.18) | pass | 0.9971 (0.9908–1.0018, −0.11) | pass | 0.9937 (0.9823–1.0020, −0.23) | pass |
| `minus` | 0.9978 (0.9960–0.9984, −0.57) | pass | 0.8080 (0.7448–0.9955, −50.18) | pass | 1.0104 (1.0079–1.0136, +3.82) | pass |
| `path-plus` | 0.9045 (0.9001–0.9257, −1.11) | pass | 1.0200 (1.0015–1.0371, +0.24) | pass | 1.0501 (1.0319–1.0642, +0.59) | FAIL |
| `predicate-counts` | 0.9692 (0.9539–0.9814, −0.20) | pass | 1.0111 (1.0000–1.0348, +0.05) | pass | 1.0219 (1.0128–1.0416, +0.10) | pass |
| `predicate-subjects` | 0.9856 (0.9763–0.9970, −0.12) | pass | 1.0025 (0.9955–1.0139, +0.02) | pass | 1.0401 (1.0228–1.0528, +0.26) | pass |
| `star-lookup` | 0.9518 (0.9474–0.9621, −3.25) | pass | 0.9947 (0.9900–1.0000, −0.34) | pass | 0.9897 (0.9823–0.9996, −0.66) | pass |
| `subquery-agg` | 0.9960 (0.9921–1.0044, −0.66) | pass | 0.9878 (0.9840–0.9951, −2.01) | pass | 1.0015 (0.9952–1.0061, +0.24) | pass |
| `types-grouped` | 0.9615 (0.9556–0.9730, −0.50) | pass | 1.0316 (1.0197–1.0511, +0.24) | pass | 1.0736 (1.0542–1.0833, +0.57) | FAIL |
| `values-star` | 0.9348 (0.9290–0.9432, −1.34) | pass | 0.9809 (0.9737–0.9893, −0.32) | pass | 0.9977 (0.9903–1.0080, −0.04) | pass |

A targeted hardware-counter run (`scripts/request-insn.py` on atlas over four `A,B,B,A`
rounds of 50 requests on the exact paired wally binaries, kernel instructions unavailable
at `perf_event_paranoid 2`) returned zero flags (`verdict: clean`) on eager `path-plus`
(`1.0013` user instructions, `0.997` CPU time, `3.50` vs `3.50` context switches),
`types-grouped` (`1.0002` user instructions, `0.999` CPU time, `3.50` vs `3.50` context
switches) and `minus` (`1.0001` user instructions, `1.005` CPU time, `3.50` vs `3.50`
context switches). All three eager entries are tracked under
[item 1680's ledger](../../ROADMAP-DETAILS.md#query-costs-and-observations-in-item-1680).

Seven controlled same-binary (`sparkles-tip` against itself with `SHARE_STORE=1`)
multi-thread streaming runs on quiet Atlas (6 P-cores with SMT on CPUs 0 to 11, client on
E-core CPU 12) tested whether CPU pinning, higher warm-up, persistent HTTP connections or
per-core `SCHED_IDLE` spinners could meet `scripts/nsc-bench-summary.py`'s 3% same-binary
spread bound. Every configuration failed validity at 9.7% to 25.2% spread, including a
six-thread non-SMT P-core control pinned to CPUs `0,2,4,6,8,10`:

| configuration | threads | server CPUs | client | rounds × reps (warm-up) | spinners | spread | process speed | valid |
|---|--:|---|---|---|---:|--:|---|---|
| `c1-curl-nospin` | 12 | `0-11` | curl | 3 × 10 (3) | none | 9.7% | 0.982 to 1.027 | false |
| `p1-12t-persist-nospin` | 12 | `0-11` | persistent | 3 × 20 (10) | none | 16.6% | 0.889 to 1.037 | false |
| `p2-12t-persist-6pcore-sys` | 12 | `0-11` | persistent | 3 × 20 (10) | syscall (7 CPUs) | 25.2% | 0.911 to 1.104 | false |
| `p3-12t-persist-12cpu-sys` | 12 | `0-11` | persistent | 3 × 20 (10) | syscall (13 CPUs) | 20.7% | 0.978 to 1.019 | false |
| `p4-12t-persist-6pcore-usr` | 12 | `0-11` | persistent | 3 × 20 (10) | user (7 CPUs) | 10.3% | 0.946 to 1.072 | false |
| `p5-6t-persist-6pcore-sys` | 6 | `0,2,4,6,8,10` | persistent | 3 × 20 (10) | syscall (7 CPUs) | 15.3% | 0.971 to 1.023 | false |
| `p6-12t-curl-6pcore-sys` | 12 | `0-11` | curl | 2 × 10 (10) | syscall (7 CPUs) | 15.5% | 0.910 to 1.091 | false |

Every one of the seven tested configurations exceeded the 3% same-binary spread bound
(`9.7%` to `25.2%` spread). Comparing the matched persistent-client invalid runs
descriptively, the `order-by-full` arm-A execution median rose from `11.589 ms` without
spinners (`p1-12t-persist-nospin`) to `48.679 ms` with syscall spinners on all twelve server
CPUs and the client CPU (`p3-12t-persist-12cpu-sys`). These seven failed controls do not establish the underlying
cause or prove that atlas cannot pass under an untested configuration; idle C-state and
P-state transitions without spinners and scheduler or dynamic-turbo interaction with
`SCHED_IDLE` spinners remain hypotheses. The diagnostic conclusion is limited to the seven
tested multi-thread `nsc-bench-remote.sh` configurations on atlas.

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| Retained-memory and optional-feature comparison (1.05M) | Namespace and `forge` (1 thread) | `765fc956` vs. `6e696f22` | [41dff4bc…](runs/41dff4bc69c62404fb7eb9a69aefb5c3cbbe1a0284de4bd80748ece7c2c9132c/README.md) |
| Horn classification and kept-frame screen (100k people) | Namespace AMD EPYC (built on `atlas`) | `7070fa7c` vs. `aaa6f015` | [horn-kept-integration-screen-aaa6f015](runs/horn-kept-integration-screen-aaa6f015/README.md) |
| Expression sort-key cost after dependency refresh (1.05M) | `forge` (1 thread) | `6d55f1e6` vs. `6724abe9`, 2026-11-05 | [2026-11-05-dependency-refresh-expr-order-key](runs/2026-11-05-dependency-refresh-expr-order-key/README.md) |
| Query layout after classification batch (item 733) | `forge` (1 thread) | `ae8a6cd5` vs. `5b0acdf9`, midpoint `4ab93ecb`, classifier merge `e951e2c3`, 2026-11-04 | [2026-11-04-item733-layout-forge](runs/2026-11-04-item733-layout-forge/README.md) |
| Synthetic 1.05M and 10.5M 5-engine suites and cold starts | `forge` (12 GiB cap) | Sparkles `6699f27d` (2026-10-23); peers 2026-10-18 to 2026-10-19 | [1.05M](../2026-10-23-synthetic-1.05m-forge.json), [10.5M](../2026-10-23-synthetic-10.5m-forge.json) |
| Error recovery (Jena `knows-reach`, Fluree `count-all`) | `forge` (12 GiB cap) | Source-oracle recovery, 2026-10-25 | [validation.json](runs/2026-10-25-error-recovery-forge/validation.json) |
| Cold against Fluree at 1.05M (immediate and 1 s pause) | `forge` | Sparkles `b47b582b` vs. Fluree 4.2.2, 2026-11-21 | [2026-11-21-cold-fluree-forge-b47b582b](runs/2026-11-21-cold-fluree-forge-b47b582b/README.md) |
| Cold read hints / sparse vocab / format 3 / lookahead / prewarm | `forge` | Hints `6d518b71`; format 3 `e86a371a` (2026-10-23); lookahead `72d85c7f`, `04d49b57`, `38deb1e8`, `cd46d9c3` (2026-11-01) | [2026-11-01-cold-lookups-forge](runs/2026-11-01-cold-lookups-forge/validation.json) |
| Cold first-request warm-up vs. Oxigraph | `forge` | Pre-warmup `21da069d` vs. warmup `b1f206b9`, 2026-11-02 | [2026-11-02-first-request-forge](runs/2026-11-02-first-request-forge/validation.json) |
| Separate Wally `optional-chain` profile (10.5M) | `wally` (Core i7-12800H, 26 GiB cap) | Sparkles `6b7f32ce`, 2026-10-25 | [validation.json](runs/2026-10-25-error-recovery-wally-optional-chain/validation.json), [recovery inventory](../2026-10-25-query-error-recovery-inventory.json) |
| Short-query integration control (1.05M) | `forge` (pinned) | `5a7e4238` vs. `adc2dcbe`, 2026-10-26 | [validation.json](runs/2026-10-26-post-adc2dcbe-intel-control/validation.json) |
| Short-query check of startup and credential changes | `forge` (Intel Core i5-13500, pinned) | Parent `34b69139`, batch `65e369db`, head `1acdc38a`, 2026-10-31 | [validation.json](runs/2026-10-31-values-star-startup-forge/validation.json) |
| Pinned checks of screen flags (batches 19 to 29) | `forge` (CPU 2/4 pinned, built on laptop) | Batch 30 `8baa5686` vs. `06ca04ef`, `c2b5d7cf`, `f854145b`, `321508fe`, `adbe757c`, 2026-11-18 | [validation.json](runs/2026-11-18-post-push-pinned-forge-8baa5686/validation.json) |
| Eager-against-cursor matrix baseline | `forge` | Engine `04d49b57`, scripts `6cd4b67e`, 2026-11-01 | [record.json](runs/2026-11-01-executor-matrix-forge-6cd4b67e/record.json), [summary.md](runs/2026-11-01-executor-matrix-forge-6cd4b67e/summary.md), [run.sh.txt](runs/2026-11-01-executor-matrix-forge-6cd4b67e/run.sh.txt) |
| Matrix after stages 1 and 3 | `forge` | Sparkles `e52937ca`, 2026-11-02 | [record.json](runs/2026-11-02-executor-matrix-forge-e52937ca/record.json), [summary.md](runs/2026-11-02-executor-matrix-forge-e52937ca/summary.md), [run.sh.txt](runs/2026-11-02-executor-matrix-forge-e52937ca/run.sh.txt), [compare-exec.md](runs/2026-11-02-executor-matrix-forge-e52937ca/compare-exec.md), [compare-wall.md](runs/2026-11-02-executor-matrix-forge-e52937ca/compare-wall.md) |
| Matrix after stage 4 and stage-4 A/B fixes | `forge` | Matrix `9d086646` (scripts `e52937ca`, 2026-11-02); A/B main `58bbfca5` vs. `815822db` (2026-11-03) | [record.json](runs/2026-11-02-executor-matrix-forge-9d086646/record.json), [summary.md](runs/2026-11-02-executor-matrix-forge-9d086646/summary.md), [run.sh.txt](runs/2026-11-02-executor-matrix-forge-9d086646/run.sh.txt), [compare-exec.md](runs/2026-11-02-executor-matrix-forge-9d086646/compare-exec.md), [compare-wall.md](runs/2026-11-02-executor-matrix-forge-9d086646/compare-wall.md), [stage4 A/B summary](runs/2026-11-03-executor-stage4-ab-forge-815822db/summary.md), [stage4 A/B commands](runs/2026-11-03-executor-stage4-ab-forge-815822db/run.sh.txt) |
| Per-query costs after stage 4 | `forge` | Pre-stage-4 `005df56d`, merge `62d9cb53`, fixed `b4d59853`, non-executor batch `125edd41`, 2026-11-03 | [summary.md](runs/2026-11-03-exec-overhead-ab-forge-b4d59853/summary.md), [run.sh.txt](runs/2026-11-03-exec-overhead-ab-forge-b4d59853/run.sh.txt) |
| Grouping operator (items 826 and 1098) | `forge` (item 826 built on `wally`; item 1098 built on `forge`) | Item 826: `7e272f4d` vs. `d1f13592` (2026-11-17); item 1098: `59d29b40` vs. `bccc5f7b` and `92371f0f` | [eager/summary.md](runs/2026-11-17-grouping-operator-ab-forge-d1f13592/eager/summary.md), [run.sh.txt](runs/2026-11-17-grouping-operator-ab-forge-d1f13592/run.sh.txt), [item 1098 README](runs/ce40bfef42a7a7384020a8f4a5b3a4c9b194efe0db6878493e2f3de9ffabe4ec/README.md) |
| Leaf cursors (item 829 part 1, scripts rerun and `q9-star` rerun) | `forge` (built on `stanley`, counters on `stanley`) | Base `bccc5f7b` vs. `9df856f3` (2026-11-18 / 2026-11-20); `q9-star` `bccc5f7b`, `5f3f69c2`, `cde29b37` (2026-11-20) | [ab README](runs/2026-11-18-leaf-cursors-ab-forge-9df856f3/README.md), [scripts rerun](runs/2026-11-20-leaf-cursors-scripts-rerun-forge-9df856f3/README.md), [q9-star rerun](runs/2026-11-20-leaf-cursors-q9-star-forge-cde29b37/README.md) |
| Per-query floor cache (items 678, 1069 and 1140) | `forge` and `atlas` | Forge: `3a8b7adb` vs. `c0948014` and `174de1f8` (2026-11-19); screens `174de1f8` vs. `c0948014` and `75a70587` vs. `7e272f4d` (2026-11-18); Atlas item 1140: `a643de75..329f82f9` (`f0240009` helper) | [g1](runs/2026-11-19-floor-table-ab-forge-3a8b7adb/g1-streaming/summary.md), [g2](runs/2026-11-19-floor-table-ab-forge-3a8b7adb/g2-vs-direct/summary.md), [g3](runs/2026-11-19-floor-table-ab-forge-3a8b7adb/g3-t12-streaming/summary.md), [g4](runs/2026-11-19-floor-table-ab-forge-3a8b7adb/g4-t12-eager/summary.md), [g5](runs/2026-11-19-floor-table-ab-forge-3a8b7adb/g5-vs-maps-streaming/summary.md), [g6](runs/2026-11-19-floor-table-ab-forge-3a8b7adb/g6-vs-maps-eager/summary.md), [run.sh.txt](runs/2026-11-19-floor-table-ab-forge-3a8b7adb/run.sh.txt); earlier: [f5](runs/2026-11-18-floor-cache-ab-forge-174de1f8/f5-screen-streaming/summary.md), [f6](runs/2026-11-18-floor-cache-ab-forge-174de1f8/f6-screen-auto/summary.md), [f7](runs/2026-11-18-floor-cache-ab-forge-174de1f8/f7-layout-auto/summary.md), [f8](runs/2026-11-18-floor-cache-ab-forge-174de1f8/f8-layout-streaming/summary.md), [run.sh.txt](runs/2026-11-18-floor-cache-ab-forge-174de1f8/run.sh.txt) |
| Matrix at batches 30 and 33 against `cc94ac7f` | `forge` (built on laptop: GCC 15.3.0, clang 23.1.0git, rustc 1.99.1) | Baseline `cc94ac7f`, batch 30 `8baa5686` (2026-11-18), pre-batch-32 `eda22fce` and batch 33 `bccc5f7b` (2026-11-19) | [cc94ac7f](runs/2026-11-18-executor-matrix-forge-cc94ac7f/summary.md), [8baa5686](runs/2026-11-18-executor-matrix-forge-8baa5686/summary.md), [b30 exec](runs/2026-11-18-executor-matrix-forge-8baa5686/compare-cc94ac7f-exec.md), [b30 wall](runs/2026-11-18-executor-matrix-forge-8baa5686/compare-cc94ac7f-wall.md), [bccc5f7b](runs/2026-11-19-executor-matrix-forge-bccc5f7b/summary.md), [eda22fce](runs/2026-11-19-executor-matrix-forge-eda22fce/summary.md), [b33 exec](runs/2026-11-19-executor-matrix-forge-bccc5f7b/compare-cc94ac7f-exec.md), [b33 wall](runs/2026-11-19-executor-matrix-forge-bccc5f7b/compare-cc94ac7f-wall.md) |
| Pinned checks, drift and attribution at batch 37 | `forge` (built on laptop; attribution profiles on laptop) | `cc94ac7f`, `eda22fce`, `bccc5f7b`, `ffb18866`, `1cbc23cd`, `71c277b0`, `321508fe`, `06ca04ef`, `adbe757c`, `65c570db`, `a016b7bd`, 2026-11-19 | [README.md](runs/2026-11-19-post-push-pinned-forge-stage3/README.md), [attribution](runs/2026-11-19-post-push-pinned-forge-stage3/attribution/README.md), [perf/](runs/2026-11-19-post-push-pinned-forge-stage3/attribution/perf/) |
| Execution mode of quick texts in fresh servers | `atlas` and Namespace (built on laptop and `wally`) | `125edd41`, `40ca3535`, `bf740bed`, `cf033f12`, `6b8f86e6`, 2026-11-03 | [record dir](runs/2026-11-03-mode-history-atlas-6b8f86e6/), [first-runs.txt](runs/2026-11-03-mode-history-atlas-6b8f86e6/first-runs.txt), [switches-off.txt](runs/2026-11-03-mode-history-atlas-6b8f86e6/switches-off.txt), [cross-stores.txt](runs/2026-11-03-mode-history-atlas-6b8f86e6/cross-stores.txt), [perf](runs/2026-11-03-mode-history-atlas-6b8f86e6/perf/rec1.sh.txt) |
| Matrix flags at batches 49 and 50 (same-day run) | `forge` | Batch 48 `6dbf2a08`, batch 49 `b47b582b`, batch 50 `0779d666`, 2026-11-21 | [2026-11-21-matrix-flags-forge-full3](runs/2026-11-21-matrix-flags-forge-full3/README.md) |
| Streamed response hand-off (item 534 full-range and isolated) | `atlas` (quiet) | Full-range `5369883f..dcdf4726` (2026-11-28); isolated `5369883f..fbe62c12` (2026-12-02) | [dcdf4726](runs/2026-11-28-streamed-response-atlas-dcdf4726/README.md), [fbe62c12](runs/2026-12-02-streamed-response-atlas-fbe62c12/README.md) |
| Isolated cursor BIND reuse confirmation (item 293) | `forge` (quiet, 99.69% idle, 0.00% steal; built on `wally`: GCC 16.2.0, Clang 21.1.8, rustc 1.99.1, LLD 23.1.1) | `944f62c4f..ffac23471` (`crates/` matches `17674a34..775d3d670`, `DYNAMIC_A=0`, `DYNAMIC_B=0`), 2026-12-02 | [2026-12-02-bind-reuse-293-forge-ffac23471](runs/2026-12-02-bind-reuse-293-forge-ffac23471/README.md) |
| Sub-0.3 ms Intel gate and 12-thread spread diagnostic | `atlas` (quiet, 99.70–99.80% idle, `powersave`, `balance_performance`, `no_turbo=0`; built on `wally`: GCC 15.3.0, LLD 23.1.1, Clang 23.1.0git, rustc 1.99.1) | `5369883f..fbe62c12`, build-config SHA-256 `3d5fbe7622ce7a3f8ef0eb6729083e830c8d91ef664861d3d9e400de69aa5fcd`, 2026-12-03 | [2026-12-03-sub300us-gate-atlas-fbe62c12](runs/2026-12-03-sub300us-gate-atlas-fbe62c12/README.md) |
