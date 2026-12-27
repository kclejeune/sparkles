# Per-call paths of the bindings on atlas

This run compares release builds of the bindings at `cb8a0acb5` (base) and `7633cdda3`
(tip) on `atlas`, an Intel Core i5-13500, with the processes pinned to CPUs 0 to 11.
Both builds use the same toolchain and flags. The data is that of the
[bindings benchmark](../../README.md) at 10,000 people, which is 105,300 distinct quads.
`node-100k.json` uses 100,000 people, and its query stops at 500,000 rows.

Each arm runs in fresh processes that alternate between the arms, and the order turns
around in every other round. The drivers are those of `scripts/bench-bindings`. The arms
gave equal answers for the seven Node.js cases, six JVM cases and six Python cases that
were compared. The export's answers were compared at 105,300 rows by value and at 500,000
rows only by the number of rows.

The host ran one other compile outside the benchmark lock during most of the run. Its load
average was between 2 and 6.2 and is recorded for each process.

| File | Cases |
|---|---|
| `node-10k.json`, `node-100k.json` | `export-500k` with every term read |
| `node-other.json` | Graph calls and two small queries in Node.js |
| `python.json` | Graph calls in Python |
| `jvm-contains.json` | Single JVM calls in a loop of five seconds. The TDB2 arm did not start and has no samples. |
| `jvm-read.json` | JVM graph calls in passes of 1,000, after ten warm-up passes |
| `jvm-value-alone.json`, `jvm-value-long.json` | The value lookup without another case before it, and after 500 warm-up passes |

In `jvm-read.json` the value lookup takes 1.8 times as long on the tip. This is a
warm-up effect. The case before it is `contains`, which on the base compiles the pattern
encoder that the value lookup also uses. The ratio is 1.01 when the case runs alone and
0.99 after 500 warm-up passes.
