---
description: Published write and update results covering serial latency, group commit, concurrent readers and writers and maintenance work.
---

# Writes and updates results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup and answer checks](../reference/README.md)

## Comparison summary

Write benchmarks measure durable commit latency, multi-writer group-commit throughput, read/write interference under concurrency, compaction, backups and incremental view updates. On the 5,000 single-triple churn test on `27b2cd3`, Sparkles sustains 541 durable commits/s at 1.05M and 422 at 10.5M (in Forge's slow NVMe sync state; prior fast-state runs reached 778 to 935 at 1.05M and 681 to 684 at 10.5M against 715 to 809 for unsynced Oxigraph). Under sixteen unpaced readers, Sparkles reaches 2,358 reads/s at 1.05M and 223 reads/s at 10.5M against Oxigraph's 15.7 and 0 reads/s. The [focused serial assessment](#serial-writes-with-reader-work) predates write-through fences.

## Writes and updates

Sparkles synchronizes the WAL record and any new vocabulary entries before acknowledging a write, matching Jena TDB2's durability guarantee. The other engines run with their defaults: Oxigraph writes its RocksDB WAL without synchronizing it, QLever holds updates in memory and Fluree uses its default commit path.

### Durable commit latency

Serial single-triple commits alternated Sparkles and Oxigraph over six rounds on fresh store copies (literal inserts add vocabulary terms, IRI inserts reuse existing terms). This serial run predates write-through commit and annotation fences, whereas the churn table below includes both.

| Serial commits, ms | Sparkles median | Sparkles p90 | Oxigraph median | Oxigraph p90 |
|---|---:|---:|---:|---:|
| 1.05M, literal insert | 1.126 | 1.345 | **0.613** | 1.255 |
| 1.05M, IRI insert | 1.080 | 1.273 | **0.627** | 1.298 |
| 1.05M, delete | 1.075 | 1.272 | **0.549** | 1.060 |
| 10.5M, literal insert | 1.284 | 2.781 | **0.926** | 1.318 |
| 10.5M, IRI insert | 1.200 | 2.702 | **0.929** | 1.360 |
| 10.5M, delete | 1.205 | 2.711 | **0.817** | 1.117 |

Oxigraph issued zero device writes during these runs, while 5,000 Sparkles commits issued 14 device cache flushes.

The comparative `updates` mode (`mise run bench 100000 .artifacts/bench --mode updates`) sends the same 5,000 serial single-triple INSERT and DELETE requests to every engine with zero failed commits. The WAL preallocates in steps from 64 KiB to 4 MiB (`--wal-prealloc-kb`, `0` disables) while tracking logical commit ends for torn-tail recovery.

| Churn of 5,000 commits | sparkles | jena-fuseki | qlever | fluree | oxigraph |
|---|---:|---:|---:|---:|---:|
| 1.05M: commits/s | 541 | 16 | 423 | 259 | **744** |
| 1.05M: latency p50 / p99 (ms) | 1.51 / 3.61 | 70.93 / 88.19 | 2.27 / 5.78 | 3.17 / 25.22 | **1.35 / 2.09** |
| 10.5M: commits/s | 422 | 26 | 387 | 361 | **715** |
| 10.5M: latency p50 / p99 (ms) | 2.67 / 3.74 | 19.75 / 90.27 | 2.48 / 6.30 | 1.69 / 6.46 | **1.35 / 2.14** |

*Measured on Forge (`27b2cd3` ran in the NVMe drive's slow sync state; prior fast-state pairs reached 778 and 935 commits/s at 1.05M and 684 at 10.5M). Revisions and records appear in [Run environment](#run-environment).*

#### Persistent HTTP write dispatch

Persistent SPARQL writes previously ran a `no_wait` attempt on the Tokio worker thread,
which could still seal and drive a durability fence in place. The server now dispatches
persistent HTTP SPARQL writes to the blocking pool before parsing, so one blocking task
parses, commits and builds the response while eligible in-memory updates and dry runs
keep the in-place path (`f6c5933e7`, measured as `a6a7b8d2f` against `e6a888073`).

The table compares `e6a888073` against `a6a7b8d2f` on quiet `forge` Intel hardware
(`rustc 1.99.1`, `mbx 2.4.0`, `CARGO_PROFILE_RELEASE_DEBUG=0`, identical `.comment` and
no `.debug_info`). Five balanced ABBA blocks ran 10 fresh processes per arm and operation
on a 100,000-person dataset with 200 warmup commits and 2,000 measured single-triple
commits per process, pinning the server to CPUs `0-11` and the client to CPUs `12-13`.
All 10 processes per arm stayed fast with median latency below 1,000 µs. Overhead is
mean request latency minus mean sync time, and the delta is the median block
difference with a 95% confidence interval over five blocks.

| Operation | Base p50 (µs) | Tip p50 (µs) | Base sync (µs) | Tip sync (µs) | Base overhead (µs) | Tip overhead (µs) | Overhead delta (95% CI, µs) | Fast / runs |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `literal` | 485 | **449** | 255 | 251 | 243 | **211** | **−34** [−46, −17] | 10/10 |
| `iri` | 472 | **454** | 248 | 241 | 235 | **223** | **−21** [−54, −2] | 10/10 |
| `delete` | 486 | **444** | 245 | 236 | 251 | **212** | **−44** [−48, −28] | 10/10 |

Every operation improved with its 95% confidence interval strictly below zero. This run
covered default persistent HTTP writes without secondary indexes. Indexed cases,
ungrouped single-writer mode and annotation controls remain open for item 1490.

### Serial writes with reader work

The [bounded assessment](../2026-10-25-durable-write-assessment-forge.json) used `4f2e1633` before write-through fences. At 10.5M triples, serial literal insert medians were 1.254 and 1.167 ms for Sparkles (about 0.25 ms direct sync) against 0.625 and 0.594 ms for unsynced Oxigraph.

With one writer and sixteen unpaced star-join readers, Sparkles sustained 275–279 writes/s (p99 7.37–7.46 ms) and 232–245 reads/s at 10.5M, while Oxigraph reached 585–827 writes/s (p99 2.80–4.08 ms) with zero reads finishing in 30 s. At 1.05M, Sparkles completed 373–388 writes/s and 2,463–2,644 reads/s against Oxigraph's 1,416–1,524 writes/s and 13.6–17.2 reads/s. All 80,000 churn state checks and initial reader answer bags matched, though this run is not a mixed-write power-loss test.

### Concurrent durable commits

Group commit is enabled by default (`--no-group-commit` selects individual commit synchronization). Six alternating rounds ran on fresh store copies with six server CPUs and four client CPUs, verifying contiguous commit receipts and final state.

| 50,000 changes, transactions/s | 1.05M ordinary | 1.05M group commit | 10.5M ordinary | 10.5M group commit |
|---|---:|---:|---:|---:|
| Four writers | 3,399.8 | **6,173.8** | 3,375.6 | **6,160.0** |
| Sixteen writers | 3,342.8 | **18,119.2** | 3,332.0 | **18,304.4** |

| Request latency (ms) | 1.05M ordinary | 1.05M group commit | 10.5M ordinary | 10.5M group commit |
|---|---:|---:|---:|---:|
| Four writers, p50 / p99 | 1.159 / 1.383 | **0.631 / 0.954** | 1.168 / 1.381 | **0.633 / 0.952** |
| Sixteen writers, p50 / p99 | 4.738 / 5.867 | **0.813 / 1.467** | 4.752 / 6.083 | **0.793 / 1.445** |

*Measured on Forge with the same binary for both writers (see [Run environment](#run-environment)).*

At sixteen writers, per-writer commit share stayed within 1.2% of the mean with group commit (0.3% ordinary). A single writer bypasses grouping and matches ordinary serial latency over 5,000 single-triple commits, and `scripts/bench.sh` churn and mixed modes measured within 3% between writers.

| Serial commits, p50 / p90 (ms) | 1.05M ordinary | 1.05M group commit | 10.5M ordinary | 10.5M group commit |
|---|---:|---:|---:|---:|
| Literal insert | 0.426 / 0.461 | 0.427 / 0.459 | 0.429 / 0.463 | 0.421 / 0.458 |
| IRI insert | 0.426 / 0.458 | 0.425 / 0.459 | 0.422 / 0.460 | 0.425 / 0.464 |
| Delete | 0.425 / 0.459 | 0.430 / 0.459 | 0.423 / 0.456 | 0.425 / 0.456 |

### Group commit on indexed datasets

Full-text, spatial and embedding indexes also group commits. These runs verify the [group commit performance gates](../../specs/X09-group-commit-by-default.md#179-performance-gates) (`scripts/bench-indexed-commit.py`) on native storage across five ABBA blocks (ten fresh processes per setting), validating acknowledgements, index queries and cold reopen on every process.

#### Group commit on indexed datasets on forge

All gates are met on `forge`. The initial campaign met 35 of 36 serial checks, all six throughput gates, all ten memory gates and three of four reader gates. The two unresolved items (10.5M spatial literal p90 and 1.05M spatial reader rate) passed in the [forge rerun](#rerun-on-forge) and [atlas rerun](#rerun-on-atlas) after calibrating offered rates to the drive's slow state, and [write-through fences](#write-through-fences) re-verified 1.05M throughput in the slow drive state.

*Revisions, dates and records appear in [Run environment](#run-environment).*

#### Serial commits

Each serial run commits 2,000 single changes after 200 warmups. Both modes execute the ordinary path when idle, and the paired ratio gate is at most 1.05.

| Index | Dataset | Change | p50 ordinary (ms) | p50 grouped (ms) | p50 paired ratio | p90 ordinary (ms) | p90 grouped (ms) | p90 paired ratio |
|---|---|---|---:|---:|---:|---:|---:|---:|
| Full-text | 1.05M | literal | 1.774 | 1.768 | 0.984 met | 1.874 | 1.966 | 1.008 met |
| Full-text | 1.05M | iri | 0.464 | 1.053 | 1.001 met | 1.106 | 1.723 | 0.973 met |
| Full-text | 1.05M | delete | 0.412 | 0.407 | 0.985 met | 0.431 | 0.427 | 0.990 met |
| Full-text | 10.5M | literal | 0.437 | 0.443 | 1.000 met | 1.188 | 0.483 | 1.007 met |
| Full-text | 10.5M | iri | 0.412 | 0.414 | 1.004 met | 0.458 | 0.446 | 0.986 met |
| Full-text | 10.5M | delete | 0.411 | 0.410 | 1.002 met | 0.432 | 0.428 | 0.990 met |
| Spatial | 1.05M | literal | 1.733 | 0.433 | 0.989 met | 1.822 | 1.163 | 0.973 met |
| Spatial | 1.05M | iri | 0.411 | 0.413 | 1.010 met | 0.456 | 0.456 | 1.001 met |
| Spatial | 1.05M | delete | 0.406 | 0.409 | 1.011 met | 0.431 | 0.428 | 1.005 met |
| Spatial | 10.5M | literal | 1.736 | 1.786 | 1.025 met | 1.846 | 1.950 | 1.077 **missed** |
| Spatial | 10.5M | iri | 0.409 | 0.414 | 1.012 met | 0.449 | 0.463 | 1.032 met |
| Spatial | 10.5M | delete | 0.412 | 0.411 | 0.996 met | 0.435 | 0.429 | 0.985 met |
| Embedding | 1.05M | literal | 0.473 | 0.441 | 0.978 met | 1.536 | 0.797 | 0.960 met |
| Embedding | 1.05M | iri | 0.410 | 0.415 | 1.002 met | 0.431 | 0.448 | 1.008 met |
| Embedding | 1.05M | delete | 0.411 | 0.410 | 0.996 met | 0.435 | 0.434 | 1.003 met |
| Embedding | 10.5M | literal | 0.381 | 0.376 | 0.987 met | 1.852 | 1.843 | 0.976 met |
| Embedding | 10.5M | iri | 0.411 | 0.412 | 1.010 met | 0.437 | 0.441 | 0.999 met |
| Embedding | 10.5M | delete | 0.415 | 0.417 | 1.011 met | 0.441 | 0.452 | 1.019 met |

Raw medians reflect the NVMe drive switching between fast (~0.23 ms) and slow (1.2–1.7 ms) sync states across processes (32/180 ordinary vs 27/180 grouped > 1 ms, Fisher p = 0.57). Paired ratios center on 1.001 (sign test p = 0.43), confirming no general single-writer cost, and the single 10.5M spatial literal miss (1.077) passed on both reruns below.

#### Four writers

Four clients commit 50,000 changes. The paired throughput gate scales up to 1.5× at ordinary sync times of at least 1.2 ms, and the peak RSS overhead limit is 64 MiB.

| Index | Dataset | Ordinary tx/s | Grouped tx/s | Paired ratio | Ordinary sync (ms) | Required gain | Peak RSS difference |
|---|---|---:|---:|---:|---:|---:|---:|
| Full-text | 1.05M | 926 (637–1,008) | **1,241** (1,207–1,503) | 1.496 met | 0.98 | 1.408 | 8.5 MiB met |
| Full-text | 10.5M | 795 (634–1,028) | **1,311** (1,154–1,543) | 1.675 met | 1.16 | 1.483 | -3.4 MiB met |
| Spatial | 1.05M | 860 (638–1,071) | **1,284** (1,199–4,106) | 1.522 met | 1.09 | 1.452 | 7.8 MiB met |
| Spatial | 10.5M | 929 (726–1,035) | **1,243** (1,118–3,634) | 1.593 met | 0.99 | 1.413 | 9.3 MiB met |
| Embedding | 1.05M | 650 (463–740) | **1,549** (766–1,816) | **2.382** met | 1.03 | 1.428 | 19.6 MiB met |
| Embedding | 10.5M | 608 (569–662) | **1,245** (1,151–1,256) | 2.059 met | 1.10 | 1.458 | 0.1 MiB met |

With four clients, text and spatial fences batch a median of 1.9 to 2.0 commits, bounding throughput gain near 2×. Drive carryover across blocks causes ordinary throughput to drop between block start (950–1,010 tx/s) and end (700–740 tx/s), while fast-state spells explain the 3,634 and 4,106 tx/s spatial upper bounds.

#### Readers during writes

Four writers run paced at 60% of the slowest unpaced run while two readers query the index continuously. The gate requires paired reader ratios at most 1.10 and schedule lag at most 50 ms.

| Cell | Rate (tx/s) | Reader p50, ordinary and grouped (ms) | Reader p99, ordinary and grouped (ms) | Paired p50 and p99 ratios | Max schedule lag, ordinary and grouped (ms) | Gate |
|---|---:|---|---|---|---|---|
| Text at 1.05M | 414 | 4.85, 4.84 | 7.94, 7.72 | 1.001, 0.993 | 6.3–30.1, 4.2–12.1 | Met. |
| Text at 10.5M | 354 | 4.87, 4.83 | 8.00, 8.10 | 0.987, 1.008 | 3.7–6.4, 2.2–10.1 | Met. |
| Spatial at 1.05M | 583 | 1.04, 0.98 | 1.66, 1.35 | 0.947, 0.813 | 136.1–271.7, 8.0–11.7 | Not established. |
| Spatial at 10.5M | 444 | 1.03, 1.02 | 1.48, 1.45 | 0.999, 0.988 | 3.5–12.3, 4.0–8.8 | Met. |

Spatial 1.05M was not established because calibration averaged fast and slow drive states, so ordinary writers sustained ~570 tx/s against the offered 583 tx/s. Both reruns below calibrated for the slow state and met the gate.

#### Memory

Every cell stayed well below the 64 MiB cap: certified peak RSS differences ranged from −3.4 to 19.6 MiB for writer runs and 0.3 to 5.6 MiB for mixed runs, using a conservative lower-bound subtraction that errs upward.

#### Rerun on forge

Five ABBA blocks ran on `forge` while another job shared the host under its heavy-job lock (see [Run environment](#run-environment)).

| Cell | Measurement | Ordinary | Grouped | Paired ratio | Gate |
|---|---|---:|---:|---:|---|
| Spatial at 10.5M, serial literal | p50 and p90 (ms) | 0.432, 0.468 | 0.434, 0.480 | 1.002, 1.012 | Met. |
| Spatial at 10.5M, serial IRI | p50 and p90 (ms) | 0.487, 1.383 | 0.480, 1.374 | 1.001, 0.992 | Met. |
| Spatial at 10.5M, serial delete | p50 and p90 (ms) | 0.423, 0.453 | 0.424, 0.462 | 0.997, 1.005 | Met. |
| Spatial at 1.05M, four writers | tx/s | 1,439 (1,269–1,816) | **2,253** (2,011–2,814) | 1.564 | Met, with 1.257 required. |
| Full-text at 1.05M, four writers | tx/s | 1,524 (1,423–2,339) | **2,381** (2,002–2,755) | 1.564 | Met, with 1.240 required. |
| Spatial at 1.05M, readers at 478 tx/s | Reader p50 and p99 (ms) | 0.972, 1.394 | 0.988, 1.398 | 1.028, 1.003 | Met. |

The drive stayed mostly in its fast state (0.58–0.62 ms ordinary sync), RSS deltas stayed between −3.7 and 3.5 MiB and calibrating the reader run to 80% of slow-state capacity kept schedule lag at 3.3 to 8.5 ms.

#### Rerun on atlas

Five ABBA blocks ran on `atlas` (same CPU, SK hynix drive and LUKS/LVM/ext4 stack as `forge`), probing the drive before each process (see [Run environment](#run-environment)).

| Cell | Measurement | Ordinary | Grouped | Paired ratio | Gate |
|---|---|---:|---:|---:|---|
| Spatial at 10.5M, serial literal | p50 and p90 (ms) | 0.568, 0.641 | 0.561, 0.629 | 0.984, 0.973 | Met. |
| Spatial at 10.5M, serial IRI | p50 and p90 (ms) | 0.648, 2.018 | 0.646, 2.020 | 0.999, 1.000 | Met. |
| Spatial at 10.5M, serial delete | p50 and p90 (ms) | 0.541, 0.612 | 0.558, 0.619 | 1.016, 1.019 | Met. |
| Spatial at 1.05M, four writers | tx/s | 723 (648–888) | **1,654** (996–2,368) | 2.253 | Met, with 1.5 required. |
| Full-text at 1.05M, four writers | tx/s | 683 (631–908) | **1,249** (1,082–2,276) | 1.805 | Met, with 1.5 required. |
| Spatial at 1.05M, readers at 466 tx/s | Reader p50 and p99 (ms) | 1.654, 2.204 | 1.653, 2.187 | 0.999, 1.005 | Met. |

RSS deltas stayed between −2.2 and 8.4 MiB, ordinary writers ran in the slow state (1.26–1.32 ms sync) and reader lag stayed at 11.1 to 21.0 ms (an earlier campaign that hit an external 7–12 ms device stall across both modes in block 5 remains in the run record). At that commit, grouped fences used buffered writes plus two `fdatasync` calls while ordinary commits wrote through `O_DIRECT`/`O_DSYNC`, limiting slow-state grouped gains to 1.40× (see [PERFORMANCE-EXPERIMENTS.md](../../PERFORMANCE-EXPERIMENTS.md#writes) for a log-only flush experiment that measured no faster). Serial `perf stat` counts showed 0.1% more user instructions per IRI insert and 0.3% per geometry insert for group admission checks.

#### Write-through fences

Fences now write records and vocabulary terms through `O_DIRECT` and `O_DSYNC` when they fit preallocated space. Running quietly on `forge` in the drive's slow state (0.95–1.47 ms ordinary sync), four grouped writers reached 1,581 vs 741 tx/s on 1.05M spatial (paired ratio 2.135×, RSS +1.4 MiB) and 1,433 vs 726 tx/s on 1.05M full-text (paired ratio 1.927×, RSS +7.3 MiB), both above the 1.5× gate (see [Run environment](#run-environment)).

#### Fences in each drive state

Outside-engine probes on `forge` alternated parallel 4 KiB `O_DIRECT`/`O_DSYNC` write-through fences against buffered writes plus parallel `fdatasync` every second, counting pairs where both seconds shared a drive state.

| State | Pairs | Write-through fence (ms) | Flushing fence (ms) | Paired ratio | Write-through faster |
|---|---:|---:|---:|---:|---:|
| Fast | 14 | **0.241** | 0.342 | 0.704 | 14 |
| Slow | 332 | **1.612** | 1.701 | 0.944 | 308 |

Write-through fences overlap in the fast state and stay faster in 308 of 332 slow-state pairs (drive thermal counters stayed zero throughout).

#### Limits of these runs

Drive flush states persist across minutes and blocks, so ABBA ordering cancels linear drift but not prior-process write carryover. The embedding cell has no reader gate and uses a deterministic local embedding provider.

### Bounded full-text checkpoint on forge

Background full-text checkpoints synchronize only newly written files across eight threads for up to four unlocked passes before acquiring the live writer lock. In a 1.05M mixed trace at 500 tx/s with two readers (one ABBA block, stall defined as >25 ms writes within 1 s), no tick needed a locked pass.

| Setting | Locked passes | Unlocked pass p50 (ms) | Stalls | Longest write (ms) | Max schedule lag (ms) | Write p99 (ms) | Reader p99 (ms) |
|---|---:|---:|---:|---:|---:|---:|---:|
| Ordinary | 0 | 27.7 | 0 | 19.5 | 31.0, 37.9 | 10.04, 9.41 | 7.69, 7.48 |
| Grouped | 0 | 31.8 | 0 | 18.6 | 10.1, 10.7 | 6.83, 6.70 | 7.51, 7.19 |

*Measured on Forge. Two-value cells list the two processes per setting (see [Run environment](#run-environment)).*

Reader p99 averaged 7.47 ms across the four processes because the eight synchronizing threads can contend for the drive.

### Reader tail of group commit

Four writers and two readers ran six rounds per setting at 10.5M triples. The paced run caps both modes at the ordinary writer's 3,452 tx/s maximum for acceptance testing, while the unpaced run shows reader latency at group commit's full write rate.

| Measure | Unpaced, ordinary | Unpaced, group commit | Ratio | Paced, ordinary | Paced, group commit | Ratio |
|---|--:|--:|--:|--:|--:|--:|
| Transactions/s | 3,452.5 | **5,995.8** | 1.737 | 3,426.7 | **3,449.7** | 1.007 |
| Writer p50 (ms) | 1.126 | **0.634** | 0.563 | 1.119 | **0.712** | 0.636 |
| Reader p50 (ms) | 0.482 | **0.332** | 0.689 | **0.478** | 0.496 | 1.037 |
| Reader p99 (ms) | **4.639** | 5.039 | 1.086 | **3.980** | 3.986 | 1.002 |

*Measured on Forge (see [Run environment](#run-environment)).*

### Concurrent writers with snapshot readers

Four writers insert 5,000 fresh quads while two readers issue up to 25 queries/s, checking each count against the response's commit snapshot and verifying final state, history and reopen afterward.

| Four writers and two readers | Ordinary writer | Group commit |
|---|---:|---:|
| 1.05M, single-quad requests, transactions/s | 1,375–1,386 | **3,344–3,365** |
| 1.05M, writer p50 (ms) | 2.796–2.810 | **1.142–1.143** |
| 1.05M, reader p50 (ms) | 0.845–0.862 | **0.545–0.585** |
| 1.05M, 100-quad requests, effective changes/s | 74,231–75,187 | **118,627–123,253** |
| 10.5M, single-quad requests, transactions/s | 202–231 | **370–386** |
| 10.5M, writer p50 (ms) | 19.093–19.274 | **9.932–10.315** |
| 10.5M, reader p50 (ms) | 0.917–0.936 | 0.895–1.000 |
| 10.5M, reader p99 (ms) | **1.410–1.549** | 1.960–2.143 |

Readers stay paced rather than saturated, and the 1.05M 100-quad runs last only 41 to 67 ms (short-burst observations).

### HTTP write snapshot

One client sends requests to a server pinned to one logical CPU starting from a compacted store. Throughput counts effective changes rather than transactions/s, and ranges span fresh processes.

| One client | Changes per request | Effective changes/s | Request p50 (ms) | Request p99 (ms) |
|---|---:|---:|---:|---:|
| 1.05M, single-triple insert and delete churn | 1 | 1,046–1,062 | 0.856–0.870 | 1.536–1.609 |
| 1.05M, inserts of new literals | 100 | 53,979–59,414 | 1.493–1.515 | 3.964–7.118 |
| 1.05M, insert and delete batches | 100 | 54,972–58,586 | 1.516–1.548 | 2.857–3.981 |
| 10.5M, single-triple insert and delete churn | 1 | 320–494 | 2.154–2.351 | 5.989–7.733 |
| 10.5M, insert and delete batches | 100 | 45,788–46,123 | 1.613–1.622 | 16.070–16.364 |

Two unsynced Oxigraph processes reached 34,641 and 58,853 effective changes/s on the 1.05M new-literal workload, overlapping Sparkles.

### Mixed load

Sixteen `star-join` readers run for 30 s via `oha` while one unpaced writer inserts single new literals, opening a new connection per request (`mise run bench 100000 .artifacts/bench --mode mixed`).

| Mixed load | sparkles | jena-fuseki | qlever | fluree | oxigraph |
|---|---:|---:|---:|---:|---:|
| 1.05M: reads/s | **2357.5** | 80.6 | 522.9 | 36.5 | 15.7 |
| 1.05M: read p50 / p99 (ms) | **6.5 / 11.4** | 193.8 / 376.2 | 26.9 / 36.3 | 423.0 / 739.7 | 935.4 / 2027.4 |
| 1.05M: writes/s | 278.0 | 15.2 | 97.1 | 249.2 | **1276.9** |
| 1.05M: write p50 / p99 (ms) | 3.4 / 6.4 | 67.9 / 86.6 | 6.2 / 30.5 | 3.8 / 14.2 | **0.8 / 1.0** |
| 1.05M: failed reads / writes | 0 / 0 | 0 / 0 | 30034 / 1046 | 0 / 0 | 0 / 0 |
| 10.5M: reads/s | **222.6** | 5.7 | 74.7 | 3.4 | 0 |
| 10.5M: read p50 / p99 (ms) | **70.5 / 118.2** | 2704.1 / 3588.4 | 212.1 / 257.6 | 4284.9 / 6931.1 | — |
| 10.5M: writes/s | 146.9 | 18.1 | 47.5 | 237.8 | **565.1** |
| 10.5M: write p50 / p99 (ms) | 6.5 / 14.1 | 67.3 / 87.7 | 10.7 / 133.6 | 3.8 / 16.8 | **1.6 / 3.9** |
| 10.5M: failed reads / writes | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 |

*Measured on Forge (`27b2cd3` Sparkles refresh beside retained peer baselines). Revisions and records appear in [Run environment](#run-environment).*

At 1.05M, QLever recorded 30,034 failed reads and 1,046 failed writes. At 10.5M, no Oxigraph read completed within 30 s. Earlier Forge runs pinned requests to performance cores (on `atlas`, that placement gave 195–253 writes/s vs 279–367 with `--request-cpus all`). The server now spreads across all CPUs once concurrency exceeds one request per performance core, reaching 2,357.5 reads/s and 278.0 writes/s at 1.05M on Forge and 222.6 reads/s at 10.5M.

### Sustained mixed write run, 10.5M triples

A 300-second sustained run (`scripts/bench-longwrite.sh` on quiet `forge`, `27b2cd3`) drove 16 concurrent readers across nine SPARQL templates alongside one unpaced writer committing 100-triple synced batches (38,254 writes / 1,920,343 triples written and 147,938 reads, zero write or read errors).

| Engine | Durability | Writes/s | Triples/s | Write p50 / p99 (ms) | Reads/s | Read p50 / p99 (ms) | RSS end / max (MiB) | Disk start / end (MiB) | SIGKILL recovery / restart (s) |
|---|---|---:|---:|---|---:|---|---|---|---|
| sparkles | synced | 127.5 | 6,401.1 | 8.0 / 16.8 | 493.1 | 12.0 / 150.7 | 1,515.4 / 1,528.3 | 254.3 / 453.7 | 1.872 / 1.768 |

Net of idle background I/O, the run issued 1.66 device writes and 0.01 disk flushes per committed batch. State verification matched all 199,917 live triples at the end of the run, after a `SIGKILL` crash recovery and after a clean restart.

### Queries after updates

After 5,000 single-triple changes on `27b2cd3`, Sparkles merges its uncompacted delta into affected index blocks on read. At 10.5M, changed-store latencies moved from 13.5, 5.2 and 7.2 ms to 16.3, 6.7 and 8.5 ms on `two-hop-count`, `contains` and `regex-iri`. At 1.05M, `two-hop-count` took 5.6 ms (vs 4.7 ms loaded and Fluree's 7.8 ms changed).

In the changed-store suite on Forge (see [Run environment](#run-environment)), Sparkles' 16-client `star-join` throughput moved from 235 to 200 q/s at 10.5M against QLever's 85 q/s. QLever's changed-store `types-grouped` answer differed and was unranked, and Fluree's 10.5M changed run again hit OOM on `optional-chain` and erred on `count-all`.

### Automatic compaction, 1.05M triples

Fifty thousand single-triple HTTP commits (35,000 inserts, 15,000 deletes) ran against the 1.05M store on a busy development laptop (load average ~38 on 16 cores, so tails are noisy).

| Query, median of 20 | With a 50,000-quad delta | After an automatic compaction |
|---|---:|---:|
| `types-grouped` | 5.8 ms | **1.9 ms** |
| `predicate-counts` | 2.0 ms | **1.9 ms** |
| `distinct-obj` | 7.8 ms | **2.2 ms** |

Compaction took 2.0 s with a 5.7 ms writer lock. With `deltaRatio` 0.01, two compactions ran during the 50,000 commits (1.26 s and 1.44 s, carrying 348 and 497 concurrent commits with 3.4 and 3.3 ms lock holds), and concurrent commit latency (2.0 / 15.1 ms p50/p99) stayed faster than without compaction (2.7 / 21.0 ms).

### Other measurements

Write-time SHACL and ShEx validation checks only focus nodes affected by a write. Across 20 samples on 1.05M quads, per-mode variance spans several milliseconds, so these numbers demonstrate incremental cost relative to full-store validation rather than small per-mode gaps.

| Single-triple insert, mean ms | off | warn | reject | full validation of the store |
|---|---:|---:|---:|---:|
| SHACL, plain write, no delta | 9.58 ± 1.13 | 6.76 ± 2.46 | 10.04 ± 2.05 | 478 to 485 |
| SHACL, write of a person, 10,000-change delta | 9.28 ± 2.06 | 8.90 ± 2.55 | 11.02 ± 2.49 | 488 to 489 |
| ShEx, plain write, no delta | 10.02 ± 2.25 | 10.63 ± 2.28 | 10.13 ± 2.26 | 1,091 to 1,432 |
| ShEx, write of a person, 10,000-change delta | 8.33 ± 2.84 | 11.37 ± 1.77 | 10.23 ± 2.69 | 1,046 to 1,398 |

### Spatial index commit cost

On the native store, a one-triple commit without geometry takes 0.025 ms with the spatial index on and off (medians of 200). A commit of 1,000 `geo:asWKT` points takes 4.119 ms with the index and 3.546 ms without it (medians of 20).

### Persistent collections of the commit path

Delta predicate statistics, the control keyspace and the spatial tail clone persistent collections (`PMap` and `AppendVec`) on write. The [collection runs](runs/2026-12-24-persistent-collections-wally/README.md) time single operations against `imbl` 7.0.2 on one core of a busy development laptop. Timings are approximate, and no whole-store commit is measured. Each cell gives the ratio of medians in two runs, where a value below 1 is faster than `imbl`.

| `PMap` or `AppendVec` over `imbl` | 100 entries | 10,000 entries | 1,000,000 entries |
|---|---:|---:|---:|
| Clone and update one existing predicate | 0.80, 0.72 | 0.79, 0.84 | 0.77, 0.74 |
| Clone and add one new predicate | 0.69, 0.65 | 0.77, 0.74 | 0.67, 0.67 |
| Insert into one unshared map | 0.86, 0.64 | 0.78, 0.81 | 0.77, 0.88 |
| Look up one predicate | 0.38, 0.39 | 0.43, 0.44 | 0.76, 0.74 |
| Clone and set one control key | 0.92, 0.91 | 0.85, 0.75 | 0.86, 0.96 |
| Clone and remove one control key | 1.12, 1.04 | 1.01, 1.10 | 0.99, 1.01 |
| Look up one control key | 0.96, 0.96 | 1.08, 0.95 | 1.06, 0.88 |

A commit of one row to a spatial tail takes about half of `imbl`'s time. Building a map of 10,000 predicates from sorted entries takes 12 ns an entry against 103 ns for inserts in key order.

### Branches and merges, 10.5M triples

Release-build `time_total` timings on a busy development laptop (load average 35 to 85 on 16 cores), with queries as medians of 15 interleaved requests.

| Step | Time |
|---|---:|
| Create a branch of `main` at its head (four runs) | 19.5–32.7 ms |
| `star-join` on `main` | 38.3 ms |
| `star-join` on the new branch | 38.7 ms |
| Preview a merge of 10,000 inserted quads into a `main` with 10,000 of its own | 61.9 ms |
| That merge, committed | 114.9 ms |
| First request to the branch after a restart | 3.2 ms |

A branch writes ~1.4 KB of files (~70 KB on disk once its log opens) and shares upstream index files and cached blocks until compaction.

### Point-in-time reads, 1.05M triples

A 1M-triple base took 50,000 single-quad commits with full history retention (medians of 20, excluding startup).

| Request | Time |
|---|---:|
| `COUNT(*)` at base + 25,000, first | 19.89 ms |
| The same, second / warm median | 1.04 / 0.95 ms |
| Selective read at base + 25,001, first / warm | 1.20 / 0.69 ms |
| `COUNT(*)` at the sealed base, first / warm | 18.12 / 0.67 ms |
| Sealed base, first after a restart (median of 3) | 14.40 ms |
| After a restart, at base + 25,000 | 21.39 ms |

Uncached historical reads replay commits from the nearest sparse WAL index point. On the native store, mid-history reads take 42.33 ms cold and 1.82 µs cached, 1- and 100-commit head diffs take 0.126 and 0.181 ms and reopening with 50,000-commit replay takes 221.51 ms.

### Diffs grouped by class

On 200,000 typed resources, `Diff::group_by_class` groups single-commit changes into 30 classes (best of five on a shared development laptop, `cargo test --release -p sparkles-core --test integration -- diff_groups:: --ignored`).

| Changes | Diff | Grouping by class |
|---:|---:|---:|
| 1,000 | 0.68 ms | 1.30 ms |
| 10,000 | 5.35 ms | 11.21 ms |
| 100,000 | 78.63 ms | 119.54 ms |

Grouping adds roughly 1.2 µs per change, scaling with diff size rather than store size.

### Backup repositories, 10.5M triples

`scripts/backup-bench.sh` ran three rounds on quiet `forge` (`27b2cd3`, median and range, including startup) on the 266.5 MB store (10,527,319 quads) with warm page cache and a local `fs` repository on the same ext4 volume.

| Case | Seconds | Size |
|---|---:|---|
| Full backup into an empty repository | 1.18 (1.14–1.19) | 266.5 MB logical, 238.9 MB stored, 225 MB/s |
| Incremental backup after 1,000 single-quad commits | 0.55 (0.53–0.56) | 64.4 KB added (3 new blobs, 59 reused) |
| Restore into a new directory, with the quick check | 1.29 (1.20–1.50) | 266.7 MB |
| Verify at level `data` | 0.30 (0.27–0.31) | 65 GETs |

Incremental backups copy only the appended WAL tail and changed files. S3, cold caches and stores larger than memory were not measured. On the same `27b2cd3` build, the functional catalog recovery replay (`scripts/test-f8/run.sh`) restored both datasets offline in 515.2 ms (526.2 ms with `--capture-after-jobs`) with 1,430.7 ms RTO (1,464.5 ms after jobs) and zero lost commits ([recovery-f8-record.json](runs/2026-12-28-forge-27b2cd3/recovery-f8-record.json)).

### Incremental views

The [incremental view tests](../../specs/F13-incremental-views-and-provenance.md) use a quiet release build on `atlas` over synthetic people/team data (SNB, BSBM and fan-out workloads are outside this study). Each view takes 200 one- or two-quad commits on an in-memory store, compared against five uncached query evaluations.

| View | People | Query ms | Pass median ms | Pass p95 ms | Query / pass | State MiB |
|---|---:|---:|---:|---:|---:|---:|
| `team-sizes`, COUNT by team | 200,000 | 0.4 | 0.012 | 0.020 | 35 | 0.2 |
| `team-ages`, SUM and AVG by team over a join | 200,000 | 5.1 | 0.020 | 0.032 | 259 | 0.4 |
| `colleagues-known`, a three-pattern join | 200,000 | 9.8 | 0.193 | 0.313 | 51 | 0.0 |
| `labelled`, OPTIONAL label | 200,000 | 1.7 | 0.010 | 0.018 | 167 | 22.9 |
| `teams`, DISTINCT | 200,000 | 0.6 | 0.007 | 0.016 | 89 | 0.1 |
| `team-sizes` | 1,000,000 | 0.5 | 0.035 | 0.042 | 15 | 0.8 |
| `team-ages` | 1,000,000 | 27.1 | 0.096 | 0.115 | 282 | 1.8 |
| `colleagues-known` | 1,000,000 | 78.2 | 0.230 | 0.588 | 340 | 0.0 |
| `labelled` | 1,000,000 | 9.5 | 0.011 | 0.019 | 838 | 114.7 |
| `teams` | 1,000,000 | 4.0 | 0.008 | 0.017 | 492 | 0.5 |

Four of five views clear the 100× spec target at 1M people. `team-sizes` misses at both scales (and cheap 200k queries miss) because the index answers grouped single-pattern counts in under a millisecond. `colleagues-known` stores no join state and probes indexes per change, while `labelled` retains 114.7 MiB of output rows at 1M.

On a persistent 50,000-person store (3,000 two-quad commits, 3 rounds), an active subscription copies commit deltas into the view ring (~4% overhead), whereas unsubscribed commits check only an atomic counter.

| Case | Commit median ms | Commit p99 ms |
|---|---:|---:|
| Nothing subscribed | 0.321–0.335 | 0.472–0.504 |
| One live query subscribed | 0.345–0.346 | 0.511–0.548 |

With 0, 10 and 100 views across 2,000 commits, commit latency does not grow because views advance asynchronously on a worker thread (the 0-view run went first on a cold page cache, and 100 views required 5.4 s of single-worker catch-up).

| Views | Commit median ms | Commit p99 ms | Commits per second | Catch-up after the last commit ms |
|---:|---:|---:|---:|---:|
| 0 | 0.324 | 1.908 | 1,609 | 0 |
| 10 | 0.229 | 0.355 | 4,175 | 64 |
| 100 | 0.230 | 0.370 | 4,128 | 5,352 |

Views over RDFS-on-read or materialized inferences re-evaluate the full query on touching commits and skip unrelated commits in at most 0.053 ms (`inferred_pass_against_query`, medians of three runs on `forge` CPUs 0–11). A materialized class-count view skipped 166 of 200 commits and matched one-off query times on the 34 touching commits (3.8 vs 3.8 ms at 200k, 12.6 vs 12.5 ms at 1M).

| View | People | Query ms | Round median ms | Round p95 ms | Median round / query | Round after an unrelated commit ms |
|---|---:|---:|---:|---:|---:|---:|
| RDFS, COUNT by team over a superproperty | 200,000 | 18.4 | 17.2 | 17.5 | 0.93 | 0.031 |
| RDFS, COUNT of a class reached by a domain | 200,000 | 6.0 | 6.1 | 6.2 | 1.01 | 0.041 |
| Materialized, COUNT by team | 200,000 | 2.0 | 2.1 | 2.2 | 1.07 | 0.011 |
| RDFS, COUNT by team over a superproperty | 1,000,000 | 215.4 | 195.6 | 209.3 | 0.93 | 0.044 |
| RDFS, COUNT of a class reached by a domain | 1,000,000 | 40.5 | 40.8 | 41.0 | 1.00 | 0.053 |
| Materialized, COUNT by team | 1,000,000 | 9.8 | 10.3 | 10.4 | 1.05 | 0.011 |

#### Provenance annotations

[Provenance annotations](../../specs/F13-incremental-views-and-provenance.md#provenance-annotations) (`annotation_cost`, 200 rounds at 200k people, medians of three runs on an idle ephemeral Namespace instance, see [Run environment](#run-environment)) trade extra memory and build time for exact incremental deletions without re-querying.

| View | Provenance | Build ms | Pass median ms | Pass p95 ms | State MiB |
|---|---|---:|---:|---:|---:|
| `team-sizes` | none | 40.4 | 0.006 | 0.016 | 0.2 |
| `team-sizes` | count | 54.5 | 0.013 | 0.020 | 0.3 |
| `team-sizes` | lineage | 197.8 | 0.024 | 0.085 | 15.8 |
| `team-sizes` | why | 205.4 | 0.027 | 0.039 | 1.4 |
| `team-ages` | none | 36.7 | 0.013 | 0.027 | 0.4 |
| `team-ages` | count | 138.9 | 0.021 | 0.038 | 0.5 |
| `team-ages` | lineage | 377.2 | 0.038 | 0.061 | 31.5 |
| `team-ages` | why | 355.8 | 0.036 | 0.057 | 2.3 |
| `colleagues-known` | none | 9.2 | 0.126 | 0.244 | 0.0 |
| `colleagues-known` | count | 2,212.3 | 0.014 | 0.029 | 0.0 |
| `colleagues-known` | lineage | 2,195.8 | 0.014 | 0.025 | 0.0 |
| `colleagues-known` | why | 2,208.7 | 0.014 | 0.026 | 0.0 |
| `labelled` | none | 55.7 | 0.007 | 0.019 | 22.9 |
| `labelled` | count | 89.6 | 0.009 | 0.020 | 47.3 |
| `labelled` | lineage | 276.5 | 0.010 | 0.022 | 85.7 |
| `labelled` | why | 266.5 | 0.011 | 0.028 | 87.3 |
| `teams` | none | 17.6 | 0.006 | 0.014 | 0.1 |
| `teams` | count | 22.6 | 0.006 | 0.015 | 0.1 |
| `teams` | lineage | 94.5 | 0.007 | 0.016 | 8.0 |
| `teams` | why | 96.4 | 0.007 | 0.016 | 0.8 |

Annotated passes add at most 0.025 ms to medians (individual `lineage` runs reached 0.054 ms), while `lineage` uses 4–80× and `why` (capped at 8 supports) 4–8× plain state. Annotated builds probe indexes directly (1.3–10× slower, 240× on `colleagues-known`), though ordering probes by fewest estimated quads makes annotated `colleagues-known` passes 9× faster than plain passes.

#### Property path views

`path_pass_against_recompute` measures the [fixed-point operator](../../specs/F13-incremental-views-and-provenance.md#fixed-point-operator) across 200 mixed commits (two in five touching a view's path) over 200k people and a 4-way unit tree (medians of five processes on a 6-CPU-pinned Namespace instance, every view matching full recompute).

| View | Query ms | Maintained pass median ms | Maintained pass p95 ms | Build ms | State MiB |
|---|--:|--:|--:|--:|--:|
| `reach-one` | 16.0 | 0.002 | 0.027 | 176 | 17.9 |
| `unit-ancestors` | 43.4 | 0.002 | 0.067 | 16 | 16.0 |
| `under-root` | 0.70 | 0.006 | 0.023 | 7.7 | 2.0 |
| `people-under` | 61.4 | 0.026 | 0.235 | 523 | 17.8 |

Each reachable pair keeps a ~40-byte record so edge deletions check only affected walks. Overdeletion experiment runs are linked in [Run environment](#run-environment) and [PERFORMANCE-EXPERIMENTS.md](../../PERFORMANCE-EXPERIMENTS.md#incremental-views).

### Aggregates and correlated EXISTS in views

`aggregate_pass_against_recompute` measures [aggregate and correlated EXISTS operators](../../specs/F13-incremental-views-and-provenance.md#aggregates-and-correlated-exists) on 200k people (200 commits, verified against recompute, zero `recompute` nodes). This is a laptop design check on `stanley` under its heavy lock, not a published benchmark.

| View | Build ms | Query ms | Pass median ms | Pass p95 ms | Query / pass | State MiB |
|---|--:|--:|--:|--:|--:|--:|
| `team-age-range`, MIN and MAX by team over a join | 118.9 | 51.6 | 0.013 | 0.022 | 3,919 | 0.3 |
| `full-teams`, COUNT by team with HAVING | 32.7 | 0.4 | 0.010 | 0.017 | 40 | 0.2 |
| `team-labels`, GROUP_CONCAT and SAMPLE by team | 131.6 | 18.9 | 0.018 | 0.048 | 1,073 | 14.7 |
| `knows-older`, correlated EXISTS | 19,101.5 | 22,485.8 | 2.531 | 19,415.7 | 8,882 | 20.6 |

`knows-older` re-evaluates one person on `knows` commits (2.5 ms median), but inserting an age touches `?q :age ?b` without an outer binding and forces a full 200k-row re-evaluation (19.4 s p95).

### Ordered windows in views

`window_against_recompute` measures [ordered windows](../../specs/F13-incremental-views-and-provenance.md#ordered-windows) across 400 commits on 200k people, half of which delete the oldest age and so exhaust the 100-row reserve. It ran alone on `forge` (12 Rayon threads, medians of four processes, all views matching recompute).

| View | Build ms | Query ms | Pass median ms | Pass p95 ms | Pass max ms | Query / pass | State MiB |
|---|--:|--:|--:|--:|--:|--:|--:|
| `oldest` (`LIMIT 10`) | 79.8 | 1.3 | 0.024 | 0.028 | 1.515 | 53 | 0.0 |
| `oldest-page-5` (`OFFSET 40`) | 79.4 | 1.3 | 0.026 | 0.029 | 1.581 | 51 | 0.0 |
| `oldest-page-10001` (`OFFSET 100000`) | 254.6 | 178.0 | 0.035 | 0.053 | 335.723 | 5,137 | 34.5 |
| `every-age` (no `LIMIT`) | 206.5 | 15.7 | 0.054 | 0.130 | 0.151 | 293 | 84.2 |
| `largest-teams` | 39.1 | 0.7 | 0.009 | 0.054 | 0.079 | 80 | 0.2 |

The longest pass of the first three views is a refill of the reserve by the engine's bounded top-k. The refill at offset 100,000 orders 100,110 rows.

A sorted vector in place of the counted blocks costs 13.8 ms for each pass of `oldest-page-10001`. Keeping `every-age` without its order costs 0.039 ms per pass, 34.9 ms to build and 16.5 MiB.

### Views maintained at commit

`commit_latency_with_a_commit_view` compares durable two-quad commits of one writer on 50k people with no view, with an asynchronous grouped `COUNT` view and with the same view maintained at commit (`forge`, medians of five processes).

| View | Median ms | p99 ms |
|---|--:|--:|
| None | 1.618 | 1.891 |
| Asynchronous | 1.687 | 1.982 |
| At commit | 1.732 | 2.052 |

The view maintained at commit adds 6.3% to 7.4% to the median of each process. When the drive answers a synchronization in about 0.25 ms, the same pass of about 0.06 ms is 20% of a commit of 0.31 ms.

### Incremental view gate baseline

The `mise run bench:incr` [rewrite gate](../../BENCHMARKING.md#incremental-view-maintenance) baseline ran alone on `forge` (200k people, 12 Rayon threads, medians of five processes, all views matching recompute). Full records live in [Run environment](#run-environment).

| View | Build ms | Query ms | Pass median ms | Pass p95 ms | Advance µs |
|---|--:|--:|--:|--:|--:|
| team-sizes | 50.3 | 0.389 | 0.013 | 0.023 | 4.28 |
| team-ages | 62.2 | 4.76 | 0.024 | 0.036 | 7.09 |
| colleagues-known | 13.2 | 9.53 | 0.196 | 0.285 | 192 |
| labelled | 89.3 | 1.82 | 0.011 | 0.021 | 4.62 |
| teams | 22.1 | 0.642 | 0.008 | 0.016 | 3.40 |

Inferred-view rounds matched one-off queries (17.5 ms RDFS team sizes, 6.3 ms RDFS agents, 2.1 ms materialized team sizes, skipping unrelated commits in 0.011 to 0.041 ms). Commit latency is not a useful gate on `forge` because the drive alternates between ~0.25 ms and ~1.6 ms (0-view median 1.60 ms, range 0.28 to 1.70 ms), and 100-view catch-up spanned 2.0 to 4.8 s.

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| 5,000-commit churn, mixed load, changed-store queries, 300 s sustained write, backup and catalog recovery refresh | `forge` (Intel Core i5-13500, Linux `7.3.3`, quiet single-job) | Sparkles `27b2cd3aaa2c44c412de06d94f51e8ede3aa3305` (SHA-256 `891de77f9dbc8f44775d99195c8eb906120bbc143e510f9072b9091202eb8298`) | [1.05m-record.json](../synthetic/runs/2026-12-28-forge-27b2cd3/1.05m-record.json), [10.5m-record.json](../synthetic/runs/2026-12-28-forge-27b2cd3/10.5m-record.json), [longwrite-10.5m-record.json](runs/2026-12-28-forge-27b2cd3/longwrite-10.5m-record.json), [backup-10.5m-record.json](runs/2026-12-28-forge-27b2cd3/backup-10.5m-record.json), [recovery-f8-record.json](runs/2026-12-28-forge-27b2cd3/recovery-f8-record.json) |
| 5,000-commit churn, mixed load and changed-store peer baselines | `forge` | Sparkles `98f1728d` and `b62d3722` (2026-11-02); peer cells 2026-10-18 to 2026-10-19; full changed-store suite `6699f27d` (2026-10-23) | [2026-11-02-competitive-writes-forge](runs/2026-11-02-competitive-writes-forge/README.md), [1.05M updates](../2026-10-23-synthetic-updates-1.05m-forge.json), [10.5M updates](../2026-10-23-synthetic-updates-10.5m-forge.json) |
| Focused durable write assessment | `forge` | Pre-item-501/502 build, 2026-10-25 | [2026-10-25-durable-write-assessment-forge.json](../2026-10-25-durable-write-assessment-forge.json) |
| Concurrent durable commits (group commit) | `forge` (6 server CPUs, 4 client CPUs) | Sparkles `758a6a25`, 2026-10-17 | Inline A/B output |
| Indexed group-commit gates and reruns | `forge` and `atlas` (Intel Core i5-13500, SK hynix drive, LUKS/LVM/ext4) | Initial `5b40d0ec` (2026-10-23), mixed checkpoint (2026-10-24), reruns `a202e8f2` (2026-10-31) | [forge rerun](runs/2026-10-31-indexed-group-commit-forge/README.md), [atlas rerun](runs/2026-10-31-indexed-group-commit-atlas/README.md) |
| Write-through fences and drive-state probes | `forge` (heavy-job lock) | Write-through `3da475a9` (2026-10-31); fence probes (2026-11-01) | [write-through fences](runs/2026-10-31-write-through-fences-forge/README.md), [fence probes](runs/2026-11-01-fence-probe-forge/README.md) |
| Reader tail of group commit (10.5M) | `forge` | 2026-10-16 | Inline A/B output |
| Hybrid CPU placement under mixed load | `atlas` (Intel Core i5-13500) | 2026-11-02 | [changed-reads-and-placement](runs/2026-11-02-changed-reads-and-placement-atlas/README.md), [hybrid-mixed](runs/2026-11-02-hybrid-mixed-atlas/README.md) |
| Persistent collections microbenchmarks (`PMap` / `AppendVec` vs. `imbl` 7.0.2) | `wally`, a busy laptop (Intel Core i7-12800H, 1 pinned core) | Rust 1.99.1, `mbx 1.29.1`, release + thin LTO, 2026-12-24 | [2026-12-24-persistent-collections-wally](runs/2026-12-24-persistent-collections-wally/README.md) |
| Incremental and inferred views | `atlas` (Intel Core i5-13500, 20 threads) and `forge` (Intel Core i5-13500, Nix dev shell, CPUs 0–11) | Release builds | `crates/sparkles-incremental/tests/incr_bench.rs` |
| Provenance annotations (200k people) | Ephemeral Namespace instance (8 AMD EPYC vCPUs) | Sparkles `5368bd97`, 2026-11-01 | [2026-11-01-provenance-annotations-nsc](runs/2026-11-01-provenance-annotations-nsc/README.md) |
| Property path views (200k people) | Namespace instance (8 vCPU, 6 CPUs pinned) | Fixed-point operator, 2026-11-01 | [2026-11-01-property-paths-nsc](runs/2026-11-01-property-paths-nsc/README.md) |
| Aggregates and correlated `EXISTS` in views | `stanley` (Intel Core Ultra X7 358H, 16 threads, `RAYON_NUM_THREADS=12`) | Sparkles `1f051759` | `aggregate_pass_against_recompute-stanley-1f051759.log` |
| Ordered windows in views (200k people) | `wally` (Intel Core i7-12800H, 20 threads) | Sparkles `1396fa6c`, 2026-11-21 | [2026-11-21-ordered-windows-wally](runs/2026-11-21-ordered-windows-wally/README.md) |
| Counted windows and views maintained at commit | `forge` (Intel Core i5-13500, CPUs 0–11, 12 Rayon threads) | Sparkles `77f79b095` against `8aa3e48d3`, 2026-12-25 | [2026-12-25-ordered-windows-commit-views-forge](runs/2026-12-25-ordered-windows-commit-views-forge/README.md) |
| Incremental view gate baseline | `forge` (12 Rayon threads) | Sparkles `64391e7f` (engine `04d49b57`), 2026-11-01 | [record.json](runs/2026-11-01-incr-gate-forge-64391e7f/record.json), [run.sh.txt](runs/2026-11-01-incr-gate-forge-64391e7f/run.sh.txt) |
| Pre-Wave D write churn screen and cold reopen parity | `atlas` (quiet Intel host) | Sparkles `55cfccef0` vs `0048fc62e`, 4 runs per revision across 2 A,B,B,A rounds of 500 commits, 1 cold reopen check per revision | [README.md](../synthetic/records/step4-baseline-b6365e2e8/README.md), [atlas-writes-results.txt](../synthetic/records/step4-baseline-b6365e2e8/atlas-writes-results.txt), [summary](../synthetic/RESULTS.md#quiet-atlas-write-screen-and-reopen-durability) |
| Persistent HTTP write dispatch (item 1490, 100k people) | `forge` (Intel, Linux `7.3.3`, quiet, CPUs `0-11` server and `12-13` client) | Base `e6a888073` vs. `a6a7b8d2f` (`f6c5933e7`), `rustc 1.99.1`, `CARGO_PROFILE_RELEASE_DEBUG=0`, 5 ABBA blocks | Inline A/B summary (raw outputs archived in `.artifacts/forge-ab/`) |

<!-- Immutable run records link to these historical fragments. -->

Archived analysis · <a id="serial-latency-of-the-unified-wal-path"></a>[Serial write latency](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/writes/RESULTS.md#serial-latency-of-the-unified-wal-path)
