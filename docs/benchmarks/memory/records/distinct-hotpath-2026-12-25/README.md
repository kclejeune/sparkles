# DISTINCT set growth and short runs, forge, 2026-12-25

These manual records compare `2f5906169` (A) with `26c671fd2` (B) for
[roadmap item 1237](../../../../ROADMAP-DETAILS.md#performance-follow-ups). Both are release
builds made on `forge` (13th-generation Intel Core i5-13500) with rustc 1.99.1. The data is
`scripts/gen-data.py 100000`, whose compressed file has sha256
`b6ebcf554bcd529c4459935e75db570490507317a612e1e1b4c0e16cd3aa563d`, the same bytes as in
the [2026-11-20 run](../charged-distinct-2026-11-20/README.md). Servers ran with one Rayon
thread, pinned to CPU 2 with the client on CPU 4.

| File | Contents |
|---|---|
| `insn-summary.md`, `insn-samples.tsv` | Instructions and CPU time per request from `scripts/request-insn.py`, in eight rounds of A,B,B,A with 20 counted requests. |
| `streaming-invalid-summary.md`, `streaming-invalid-rows.tsv` | Elapsed times of eight streaming rounds. The harness marked the pass invalid for a same-binary spread of 5.6%, above its 3% limit. |

`distinct-two-wide` executes 0.962 times the instructions and takes 0.916 times the CPU time
in both modes. `distinct-two` executes the same instructions in both builds, since its plan
is a semi-join ordered on both output columns, whose DISTINCT compares neighbouring rows and
keeps no set.

The harness's verdict is flagged, with five of its 26 rows marked. Two are the reductions of
`distinct-two-wide`. The others are grouping queries, which share the row set.

| Query | Mode | Instructions B/A | 95% interval | Mark |
|---|---|--:|---|---|
| `predicate-subjects` | automatic | 0.9964 | 0.9697 to 1.0012 | Flagged. The processes of A are bimodal with a spread of 5.01%, so the row is inconclusive. |
| `predicate-subjects` | streaming | 0.9908 | 0.9893 to 0.9989 | Flagged. The interval passes the 1% floor on the lower side. |
| `types-grouped` | automatic | 1.0010 | 0.9994 to 1.0031 | Split. The processes of B are bimodal, so the row is inconclusive. |

The two bimodal rows need a rerun under an explicit mode before they support a conclusion.
All three rows execute about 0.4M instructions, and queries this small are decided by an
Intel timing run and not by these counts. The other grouping rows are within the harness's
floors.

Later changes to this code make the room in the set for short runs, check for cancellation
while the table is rebuilt and move the check of short runs. These records do not measure
those changes, and item 1237 requires new counts and timings of the final build.

The invalid elapsed pass does not size any effect. In it, `distinct-two-wide` was faster in
every round with a spread too wide to use. `seg-so`, which is
`SELECT DISTINCT ?s ?o WHERE { ?s ?p ?o }`, took 0.589 to 0.604 times as long in every round.
`seg-bind` is `SELECT DISTINCT ?s ?t WHERE { ?s foaf:knows ?a . BIND(STRLEN(STR(?a)) AS ?t) }`.
Both builds returned the same answers to all six queries.
