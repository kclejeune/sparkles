---
description: How long does an application wait for a query over HTTP?
---

# SPARQL queries

How long does an application wait for a query over HTTP?

![WatDiv geometric means in ms. Sparkles 4.63, Fluree 6.97, Fuseki 13.6, Oxigraph 16.2, QLever 17.9.](../images/benchmark-queries.svg)

All five engines returned the same answers on [88 WatDiv queries](watdiv/RESULTS.md#watdiv)
over 10.97 million triples. The chart weights each of the 20 templates equally.
The three complex templates had a geometric mean of 14.1 ms on Sparkles, over three times the overall mean.

## Choose a query shape

- [Synthetic queries](synthetic/RESULTS.md) separate warm lookups, cold starts and concurrent requests.
- [BSBM](bsbm/RESULTS.md) follows a shopper from product discovery to comparisons and reviews.
- [SP²Bench](sp2bench/RESULTS.md) stresses joins and large responses. Query 4 returned 1.82 GiB of TSV. The run used a 4 GiB limit after the 1 GiB default rejected the response.
- [DBpedia](dbpedia/RESULTS.md) shows how real data changes the comparison. Engines disagree on `births-by-decade` on the full dataset.

[Comparison methods](reference/README.md) · [All benchmarks](../BENCHMARKS.md)
