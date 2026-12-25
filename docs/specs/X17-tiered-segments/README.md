# X17: Tiered segments

> **Status:** implemented in part (tiered segments with a verified local cache, the S3 backend, server configuration, transfer scheduling and lazy open/idle unload landed; the timing and scale gates remain open)

This spec covers immutable generations uploaded to S3-compatible storage after compaction, fetched as whole segments into a local disk cache and memory-mapped from there, with lazy dataset open and idle unload.
[Roadmap item 455](../../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation) holds the work.

Read the [design](SPEC.md), its [candidate phases](SPEC.md#candidate-phases) and its
[acceptance gates](SPEC.md#acceptance-gates). Its [Provenance](SPEC.md#provenance) records
the design sources.
