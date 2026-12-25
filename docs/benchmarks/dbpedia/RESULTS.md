---
description: Published Sparkles results on the 50M-triple slice and full English DBpedia datasets.
---

# DBpedia results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup](../reference/README.md)

## Comparison summary

DBpedia extracts structured RDF facts from Wikipedia, testing real-world label searches, entity lookups, aggregations and datasets larger than RAM. All five engines agreed on the 27 queries checked for content on the 50M slice.
On the full dataset, Fluree returned 165 groups for `births-by-decade` while
Sparkles and QLever returned 171. The rankings exclude this disagreement
and [two queries with different triple counts](#difference-in-count-all-and-predicate-counts).

## DBpedia

### DBpedia at the 50M slice

Warm medians cover 5 requests after 1 warm-up (including `curl`), and cold times cover 1
request after restart and cache eviction under a 600 s request limit (300 s answer-check
limit). `label-regex` is bimodal in Sparkles (~0.65 or ~1.4 ms server time per process).
See [Run environment](#run-environment) for revisions and records.

| query | Sparkles warm (ms) | Fuseki warm (ms) | QLever warm (ms) | Fluree warm (ms) | Oxigraph warm (ms) |
|---|---:|---:|---:|---:|---:|
| abstract-contains | **6.8** | 58.7 | 20.8 | 9.1 | 49.0 |
| births-by-decade ¶ | **7.1** | 225.7 | 13.5 | 166.7 | 433.5 |
| category-people-1 | **3.8** | 6.9 | 12.1 | 4.5 | 4.7 |
| category-people-2 | **3.7** | 7.9 | 13.9 | 4.2 | 4.4 |
| category-tree | **3.6** | 7.5 | 7.2 | 3.7 | 4.0 |
| class-counts | **3.8** | 9639.2 | 24.7 | 297.0 | 1081.3 |
| costar-birthplace | **5.8** | 92.9 | 21.7 | 21.5 | 158.8 |
| count-all | 3.6 | 6585.3 † | 137.6 | 3.8 | 9778.3 † |
| country-population | **3.6** | 7.0 | 7.9 | 5.0 | 5.9 |
| entity-facts-1 | **3.5** | 7.6 | 6.0 | 3.8 | 4.6 |
| entity-facts-2 | **3.7** | 8.6 | 6.0 | 4.0 | 5.6 |
| entity-summary-1 | **3.8** | 8.0 | 6.5 | 3.9 | 4.3 |
| entity-summary-2 | **3.5** | 7.7 | 6.6 | 4.0 | 4.3 |
| export-1m § | 282.7 | 2579.0 | 1597.1 | 579.6 | 5304.6 |
| film-director-optional | **4.1** | 41.5 | 14.9 | 15.2 | 54.1 |
| geo-box | **6.5** | 48.9 | 13.5 | 40.8 | 36.6 |
| inlinks-count-1 | **3.9** | 11.2 | 4.4 | **3.9** | 5.0 |
| inlinks-count-2 | 3.9 | 9.6 | 4.8 | **3.7** | 4.8 |
| label-regex | **4.3** | 12.8 | 6.2 | 5.6 | 15.6 |
| outlink-classes-1 | **3.9** | 7.9 | 12.5 | 5.7 | 5.5 |
| outlink-classes-2 | **3.7** | 7.4 | 10.5 | 5.2 | 4.4 |
| people-no-birthdate | **5.4** | 186.9 | 8.4 | 20.3 | 397.8 |
| place-births-1 | **4.1** | 6.2 | 12.2 | 4.7 | 5.9 |
| place-births-2 | **3.8** | 7.6 | 11.6 | 4.7 | 6.4 |
| place-union-1 | 4.0 | 7.3 | 6.0 | **3.9** | 4.6 |
| place-union-2 | **3.7** | 7.3 | 5.6 | 3.8 | 4.3 |
| predicate-counts | 8.5 | 12505.5 † | 250.7 | 2480.6 | 11289.1 † |
| redirect-target-1 | **3.8** | 6.0 | 17.2 | 4.1 | 4.2 |
| redirect-target-2 | **3.9** | 6.7 | 12.5 | 4.2 | 4.3 |
| sameas-subjects | **3.6** | 9.4 | 5.2 | 4.0 | 5.0 |
| top-linked | **61.0** | 33712.5 | 471.6 | 5369.4 | 282458.5 ‡ |

| query | Sparkles cold (ms) | Fuseki cold (ms) | QLever cold (ms) | Fluree cold (ms) | Oxigraph cold (ms) |
|---|---:|---:|---:|---:|---:|
| abstract-contains | **57.5** | 1544.0 | 259.7 | 146.0 | 1240.8 |
| births-by-decade ¶ | **37.8** | 2883.1 | 43.8 | 246.8 | 4380.9 |
| category-people-1 | **12.8** | 71.7 | 45.8 | 130.2 | 50.6 |
| category-people-2 | **17.8** | 70.9 | 48.5 | 121.1 | 33.0 |
| category-tree | **6.9** | 58.4 | 29.5 | 48.3 | 11.0 |
| class-counts | **7.9** | 17438.0 | 58.7 | 389.7 | 1298.7 |
| costar-birthplace | **22.5** | 1550.2 | 49.3 | 91.9 | 1216.0 |
| count-all | 4.1 | 4857.7 † | 265.8 | 36.0 | 10994.9 † |
| country-population | **11.7** | 115.9 | 36.5 | 222.9 | 73.4 |
| entity-facts-1 | **8.2** | 66.3 | 28.1 | 78.4 | 41.5 |
| entity-facts-2 | **10.8** | 85.5 | 32.8 | 91.1 | 48.5 |
| entity-summary-1 | **9.5** | 49.0 | 27.5 | 43.6 | 17.1 |
| entity-summary-2 | **10.7** | 68.9 | 30.6 | 35.4 | 18.1 |
| export-1m § | 543.0 | 20355.4 | 2159.1 | 1259.5 | 24409.3 |
| film-director-optional | **12.2** | 1504.7 | 42.0 | 750.8 | 935.8 |
| geo-box | **31.4** | 502.3 | 42.8 | 708.1 | 223.2 |
| inlinks-count-1 | **6.5** | 426.1 | 23.3 | 61.2 | 15.5 |
| inlinks-count-2 | **6.8** | 371.7 | 24.2 | 44.2 | 17.8 |
| label-regex | **19.7** | 604.3 | 32.4 | 173.1 | 262.8 |
| outlink-classes-1 | **21.6** | 128.8 | 40.9 | 101.3 | 73.2 |
| outlink-classes-2 | **18.1** | 92.0 | 35.3 | 85.0 | 50.5 |
| people-no-birthdate | **17.3** | 1118.4 | 28.3 | 86.4 | 4383.6 |
| place-births-1 | **15.2** | 109.1 | 60.4 | 180.4 | 73.4 |
| place-births-2 | **19.0** | 150.3 | 65.5 | 186.8 | 88.3 |
| place-union-1 | **12.9** | 80.2 | 43.5 | 97.9 | 47.5 |
| place-union-2 | **12.5** | 71.2 | 39.9 | 103.8 | 38.5 |
| predicate-counts | 19.0 | 11164.3 † | 294.8 | 3475.5 | 14950.4 † |
| redirect-target-1 | **9.3** | 60.8 | 48.1 | 56.3 | 18.1 |
| redirect-target-2 | **12.6** | 63.9 | 41.6 | 58.6 | 21.9 |
| sameas-subjects | **6.3** | 325.7 | 25.0 | 67.7 | 17.5 |
| top-linked | **135.0** | 48716.9 | 576.4 | 6656.7 | 301481.4 ‡ |

- † On `count-all` and `predicate-counts`, Jena and Oxigraph merge three pairs of distinct
  `xsd:float` lexical forms with equal numeric values (41,127,697 vs 41,127,700 triples),
  leaving both queries unranked because RDF 1.1 distinguishes lexical forms.
- ‡ Oxigraph's `top-linked` answer check timed out at 300 s, leaving its timing unverified
  and unranked.
- ¶ Sparkles and QLever `births-by-decade` come from the
  [paired decimal-arithmetic run](#decimal-arithmetic-and-inline-dates) (80 matching groups,
  Sparkles p95 25.6 ms due to one slow pass).
- § `export-1m` checks row counts only (1M rows) and is unranked.

Throughput (16 `curl` workers, 64 requests, median of three batches) and single-pass load
costs on the 50M slice:

| query | Sparkles (q/s) | Fuseki (q/s) | QLever (q/s) | Fluree (q/s) | Oxigraph (q/s) |
|---|---:|---:|---:|---:|---:|
| entity-facts-1 | **272.5** | 240.9 | 261.3 | 271.6 | 269.7 |
| place-births-1 | **269.6** | 244.3 | 244.5 | 267.3 | 268.7 |

| load measurement | Sparkles | TDB2 | QLever | Fluree | Oxigraph |
|---|---:|---:|---:|---:|---:|
| Time in seconds | **24.55** | 579.35 | 49.46 | 106.14 | 83.27 |
| Peak RSS in MiB | **3229** | 6411 | 7134 | 5057 | 3550 |
| Index size in GiB | **1.41** | 4.25 | 1.57 | 3.48 | 5.96 |

### DBpedia at 1.24 billion triples

Full English DBpedia (1,237,418,025 lines, 1,014,683,275 distinct triples, 205.9M terms,
28.7 GiB index) runs under a 14 GiB cap with no swap, an 8 GiB query budget and a 300 s
timeout. Fluree's input was pre-split into 370 pieces of at most 512 MB (excluded from load
time) to avoid its chunk-boundary import failure, and Fluree hit the 14 GiB cap after four
warm queries while completing all 31 cold queries.

| query | sparkles (ms) | qlever (ms) | fluree (ms) |
|---|---:|---:|---:|
| abstract-contains | **37.2 ± 7.0** | 234.2 ± 1.1 ‡ | 6719.1 ± 317.4 |
| births-by-decade | 51.3 ± 3.5 | 137.9 ± 8.3 | 4300.2 ± 88.3 † |
| category-people-1 | **13.0 ± 0.9** | 53.6 ± 3.5 | 63.2 ± 34.1 |
| category-people-2 | **6.8 ± 1.8** | 36.3 ± 8.2 | 49.1 ± 34.3 |
| category-tree | **269.3 ± 2.3** | 2050.1 ± 10.1 ‡ | — § |
| class-counts | **10.8 ± 2.2** | 99.1 ± 5.8 ‡ | — § |
| costar-birthplace | **50.9 ± 5.8** | 154.4 ± 5.6 ‡ | — § |
| count-all | 8.4 ± 3.4 † | 2616.8 ± 11.9 † | — § |
| country-population | **12.2 ± 1.7** | 19.6 ± 6.0 ‡ | — § |
| entity-facts-1 | **10.9 ± 0.5** | 16.1 ± 0.3 ‡ | — § |
| entity-facts-2 | **5.7 ± 2.6** | 12.1 ± 4.0 | — § |
| entity-summary-1 | **10.5 ± 0.9** | 21.6 ± 7.0 | — § |
| entity-summary-2 | **6.4 ± 1.5** | 12.1 ± 3.1 | — § |
| export-1m | **241.7 ± 13.2** | 1440.1 ± 3.3 | — § |
| film-director-optional | **21.2 ± 1.2** | 33.3 ± 8.1 ‡ | — § |
| geo-box | **27.1** | 143.8 ± 1.4 ‡ | — § |
| inlinks-count-1 | **10.4 ± 1.0** | 14.7 ± 1.4 ‡ | — § |
| inlinks-count-2 | **11.5 ± 0.6** | 16.5 ± 1.1 ‡ | — § |
| label-regex | **13.6 ± 3.1** | 19.0 ± 0.0 | — § |
| outlink-classes-1 | **16.4 ± 5.3** | 22.6 ± 5.1 ‡ | — § |
| outlink-classes-2 | **16.3 ± 6.2** | 23.7 ± 4.1 ‡ | — § |
| people-no-birthdate | **50.7 ± 0.8** | 65.6 ± 4.9 ‡ | — § |
| place-births-1 | **16.9 ± 0.7** | 43.9 ± 2.4 | — § |
| place-births-2 | **15.6 ± 2.8** | 41.9 ± 1.0 | — § |
| place-union-1 | **12.8 ± 1.1** | 13.7 ± 4.3 | — § |
| place-union-2 | **10.0 ± 0.7** | 15.0 ± 0.6 | — § |
| predicate-counts | 18.4 ± 2.6 † | 5732.6 ± 45.0 † | — § |
| redirect-target-1 | **13.6 ± 4.2** | 22.8 ± 1.3 | — § |
| redirect-target-2 | **9.1 ± 5.5** | 22.7 ± 1.6 | — § |
| sameas-subjects | **8.8 ± 1.1** | 21.3 ± 2.9 ‡ | — § |
| top-linked | **572.6 ± 14.9** | 5580.6 ± 7.6 | — § |
| **throughput**, entity-facts-1, 16 clients (q/s) | **1517** | 1064 | — § |
| **throughput**, place-births-1, 16 clients (q/s) | **830** | 231 | — § |

- ‡ Equal values as different RDF terms (QLever `xsd:int`).
- § Fluree OOM-killed at the 14 GiB cap.
- † Unranked answer disagreement (`births-by-decade` 165 vs 171 groups, and `count-all` /
  `predicate-counts` [explained below](#difference-in-count-all-and-predicate-counts)).
- `geo-box` uses the median of 11 warm requests with the
  [numeric column](#numeric-literals-in-the-vocabulary).

| query (cold) | sparkles (ms) | qlever (ms) | fluree (ms) |
|---|---:|---:|---:|
| abstract-contains | **721.0** | 4296.2 | 4195.1 |
| births-by-decade | 101.8 | 165.2 | 6108.5 † |
| category-people-1 | **118.6** | 224.0 | 2886.2 |
| category-people-2 | **154.1** | 166.2 | 2172.0 |
| category-tree | **368.9** | 2098.1 | 4559.3 |
| class-counts | **6.4** | 177.8 | 9581.4 |
| costar-birthplace | **146.6** | 183.0 | 4358.2 |
| count-all | 5.5 † | 4630.4 † | 1273.3 |
| country-population | **31.6** | 45.6 | 4324.1 |
| entity-facts-1 | **18.7** | 36.4 | 1312.2 |
| entity-facts-2 | **25.0** | 40.4 | 837.6 |
| entity-summary-1 | **8.4** | 29.0 | 1303.7 |
| entity-summary-2 | **9.3** | 29.5 | 799.9 |
| export-1m | **1000.4** | 4261.4 | 6647.1 |
| film-director-optional | **35.3** | 68.6 | 13434.8 |
| geo-box | **108** | 157.9 | 12218.4 |
| inlinks-count-1 | **13.1** | 30.2 | 792.6 |
| inlinks-count-2 | **10.4** | 27.3 | 1275.8 |
| label-regex | **40.1** | 71.3 | 4328.6 |
| outlink-classes-1 | **61.7** | 73.7 | 1711.0 |
| outlink-classes-2 | 43.8 | **34.9** | 1665.2 |
| people-no-birthdate | 97.3 | **92.0** | 2113.6 |
| place-births-1 | **74.3** | 283.9 | 3293.1 |
| place-births-2 | **85.8** | 361.5 | 3956.5 |
| place-union-1 | **34.3** | 220.3 | 1235.7 |
| place-union-2 | **30.9** | 217.4 | 1244.6 |
| predicate-counts | 32.0 † | 5880.8 † | 81502.3 |
| redirect-target-1 | **21.9** | 45.9 | 1290.5 |
| redirect-target-2 | **20.4** | 48.0 | 1276.7 |
| sameas-subjects | **9.4** | 38.2 | 772.8 |
| top-linked | **938.8** | 6538.4 | 57624.6 |

#### Difference in `count-all` and `predicate-counts`

QLever folds distinct lexical forms of equal `xsd:float` and `xsd:double` values (two pairs
in `geo:lat` and `dbo:orbitalPeriod`), counting 1,014,683,273 triples where Sparkles and
Fluree preserve RDF 1.1 lexical identity at 1,014,683,275 ([COMPARISON.md](../../COMPARISON.md#general)).

#### Numeric literals in the vocabulary

Non-canonical numeric literals (2,057,247 in DBpedia) live in the vocabulary alongside an
8-byte numeric column (`vocab.num`, 20.7 MB on disk, 4.3 MB resident) so range filters,
sorts and aggregates avoid decoding keys. Alternating cold (10 rounds) and warm (11 runs)
medians with identical answers compare the default against `SPARKLES_NUMERIC_COLUMN=off`:

| 1.01B | cold, with (ms) | cold, without (ms) | warm, with (ms) | warm, without (ms) |
|---|---:|---:|---:|---:|
| `geo-box` | **108** | 255 | **27.1** | 139.5 |
| `country-population` | 29.0 | **28.2** | **2.8** | 3.2 |
| `geo-avg` | **553** | 3,001 | **191** | 580 |
| `lat-order` | **72** | 137 | **21.8** | 50.2 |
| `pop-topk` | **41** | 90 | **9.3** | 20.7 |
| `pop-range` | **43** | 65 | **7.8** | 17.2 |
| `elev` | **41** | 54 | **6.7** | 14.0 |

#### Prefix filtering and large results

Anchored prefix regexes (`^The B`) narrow vocabulary ID ranges before joins. Exports above
65,536 rows serialize in 65,536-row chunks sorted by vocabulary ID with overlapped
read-ahead, adding up to ~70 MiB of memory during export.

### Cursor expression reuse controls

An earlier Python complete-HTTP JSON [assessment](../2026-10-25-cursor-bind-assessment-forge.json)
independently verified all 80 `births-by-decade` groups on the 50M slice and kept 171
groups on full DBpedia (164.6 ms warm / 214.4 ms cold streaming at ~8.3 MiB query-accounted
peak vs 42.9 ms eager at ~52.4 MiB).

### Decimal arithmetic and inline dates

Inline 128-bit decimal arithmetic and inline date component reads accelerate
`births-by-decade`'s `FLOOR(YEAR(?d) / 10) * 10` ([study](../../specs/X06-benchmark-coverage.md#decimal-arithmetic-and-inline-date-components)).
In a 20-round paired 50M Forge run (80 agreeing groups), complete-HTTP medians were 3.9 ms
warm and 27.5 ms cold for Sparkles vs 17.2 and 29.3 ms for QLever (cold within 10%). With
hybrid cursor-batch placement (`bf2b473c`, 12 rounds), every warm Sparkles process stayed
under 5 ms (4.77 ms vs 16.78 ms warm, 26.3 vs 35.1 ms cold). On full DBpedia, the
decimal-arithmetic build took 58.9 ms warm and 109.5 ms cold (171 groups).

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| DBpedia 50M slice comparison | `forge` | Sparkles `6699f27d` (2026-10-23); peer engines 2026-10-20 over 2026-10-19 stores | [2026-10-23-dbpedia-50m-forge.json](../2026-10-23-dbpedia-50m-forge.json) |
| DBpedia 1.24B full comparison | `forge` (14 GiB systemd scope, no swap) | 2026-10-03 to 2026-10-09 | Summary tables above |
| Cursor expression reuse controls | `forge` | Pre-decimal complete-HTTP JSON assessment, 2026-10-25 | [2026-10-25-cursor-bind-assessment-forge.json](../2026-10-25-cursor-bind-assessment-forge.json) |
| Decimal arithmetic (50M and 1.24B) | `atlas` (Intel Core i5-13500) and `forge` | Decimal arithmetic `249f5f35`, 2026-10-30 | [2026-10-30-births-decimal-atlas.json](../2026-10-30-births-decimal-atlas.json) |
| Paired `births-by-decade` recheck (50M) | `forge` | Sparkles `1acdc38a` vs QLever 0.5.48, 2026-10-31 | [record.json](runs/2026-10-31-births-by-decade-forge/record.json) |
| Hybrid placement `births-by-decade` follow-up (50M) | `forge` | Hybrid placement `bf2b473c` vs QLever, 2026-11-02 | [2026-11-02-hybrid-placement-forge](../bsbm/runs/2026-11-02-hybrid-placement-forge/README.md#final-measurements) |
