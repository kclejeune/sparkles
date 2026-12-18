# Pre-Wave D quiet Intel baseline records (`b6365e2e8`)

These manual records archive the quiet Intel query, instruction-count, external
sort and write screens summarized in
[Synthetic suite results](../../RESULTS.md#pre-wave-d-quiet-intel-baseline),
[Memory and disk results](../../../memory/RESULTS.md#external-sort-memory),
[Writes and updates results](../../../writes/RESULTS.md#run-environment) and the
[X19 Outcome](../../../../specs/X19-charged-buffers/SPEC.md#outcome). They are
not `bench-record` manifests, so the synthetic [run catalog](../../RUNS.json)
does not list them. Measurements from `forge` and `atlas` are qualified
separately and are never pooled or compared across hosts.

## Binaries and toolchain

All tested binaries were compiled on `wally` with `--locked --release -p sparkles-server --bin sparkles`, thin LTO, `codegen-units=4` (`codegen-units=1` for
`sparkles-core` and `sparkles-owl`) and `mbx_policy`
`d8bf0b48d620f6bf62929d3db32bd253653505cdb33a5bd1efed1e79aaca05b4`. The compiler
and linker toolchain recorded by the `atlas` summaries is `rustc 1.99.1 (58cf8f9c3 2026-10-13)`, `GCC 16.2.0`, `clang 21.1.8` and `LLD 23.1.1`.

| Revision | Binary | SHA-256 | Used on |
|---|---|---|---|
| `55cfccef0` | `sparkles.stripped` | `e6be3d0487d44b08bb1ae528e3deeaf829b9ec30b578b78b9bb45bd01a9c95e4` | `atlas` (`1193` screens and write screen) |
| `0048fc62e` | `sparkles.stripped` | `5662b71fae043dccb800eb2a4a175dcc5abb057e6cf1853692cdcd272bb0e73d` | `atlas` (write screen; unstripped `sparkles` `5444ffa963f09e5a80a3503a979cff908d9a4d0fdd2268b64a513e27683c794f`) |
| `b6365e2e8` | `sparkles.stripped` | `f97ad86e7d39f552e001aade0fd117e7a8ed0988114b1bdc90ac830c40cec2ae` | `forge` (executor matrix) and `atlas` (`1193` screens) |

## Hosts and workload configuration

- **`forge`** (13th Gen Intel Core i5-13500, 20 CPUs, 15,614 MiB RAM, kernel `7.3.3`, 0.00% CPU steal): ran `scripts/bench-executors.sh` with `scripts/nsc-bench-remote.sh` on single binary `b6365e2e8` comparing `execution=eager` against `execution=streaming` across 31 synthetic queries at 1.05M triples (`people-100000`, SHA-256 `c2d387f07a0717fdcd1d001081507b5ac09608961f562f0102d971c36e36edd8`) and 10.5M triples (`people-1000000`, SHA-256 `10daf6486c20f8dd4579d819ea73bb5e7836e054cd6d2d1b73f99f35233635f8`). Each cell ran 1 and 12 Rayon threads across two A,B,B,A rounds with 3 warm-up and 10 timed `curl` requests per query and server (user busy loops enabled for the 1-thread cells, none for 12 threads). All 248 answer checks passed.
- **`atlas` (`1193` instruction counts and CPU timings)** (13th Gen Intel Core i5-13500, kernel `7.3.3`, `perf_event_paranoid=2`, user-space instructions only): compared `55cfccef0` as A against `b6365e2e8` as B across six A,B,B,A rounds with the server pinned to CPU 2, the client pinned to CPU 3, `RAYON_NUM_THREADS=1` and idle-priority spinners on. The unbounded screen ran 5 warm-up and 30 counted requests per query and process across 10 queries in `auto` and `streaming` modes. The spilled screen ran 5 warm-up and 15 counted requests per query and process under a 2 MiB spill limit across `order-by-expr-spill`, `order-by-few-keys` and `order-by-many-keys` in `streaming` mode.
- **`atlas` (write churn and reopen check)**: compared `55cfccef0` against `0048fc62e` across two A,B,B,A rounds (4 runs per revision, 8 runs total) of 500 serial single-triple churn commits per run on the 1.05M synthetic dataset, with 0 write errors in every run and one cold reopen check per revision in rounds 1 and 2 returning exactly `1,053,001` quads.

## Archived files

| File | SHA-256 | Contents |
|---|---|---|
| [forge-executors-summary.md](forge-executors-summary.md) | `78f84a7f119f463a3ec5e6c1686b1c96d6819bde39e460376c554d9e83d1d23f` | Per-query eager and streaming median wall and execution times on `forge` (`b6365e2e8`). |
| [forge-executors-record.json](forge-executors-record.json) | `592eb8ab43edbb4abc83184ce58d50806057d51883e59b6d0076adc948933db1` | Machine-readable `forge` gate record with manifest, settings, metrics and all 248 answer-check fingerprints. |
| [atlas-1193-unbounded-summary.md](atlas-1193-unbounded-summary.md) | `2fa822b5c5d4785edb169c32563ac6899482b359b1c75ac85b5b485270275051` | Per-request instruction counts and CPU-time ratios for 10 unbounded queries in `auto` and `streaming` modes on `atlas` (`55cfccef0` vs `b6365e2e8`). |
| [atlas-1193-spilled-summary.md](atlas-1193-spilled-summary.md) | `4d18adeb5f220d4d3b95be9e49f934e2cf7077f41cbbaa8d5601ad3d22b6a205` | Per-request instruction counts and CPU-time ratios for three 2 MiB spilled `ORDER BY` queries on `atlas` (`55cfccef0` vs `b6365e2e8`). |
| [atlas-writes-results.txt](atlas-writes-results.txt) | `915f09604267f4c766f4534864129d9b7271c403b5ef5c94817046568e09dc9b` | Raw per-round JSON metrics for eight 500-commit churn runs and two cold-reopen counts on `atlas` (`55cfccef0` vs `0048fc62e`). |
