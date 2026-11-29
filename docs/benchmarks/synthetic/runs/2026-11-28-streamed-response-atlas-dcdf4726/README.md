# Streamed response hand-off on atlas

This manual record times roadmap item 534's streamed response hand-off on atlas, an Intel
Core i5-13500 with forge's hardware. The base is 5369883f, the first parent of fbe62c12,
which merged the hand-off into batch 59. The tip is dcdf4726. The range holds 852 commits
and other items, so each build also ran with `execution=eager` as a comparison that takes
no cursor hand-off. Item 534 also changes the result encoders and the server's write path
that eager answers share, so the eager arms do not separate its effects from the rest of
the range.

Both binaries are release builds made on wally with mbx 1.29.1 through
`scripts/nsc-build.sh` with `--locked`, `CARGO_BUILD_JOBS=8` and
`MBX_LEARNED_INCREMENTAL=false`, as `build.sh.txt` shows. Their `.comment` sections name
rustc 1.99.1, LLD 23.1.1, GCC 16.2.0 and Clang 21.1.8 for both builds. The base binary has
SHA-256 `a8c75cac2ee54729b5778889e97379725b8d7b7752db6d12494aa23164689098` and the tip
binary `08e955dcf1f9dd664b50e93ea58d565de387fa55496481b46c1fd9ee9c0c5267`. The data is
`people-100000.nt.zst`, 1,052,807 triples with SHA-256
`befe6b2d417c379b1abf871abe95b8e8712637ad02f479c2aeffa735b188f4d3`.

`controller.sh.txt` ran on stanley. It staged the binaries, the data, the queries and the
scripts of dcdf4726 on atlas, checked their checksums there, and started `timing.sh.txt`
as a systemd user unit with a 12 GiB memory cap under atlas's benchmark lock and heavy
lock. The unit ran from 21:39 UTC on 2026-11-28 to 06:06 UTC on 2026-11-29 and exited 0.
The controller's ssh connection to atlas dropped once at 05:50 UTC while it waited and
reconnected after 60 seconds, and the unit ran on without it.
The staged `scripts/nsc-bench-remote.sh` differs from that of dcdf4726 in one line. It
passes each arm's own store directory to `--loc` instead of a symbolic link to it, because
the tip refuses a symlinked store directory. `harness.sha256` in the archive gives the
staged script's checksum.

Each cell is one interleaved run of six arms through `scripts/nsc-bench-remote.sh`. Arms A
and B are the base and the tip with `execution=streaming`, C and D the two builds with the
default `auto` execution, and E and F the two builds with `execution=eager`. Rounds
alternate the orders `A B C D E F F E D C B A` and `B A D C F E E F C D A B`. In cells `12t`
and `1t` every server process answers the 31 queries of `scripts/bench.sh` in native JSON
with curl, three warm-up requests and ten timed requests per query. Cell `12t` has 12 Rayon threads on CPUs
0 to 11 with the client on CPU 12 and no spinners, over 24 rounds. Cell `1t` has one
thread on CPU 2 with the client on CPU 4 and spinners, over 12 rounds. `select-rerun.py.txt`
picked twelve 12-thread queries, and cell `12t-rerun` timed them with 24 rounds of 20
requests. Each cell started after a 15-second idle and steal check under the locks, which
passed on its first attempt with at least 98.9% idle and no steal.

`atlas-run.tar.zst` holds every cell's samples, answers, server logs, run settings and
summaries, the preflight checks, the timing log and the staged scripts. The server stores
are left out. `analysis.txt` is the output of `analyze.py.txt` over the archive. For each
pair of arms and each metric it gives the medians, the ratio of medians, the 95% bootstrap
interval of the median per-round ratio, the added time and the class under the Intel rule,
and it uses the rerun's numbers for the queries that the rerun timed. Its sections on the
saving per request list a fixed set of eleven short queries. `minus` and `star-lookup` take
more than 1 ms there in 12-thread streaming, and all eleven take more than 1 ms in the
one-thread wall times. The nine queries under 1 ms in the synthetic results are those whose
base streamed median is below 1 ms. `spread.txt` is the
output of `spread.py.txt`, which gives for each arm the median over queries of the range
of its server-process medians and of the excess of their 90th over their 10th percentile,
and the spread of the server processes' normalized execution times. `record.json` gives the identities, the settings, each
pair's validity and answer checks, and `SHA256SUMS` lists every file of the record.

Every cell failed the summary script's validity diagnostic. Its same-binary spread is the
median, over the queries of at least 0.3 ms, of the larger of the two arms' ratios of the
highest to the lowest server-process median, less one. Its process speed is each
process's execution time normalized to its arm, against the median process. The 12-thread
cells had spreads of 12% to 25% against the limit of 3%. One base server process in the
first 12-thread pass and one in the rerun had 13% and 26% lower normalized execution time
than the median process, against the limit of 5%, and the rerun's slowest process was
5.9% above it. The one-thread cell had spreads of 3.7% to 4.6% with every server process
within 3.0% of the median. These cells hold 24 or 48 server processes per arm.
In `spread.txt` the 90th percentile exceeds the 10th by 1.3% to 1.9% in the one-thread
cell's execution times, by 3.9% to 7.7% in the first 12-thread pass and by 4.5% to 9.7% in
the rerun. The ratios of this run
are therefore observations from cells that failed the diagnostic.

Every arm returned the same row count and the same ORDER BY digest on every query, and
each build returned the same answers in all three modes. The two builds differ in the
values of `group-avg`, whose averages of integer ages follow ARQ's division precision
since item 1084. For `export-500k`, a LIMIT without ORDER BY, every arm returned 500,000
distinct rows with the same digest. The results are in the
[synthetic results](../../RESULTS.md#streamed-response-hand-off-on-atlas).
