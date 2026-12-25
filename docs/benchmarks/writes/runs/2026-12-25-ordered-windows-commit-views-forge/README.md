# Ordered windows and commit-time views on forge

This record holds the measurements of the counted windows of
[F13 §4.4](../../../../specs/F13-incremental-views-and-provenance.md#ordered-windows) and of
[commit-time table views](../../../../specs/F13-incremental-views-and-provenance.md#commit-time-table-views).
It is a manual record. The files are the raw output of the runs and are not edited, apart
from the names of the arms in the file names.

The runs are from 2026-12-25 on forge, an Intel Core i5-13500, on CPUs 0 to 11 with
`RAYON_NUM_THREADS=12`, under the host's heavy lock with no other build or benchmark
beside them. Each file starts with its date and the host's load.
The base arm is commit `8aa3e48d3` and the tip arm is commit `77f79b095`. Both are release
builds of `crates/sparkles-incremental/tests/incr_bench.rs` with the toolchain of the
repository and mbx 1.29.1. The base binary was built on atlas and the tip binary on wally.
Both probe binaries were built on wally, and the base one repeats the base arm's times. The base arm's copy of the benchmark has the two added cases, `oldest-page-10001`
and `every-age`, and nothing else of the tip. `run.sh.txt` is the script. It calls the tip
binary `src2` and the probe binaries `xbase` and `xsrc`.

| Files | Content |
|---|---|
| `window_against_recompute.N.ARM.txt` | Eight processes in the order base, tip, tip, base, twice, with 200,000 people and 400 commits per view. |
| `commit_path_without_views.N.ARM.txt` | The commit path of a store without views, in the same order. |
| `commit_latency_with_a_commit_view.N.tip.txt` | Five processes, each with five rounds of 2,000 commits with no view, an asynchronous view and a commit-time view. |
| `*.xN.probe-ARM.txt` | Probe builds that also time the query before the view exists and after its passes, and the parts of a commit with a view. Their numbers explain the others and are not reported as results. |

Every benchmark checks at its end that the maintained rows equal the query evaluated
again, and every process passed. The drive answers a synchronization in about 0.25 ms or
in about 1.6 ms and changes between the two within a run, so commit latencies are
compared only between cases that ran in the same state. `SHA256SUMS` identifies the files.
