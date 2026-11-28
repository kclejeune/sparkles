# Serial WAL commit latency on forge

The native write campaigns compare `3ba8f6d6`, the first parent of the merge that
unified persistent WAL commits, with the Batch 79 binary at `a599af6a`. Both binaries
were built in release mode on `wally`. The comparison spans changes between these
revisions, including the idle-writer and persistent-collection changes. Their full
revisions, binary hashes, filesystem, drive and runtime settings are in [record.json](record.json).

The host was `forge`, an Intel Core i5-13500 with an SK hynix HFS512GEJ9X102N NVMe
drive under LUKS, LVM and ext4. The launcher held the host's heavy-job lock. The
server ran on CPUs 0 through 11 and the client on CPUs 12 and 13. Both arms used the
same native storage with synchronization before acknowledgement and no injected delay.

The native indexed-commit harness and client came from `a599af6a`. The
[harness patch](harness.patch) adds an unindexed fixture and lets both binaries run
with batching disabled. Apply it with `git apply --unidiff-zero`. The
[launcher](run.sh.txt) gives the exact commands. Every
cell used 1,052,818 unique synthetic triples and five blocks of four fresh server
processes in A, B, B, A order. Each process used a new copy of the seed store and sent
2,000 timed single-triple updates over one connection after 200 warmups. The delete
cell inserted its target triples before the warmups. Annotated commits carried the
same message on both arms.

Each process checked for contiguous, distinct receipts, verified committed data and
checked that the data and history agreed after closing and reopening the store.
Indexed processes also compared the live and reopened text-index answers. The
[results](../../RESULTS.md#serial-latency-of-the-unified-wal-path) give the
per-cell statistics. The ratio compares adjacent processes within the same block
and reports the median across ten pairs. The 95% interval resamples whole blocks.
