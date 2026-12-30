---
description: Methodology for SP²Bench SPARQL benchmarks over generated bibliographic data.
---

# SP²Bench

SP²Bench v1.01 generates 10,000,091 DBLP-style bibliographic triples (1.49 GB N-Triples) and stresses complex joins, optional blocks, negation, and large result streams under a 600 s request budget and the [reference setup](../reference/README.md#setup). Independent source reconstruction verifies Sparkles answers on `q4`, `q5a`, and `q6`.

On the Intel Core i5-13500 reference host under a 12 GiB cap, Sparkles is the only tested engine to complete all 17 queries within 600 s, including `q5a` in 4.45 s where all peers time out. Sparkles raises its response cap from the 1 GiB default to 4 GiB (`--max-result-mb 4096`) to stream `q4`'s 1.82 GiB TSV answer, while Oxigraph leads `q12b` (3.7 vs 4.1 ms).

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#standard-suites)

## Response budgets for q4

The [skewed journal fixture](../../../crates/sparkles-core/tests/integration/eager_memory_retry.rs)
checks the automatic cursor with a 12 MiB query limit. It hands the TSV writer to
the streaming path after 8 KiB and discards the bytes as they arrive. A 64 KiB
response limit must stop the stream with a result byte error. A 1 MiB response
limit must deliver all 19,900 pairs. The test reports time to handoff, total time,
bytes, rows and peak charged query memory for each limit. The full comparison
still uses the generated 10M dataset and checks the complete TSV answer.

```sh
mbx test --locked -p sparkles-core --test integration q4_tsv_handoff -- --nocapture
```
