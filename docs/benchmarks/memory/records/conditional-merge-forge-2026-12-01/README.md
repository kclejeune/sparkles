# Conditional merge OPTIONAL qualification, forge

These are the manual records behind the quiet `forge` streaming-to-eager and
automatic-execution qualification in the [memory results](../../RESULTS.md#automatic-exists)
and the [X05 outcome](../../../../specs/X05-streaming-query-execution.md#pair-conditions-in-the-streamed-merge-2026-11-23).
They are manual records, not bench-record files, so the [run catalog](../../RUNS.json)
does not list them. Every copied TSV, query, host record, admission log and script archive
keeps the exact bytes written on `forge`.

Both binaries are release builds made on `wally` with `rustc 1.99.1 (58cf8f9c3 2026-10-13)`,
`mbx 1.31.0`, `mbx build --release -p sparkles-server` and `strip --strip-debug`, then
transferred to `forge` (`Linux forge 7.3.3 #1-NixOS SMP PREEMPT_DYNAMIC x86_64`, Intel Core
i5-13500) where no builds ran:

* `bin/base` (`origin/main` at `92db6953`): `3382e1a44c6f869c479667f2c6b92af698503195b8987ca388e299329ff47309`
* `bin/cand` (item 570 automatic admission candidate on `92db6953`): `69bd779dfc7823a0baa5f44f208e3cb732a33812a741972c0b901395db0f39c9`

The dataset is the 10.5M-quad synthetic store loaded from `people-1000000.nt.zst`
(`3f51783448371dd0f57391e7d3fdadae66442f0c32ae260c93a3a96b43b1cbd4`) at
`device=65026`, `inode=26100246`, `mtime=2026-12-01 21:27:12 -0500`. Every server ran on
`forge` with one Rayon thread, `--result-cache-mb 0`, the server pinned to performance CPU 2
and the client pinned to performance CPU 4, under both the host heavy lock and benchmark
lock after waiting for a one-minute load average of at most `1.0` as logged in
`admission-base.log` and `admission-cand.log`. Each arm ran six A, B, B, A rounds with two
warm-up requests and twelve timed requests per query per process, giving 144 timed samples
per mode, query and arm (4,320 timed samples and 360 answer checks across the three arms).
The scripts `qualify-base.sh` and `qualify-cand.sh` are archived in `scripts.tar.zst`.

| Directory | Binary | Arm A | Arm B | Purpose |
|---|---|---|---|---|
| `base-eager-vs-streaming` | `bin/base` (`92db6953`) | `execution=eager` | `execution=streaming` | Baseline streamed-to-eager qualification across all five `qp2` fixtures |
| `cand-eager-vs-streaming` | `bin/cand` | `execution=eager` | `execution=streaming` | Candidate streamed-to-eager qualification across all five `qp2` fixtures |
| `cand-eager-vs-auto` | `bin/cand` | `execution=eager` | `execution=auto` | Candidate automatic-mode routing and timing check |

All five queries returned the exact checked sorted-TSV answer digests listed in
`checked-answers.tsv` across every process, mode and arm (`class-exists` and `class-fail`
share `d03230387b6069c9`). On `bin/cand`, executed `--time` plans confirmed that `auto`
routes `knows-exists`, `knows-mixed` and `knows-fail` through the native cursor conditional
merge (`OptionalJoin ... [merge on ?p]`, `materializes: false`), routes `class-fail`
through the cursor hash join, and keeps non-mergeable `class-exists` eager.
