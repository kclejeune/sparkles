---
description: HTTP SPARQL query latency across WatDiv, synthetic, BSBM, SP²Bench and DBpedia workloads.
---

# SPARQL queries

[WatDiv](watdiv/RESULTS.md#watdiv) varies how triple patterns connect. The 20 templates
cover chains, stars, snowflakes and complex joins. All five engines agreed on the
answers to all 88 query instances.

## Choose a query shape

- [Synthetic queries](synthetic/RESULTS.md) cover 28 operations across warm lookups, cold starts and 16-client throughput at 1.05M and 10.5M triples.
- [BSBM](bsbm/RESULTS.md) tests e-commerce Explore and Business Intelligence queries and multi-client mixes at 10M triples. Fluree's driver throughput stays unranked because fixed-instance answers disagree.
- [SP²Bench](sp2bench/RESULTS.md) stresses large bibliographic joins at 10M triples. `q4` returns 1.82 GiB of TSV under a raised 4 GiB Sparkles response cap instead of the 1 GiB default.
- [DBpedia](dbpedia/RESULTS.md) tests a 50M-line sample and the full English dataset of 1.24 billion input lines. Engines disagree on `births-by-decade` and on how to count some numeric literals.

[Comparison methods](reference/README.md) · [All benchmarks](../BENCHMARKS.md)
