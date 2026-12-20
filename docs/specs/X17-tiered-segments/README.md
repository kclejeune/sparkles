# X17: Tiered segments

> **Status:** implemented in part (library-level tiered segments, verified local cache and lazy open/idle unload landed; server backend configuration, transfer scheduling and production S3 adapter remain open)

This spec covers immutable generations uploaded to S3-compatible storage after compaction, fetched as whole segments into a local disk cache and memory-mapped from there, with lazy dataset open and idle unload.
[Roadmap item 455](../../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation) holds the work.

Read the [design](SPEC.md), its [candidate phases](SPEC.md#candidate-phases) and its
[acceptance gates](SPEC.md#acceptance-gates). Its [Provenance](SPEC.md#provenance) records
the design sources.
