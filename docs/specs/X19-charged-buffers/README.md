# X19: Charged buffers

> **Status:** implemented in part

This spec covers buffers whose memory charge is their allocation and one heap audit
shared by every cursor operator.
[Roadmap item 1192](../../ROADMAP-DETAILS.md#numbered-phases-of-items-453-455-and-456)
(with item 1144, plus items 1185 and 1187) tracks the remaining spooled merge
writer charging and [criterion 4](SPEC.md#acceptance-criteria) Intel timing
confirmations.

The `Charged` buffer type and the audit harness are in place, and every cursor heap-parity fixture
in `crates/sparkles-core/tests/heap_audit/cursor_memory_audit.rs` passes
`Allowance::EXACT` across DISTINCT, external sort, grouping, decoded sort/filter
keys, BIND reuse and the audited cursor operators. The spooled merge writer in
`crates/sparkles-core/src/sparql/cursor/merge.rs` still opens runs through
uncharged `create` (tracked with `SPOOLED_ALLOWED` in
`crates/sparkles-core/tests/heap_audit/cursor_alloc_audit.rs` under items 1144
and 1192), item 453 tracks eager arithmetic `FILTER` heap parity, and unbounded
instruction counts and Intel timing confirmations for the newly moved operators
(including `ORDER BY` and `FILTER` in both modes) remain open under items 1185,
1187 and 1192. The initial audit [findings](SPEC.md#findings) preserve the
pre-migration baseline.
The [sort audit](../../benchmarks/memory/RESULTS.md#external-sort-memory)
also covers run writing, merge heads and deep offsets. Item 1193 and
[criterion 4](SPEC.md#acceptance-criteria) for the external sort are complete:
quiet `atlas` runs qualify the 2 MiB spilled `ORDER BY` workload, including few
distinct dictionary keys, isolated unbounded instruction counts for
`b802e9941..3d6b3da29` and `3d6b3da29..b6365e2e8` report zero flags within the
instruction noise floor (`verdict: clean`), and the isolated `atlas`
elapsed-time A/B for `b802e9941` vs `3d6b3da29` confirms `distinct-join`
(`0.998`, per-round B/A `1.000`, `0.998`, `0.995`, `0.998`) and `order-by-full`
(`0.986`, per-round B/A `0.954`, `1.012`, `0.983`, `0.996`), as recorded in the
[outcome](SPEC.md#outcome).
[Item 1237](../../ROADMAP-DETAILS.md#performance-follow-ups) holds the small
costs that the move of DISTINCT left on two streamed queries.

Read the [design](SPEC.md) and its [acceptance criteria](SPEC.md#acceptance-criteria).
The streaming executor that the operators belong to is described in
[X05](../X05-streaming-query-execution.md), and the query memory pool in
[X08](../X08-disk-spill-and-server-memory.md).
