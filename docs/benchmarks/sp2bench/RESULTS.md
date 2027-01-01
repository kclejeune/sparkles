---
description: Published Sparkles results on SP²Bench queries over generated bibliographic data.
---

# SP²Bench results

## SP2Bench

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup](../reference/README.md)

### SP2Bench at 10M triples

SP²Bench evaluates DBLP-style bibliographic queries designed to stress OPTIONAL blocks, filters, unions, duplicates and multi-gigabyte join outputs. Sparkles completes all 17 SP²Bench queries at 10M triples with verified answers under a 600 s request budget and
12 GiB server cap, using a benchmark-only 4 GiB response cap (`--max-result-mb 4096`)
for `q4`'s 1.82 GiB TSV answer rather than the 1 GiB default. Sparkles is the only engine
completing `q5a` within 600 s and finishes `q4` in 10.8 s (2.8× faster than the prior `forge` baseline). On `q12b`, Oxigraph leads Sparkles (3.7 vs 4.1 ms).

## SP²Bench on Forge

Times are $\text{mean} \pm \sigma$ in ms under the [reference setup](../reference/README.md#setup), where
Fluree's plain TSV SELECT responses are not format-matched against standard SPARQL TSV and
ASK requests use JSON. Sparkles cells come from the quiet-`forge` `27b2cd3` refresh with
all 17 answers verified ([record.json](runs/2026-12-28-forge-27b2cd3-q2-verified/record.json)
and [q2.json](runs/2026-12-28-forge-27b2cd3-q2-verified/q2.json)). `q2` matches the
five-engine Forge baseline value hash (`830855707685b6a8`, 618,685 rows) and `q4`, `q5a`,
`q6`, `q8` and `q12b` pass the independent source oracle
([answer-validation.json](runs/2026-12-28-forge-27b2cd3-q2-verified/answer-validation.json)).
Peer columns retain the prior `forge` baselines, where paired reruns supplied QLever `q11`,
Jena `q12a`/`q12b` and Oxigraph `q12b` and isolated recovery runs supplied peer cells
affected by the earlier concurrent answer check. See [Run environment](#run-environment)
for exact sample counts and records.

| query | sparkles (ms) | jena-fuseki (ms) | qlever (ms) | fluree (ms) | oxigraph (ms) |
|---|---:|---:|---:|---:|---:|
| q1 | **3.4 ± 0.1** | 8.3 ± 0.8 | 9.9 ± 1.6 | 3.7 ± 0.2 | 29.6 ± 5.7 |
| q2 | **329.9 ± 30.3** | 35233.4 ± 1583.9 | 3232.6 ± 20.3 ‡ | 3235.6 ± 38.1 | 40256.7 ± 93.7 |
| q3a | **27.0 ± 1.4** | 1281.1 ± 497.7 | 236.8 ± 8.2 | 2519.7 ± 26.2 | 2868.4 ± 35.4 |
| q3b | **4.9 ± 0.1** | 515.3 ± 40.1 | 9.9 ± 0.9 | 2088.3 ± 41.3 | 2035.7 ± 15.5 |
| q3c | **4.0 ± 0.1** | 472.2 ± 10.5 | 7.3 ± 0.7 | 2161.0 ± 46.9 | 2030.6 ± 15.0 |
| q4 | **10808.0 ± 211.1** | timeout | error | error | timeout |
| q5a | **4445.3 ± 103.6** | timeout | timeout | timeout | timeout |
| q5b | **118.4 ± 3.1** | 7036.6 ± 80.5 | 611.1 ± 21.3 | 2708.5 ± 20.3 | 21273.6 ± 22.8 |
| q6 | **587.0 ± 4.0** | 108648.1 ± 454.0 | wrong answer | timeout | timeout |
| q7 | **128.7 ± 1.7** | timeout | 304.8 ± 14.2 | 5460.1 ± 77.1 | timeout |
| q8 | **5.8 ± 0.1** | 35.2 ± 2.9 | error | 187.5 ± 5.4 | 1911.6 ± 52.6 |
| q9 | **64.3 ± 0.4** | 4227.3 ± 15.1 | 284.0 ± 6.8 | 6436.7 ± 23.0 | 5202.0 ± 22.1 |
| q10 | **3.8 ± 0.2** | 7.3 ± 0.5 | 7.1 ± 0.7 | 4.2 ± 0.2 | 7.6 ± 0.9 |
| q11 | **3.7 ± 0.1** | 375.8 ± 21.4 | 43.6 ± 4.6 | 52.2 ± 1.6 | 31619.1 ± 97.9 |
| q12a | **3.9 ± 0.1** | 9.0 ± 1.1 | 248.7 ± 7.4 | 1694.3 ± 22.0 | 6794.7 ± 61.5 |
| q12b | 4.1 ± 0.2 | 9.7 ± 1.3 | error | 186.7 ± 5.8 | **3.7 ± 0.1** |
| q12c | **3.4 ± 0.1** | 6.7 ± 0.2 | 5.2 ± 1.5 | 3.8 ± 0.1 | 3.7 ± 0.1 |

‡ Equal values returned as different RDF terms.

### Complete answers and remaining limits

- Independent source reconstruction verifies Sparkles' `q4` (41,073,618 rows, 1.82 GiB TSV),
  `q5a` (385,208 rows) and `q6` (906,313 rows).
- QLever's `q6` returns 1,256,087 rows ([witness](runs/2026-10-25-error-recovery-forge/peers/qlever-q6-witness.json))
  and disagrees with the source oracle, so its latency is excluded. QLever's `q8` and `q12b`
  exceed its 8 GiB query budget on Forge, and raising it to 10 GiB returns wrong answers
  before hitting the 12 GiB server cap ([probes](runs/2026-10-25-error-recovery-forge/peers/budget-10g)).
- On `q11`, Sparkles reads the low end of the sorted vocabulary for `rdfs:seeAlso` and
  stops after 120 rows instead of ranking all 603,577 strings, matching the retained
  ordered ten-row reference.

### Paired DISTINCT joins at 10M triples

On the reference Core i5-13500, `q5a` took a median of 4,437.743 ms on
`v0.1.0` at `2c792011d5` and 431.668 ms on `cd7a5d64d1`, a 10.28× speedup.
Peak server RSS fell from 423.9 to 370.2 MiB. The equivalent `q5b` query took
132.513 and 132.314 ms respectively. Both queries returned the same 385,208
rows on each build and matched the source oracle for `q5a`.

The [four alternating pairs](runs/sha256-06d876c63de6b4f450e9b86b3075c3c870b4bb82232ce18704b149e2f06d74b1/record.json) ran against one store under a 12 GiB cap.
Each fresh server handled one warm-up request and one timed HTTP request
with TSV output. The medians exclude the same-binary control.

## Separate Wally memory profile

This separate higher-memory run on Wally (24 GiB cap, no swap, QLever 20 GiB budget, Jena
16 GiB heap and 256 MiB stack) isolates the four Forge failure queries without cross-host
speedup claims.

| Query, mean ± σ ms | Sparkles | Jena | QLever | Fluree | Oxigraph |
|---|---:|---:|---:|---:|---:|
| q4 | **15115.9 ± 41.9** | timeout | wrong answer | OOM | timeout |
| q6 | **1104.5 ± 9.1** | 122587.3 ± 454.0 | wrong answer | timeout | timeout |
| q8 | **9.8 ± 0.5** | 53.2 ± 17.4 | wrong answer | 232.5 ± 13.2 | 1993.2 ± 15.8 |
| q12b | 5.7 ± 0.3 | 12.0 ± 1.1 | wrong answer | 223.8 ± 14.6 | **5.2 ± 0.3** |

- Only oracle-verified answers are timed (3 samples on `q4`/`q6`, 10 on `q8`/`q12b`).
- QLever's `q4` violates SPARQL Unicode codepoint string ordering ([witness](runs/2026-10-25-error-recovery-wally/raw/qlever-q4-witness.json)),
  its `q6` returns 1,256,087 wrong rows, its `q8` returns 0 rows instead of 656, and its
  `q12b` returns `false` instead of `true` (reproduced by minimal
  [control queries](runs/2026-10-25-error-recovery-forge/peers/diagnostic-controls)).
- Fluree OOM-kills on `q4` even under a 26 GiB cap with a 512 MiB cache
  ([probe](runs/2026-10-25-error-recovery-wally-fluree-resource/validation.json)).
- An answer-only [Oxigraph extended check](runs/2026-10-25-error-recovery-wally/oxigraph-extended/validation.json)
  verified all 41,073,618 `q4` rows within 1,800 s without producing a warm latency.
- The [recovery inventory](../2026-10-25-query-error-recovery-inventory.json) tracks all
  53 recovered and retained failure cells across suites.

## Loading

Bulk loading times, peak memory and index sizes for SP²Bench 10M appear in
[Bulk loading](../loading/RESULTS.md#bulk-loading) (Sparkles 3.26 s, 279 MiB index,
2,516 MiB peak RSS vs Fluree 1,835 MiB and QLever 1,879 MiB / 294 MiB index).

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| SP²Bench 10M Sparkles refresh (17/17 verified, `q2` ranked) | `forge` (Intel Core i5-13500, Linux `7.3.3`, quiet single-job, 4 GiB response cap) | Sparkles `27b2cd3aaa2c44c412de06d94f51e8ede3aa3305` (SHA-256 `891de77f9dbc8f44775d99195c8eb906120bbc143e510f9072b9091202eb8298`) | [record.json](runs/2026-12-28-forge-27b2cd3-q2-verified/record.json), [q2.json](runs/2026-12-28-forge-27b2cd3-q2-verified/q2.json), [answer-validation.json](runs/2026-12-28-forge-27b2cd3-q2-verified/answer-validation.json) |
| SP²Bench 10M Sparkles prior refresh (`q2` unranked) | `forge` (Intel Core i5-13500, Linux `7.3.3`, quiet single-job, 4 GiB response cap) | Sparkles `27b2cd3aaa2c44c412de06d94f51e8ede3aa3305` (SHA-256 `891de77f9dbc8f44775d99195c8eb906120bbc143e510f9072b9091202eb8298`) | [record.json](runs/2026-12-28-forge-27b2cd3/record.json), [q2.json](runs/2026-12-28-forge-27b2cd3/q2.json) |
| Full SP²Bench 10M peer baselines and loading | `forge` (12 GiB server cap) | Sparkles `6699f27d`, 2026-10-23 | [2026-10-23-sp2b-10m-forge.json](../2026-10-23-sp2b-10m-forge.json) |
| Error recovery (`q4`, `q6` Sparkles) | `forge` (12 GiB server cap, 4 GiB response allowance) | Sparkles `6b7f32ce`, SHA-256 `cf6f4cf5fd754c8344fd0f0c02b81dce5016c8b8ccfcbe034f5fe7927cfd46c8`, 2026-10-25 | [sparkles-record.json](runs/2026-10-25-error-recovery-forge/sparkles-record.json), [sparkles-qualified-record.json](runs/2026-10-25-error-recovery-forge/sparkles-qualified-record.json), [validation.json](runs/2026-10-25-error-recovery-forge/validation.json) |
| Error recovery (QLever and Fluree peers) | `forge` (12 GiB server cap) | Isolated peer checks, 2026-10-25 | [qlever-record.json](runs/2026-10-25-error-recovery-forge/peers/qlever-record.json), [fluree-record.json](runs/2026-10-25-error-recovery-forge/peers/fluree-record.json), [validation.json](runs/2026-10-25-error-recovery-forge/peers/validation.json) |
| Pure ASK prefix (`q12b` Sparkles / Oxigraph) | `forge` (12 GiB server cap) | Sparkles `b26ce6a9`, 2026-10-25 | [2026-10-25-pure-ask-prefix-q12b-forge.json](../2026-10-25-pure-ask-prefix-q12b-forge.json) |
| Paired competitive queries (`q12a`, Jena `q12b`) | `forge` (12 GiB server cap) | Sparkles `2ec8a266`, 2026-10-25 | [2026-10-25-competitive-query-pairs-forge.json](../2026-10-25-competitive-query-pairs-forge.json) |
| Paired `q11` recheck (Sparkles / QLever) | `forge` (12 GiB server cap) | Sparkles `d65eaf40`, 2026-10-31 | [2026-10-31-q11-recheck-forge](runs/2026-10-31-q11-recheck-forge/README.md) |
| Separate Wally memory profile (`q4`, `q6`, `q8`, `q12b`) | `wally` (Core i7-12800H, 31,766 MiB RAM, 24 GiB cap, no swap, AC power, `powersave` governor, turbo enabled) | Matched Wally profile, 2026-10-25 | [suite-validation.json](runs/2026-10-25-error-recovery-wally/suite-validation.json), [validation.json](runs/2026-10-25-error-recovery-wally/validation.json), [q6 suite-validation.json](runs/2026-10-25-error-recovery-wally-q6/suite-validation.json), [oxigraph-extended](runs/2026-10-25-error-recovery-wally/oxigraph-extended/validation.json), [fluree-resource](runs/2026-10-25-error-recovery-wally-fluree-resource/validation.json) |
| Completed recovery inventory | Cross-run accounting | 53 recovered/retained cells, 2026-10-25 | [2026-10-25-query-error-recovery-inventory.json](../2026-10-25-query-error-recovery-inventory.json) |
