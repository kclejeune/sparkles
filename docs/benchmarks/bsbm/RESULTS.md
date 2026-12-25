---
description: Published Sparkles results for the BSBM Explore and Business Intelligence workloads.
---

# BSBM results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup](../reference/README.md)

## Comparison summary

BSBM (Berlin SPARQL Benchmark) simulates e-commerce product search (Explore) and analytical aggregation (Business Intelligence) under single and concurrent clients. At 10M triples, Sparkles holds the lowest median across every ranked Explore and Business
Intelligence (BI) template. Fluree's Explore and BI driver throughput stays unranked
because its fixed-instance answers disagree (`q8`, `q11`, `q12` in Explore and `q2`, `q3`,
`q8` in BI). No engine completed a qualified BI driver run.

## BSBM

Latencies pool 30 HTTP samples across three fixed instances per template (90 samples for
paired reruns) under the [reference setup](../reference/README.md#setup). A † excludes
unresolved answer disagreements from ranking. The 100M scale is unmeasured.

### BSBM Explore at 10M triples

Paired reruns supply `q5` (Sparkles/QLever/Fluree) and `q7`/`q8` (Sparkles/Oxigraph).
See [Run environment](#run-environment) for revisions and records.

| Template, median ms | Sparkles | Jena | QLever | Fluree | Oxigraph |
|---|---:|---:|---:|---:|---:|
| q1 | **3.95** | 8.00 | 9.63 | 4.71 | 4.60 |
| q2 | **4.09** | 9.31 | 14.91 | 4.41 | 4.67 |
| q3 | **4.02** | 8.22 | 12.64 | 4.53 | 4.79 |
| q4 | **4.11** | 8.23 | 25.43 | 5.25 | 5.65 |
| q5 | **4.65** | 629.44 | 20.26 | 5.59 | 42.65 |
| q7 | **3.78** | 7.23 | 90.64 | 5.07 | 4.09 |
| q8 | **3.75** | 7.26 | 50.76 | 4.29 † | 3.96 |
| q9, unranked | 3.46 | 6.61 | 6.24 | 3.61 | 3.67 |
| q10 | **4.12** | 6.98 | 139.03 | 5.55 | 4.35 |
| q11 | **3.41** | 6.63 | 6.13 | 3.56 † | 3.54 |
| q12 | **3.65** | 7.18 | 11.96 † | 3.96 † | 3.90 |

Source reconstruction independently confirms Sparkles on `q8`, `q11` and `q12` (where
Fluree differs on all nine instances and QLever differs on `q12`). `q9` (DESCRIBE) is
engine-dependent and unranked. On `q5`, the closest single instance is within 4% of Fluree.

Driver throughput (50 warm-up and 500 measured mixes):

| Mix | Clients | Sparkles | Jena | QLever | Fluree | Oxigraph |
|---|---:|---:|---:|---:|---:|---:|
| Standard QMpH | 1 | **45,077** | 2,047 | error | 95,969 † | 15,622 |
| Standard QMpH | 4 | **165,605** | 3,173 | error | 304,636 † | error |
| Standard QMpH | 16 | **200,083** | 2,012 | error | 579,271 † | error |
| SELECT-only QMpH | 1 | **36,687** | 2,105 | error | 103,489 † | 18,144 |
| SELECT-only QMpH | 4 | **169,528** | 3,237 | error | 329,816 † | 74,102 |
| SELECT-only QMpH | 16 | **203,454** | error | error | 662,847 † | error |

- QLever refuses the standard mix's RDF/XML requests (HTTP 406) and crashed with SIGSEGV
  in isolated SELECT-only retries after 256–292 mixes ([receipt](runs/2026-10-25-error-recovery-explore-forge/validation.json)).
- Fluree's throughput stays unranked because its fixed `q8`, `q11` and `q12` answers disagree.
- Oxigraph's 1-client SELECT-only cell comes from an isolated recovery run matching peer
  average result counts ([record](runs/2026-10-25-error-recovery-explore-forge/isolated/oxigraph/results/record.json)).

### BSBM BI at 10M triples

Paired reruns supply `q2` (Sparkles/QLever/Fluree) and `q3` (Sparkles/QLever). Oxigraph
timed out on two `q7` instances.

| Template, median ms | Sparkles | Jena | QLever | Fluree | Oxigraph |
|---|---:|---:|---:|---:|---:|
| q1 | **13.59** | 3,241.71 | 52.51 | 155.26 | 2,077.28 |
| q2 | **20.54** | 3,562.21 | 162.30 | 22.50 † | 32,569.39 |
| q3 | **25.41** | 1,733.90 | 27.62 | 287.78 † | 3,287.87 |
| q4 | **152.80** | 8,452.57 | 1,848.57 | 162.22 | 6,868.73 |
| q5 | **27.32** | 198.17 | 98.63 | 693.70 | 138.93 |
| q6 | **16.50** | 23.72 | 67.88 | 338.27 | 28.77 |
| q7 | **52.62** | 74.60 | 59.38 | 210.01 | timeout |
| q8 | **35.04** | 121.75 | 68.09 † | 202.66 † | 184.04 |

- Source oracles (`bi-float-oracle.py`, `bi-answer-oracle.py`) verify all five engines on
  `q4` to `q7` within binary32 float rounding (allowing tie-breaking variation on `q7`'s
  inner LIMIT) and confirm Sparkles on `q2`, where Fluree differs and stays unranked.
  Fluree `q3`/`q8` and QLever `q8` remain unresolved fingerprint disagreements.
- `q4` is within 10% of Fluree. On `q3`, Sparkles' lead over QLever (1.09×–1.13× across
  paired passes) depends on hybrid P-core placement, taking 31.46 ms vs QLever's 29.18 ms
  when an instance schedules on an efficiency core ([placement study](runs/2026-11-02-hybrid-placement-forge/README.md)).

BI driver throughput (generated parameters, 1,800 s wall budget):

| BI QMpH | Clients | Sparkles | Jena | QLever | Fluree | Oxigraph |
|---|---:|---:|---:|---:|---:|---:|
| Standard mix | 1 | timeout * | timeout | error | timeout | timeout |
| Standard mix | 4 | error | timeout | error | 2,174 † | timeout |
| Standard mix | 16 | error | timeout | error | 3,143 † | timeout |

- In the baseline run, Sparkles hit the 5.2 GiB query pool cap on `q4` (1 and 4 clients)
  and admission wait at 16 clients. The current engine streams that `q4` instance in
  15.1 s at 282 MB peak RSS.
- A 1-client retry (`*`) hit Sparkles' 200M intermediate row cap on a generated `q6`
  (200,003,584 rows). Raising the cap to `--max-rows 1000000000` completed that query, but
  the 500-mix driver still timed out at 1,800 s after 218 mixes ([receipt](runs/2026-10-25-error-recovery-forge/validation.json)).
- Fluree's 4- and 16-client QMpH values stay unranked because no peer completed for
  result-count comparison and its fixed `q2`, `q3` and `q8` answers disagree. See the
  [recovery inventory](../2026-10-25-query-error-recovery-inventory.json) for full cell status.

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| BSBM Explore 10M full suite | `forge` (12 GiB cap) | Sparkles `6699f27d`, 2026-10-23 | [2026-10-23-bsbm-10m-explore-forge.json](../2026-10-23-bsbm-10m-explore-forge.json) |
| BSBM Explore paired `q5` and BI paired `q2` | `forge` (12 GiB cap) | Sparkles `2ec8a266`, 2026-10-25 | [2026-10-25-competitive-query-pairs-forge.json](../2026-10-25-competitive-query-pairs-forge.json) |
| BSBM Explore paired `q7` and `q8` (Wave A) | `forge` (12 GiB cap) | Sparkles `47bec6f2`, 2026-10-31 | [2026-10-31-wave-a-forge](runs/2026-10-31-wave-a-forge/README.md) |
| BSBM Explore driver recovery (Oxigraph / QLever) | `forge` (12 GiB cap) | Isolated driver checks, 2026-10-25 | [record.json](runs/2026-10-25-error-recovery-explore-forge/isolated/oxigraph/results/record.json), [validation.json](runs/2026-10-25-error-recovery-explore-forge/validation.json) |
| BSBM BI 10M full suite | `forge` (12 GiB cap) | Sparkles `6699f27d`, 2026-10-23 | [2026-10-23-bsbm-10m-bi-forge.json](../2026-10-23-bsbm-10m-bi-forge.json) |
| BSBM BI paired `q3` (hybrid placement) | `forge` (12 GiB cap) | Sparkles `bf2b473c`, 2026-11-02 | [2026-11-02-hybrid-placement-forge](runs/2026-11-02-hybrid-placement-forge/README.md#final-measurements) |
| BSBM BI 1-client driver retry (`q6` row budget) | `forge` (12 GiB cap, `--max-rows 1000000000`) | Sparkles `6b7f32ce`, 2026-10-25 | [validation.json](runs/2026-10-25-error-recovery-forge/validation.json) |
| Completed recovery inventory | Cross-run accounting | Retained failure inventory, 2026-10-25 | [2026-10-25-query-error-recovery-inventory.json](../2026-10-25-query-error-recovery-inventory.json) |
