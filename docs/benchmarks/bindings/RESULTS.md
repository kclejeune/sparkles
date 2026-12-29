---
description: Published benchmark results for the Sparkles JVM, Python and Node.js language bindings.
---

# Language bindings results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup](../reference/README.md)

## Comparison summary

Language binding benchmarks measure in-process query, load and point-lookup latency including host-language boundary overhead across ten JVM (Jena 5.6.0), Python (CPython 3.14.10) and Node.js (v22.24.0) engines on 1,052,807 triples (100,000 people) on quiet `forge` (build `27b2cd3`). All 36 of 36 cases agree by value across all ten timed engines (with `export-500k` checking row counts only).

## Bindings

Medians of process medians in ms across 2 processes, 1 warm-up and 5 measured samples per
case, including full result consumption (see [Run environment](#run-environment)).
Equal values serialized as different RDF terms are marked ‡. Losses cluster on tiny
point lookups where native-boundary overhead outweighs query work.

### JVM

Jena `QueryExec` on `DatasetGraphSparkles` vs TDB2 and in-memory TIM on 1,052,807 triples:

| Case, ms | Sparkles on disk | Sparkles in memory | TDB2 | TIM |
|---|---:|---:|---:|---:|
| Load the N-Triples file (s) | 0.80 | **0.63** | 4.49 | 4.74 |
| `count-all` | **0.957** | 0.974 | 140.1 | 327.8 |
| `star-join` | 8.074 | **7.682** | 29.2 | 21.1 |
| `two-hop-count` | 1.804 | **1.757** | 362.5 | 281.5 |
| `group-avg` | **2.346** | 2.440 | 207.3 | 111.8 |
| `order-by-full` | 128.1 | **120.9** | 582.8 | 313.6 |
| `export-500k` | 228.7 | **209.0** | 279.4 | 216.8 |
| `knows-reach` | 10.7 | **10.4** | 422.0 | 161.5 |
| `star-lookup` | 0.832 | 0.822 | 0.829 ‡ | **0.452** |
| `values-star` | 0.712 | 0.700 | 0.643 | **0.490** |
| `employee-docs` | 0.668 | 0.654 | 0.509 | **0.316** |
| Peak RSS, load process (MiB) | 484 | **477** | 2,843 | 1,776 |
| Peak RSS, read process (MiB) | **488** | 645 | 1,010 | 2,840 |

On 4 threads on quiet `forge` (1.05M triples, each operation in its own read transaction),
Sparkles reaches 2.37M `contains`/s (2.49M at 6T vs TDB2 614k and TIM 393k), 1.08M
`getProperty`/s (1.45M at 6T vs TDB2 586k and TIM 370k), 590k `find`/s (853k at 6T vs
TDB2 584k and TIM 355k), and 45.0k `ASK`/s (51.3k at 6T vs TDB2 50.8k and TIM 50.0k).
Single-thread JNI point-operation medians (µs, retained from the prior `atlas` 105k-triple
in-memory dataset micro-benchmark):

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

Native API vs `pyoxigraph` 0.5.11 and `rdflib` 7.6.0 on Sparkles on quiet `forge`
(1,052,807 triples). `rdflib` Memory was excluded from multi-round timing at 1.05M triples
because a single round exceeds 30 minutes, so untimed cells appear as unavailable (`—`):

| Case, ms | sparkles | pyoxigraph | rdflib on Sparkles | rdflib Memory |
|---|---:|---:|---:|---:|
| Load the N-Triples file (s) | **0.34** | 1.55 | 16.36 | — * |
| `count-all` | **0.068** | 150.0 | 0.357 | — * |
| `star-join` | **10.3** | 99.6 | 36.8 | — * |
| `two-hop-count` | **0.749** | 342.0 | 15.0 | — * |
| `group-avg` | **2.603** | 80.7 ‡ | 7.991 | — * |
| `order-by-full` | **245.9** | 591.7 | 911.0 | — * |
| `export-500k` | **777.4** | 1,496 | 4,372 | — * |
| `knows-reach` | **9.891** | 104.8 | 97.5 | error * |
| `star-lookup` | 0.359 | **0.295 ‡** | 1.121 | — * |
| `values-star` | 0.198 | **0.137** | 0.725 | — * |
| `employee-docs` | 0.216 | **0.141** | 0.861 | — * |
| Peak RSS, load process (MiB) | **374** | 417 | 726 | — |
| Peak RSS, read process (MiB) | **392** | 438 | 880 | — |

`*` `rdflib` Memory was excluded from multi-round timing at 1.05M triples because one round
exceeds 30 minutes; during the 11-engine answer verification, only `minus` (outside the
timed subset above) timed out and `knows-reach` raised `RecursionError`
([record.json](runs/2026-12-28-forge-27b2cd3/record.json)).

### Node.js

`@sparkles-rdf/engine` vs Oxigraph JS 0.5.11 and N3.js 2.13.11 with Comunica 5.4.1 on
quiet `forge` (1,052,807 triples):

| Case, ms | @sparkles-rdf/engine | oxigraph (JS) | N3.js and Comunica |
|---|---:|---:|---:|
| Load the N-Triples file (s) | **0.35** | 2.83 | 4.15 |
| `count-all` | **0.424** | 289.9 | 4,586 |
| `star-join` | **9.223** | 17,919 | 1,539 |
| `two-hop-count` | **1.147** | 495.3 | 3,005 |
| `group-avg` | **2.004** | 123.5 ‡ | 1,961 ‡ |
| `order-by-full` | **189.2** | 846.8 | 2,056 |
| `export-500k` | **374.3** | timeout | 2,264 |
| `knows-reach` | **10.7** | 115.8 | 4,890 |
| `star-lookup` | **0.768** | 0.768 ‡ | 47.0 |
| `values-star` | 0.504 | **0.475** | 29.2 |
| `employee-docs` | 0.542 | **0.474** | 103.3 |
| Peak RSS, load process (MiB) | **460** | 686 | 1,665 |
| Peak RSS, read process (MiB) | **488** | 810 | 2,119 |

`export-500k` returns 500,000 rows on this 1.05M-triple dataset; Oxigraph JS exceeded the
120 s per-sample timeout on `export-500k`.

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

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| Full 10-engine 1.05M binding comparison (JVM, Python, Node.js; 36/36 value agreement) | `forge` (Intel Core i5-13500, 6 P-cores pinned `0,2,4,6,8,10`, quiet) | Sparkles `27b2cd3`, Jena 5.6.0, CPython 3.14.10, Node v22.24.0, pyoxigraph/oxigraph 0.5.11, rdflib 7.6.0, N3 2.13.11, Comunica 5.4.1, 2026-12-28 | [record.json](runs/2026-12-28-forge-27b2cd3/record.json), [answers.json](runs/2026-12-28-forge-27b2cd3/answers.json) |
| Single-thread JNI point operations (prior baseline) | `atlas` (CPUs 0–11 pinned, 105k triples) | `mise run bench:bindings` | Summary table above |
| Python native small-query and per-call assessment | `forge` (6 distinct P-cores pinned) | CPython 3.14.7, pyoxigraph 0.5.11, 2026-10-25 | [2026-10-25-python33-current-source-forge.json](../2026-10-25-python33-current-source-forge.json) |
| rdflib, Node.js and Jena per-call figures | 8-vCPU AMD EPYC cloud instances | Matched binding builds | [JVM bindings outcome](../../specs/P04-jvm-bindings/OUTCOME.md) |
