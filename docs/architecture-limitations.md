---
description: Consolidated known limitations across Sparkles storage, durability, versioning, branches, and query and reasoning internals.
---

# Known limitations

This page consolidates the current storage, versioning, and execution boundaries across the Sparkles architecture.

## Storage and durability

- The largest measured dataset is English DBpedia at 1.24 billion triples. Stores outside the [first-release format cutoff](specs/X16-storage-consolidation/SPEC.md#phase-1-first-release-format-cutoff-item-479) require a dump and reload; run `sparkles migrate --check` before upgrading.
- New persistent datasets build the [`partitioned` index format](storage/README.md#storage-and-indexes), which raises the dataset reader floor to at least 15, and to 19 for a dataset without named graphs, whose GSPO order is virtual. `SPARKLES_INDEX_FORMAT=flat` keeps the flat layout, existing datasets are not converted, and BP128 column compression and the Unix-only `lsm` format require explicit configuration.
- Bulk loads into a populated `partitioned` dataset hold the writer lock for the whole rebuild. A partial compaction whose working set exceeds the build-memory limit becomes a full rebuild, and a compaction limited to less than 128 MiB writes `flat`.
- The `lsm` writer setting applies to the whole process rather than one dataset.
- A dataset with ranges in the [segment tier](storage/README.md#segment-tier) opens only on a server with its configuration, offline commands cannot read it, and unused bucket objects are never deleted ([item 1800](ROADMAP-DETAILS.md#tier-5-backlog)).
- FSST vocabulary compression is off by default because string-heavy queries measure 4–12% slower, and `--prewarm` caps at 4 GiB.
- Idle starts can delay first queries ([dense exports](specs/X07-cold-sparse-reads.md#dense-reads-at-101b), [warm lookups](specs/X07-cold-sparse-reads.md#phase-4-and-the-join-read)).
- Small initial loads up to `min(bulk_threshold, 8192)` estimated quads stage through delta transactions rather than rebuilding indexes ([WAL latency](benchmarks/writes/RESULTS.md#durable-commit-latency), [spatial commits](benchmarks/writes/RESULTS.md#spatial-index-commit-cost)), and live index, vocabulary, and WAL files stay unencrypted on disk.

## Versioning and branches

- Historical reads require a retained generation, or a change log that records every commit up to the next retained state, historical full-text queries require `text: true` snapshots, backups with history restore snapshot text indexes while clones omit them, and snapshot pins do not auto-rebase.
- Bulk commits above 1,000,000 quads into populated stores log counts only in the change log, and immediate post-load crashes can omit change-log entries.
- Direct Rust branch mutations detect conflicts on the calling thread only.
- Multiple `TX … TC` blocks in an RDF Patch commit together, and Sparkles lacks cross-dataset blank-node targeting, rotating patch logs, and two-way remotes. [Replicas](operations/README.md#replication) follow `main` only.
- Git imports retain the net change and affected blank-node partitions. A cold import verifies all graphs. Clones and restores need local remote configuration. The [webhook limit](API.md#git-sync) applies per server process.
- [Change requests](API.md#change-requests) cover governed vocabularies only.

## Query and reasoning internals

- Query plans [nest up to 4,000 levels](API.md#nesting-limits), some order-dependent `DISTINCT` queries [cannot spill](API.md#disk-spill), and public incremental views support tables only.
- Allocator overhead is roughly 1.16–1.2× counted bytes, and caller-owned snapshot getters bypass memory budgets (use `WriteTxn::prepare_read_view`).

## Roadmap

Planned storage, versioning, and engine work is tracked in [ROADMAP.md](ROADMAP.md).
