---
description: Methodology for the 28-query synthetic SPARQL suite over generated people, organisations and documents.
---

# Synthetic suite

The [generator](../../../scripts/gen-data.py) creates people, organizations and documents. For 100,000 and
1,000,000 people, the warm comparison runs 28 SPARQL queries at about 1.05M
and 10.5M triples. Each mean covers ten HTTP requests after two warm-ups.
Starting `curl` and making the round trip account for about 3.5 ms, close to
the entire time of some small queries.

The harness compares answer fingerprints by value. For `export-500k`, LIMIT
without ORDER BY allows different rows, so the peer check compares counts.
Unresolved disagreements stay unranked. Cold starts, changes to the store and
mixed reads and writes have separate runs.

The [generated tables](RECORDS.md) give medians from the two warm runs
selected in [report.json](report.json), separate from the manual means.
Each table names Sparkles, Jena, QLever, Fluree and Oxigraph in column
headings and preserves the status of missing or unqualified answers.
The charts plot qualified medians in milliseconds on a logarithmic axis.
Points farther left indicate shorter times. An absent point means there is no
qualified time for that engine and query.

| Input | Values by query and engine | Full-size chart |
|---|---|---|
| 1.05M triples | [Read the 1.05M table](RECORDS.md#105m) | [Open the 1.05M SVG](figures/1.05m-warm.svg) |
| 10.5M triples | [Read the 10.5M table](RECORDS.md#105m-1) | [Open the 10.5M SVG](figures/10.5m-warm.svg) |

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#engine-comparison)

The [Horn classification and kept-frame screen](RESULTS.md#horn-classification-and-kept-frame-screen-leads)
records unresolved per-query timing leads separately from the peer comparisons.

The eager-against-cursor matrix of the [rewrite gates](../../BENCHMARKING.md#rewrite-gates) records its baseline in [the results](RESULTS.md#eager-against-cursor-matrix). A change to an executor path runs `mise run bench:executors` on forge and compares the record with that baseline through `scripts/bench-gate.py compare`.

The timed native checker accepts successful, complete SELECT and ASK answers whose
result kind matches the query. SELECT counts must match the returned rows. ASK counts
are one for either boolean value. Eager metadata may omit status, while an explicit
status must be complete. Missing metadata, errors and truncated or stopped responses
fail the check. A display `send` cap that leaves rows out is not a complete benchmark
answer; a SPARQL LIMIT remains part of the query. Unordered LIMIT results retain the
existing count, schema, distinctness and input-membership checks. A run's recorded
harness identity determines which validation it performed.
