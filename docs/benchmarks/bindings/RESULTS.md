---
description: Published benchmark results for the Sparkles JVM, Python and Node.js language bindings.
---

# Language bindings results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup](../reference/README.md)

## Comparison summary

Language binding benchmarks measure in-process query, load and point-lookup latency including host-language boundary overhead across JVM (Jena), Python and Node.js clients on the same 28 synthetic queries. The checks
compare returned values except for `export-500k`, which checks row counts only.

## Bindings

Medians of process medians in ms including full result consumption (see
[Run environment](#run-environment)). Losses cluster on small point lookups where
native-boundary overhead outweighs query work.

### JVM

Jena `QueryExec` on `DatasetGraphSparkles` vs TDB2 and in-memory TIM:

| Case, ms | Sparkles on disk | Sparkles in memory | TDB2 | TIM |
|---|---:|---:|---:|---:|
| Load the N-Triples file (s) | **0.51** | 0.53 | 1.30 | 0.87 |
| `count-all` | 0.988 | **0.979** | 23.7 | 46.3 |
| `star-join` | 1.728 | **1.694** | 5.740 | 4.014 |
| `two-hop-count` | 1.239 | **1.122** | 56.3 | 32.6 |
| `group-avg` | 1.478 | **1.456** | 25.5 | 15.3 |
| `order-by-full` | **6.991** | 8.091 | 41.4 | 22.8 |
| `export-500k` | 28.0 | **25.2** | 54.0 | 44.5 |
| `knows-reach` | 0.570 | 0.591 | 0.565 | **0.449** |
| `star-lookup` | 0.739 | 0.800 | 0.739 | **0.426** |
| `values-star` | 0.775 | 0.952 | 0.662 | **0.463** |
| `employee-docs` | 0.626 | 0.707 | 0.509 | **0.391** |
| Peak RSS, load process (MiB) | **149** | 151 | 457 | 416 |
| Peak RSS, read process (MiB) | **345** | 346 | 472 | 590 |

Single-thread JNI point-operation medians (µs, in-memory dataset). On four threads,
Sparkles reaches 1.68M `contains`/s (TDB2 678k), 1.13M `getProperty`/s (657k), 704k
`find`/s (446k) and 43.2k `ASK`/s (45.5k).

| Operation, µs | Sparkles | TDB2 | TIM |
|---|---:|---:|---:|
| `Graph.contains` in its own read transaction | 1.68 | 2.47 | **0.53** |
| `Model.getProperty` | 2.64 | 3.46 | **0.68** |
| `find` on a subject | 5.20 | 5.59 | **1.71** |
| `ASK` | 42.69 | 28.75 | **26.18** |
| `SELECT ?o` on a subject | 42.61 | 27.48 | **23.92** |
| `star-lookup` | 233.7 | 209.8 | **115.5** |
| `values-star` | 195.8 | 101.7 | **88.9** |

### Python

Native API vs pyoxigraph 0.5.11 and rdflib plugin vs rdflib Memory (`export-500k` and the
four small lookups use the six-process Forge assessment):

| Case, ms | sparkles | pyoxigraph | rdflib on Sparkles | rdflib Memory |
|---|---:|---:|---:|---:|
| Load the N-Triples file (s) | 0.15 | **0.14** | 1.46 | 1.52 |
| `count-all` | **0.236** | 14.8 | 2.413 | 641.5 |
| `star-join` | **1.224** | 8.567 | 7.682 | 400.3 |
| `two-hop-count` | **0.368** | 27.9 | 4.295 | 600.5 |
| `group-avg` | **0.711** | 6.921 | 3.580 | 237.7 |
| `order-by-full` | **20.5** | 41.6 | 76.5 | 511.1 |
| `export-500k` | **140.3** | 300.3 | 881.9 | 2,234 |
| `knows-reach` | 0.063 | **0.042** | 1.819 | 2.060 |
| `star-lookup` | **0.209** | 0.303 | 3.928 | 4.625 |
| `values-star` | 0.131 | **0.120** | 3.887 | 3.671 |
| `employee-docs` | **0.122** | 0.134 | 2.337 | 3.234 |
| Peak RSS, load process (MiB) | **65** | **65** | 127 | 160 |
| Peak RSS, read process (MiB) | 135 | **97** | 197 | 291 |

### Node.js

`@sparkles-rdf/engine` vs Oxigraph JS and N3.js with Comunica:

| Case, ms | @sparkles-rdf/engine | oxigraph (JS) | N3.js and Comunica |
|---|---:|---:|---:|
| Load the N-Triples file (s) | **0.17** | 0.22 | 0.39 |
| `count-all` | **0.462** | 25.6 | 397.8 |
| `star-join` | **3.301** | 102.0 | 212.1 |
| `two-hop-count` | **0.606** | 37.5 | 278.1 |
| `group-avg` | **1.161** | 10.8 | 210.8 |
| `order-by-full` | **91.6** | 599.5 | 192.6 |
| `export-500k` | **82.4** | 3,900 | 390.9 |
| `knows-reach` | 0.340 | **0.308** | 2.932 |
| `star-lookup` | 1.033 | **0.757** | 28.0 |
| `values-star` | 0.564 | **0.488** | 8.004 |
| `employee-docs` | 0.613 | **0.516** | 27.1 |
| Peak RSS, load process (MiB) | **94** | 143 | 341 |
| Peak RSS, read process (MiB) | **238** | 739 | 459 |

`export-500k` returns every one of the 105,300 rows of this dataset. Its figures for
`@sparkles-rdf/engine` and N3.js come from the [paired run](#paired-run-of-the-per-call-paths),
where an export of 500,000 rows from a larger dataset takes 386 ms against 1,853 ms.

### Per-call costs

Native Python figures use the quiet Forge assessment (10k-triple writes, Sparkles
transaction vs pyoxigraph `extend` and `extend` vs `bulk_extend`, canonical vs non-canonical
decimal spelling on 1,020 salary values agreeing by value).

| Python, per call | sparkles | pyoxigraph |
|---|---:|---:|
| Single `tx.add` | **4.856 µs** | 4.896 µs |
| `extend`, per quad | **4.599 µs** | 4.935 µs |
| `in` | **1.087 µs** | 1.887 µs |
| First object of `(s p ?)` | 2.030 µs | **1.359 µs** |
| `(s ? ?)`, per subject | 11.207 µs | **9.144 µs** |
| `(? p o)` over 2,982 matches | 3.052 ms | **2.910 ms** |

Node.js, rdflib and Jena cloud-instance per-call figures below vary by up to 30% across
instances ([JVM outcome](../../specs/P04-jvm-bindings/OUTCOME.md)). On rdflib vs Memory:
`(? p o)` 4.1 vs 4.1 ms, full scan 122 vs 155 ms, `contains` 4.0 vs 3.1 µs, `Graph.value`
6.7 vs 5.1 µs. On Jena vs TDB2: bound `ASK` 25 vs 27 µs, `SELECT ?o` 22 vs 23 µs, initial
binding 10 vs 12 µs, `DESCRIBE` 52 vs 36 µs, `DELETE/INSERT WHERE` 4.2 vs 3.9 ms.

| Node.js, per call | @sparkles-rdf/engine | N3.js `Store` |
|---|---:|---:|
| Single add in a transaction | 7.6 µs | **5.1 µs** |
| `addAll`, per quad | 7.0 µs | **5.8 µs** |
| `has()` | 1.9 µs | **1.3 µs** |
| First object of `(s p ?)` | **6.5 µs** | 8.0 µs |
| `(s ? ?)`, per subject | **12 µs** | 21 µs |
| `(? p o)` over 2,983 matches | 2.5 ms | **2.4 ms** |
| Iterate every quad | **59 ms** | 123 ms |

### Paired run of the per-call paths

This run on `atlas` compares the bindings before and after the Node.js export decoder, the
kept term ids of the JVM and the copied pattern IRIs of Python. JVM figures are for calls
in a loop of five seconds, and the other calls are passes over 1,000 probes or subjects.
The host was not fully quiet, so the ratios are firmer than the times
([record](runs/2026-12-27-per-call-paths-atlas/README.md)).

| Case | Before | After | Other engine |
|---|---:|---:|---:|
| Node.js, export of 105,300 rows | 89.9 ms | **82.4 ms** | 390.9 ms (N3.js and Comunica) |
| Node.js, export of 500,000 rows | 407.3 ms | **386.4 ms** | 1,853 ms (N3.js and Comunica) |
| Node.js, iterate every quad | 39.7 ms | **32.3 ms** | 71.2 ms (N3.js) |
| Node.js, `(s ? ?)`, per subject | 14.2 µs | 12.1 µs | **11.1 µs** (N3.js) |
| Node.js, first object of `(s p ?)` | 6.03 µs | 5.67 µs | **3.95 µs** (N3.js) |
| JVM, `Graph.contains` | 1.041 µs | 0.725 µs | **0.522 µs** (TIM) |
| JVM, `getProperty` | 2.474 µs | 2.510 µs | **0.615 µs** (TIM) |
| JVM, `find` on a subject | 5.475 µs | 5.578 µs | **1.758 µs** (TIM) |
| Python, first object of `(s p ?)` | 2.541 µs | 2.348 µs | **1.775 µs** (pyoxigraph) |
| Python, `(s ? ?)`, per subject | 17.9 µs | 17.1 µs | **13.2 µs** (pyoxigraph) |
| Python, `in` | 0.875 µs | **0.869 µs** | 1.993 µs (pyoxigraph) |

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| Full 28-query binding comparison (JVM, Python, Node.js) | `atlas` (CPUs 0–11 pinned) | `mise run bench:bindings` | Summary tables above |
| Python native small-query and per-call assessment | `forge` (6 distinct P-cores pinned) | CPython 3.14.7, pyoxigraph 0.5.11, 2026-10-25 | [2026-10-25-python33-current-source-forge.json](../2026-10-25-python33-current-source-forge.json) |
| rdflib, Node.js and Jena per-call figures | 8-vCPU AMD EPYC cloud instances | Matched binding builds | [JVM bindings outcome](../../specs/P04-jvm-bindings/OUTCOME.md) |
| Paired run of the per-call paths and the Node.js `export-500k` row | `atlas` (CPUs 0–11 pinned) | `cb8a0acb5` and `7633cdda3` | [2026-12-27-per-call-paths-atlas](runs/2026-12-27-per-call-paths-atlas/README.md) |
