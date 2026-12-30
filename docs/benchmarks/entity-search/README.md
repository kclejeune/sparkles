---
description: Methodology for ontology entity search benchmarks measuring typeahead latency, index builds and memory on ChEBI lite and the Gene Ontology.
---

# Ontology entity search

This Sparkles-only suite measures `GET /api/v1/datasets/{ds}/ontology/search` typeahead queries (exact and typo-tolerant), initial index builds, and incremental commit updates on ChEBI lite 256 and Gene Ontology 2026-07-26. See [Text, vector, entity, and spatial search](../../features/search-and-spatial.md) and the [ontology workbench spec](../../specs/U12-ontology-workbench/SPEC.md#ontology-browser-search) for search behavior and limits.

On a dedicated Intel Core i5-13500 host, median typeahead latency stays under 1 ms (0.75 ms on GO and 0.73 ms on ChEBI lite) across seeded prefix and typo buckets, including JSON serialization. No peer search or ontology-browser engine is ranked in this suite, and timings exclude HTTP transport overhead.

## Measured scope

`crates/sparkles/examples/entity_search_bench.rs` loads an ontology into a persistent
dataset, triggers the first search to build the per-branch index, and draws seeded
1–12 character label/synonym prefixes with 0 typos (all lengths), 1 typo (from 4 chars) or
2 typos (from 8 chars). Each query runs through `wire::call(ds, "search", …)` (including
JSON serialization, excluding HTTP transport) for `--rounds` timed passes after 1 warm-up,
followed by `--commits` small class/label edits timed at the next search.

## Running it

Build and run the release example to emit latency, memory and incremental-commit JSON:

```sh
mbx build --release -p sparkles --features ontology --example entity_search_bench
target/release/examples/entity_search_bench chebi_lite.owl \
    --per-bucket 60 --rounds 5 --seed 1 --commits 50 > chebi_lite.json
```

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md)
