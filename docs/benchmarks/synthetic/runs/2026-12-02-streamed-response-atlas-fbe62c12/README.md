# Isolated streamed response hand-off on atlas

This manual record isolates roadmap item 534's streamed response hand-off on atlas, an
Intel Core i5-13500 running Linux 7.3.3. The base is `5369883f`, the first parent of
`fbe62c12`, and the tip is `fbe62c12`. The eight-commit range `5369883f..fbe62c12` touches
only the cursor writers, result encoders, HTTP cursor hand-off and streaming observability,
leaving the query executors unchanged.

Both binaries are release builds whose `.comment` sections name rustc 1.99.1, LLD 23.1.1,
GCC 16.2.0 and Clang 21.1.8; paired build-configuration files were not captured for this
run. The base binary has SHA-256
`3bc2f682db2626939e4e0a4c90a7da8c86e7fb4a569dbf801e6e5a3e2762166b` and the tip binary
`2f2e6ad607df6de8c72c2949e93e62449c8aa67f79fc55f613ff73c4286bbb28`. The data is
`people-100000.nt.zst`, 1,052,807 triples with SHA-256
`befe6b2d417c379b1abf871abe95b8e8712637ad02f479c2aeffa735b188f4d3`.

Every timing pass ran alone on atlas under `~/lanes/.bench.lock` and `~/lanes/.heavy.lock`
with a 12 GiB memory cap after a 15-second preflight check that passed on its first attempt
with 99.66% to 99.83% idle CPU, 0.00% steal and no competing processes. JSON preflight
reports are retained for the seven primary, focused and twelve-thread timing cells at
99.66% to 99.81% idle CPU, and preflight log lines are retained in `timing-p1-1t.log` for
the diagnostic syscall timing cells at 99.68% to 99.83% idle CPU. The
hardware-counter run (`run-insn.sh.txt`) also acquired both locks and recorded system load
averages before and after in `insn-summary.md`, without a separate 15-second preflight
report. Every arm in every cell returned identical sorted TSV answers, row counts and
ORDER BY digests across the queries exercised in that cell: all 31 queries in each
full-matrix cell (`1t-streaming`, `1t-auto-r2`, `1t-eager`, `12t`, `1t-auto` and
`1t-syscall-*`), and the 10 exercised queries in `1t-sub300us-streaming` and `12t-rerun`.

The primary one-thread cells (`1t-streaming`, `1t-auto-r2` and `1t-eager`) ran two
interleaved arms through `scripts/nsc-bench-remote.sh` in native JSON with curl, one Rayon
thread on CPU 2, the client on CPU 4, user-space idle spinners (`SPIN=1`,
`SPIN_LOOP=user`), alternating `A B B A` and `B A A B` orders, ten rounds, three warm-up
requests and twelve timed requests per query (fourteen in `1t-auto-r2`). All three cells
passed `scripts/nsc-bench-summary.py`'s validity diagnostic, with same-binary spreads of
2.3%, 2.6% and 2.8% against the 3% limit and server-process speeds of 0.989 to 1.017,
0.990 to 1.041 and 0.988 to 1.012 against the 5% limit. Under the repository's real-cost
classification (lower 95% confidence bound above 1.0 and more than 0.5 µs added), these
cells record 28 slower observations across 13 queries plus an initial `subquery-agg`
streaming execution miss (`+5.5 µs`, upper 95% bound `1.0468`) and two spinner-floor short
wall-time shifts (`count-all` and `predicate-subjects`). Cell `1t-sub300us-streaming`
re-timed ten sub-0.3 ms queries under streaming in twelve rounds of 50 requests as shorter
diagnostic evidence (omitting `predicate-subjects`, with `validity: null` because none of
its queries reaches the 0.3 ms spread floor). In that diagnostic run, `subquery-agg` met
the X14 numerical thresholds (`0.9950`, upper 95% bound `1.0079`, −0.8 µs) and the other
nine focused queries ran faster in server execution time (`0.8835` to `0.9889`), while
`distinct-obj` and `path-plus` showed spinner-floor wall-time shifts. Because this archive
did not run `scripts/x08-gates/latency.sh` with at least twelve rounds of 200 to 300
requests, both orders combined through `scripts/x08-gates/combine.py`, a same-binary
control and paired build configurations, the X14 sub-0.3 ms Intel gate remains open. An
earlier `1t-auto` pass at twelve requests read 3.1% spread and was replaced by
`1t-auto-r2`, and earlier `1t-syscall-*` diagnostic cells (`SPIN_LOOP=syscall`, without
the 2 ms user-spinner wall-time floor) failed validity at 5.1% to 5.9% spread and are
retained as invalid observations.

The twelve-thread cells (`12t` at ten rounds of ten requests across all 31 queries and
`12t-rerun` at twelve rounds of twenty requests across ten selected queries) ran six
interleaved arms (`A` base streaming, `B` tip streaming, `C` base default, `D` tip
default, `E` base eager, `F` tip eager) on CPUs 0 to 11 with the client on CPU 12 and no
spinners. As in the earlier `dcdf4726` run, 12-thread execution without spinners failed
`nsc-bench-summary.py` validity on atlas: same-binary spreads were 12.4% to 14.3% in `12t`
and 8.7% to 10.8% in `12t-rerun`, and the streaming pair also exceeded the 5%
server-process speed bound in both passes (`0.9006` minimum in `12t`, `1.0661` maximum in
`12t-rerun`). All 12-thread timings are therefore inconclusive observations from invalid
cells, and valid 12-thread timing confirmation remains open under item 534.

`probe-routes-and-streaming.py.txt` ran both binaries separately from the timing passes
with JSON access logging at one and twelve threads over three warm-up and ten steady
default (`execution=auto`) requests per query, classifying each probe request from
`cursor_status` and HTTP framing (recording both predominant and mixed steady-state
routes), and tested explicit `execution=streaming` early chunked commit and
client-disconnect cleanup on `export-500k` by polling `/metrics` within a 10-second
deadline without recording a disconnect-to-cancellation latency.

`run-insn.sh.txt` ran `scripts/request-insn.py` on atlas over 20 queries in `streaming`,
`auto` and `eager` modes (four `A,B,B,A` rounds of 30 requests, server CPU 2, client CPU
4, one Rayon thread, spinners on; kernel instructions unavailable at
`perf_event_paranoid 2`). `insn-summary.md` holds the full 60-cell table: zero cells
triggered an instruction-increase flag (`count-all` `auto` `1.0009` and `eager` `1.0013`
lie inside the 1% counter noise band), five cells triggered unambiguous decrease flags, and
`count-all` streaming (`0.9740`) triggered a bimodal (`B`) downward flag that the summary
rule marks inconclusive pending a rerun. Single-batch streaming samples typically dropped
about two context switches per request (`7.00` to `5.00`), and the four default-mode
queries that moved predominantly to in-place draining dropped 0.50 to 1.50 context
switches per request.

`atlas-run.tar.zst` holds every cell's samples, answer digests, server logs, run settings
and summaries, the preflight reports, the route probe JSON, the instruction-count raw
records, the timing logs and the staged scripts, without server stores or binaries.
`analysis.txt` holds the output of `analyze.py.txt`, `spread.txt` holds the output of
`spread.py.txt`, `record.json` holds the machine-readable metadata (with per-cell
`pairs.<pair>.validity` as the validity authority) and `SHA256SUMS` lists every file of
the record. The results appear in the
[synthetic results](../../RESULTS.md#isolated-confirmation-of-fbe62c12-against-5369883f).
