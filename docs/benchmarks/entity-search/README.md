---
description: Methodology for ontology entity search benchmarks measuring typeahead latency, index builds and memory on ChEBI lite and the Gene Ontology.
---

# Ontology entity search

These Sparkles-only measurements time `GET /$/ontology/{ds}/search` typeahead queries
(exact and typo-tolerant), initial index builds and incremental commit updates on ChEBI
lite 256 and Gene Ontology 2026-07-26 (the same RDF/XML inputs as
[OWL 2 EL classification](../el-classification/README.md)). See the
[search guide](../../search/README.md#entity-search) and
[ontology workbench spec](../../specs/U12-ontology-workbench/SPEC.md#ontology-browser-search)
for search limits.

## What is measured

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
