# X14 sub-0.3 ms Intel gate and 12-thread spread diagnostic on atlas

This manual record runs the X14 sub-0.3 ms Intel gate harness for roadmap item 534 on
atlas, an Intel Core i5-13500 (6 P-cores with SMT on CPUs 0 to 11, 8 E-cores on CPUs 12
to 19) running Linux 7.3.3, together with a controlled multi-thread same-binary spread
diagnostic. The base commit is `5369883f`, the first parent of `fbe62c12`, and the tip is
`fbe62c12`. The eight-commit range `5369883f..fbe62c12` touches only the cursor writers,
result encoders, HTTP cursor hand-off and streaming observability.

Both binaries for the sub-0.3 ms gate were built on wally inside `nix develop` with
`MBX_LEARNED_INCREMENTAL=false` using
`mbx build --release --locked -p sparkles-server --bin sparkles` and stripped of debuginfo
with `objcopy --strip-debug` while preserving `.comment`. Both `.comment` sections name
GCC 15.3.0, LLD 23.1.1, Clang 23.1.0git and rustc 1.99.1, and both binaries share the
identical build configuration recorded in `base-build-config.json` and
`tip-build-config.json` (SHA-256
`3d5fbe7622ce7a3f8ef0eb6729083e830c8d91ef664861d3d9e400de69aa5fcd`). The base binary has
SHA-256 `6bcb5af76e7710f6bbee68a80370b0150dfd88f8be78f74da6dea56dfd24b834` and the tip
binary `62611e12e4cce79e8937e25ad825861073c10398601be7137cceae4127a38d65`. The data is
`people-100000.nt.zst`, 1,052,807 triples with SHA-256
`befe6b2d417c379b1abf871abe95b8e8712637ad02f479c2aeffa735b188f4d3`.

Every pass ran alone on atlas under `~/lanes/.bench.lock` and `~/lanes/.heavy.lock` inside
a named systemd user unit capped at 12 GiB of memory. Each sub-0.3 ms mode ran a 15-second
preflight check that passed on attempt 1 with 99.76% idle CPU before streaming, 99.70%
before default and 99.80% before eager, 0.00% steal and no competing processes. Every one
of the nine sub-runs recorded 0.00% steal during the timed window.

The sub-0.3 ms gate ran unmodified `scripts/x08-gates/latency.sh` in its `--base` / `--tip`
form (without `--force`) across all three modes (`streaming`, `default` and `eager`) over
all eleven queries under 0.3 ms in the stage-4 forge baseline (`count-all`, `distinct-obj`,
`employee-docs`, `minus`, `path-plus`, `predicate-counts`, `predicate-subjects`,
`star-lookup`, `subquery-agg`, `types-grouped` and `values-star`). Each mode ran twelve
`A,B,B,A` rounds with 3 warm-up and 200 timed requests per query and server process
(server pinned to CPU 2, client to CPU 4, one Rayon thread, user-space spinners on) in
three sub-runs (`tip-second`, `tip-first` and `same`), verified untimed sorted TSV answers
and all 316,800 timed native JSON answer digests per mode with
`scripts/x08-gates/answers.py`, and cancelled position bias with
`scripts/x08-gates/combine.py --labels base,tip`. One protocol difference from
[X14's Intel rule](../../../../specs/X14-unified-executor/PLAN.md#the-intel-rule) applies:
that plan specifies the two builds sharing one store, whereas unmodified
`scripts/x08-gates/latency.sh --base --tip` loads a separate store per binary in
`tip-second` and `tip-first` (confirmed by two loads in each arm's `results/load.tsv`) and
sets `SHARE_STORE=1` only on `same`. The timings are retained with this store arrangement
disclosed. A query passes when the upper end of the 95% bootstrap interval is at most 1.02
or median added time is at most 0.5 µs.

All three modes returned matching untimed and timed answers across all eleven queries (`the
answers agree`). Streaming and default execution both passed all eleven queries, while
eager execution passed nine and failed two:

- `streaming` (`gate-streaming.txt`, exit 0): all 11 queries passed and ran faster at the
  tip (`0.9045` to `0.9978`, upper 95% bounds `0.9257` to `1.0044`, −3.25 to −0.12 µs).
  `subquery-agg` read `0.9960` (`0.9921` to `1.0044`, −0.66 µs), resolving the earlier
  short-sample `1t-streaming` increase, and `predicate-subjects` read `0.9856` (`0.9763` to
  `0.9970`, −0.12 µs).
- `default` (`gate-default.txt`, exit 0): all 11 queries passed. `minus` dropped to
  `0.8080` (`0.7448` to `0.9955`, −50.18 µs), `subquery-agg` read `0.9878` (`0.9840` to
  `0.9951`, −2.01 µs), `predicate-subjects` read `1.0025` (`0.9955` to `1.0139`, +0.02 µs),
  and the sub-15 µs queries stayed within +0.02 to +0.24 µs against the 0.5 µs absolute
  bound.
- `eager` (`gate-eager.txt`, exit 1): nine queries passed and two failed. `path-plus` read
  `1.0501` (`1.0319` to `1.0642`, +0.59 µs; `tip-second` `1.0057`, `tip-first` `0.9120`,
  `same-build` `0.9877`) and `types-grouped` read `1.0736` (`1.0542` to `1.0833`, +0.57 µs;
  `tip-second` `1.0278`, `tip-first` `0.8917`, `same-build` `1.0253`). `minus` (`0.3661` ms
  in eager execution) passed the X14 gate at `1.0104` (`1.0079` to `1.0136`, +3.82 µs)
  while triggering the repository's real-cost classification (`lower 95% bound > 1.0` and
  `> 0.5 µs` added).

A targeted one-thread hardware-counter check (`eager-insn-summary.md`, `scripts/request-insn.py`
on atlas over four `A,B,B,A` rounds of 50 requests on the exact paired wally binaries,
kernel instructions unavailable at `perf_event_paranoid 2`) returned zero flags (`verdict:
clean`) on eager `path-plus` (`1.0013` user instructions, `0.997` CPU time, `3.50` vs
`3.50` context switches), `types-grouped` (`1.0002` user instructions, `0.999` CPU time,
`3.50` vs `3.50` context switches) and `minus` (`1.0001` user instructions, `1.005` CPU
time, `3.50` vs `3.50` context switches).

To diagnose why earlier twelve-thread atlas passes failed `scripts/nsc-bench-summary.py`'s
3% same-binary spread check, seven controlled same-binary (`sparkles-tip` `fbe62c12`
`2f2e6ad6` against itself with `SHARE_STORE=1`) streaming configurations ran on quiet atlas
(`scaling_governor=powersave`, `energy_performance_preference=balance_performance`,
`no_turbo=0`, client on CPU 12). All seven tested configurations failed the 3% spread bound
(`diag-12t-summary.txt`): baseline `curl` without spinners read 9.7% (`c1-curl-nospin`),
persistent HTTP without spinners read 16.6% (`p1-12t-persist-nospin`), six-P-core plus
client-CPU and twelve-server-CPU plus client-CPU `SCHED_IDLE` spinners read 10.3% to 25.2%
(`p2`, `p3`, `p4`, `p6`), and a six-thread non-SMT P-core control pinned to CPUs
`0,2,4,6,8,10` (with six-P-core plus client-CPU syscall spinners) still read 15.3% (`p5`).
As a descriptive comparison between matched persistent-client invalid runs, `order-by-full`
arm-A execution median rose from `11.589 ms` in `p1` (no spinners) to `48.679 ms` in `p3`
(syscall spinners on all twelve server CPUs and the client CPU). The diagnostic does not identify the underlying cause or
prove that no untested configuration could pass on atlas; frequency scaling, idle-state
transitions, dynamic turbo and scheduler interaction with `SCHED_IDLE` spinners remain
hypotheses. The result establishes only that all seven tested multi-thread
`nsc-bench-remote.sh` configurations on atlas exceeded the 3% same-binary spread bound.

`atlas-run.tar.zst` retains every raw sample TSV, untimed answer TSV, timed native digest
TSV, preflight JSON, server log, run manifest, build configuration, script and diagnostic
summary, without server stores or binaries. `record.json` holds the machine-readable
metadata and `SHA256SUMS` lists every file of the record. The results appear in the
[synthetic results](../../RESULTS.md#sub-03-ms-intel-gate-and-12-thread-diagnostic-for-fbe62c12).
