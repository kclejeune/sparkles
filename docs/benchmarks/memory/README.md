---
description: Methodology for measuring memory and disk usage across index, cache and execution settings.
---

# Memory and disk

These measurements separate index size on disk, resident server memory (`VmRSS` and peak
`VmHWM`), decoded block-cache budgets, streaming vs eager execution, disk spill and HTTP/backup
compression on the 1.05M and 10.5M synthetic datasets and full DBpedia under the
[reference setup](../reference/README.md#setup). Cache probes run all 28 queries once plus
three rounds of 160 concurrent star joins on a fresh server. Spill comparisons verify
identical rows against eager execution across 16 MiB and 4 MiB budgets
([spill records](records/spill-item-93-2026-10-31/README.md)).

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#engine-comparison)
