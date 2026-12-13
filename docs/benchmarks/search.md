---
description: Full-text search, ontology typeahead, vector similarity, spatial query and graph traversal benchmarks.
---

# Search and graph traversal

The [full-text comparison](full-text/RESULTS.md#full-text-search) tests seven queries
for rare and common terms. For `common-top10` and `highlight`, only hit counts were checked.

- [Ontology typeahead](entity-search/RESULTS.md#typeahead-latency) measures prefix and typo-tolerant lookup percentiles and index builds on GO and ChEBI lite.
- [Vector search](vector/RESULTS.md) compares HNSW approximate recall and latency against exact cosine scan on 100k synthetic vectors (Sparkles only).
- [Spatial queries](spatial/RESULTS.md) compare indexed against unindexed GeoSPARQL latency and report GeoSPARQL 1.0 compliance (Sparkles only).
- [Graph traversal](graph/RESULTS.md) compares bidirectional path search against property paths and reports 1M-node graph algorithm timings (Sparkles only).

[Comparison methods](reference/README.md) · [All benchmarks](../BENCHMARKS.md)
