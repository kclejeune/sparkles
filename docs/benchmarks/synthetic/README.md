---
description: Methodology for the 28-query synthetic SPARQL suite over generated people, organisations and documents.
---

# Synthetic suite

The [generator](../../../scripts/gen-data.py) creates a graph of people, organizations, documents, typed literals, `foaf:knows` edges, citations, and a small OWL class hierarchy at 1.05M and 10.5M triples. The suite tests 28 warm HTTP SPARQL queries covering scans, counts, joins, OPTIONAL, property paths, subqueries, grouping, sorting, expressions, and lookups under the [reference setup](../reference/README.md#setup), alongside separate cold-start and mixed-load runs.

On the Intel Core i5-13500 reference host at 10.5M triples, the refreshed manual table records the lowest warm mean on all 28 queries (median 5.8× ahead of QLever, 152× ahead of Oxigraph across 26 wins and 2 ties) and reaches 222 q/s under 16 concurrent `star-join` clients versus 90 q/s for QLever. The generated tables in [RECORDS.md](RECORDS.md) separately report medians from retained baseline samples. Sparkles ties Fluree within 10% on recovered `count-all` and `distinct-obj`, ties Oxigraph on `path-plus` and `values-star`, and trails Fluree on cold `count-all` after a 1 s pause at 1.05M (10.1 vs 2.8 ms) due to NVMe wake latency.

`export-500k` uses `LIMIT` without `ORDER BY`, so peer verification checks row counts only.
The [generated tables](RECORDS.md) plot qualified medians from [report.json](report.json)
on a logarithmic scale separately from the manual means.

| Input | Values by query and engine | Full-size chart |
|---|---|---|
| 1.05M triples | [Read the 1.05M table](RECORDS.md#105m) | [Open the 1.05M SVG](figures/1.05m-warm.svg) |
| 10.5M triples | [Read the 10.5M table](RECORDS.md#105m-1) | [Open the 10.5M SVG](figures/10.5m-warm.svg) |

The [eager-against-cursor matrix](RESULTS.md#eager-against-cursor-matrix) holds the
executor [rewrite gate](../../BENCHMARKING.md#rewrite-gates) baseline (`mise run bench:executors`).
Native validation requires complete, non-truncated SELECT or ASK responses matching the
query kind, with unordered LIMIT keeping count, schema, distinctness and input-membership
checks.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#engine-comparison)
