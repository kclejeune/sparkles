---
description: Methodology for the 28-query synthetic SPARQL suite over generated people, organisations and documents.
---

# Synthetic suite

The [generator](../../../scripts/gen-data.py) creates a graph of people, organizations,
documents, typed literals, `foaf:knows` edges, citations and a small OWL class hierarchy
(about 10.5 triples per person, yielding 1.05M triples at 100,000 people and 10.5M triples
at 1,000,000 people). The warm comparison runs 28 SPARQL queries covering scans, counts,
joins, OPTIONAL, property paths, subqueries, grouping, sorting, expressions and lookups
under the [reference setup](../reference/README.md#setup). Separate runs measure cold
starts, changed stores and mixed reads and writes.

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
