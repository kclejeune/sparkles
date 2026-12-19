# Pre-Wave D quiet Intel baseline records (`b6365e2e8`)

These manual records archive the quiet Intel query, sub-0.3 ms latency gate,
instruction-count, external sort, bisect, isolated elapsed-time, experiment and
write screens summarized in
[Synthetic suite results](../../RESULTS.md#pre-wave-d-quiet-intel-baseline),
[Memory and disk results](../../../memory/RESULTS.md#external-sort-memory),
[Writes and updates results](../../../writes/RESULTS.md#run-environment), the
[X19 Outcome](../../../../specs/X19-charged-buffers/SPEC.md#outcome) and
[Performance experiments not adopted](../../../../PERFORMANCE-EXPERIMENTS.md#storage-and-indexes).
They are not `bench-record` manifests, so the synthetic
[run catalog](../../RUNS.json) does not list them. Measurements from `forge`
and `atlas` are qualified separately and are never pooled or compared across
hosts.

## Binaries and toolchain

Both `forge` gate manifests, `forge-x08-sub03-runs-manifest.txt` and
`forge-x08-not-exists-runs-manifest.txt` record the cargo configuration
`--locked --release -p sparkles-server --bin sparkles` with thin LTO,
`debug=1`, `codegen-units=4` (`codegen-units=1` for `sparkles-core` and
`sparkles-owl`) and `mbx_policy`
`d8bf0b48d620f6bf62929d3db32bd253653505cdb33a5bd1efed1e79aaca05b4`. Both `forge`
executor gate manifests also record `scripts_commit`
`388e7f22ff176266ebf8f5ce1d10039aab8141e6` with zero dirty files. All `forge`
manifests and all six `atlas` instruction-count summaries record
`rustc 1.99.1 (58cf8f9c3 2026-10-13)`, `GCC 16.2.0`, `clang 21.1.8` and
`LLD 23.1.1`.

| Revision | Recorded binary SHA-256 | Used on |
|---|---|---|
| `55cfccef0` | `e6be3d0487d44b08bb1ae528e3deeaf829b9ec30b578b78b9bb45bd01a9c95e4` (`e6be3d0487d44b08` prefix in `atlas` summaries) | `forge` matched two-revision gate and sub-0.3 ms latency gate; `atlas` full-range screens, bisect pair 1, `a7de39ac7` experiment and write screen |
| `b802e9941` | `80e126c4bea3abf7c1484c11af5bbe88825485cd2d7ba3229a1123c5711acd9a` (`80e126c4bea3abf7` prefix in `atlas` bisect summaries) | `atlas` bisect pairs 1 and 2 and isolated item 1193 elapsed-time A/B |
| `3d6b3da29` | `bbac2b2bba5f26fdaca0e43e74329e7c18aa495fa13f55e79cff7978587b337e` (`bbac2b2bba5f26fd` prefix in `atlas` bisect summaries) | `atlas` bisect pairs 2 and 3 and isolated item 1193 elapsed-time A/B |
| `0048fc62e` | Not recorded in `atlas-writes-results.txt` | `atlas` write churn screen |
| `b6365e2e8` | `f97ad86e7d39f552e001aade0fd117e7a8ed0988114b1bdc90ac830c40cec2ae` (`f97ad86e7d39f552` prefix in `atlas` summaries) | `forge` single-binary matrix, matched two-revision gate and sub-0.3 ms latency gate; `atlas` full-range screens and bisect pair 3 |
| `a7de39ac7` | `fdb5c0ef918ff256` (16-hex prefix in `atlas` summary) | `atlas` reverted `Vocab::decode_block_with` experiment |

## Hosts and workload configuration

On `forge`, a 13th Gen Intel Core i5-13500 with 20 CPUs, 15,614 MiB RAM, kernel
`7.3.3` and 0.00% CPU steal during timed runs, `scripts/bench-executors.sh`
with `scripts/nsc-bench-remote.sh` ran two synthetic query matrices over the
same 31 queries (`queries_sha256`
`16993e64770f3c344bf4cf4219dd076675abc7ca533eb97136bc18c55d488d13`,
`generator_sha256`
`c04719e3cb2b687c0d0575e290cc42cec74314ff1ab815a75063e1a85159923c`). The
single-binary matrix compared `execution=eager` against `execution=streaming`
on `b6365e2e8` at 1.05M triples (`people-100000`, SHA-256
`c2d387f07a0717fdcd1d001081507b5ac09608961f562f0102d971c36e36edd8`) and 10.5M
triples (`people-1000000`, SHA-256
`10daf6486c20f8dd4579d819ea73bb5e7836e054cd6d2d1b73f99f35233635f8`) across 1
and 12 Rayon threads in two A,B,B,A rounds with 3 warm-up and 10 timed `curl`
requests per query and server, with user busy loops enabled for the 1-thread
cells and none for 12 threads; all 248 answer checks passed. The matched
two-revision four-arm query gate compared `55cfccef0` (`base-eager` and
`base-streaming`) against `b6365e2e8` (`tip-default` and `tip-streaming`) at
1.05M triples (`people-100000`) on 12 and 1 Rayon threads in two rounds
(`A,B,C,D,D,C,B,A` then `B,A,D,C,C,D,A,B`) with 3 warm-up and 10 timed `curl`
requests per query and server, with user busy loops on 1 thread and none on 12
threads; all 124 answer checks passed with zero failed checks, zero missing
checks and zero changed fingerprints.

On `forge`, `scripts/x08-gates/latency.sh` (`RAYON_THREADS=1`) ran two
position-corrected sub-0.3 ms latency gate runs comparing `55cfccef0` against
`b6365e2e8` in streaming mode on a shared store (`SHARE_STORE=1`) across
opposite-order `tip-second` and `tip-first` runs plus a `same`-build control,
with 20 rounds and 300 timed requests per query. The first run covered nine
queries (`subquery-agg`, `minus`, `optional-count`, `star-lookup`,
`class-predicate-list`, `class-predicates`, `count-all`, `distinct-obj` and
`predicate-counts`), and the follow-up run covered `not-exists`, completing
all ten sub-0.3 ms queries at `RAYON_THREADS=1`. All answers agreed and all
ten queries passed (`the latency gate passes` in both logs).

On `atlas`, a 13th Gen Intel Core i5-13500 running kernel `7.3.3` with
`perf_event_paranoid=2` (user-space instructions only), the server pinned to
CPU 2, the client pinned to CPU 3, `RAYON_NUM_THREADS=1` and spinners enabled,
six instruction-count and CPU-time runs executed in A,B,B,A rounds. The
full-range unbounded screen compared `55cfccef0` against `b6365e2e8` across six
rounds with 5 warm-up and 30 counted requests per query and process over 10
queries in `auto` and `streaming` modes, and the 2 MiB spilled screen compared
the same pair across six rounds with 5 warm-up and 15 counted requests over
`order-by-expr-spill`, `order-by-few-keys` and `order-by-many-keys` in
`streaming` mode. The three isolating bisect pairs compared `55cfccef0` vs
`b802e9941`, `b802e9941` vs `3d6b3da29` and `3d6b3da29` vs `b6365e2e8` across
four rounds with 5 warm-up and 20 counted requests over `distinct-join`,
`optional-chain`, `order-by-full` and `star-join` in `auto` and `streaming`
modes. The verification run for the reverted `Vocab::decode_block_with` closure
compared `55cfccef0` against `a7de39ac7` across six rounds with 5 warm-up and
30 counted requests over those four queries plus `knows-reach`.

On `atlas` (13th Gen Intel Core i5-13500, 20 CPUs, 15,614 MiB RAM, kernel
`7.3.3`, user busy loops, `0.00%` CPU steal), an interleaved elapsed-time A/B
compared `b802e9941` as A against `3d6b3da29` as B across four A,B,B,A rounds
with 20 timed `curl` requests per query and server process on `distinct-join`
and `order-by-full`. Both binaries returned identical sorted TSV answers, and
the run passed validity checks with 2.8% same-binary spread and server-process
speed 0.992 to 1.016 of the median.

On `atlas`, the serial write churn screen compared `55cfccef0` against
`0048fc62e` across two A,B,B,A rounds (4 runs per revision, 8 runs total) of
500 single-triple commits per run, with zero write errors in every run and one
cold reopen check per revision after runs 1 and 2 of the first A,B,B,A round
returning `1,053,001` quads.

## Archived files

| File | SHA-256 | Contents |
|---|---|---|
| [forge-executors-summary.md](forge-executors-summary.md) | `78f84a7f119f463a3ec5e6c1686b1c96d6819bde39e460376c554d9e83d1d23f` | Per-query eager and streaming median wall and execution times on `forge` (`b6365e2e8`). |
| [forge-executors-record.json](forge-executors-record.json) | `592eb8ab43edbb4abc83184ce58d50806057d51883e59b6d0076adc948933db1` | Machine-readable single-binary `forge` gate record with manifest, settings, metrics and all 248 answer-check fingerprints. |
| [forge-ab-55cfccef0-b6365e2e8-summary.md](forge-ab-55cfccef0-b6365e2e8-summary.md) | `392954f3e2d8192dec7712c83beb41cd28803cd9331507534fad070a50bfa5d7` | Matched two-revision four-arm query gate summary on `forge` (`55cfccef0` vs `b6365e2e8`, 1.05M, 1 and 12 threads). |
| [forge-ab-55cfccef0-b6365e2e8-record.json](forge-ab-55cfccef0-b6365e2e8-record.json) | `261b685fe2ddac2936274918e67cdd2051ff38f45a6feef0f2c8f9f09c19ef70` | Machine-readable matched two-revision `forge` gate record with manifest, settings, metrics and all 124 answer-check fingerprints. |
| [forge-x08-sub03-gate.log](forge-x08-sub03-gate.log) | `ba376b3f121a2e8cac13fd94c27c9ba3146f014c4dcffc128b89f711c2954785` | Position-corrected `scripts/x08-gates/latency.sh` (`RAYON_THREADS=1`) gate output on `forge` (`55cfccef0` vs `b6365e2e8`, 9 sub-0.3 ms queries, 20 rounds × 300 requests, all 9 pass). |
| [forge-x08-sub03-runs-manifest.txt](forge-x08-sub03-runs-manifest.txt) | `a37c3fcd485099178cb63b30fd662b383e2231bd160b7e6b19f7394d000c50e0` | Binary hashes, compilers, build configuration, query list and shared-store settings for the 9-query `forge` sub-0.3 ms latency gate. |
| [forge-x08-not-exists-gate.log](forge-x08-not-exists-gate.log) | `5b561b077d297246b88d31394133e20909676b94e5e1b5eab2c464775c344de2` | Position-corrected `scripts/x08-gates/latency.sh` (`RAYON_THREADS=1`) gate output on `forge` (`55cfccef0` vs `b6365e2e8`, `not-exists`, 20 rounds × 300 requests, pass). |
| [forge-x08-not-exists-runs-manifest.txt](forge-x08-not-exists-runs-manifest.txt) | `fd910f87a50355f03c02e7882c675112571296a51f0bd088acf29acc630957d8` | Binary hashes, compilers, build configuration, query list and shared-store settings for the `not-exists` `forge` sub-0.3 ms latency gate. |
| [atlas-1193-unbounded-summary.md](atlas-1193-unbounded-summary.md) | `2fa822b5c5d4785edb169c32563ac6899482b359b1c75ac85b5b485270275051` | Per-request instruction counts and CPU-time ratios for 10 unbounded queries in `auto` and `streaming` modes on `atlas` (`55cfccef0` vs `b6365e2e8`). |
| [atlas-1193-spilled-summary.md](atlas-1193-spilled-summary.md) | `4d18adeb5f220d4d3b95be9e49f934e2cf7077f41cbbaa8d5601ad3d22b6a205` | Per-request instruction counts and CPU-time ratios for three 2 MiB spilled `ORDER BY` queries on `atlas` (`55cfccef0` vs `b6365e2e8`). |
| [atlas-bisect-1-batch20b-summary.md](atlas-bisect-1-batch20b-summary.md) | `156945c86c8393441cac490c86eaa33fccac1ae89784cb87c2b27f39637fd1db` | Isolating `atlas` bisect pair 1 (`55cfccef0` vs `b802e9941`, Batch 20B): 7 of 8 query-mode pairs flagged. |
| [atlas-bisect-2-batch20a-1193-summary.md](atlas-bisect-2-batch20a-1193-summary.md) | `5ba3499a9a7d9faf5489b35e5deae4b4d9f0a9f583506dd88195d297ff4193d1` | Isolating `atlas` bisect pair 2 (`b802e9941` vs `3d6b3da29`, Batch 20A / item 1193): 0 of 8 flagged, `verdict: clean`. |
| [atlas-bisect-3-post-20a-summary.md](atlas-bisect-3-post-20a-summary.md) | `2ee059c546eeb1d3ed1e76a8e8dd91a868957f133b0059b64366903756f6ec5a` | Isolating `atlas` bisect pair 3 (`3d6b3da29` vs `b6365e2e8`, post-Batch 20A): 0 of 8 flagged, `verdict: clean`. |
| [atlas-1193-elapsed-summary.md](atlas-1193-elapsed-summary.md) | `1850576924d555be65d28c8b49fd725a9bc492e28c595c93c26784baf65104a5` | Isolated interleaved elapsed-time A/B summary on `atlas` (`b802e9941` vs `3d6b3da29`, `distinct-join` and `order-by-full`, 4 A,B,B,A rounds, valid). |
| [atlas-1193-elapsed-samples.tsv](atlas-1193-elapsed-samples.tsv) | `f7c1d5a76d4db66211b6e8891decdaf341a5df8b2f487caab6c6396cece34306` | Per-request `exec_ms` and `wall_ms` samples for the isolated `atlas` item 1193 elapsed-time A/B (`b802e9941` vs `3d6b3da29`, 640 timed samples). |
| [atlas-1193-elapsed-binaries.sha256](atlas-1193-elapsed-binaries.sha256) | `716f99e14b0c47c53a03a0cef264a3cb485202cab578e54297a346f7eaf99695` | Full SHA-256 digests for the `b802e9941` (`A`) and `3d6b3da29` (`B`) binaries timed in the isolated `atlas` elapsed-time A/B. |
| [atlas-verify-1754-a7de39ac7-summary.md](atlas-verify-1754-a7de39ac7-summary.md) | `a81d2c372906ce3f991bf46748b3f3ff77437d9dce45df688c0f12ea7f453749` | Quiet `atlas` measurement of reverted experiment `a7de39ac7` against `55cfccef0` (10 of 10 flagged). |
| [atlas-writes-results.txt](atlas-writes-results.txt) | `915f09604267f4c766f4534864129d9b7271c403b5ef5c94817046568e09dc9b` | Raw per-run JSON metrics for eight 500-commit churn runs and two cold-reopen counts on `atlas` (`55cfccef0` vs `0048fc62e`). |
