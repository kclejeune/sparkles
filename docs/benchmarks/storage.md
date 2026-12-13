---
description: How long does a bulk import take, and how much memory does it need?
---

# Loading, writes and memory

How long does a bulk import take, and how much memory does it need?

![One load in seconds. Sparkles 3.67, QLever 9.35, Fluree 10.20, Oxigraph 18.22, TDB2 45.70.](../images/benchmark-storage.svg)

Each engine [loaded the same input once](loading/RESULTS.md#bulk-loading).
Sparkles finished first. QLever used less peak memory, 1,929 MiB against 2,024 MiB.
Oxigraph read standard input to preserve blank node labels. Its parallel file loader is faster.

## Size a deployment

- [English DBpedia](dbpedia/RESULTS.md#dbpedia-at-124-billion-triples) took 480 seconds to load 1.24 billion input lines under a 14 GiB limit.
- [Memory and disk](memory/RESULTS.md#memory-and-the-speed-it-buys) separates the cache from index and query memory.
- [Writes and updates](writes/RESULTS.md) covers commits while readers are active. Compare engines with the same durability settings.

[Comparison methods](reference/README.md) · [All benchmarks](../BENCHMARKS.md)
