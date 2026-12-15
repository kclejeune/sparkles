---
description: Consolidated known limitations across Sparkles storage, durability, versioning, branches, and query and reasoning internals.
---

# Known limitations

This page consolidates the current storage, versioning, and execution boundaries across the Sparkles architecture.

## Storage and durability

- The largest measured dataset is English DBpedia at 1.24 billion triples. Stores outside the [first-release format cutoff](specs/X16-storage-consolidation/SPEC.md#phase-1-first-release-format-cutoff-item-479) require a dump and reload; run `sparkles migrate --check` before upgrading.
- FSST vocabulary compression is off by default because string-heavy queries measure 4–12% slower, and `--prewarm` caps at 4 GiB.
- Idle starts can delay first queries ([dense exports](specs/X07-cold-sparse-reads.md#dense-reads-at-101b), [warm lookups](specs/X07-cold-sparse-reads.md#phase-4-and-the-join-read)).
- Small initial loads can rebuild indexes ([WAL latency](benchmarks/writes/RESULTS.md#serial-latency-of-the-unified-wal-path), [spatial commits](benchmarks/writes/RESULTS.md#spatial-index-commit-cost)), and live index, vocabulary, and WAL files stay unencrypted on disk.

## Versioning and branches

- Historical reads require retained generations, historical full-text queries require `text: true` snapshots, backups and clones omit snapshot text indexes, and snapshot pins do not auto-rebase.
- Bulk commits above 1,000,000 quads into populated stores log counts only in the change log, and immediate post-load crashes can omit change-log entries.
- Guarded `Dataset` queries lack [read-view preparation limits](server/README.md#read-view-preparation-limits).
- Direct Rust branch mutations detect conflicts on the calling thread only.
- Multiple `TX … TC` blocks in an RDF Patch commit together, and Sparkles lacks cross-dataset blank-node targeting, rotating patch logs, and two-way remotes. [Replicas](operations/README.md#replication) follow `main` only.
- Git sync imports hold both the tracking branch and repository tree in memory (roughly 3× the larger), clones and restores omit `git-sync.json`, `--git-sync-root` is shared across remotes, webhooks are unthrottled, and a pre-publication lease expiry window exists.
- [Change requests](API.md#change-requests) cover governed vocabularies only.

## Query and reasoning internals

- Query plans [nest up to 4,000 levels](API.md#nesting-limits), some order-dependent `DISTINCT` queries [cannot spill](API.md#disk-spill), and public incremental views support tables only.
- Allocator overhead is roughly 1.16–1.2× counted bytes, and caller-owned snapshot getters bypass memory budgets (use `WriteTxn::prepare_read_view`).

## Roadmap

Planned storage, versioning, and engine work is tracked in [ROADMAP.md](ROADMAP.md).
