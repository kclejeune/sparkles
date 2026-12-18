# X19: Charged buffers

> **Status:** implemented in part

This spec covers buffers whose memory charge is their allocation and one heap audit
shared by every cursor operator.
[Roadmap item 1192](../../ROADMAP-DETAILS.md#numbered-phases-of-items-453-455-and-456) covers the remaining buffer migrations.

The `Charged` buffer type and the audit harness are in place, and the audit runs a
fixture for each cursor operator. The operators whose readings are above the exact
allowance are listed in the [findings](SPEC.md#findings), each with its roadmap item.
DISTINCT and the external sort’s vocabulary hints use `Charged` buffers.
The [sort audit](../../benchmarks/memory/RESULTS.md#external-sort-memory)
also covers run writing, merge heads and deep offsets, and quiet `atlas` runs
qualify the spilled `ORDER BY` workload including few distinct dictionary keys.
[Item 1193](../../ROADMAP-DETAILS.md#numbered-phases-of-items-453-455-and-456)
keeps [criterion 4](SPEC.md#acceptance-criteria) open for isolated unbounded
instruction counts and Intel elapsed-time confirmation, as recorded in the
[outcome](SPEC.md#outcome).
[Item 1237](../../ROADMAP-DETAILS.md#performance-follow-ups) holds the small
costs that the move of DISTINCT left on two streamed queries.

Read the [design](SPEC.md) and its [acceptance criteria](SPEC.md#acceptance-criteria).
The streaming executor that the operators belong to is described in
[X05](../X05-streaming-query-execution.md), and the query memory pool in
[X08](../X08-disk-spill-and-server-memory.md).
