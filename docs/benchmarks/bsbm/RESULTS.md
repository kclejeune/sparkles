---
description: Published Sparkles results for the BSBM Explore and Business Intelligence workloads.
---

# BSBM results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup](../reference/README.md)

## Comparison summary

BSBM (Berlin SPARQL Benchmark) simulates e-commerce product search (Explore) and analytical aggregation (Business Intelligence) under single and concurrent clients. At 10M triples, Sparkles holds the lowest median on nine of ten ranked Explore templates (tying Oxigraph on `q7` within 1%) and reaches 814,819 standard QMpH and 918,784 SELECT-only QMpH at 16 clients. On BI templates (build `eeff6c3`), Sparkles leads seven of eight templates (`q1`, `q2`, `q4`, `q5`, `q6`, `q7` and `q8`), while QLever leads `q3` (27.62 vs 34.18 ms). Fluree's Explore and BI driver throughput stays unranked because its fixed-instance answers disagree (`q8`, `q11`, `q12` in Explore and `q2`, `q3`, `q8` in BI). On the 500-mix BI driver on build `eeff6c3` without a cgroup cap, Sparkles reaches 4,779.96 QMpH at 4 clients and 6,496.83 QMpH at 16 clients while the 1-client run completes 443 measured mixes before the 1,800 s wall budget, and no qualified peer completed the BI driver for result-count cross-comparison.

## BSBM

Latencies pool 30 HTTP samples across three fixed instances per template (90 samples for
paired reruns) under the [reference setup](../reference/README.md#setup). A † excludes
unresolved answer disagreements from ranking. The 100M scale is unmeasured.

### BSBM Explore at 10M triples

Sparkles medians come from the quiet-`forge` `27b2cd3` refresh (30 samples across three
fixed instances per template), while peer columns retain the prior `forge` baselines.
See [Run environment](#run-environment) for revisions and records.

| Template, median ms | Sparkles | Jena | QLever | Fluree | Oxigraph |
|---|---:|---:|---:|---:|---:|
| q1 | **3.69** | 8.00 | 9.63 | 4.71 | 4.60 |
| q2 | **3.83** | 9.31 | 14.91 | 4.41 | 4.67 |
| q3 | **3.99** | 8.22 | 12.64 | 4.53 | 4.79 |
| q4 | **4.22** | 8.23 | 25.43 | 5.25 | 5.65 |
| q5 | **4.78** | 629.44 | 20.26 | 5.59 | 42.65 |
| q7 | 4.13 | 7.23 | 90.64 | 5.07 | **4.09** |
| q8 | **3.91** | 7.26 | 50.76 | 4.29 † | 3.96 |
| q9, unranked | 3.44 | 6.61 | 6.24 | 3.61 | 3.67 |
| q10 | **4.09** | 6.98 | 139.03 | 5.55 | 4.35 |
| q11 | **3.46** | 6.63 | 6.13 | 3.56 † | 3.54 |
| q12 | **3.76** | 7.18 | 11.96 † | 3.96 † | 3.90 |

Source reconstruction independently confirms Sparkles on `q8`, `q11` and `q12` (where
Fluree differs on all nine instances and QLever differs on `q12`). `q9` (DESCRIBE) is
engine-dependent and unranked. On `q7`, Sparkles and Oxigraph tie within 1%.

Driver throughput (50 warm-up and 500 measured mixes):

| Mix | Clients | Sparkles | Jena | QLever | Fluree | Oxigraph |
|---|---:|---:|---:|---:|---:|---:|
| Standard QMpH | 1 | **151,403** | 2,047 | error | 95,969 † | 15,622 |
| Standard QMpH | 4 | **498,491** | 3,173 | error | 304,636 † | error |
| Standard QMpH | 16 | **814,819** | 2,012 | error | 579,271 † | error |
| SELECT-only QMpH | 1 | **100,840** | 2,105 | error | 103,489 † | 18,144 |
| SELECT-only QMpH | 4 | **520,594** | 3,237 | error | 329,816 † | 74,102 |
| SELECT-only QMpH | 16 | **918,784** | error | error | 662,847 † | error |

- QLever refuses the standard mix's RDF/XML requests (HTTP 406) and crashed with SIGSEGV
  in isolated SELECT-only retries after 256–292 mixes ([receipt](runs/2026-10-25-error-recovery-explore-forge/validation.json)).
- Fluree's throughput stays unranked because its fixed `q8`, `q11` and `q12` answers disagree.
- Oxigraph's 1-client SELECT-only cell comes from an isolated recovery run matching peer
  average result counts ([record](runs/2026-10-25-error-recovery-explore-forge/isolated/oxigraph/results/record.json)).

### BSBM BI at 10M triples

Sparkles medians come from the quiet-`forge` `eeff6c3` refresh (30 samples across three
fixed instances per template, all 12 `q4` to `q7` instances verified by the independent
data oracle), while peer columns retain the prior `forge` baselines. Oxigraph timed out
on two `q7` instances.

| Template, median ms | Sparkles | Jena | QLever | Fluree | Oxigraph |
|---|---:|---:|---:|---:|---:|
| q1 | **14.63** | 3,241.71 | 52.51 | 155.26 | 2,077.28 |
| q2 | **15.84** | 3,562.21 | 162.30 | 22.50 † | 32,569.39 |
| q3 | 34.18 | 1,733.90 | **27.62** | 287.78 † | 3,287.87 |
| q4 | **81.82** | 8,452.57 | 1,848.57 | 162.22 | 6,868.73 |
| q5 | **91.14** | 198.17 | 98.63 | 693.70 | 138.93 |
| q6 | **6.78** | 23.72 | 67.88 | 338.27 | 28.77 |
| q7 | **21.75** | 74.60 | 59.38 | 210.01 | timeout |
| q8 | **64.97** | 121.75 | 68.09 † | 202.66 † | 184.04 |

- Source oracles (`bi-float-oracle.py`, `bi-answer-oracle.py`) verify all five engines on
  `q4` to `q7` within binary32 float rounding (allowing tie-breaking variation on `q7`'s
  inner LIMIT) and confirm Sparkles on `q2`, where Fluree differs and stays unranked.
  Fluree `q3`/`q8` and QLever `q8` remain unresolved fingerprint disagreements.
- On `eeff6c3` compared with `27b2cd3` on the same quiet `forge` host, BI planner and hash-join
  improvements cut pooled medians on `q4` from 814.83 to 81.82 ms (9.96×; mean 709.5 to
  74.8 ms, 9.48×), `q6` from 47.31 to 6.78 ms (6.97×; mean 47.2 to 7.1 ms, 6.61×), `q2` from
  26.31 to 15.84 ms (1.66×), and `q3` from 55.64 to 34.18 ms (1.63×). Only `q3` trails a peer
  (QLever 27.62 ms); earlier paired `q3` placement runs remain archived under
  [placement study](runs/2026-11-02-hybrid-placement-forge/README.md).

BI driver throughput (generated parameters, 50 warm-up and 500 measured mixes, 1,800 s wall budget):

| BI QMpH | Clients | Sparkles | Jena | QLever | Fluree | Oxigraph |
|---|---:|---:|---:|---:|---:|---:|
| Standard mix | 1 | timeout * | timeout | error | timeout | timeout |
| Standard mix | 4 | 4,779.96 * | timeout | error | 2,174 † | timeout |
| Standard mix | 16 | 6,496.83 * | timeout | error | 3,143 † | timeout |

- On `eeff6c3` (`*`, quiet `forge` with default server flags and no cgroup memory cap),
  Sparkles completed all 500 measured BI mixes with zero query timeouts at 4 clients
  (4,779.96 QMpH in 376.6 s) and 16 clients (6,496.83 QMpH in 277.1 s). The 1-client run
  completed 50 warm-up mixes and 443 measured mixes before hitting the 1,800 s wall budget.
  These Sparkles driver cells stay unranked against peers because no qualified peer
  completed the BI driver for generated-parameter result-count cross-comparison and the
  `eeff6c3` run did not enforce the 12 GiB cgroup cap
  ([bi-record.json](runs/2026-12-29-forge-eeff6c3/bi-record.json)).
- In the earlier 12 GiB baseline (`6699f27d`), Sparkles hit the 5.2 GiB query pool cap on
  `q4` at 1 and 4 clients and admission wait at 16 clients. A 1-client retry (`6b7f32ce`)
  with `--max-rows 1000000000` still timed out at 1,800 s after 218 mixes
  ([receipt](runs/2026-10-25-error-recovery-forge/validation.json)).
- Fluree's 4- and 16-client QMpH values stay unranked because no peer completed for
  result-count comparison and its fixed `q2`, `q3` and `q8` answers disagree. See the
  [recovery inventory](../2026-10-25-query-error-recovery-inventory.json) for full baseline
  cell status.

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| BSBM BI 10M Sparkles refresh (post-planner and hash-join build) | `forge` (Intel Core i5-13500, Linux `7.3.3`, quiet single-job) | Sparkles `eeff6c3c50d1eb31d43e346b0e168a48d8754e15` (binary SHA-256 `9dbbeaf02ff573f7585cc7a7dcc6041d8cce3b25c7bb738e75705fa7c12dca21`) | [bi-record.json](runs/2026-12-29-forge-eeff6c3/bi-record.json) |
| BSBM Explore and BI 10M Sparkles `27b2cd3` refresh | `forge` (Intel Core i5-13500, Linux `7.3.3`, quiet single-job) | Sparkles `27b2cd3aaa2c44c412de06d94f51e8ede3aa3305` (SHA-256 `891de77f9dbc8f44775d99195c8eb906120bbc143e510f9072b9091202eb8298`) | [explore-record.json](runs/2026-12-28-forge-27b2cd3/explore-record.json), [bi-record.json](runs/2026-12-28-forge-27b2cd3/bi-record.json) |
| BSBM Explore 10M peer baselines | `forge` (12 GiB cap) | Sparkles `6699f27d`, 2026-10-23 | [2026-10-23-bsbm-10m-explore-forge.json](../2026-10-23-bsbm-10m-explore-forge.json) |
| BSBM Explore paired `q5` and BI paired `q2` | `forge` (12 GiB cap) | Sparkles `2ec8a266`, 2026-10-25 | [2026-10-25-competitive-query-pairs-forge.json](../2026-10-25-competitive-query-pairs-forge.json) |
| BSBM Explore paired `q7` and `q8` (Wave A) | `forge` (12 GiB cap) | Sparkles `47bec6f2`, 2026-10-31 | [2026-10-31-wave-a-forge](runs/2026-10-31-wave-a-forge/README.md) |
| BSBM Explore driver recovery (Oxigraph / QLever) | `forge` (12 GiB cap) | Isolated driver checks, 2026-10-25 | [record.json](runs/2026-10-25-error-recovery-explore-forge/isolated/oxigraph/results/record.json), [validation.json](runs/2026-10-25-error-recovery-explore-forge/validation.json) |
| BSBM BI 10M full suite | `forge` (12 GiB cap) | Sparkles `6699f27d`, 2026-10-23 | [2026-10-23-bsbm-10m-bi-forge.json](../2026-10-23-bsbm-10m-bi-forge.json) |
| BSBM BI paired `q3` (hybrid placement) | `forge` (12 GiB cap) | Sparkles `bf2b473c`, 2026-11-02 | [2026-11-02-hybrid-placement-forge](runs/2026-11-02-hybrid-placement-forge/README.md#final-measurements) |
| BSBM BI 1-client driver retry (`q6` row budget) | `forge` (12 GiB cap, `--max-rows 1000000000`) | Sparkles `6b7f32ce`, 2026-10-25 | [validation.json](runs/2026-10-25-error-recovery-forge/validation.json) |
| Completed recovery inventory | Cross-run accounting | Retained failure inventory, 2026-10-25 | [2026-10-25-query-error-recovery-inventory.json](../2026-10-25-query-error-recovery-inventory.json) |
