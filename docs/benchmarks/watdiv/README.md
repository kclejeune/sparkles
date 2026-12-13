---
description: Methodology for WatDiv query template and instance benchmarks over HTTP.
---

# WatDiv

WatDiv v0.6 (scale 100, 10,973,381 triples) tests 20 query templates across four shapes
(linear, star, snowflake and complex) with 88 total instances under the
[reference setup](../reference/README.md#setup). Each template score is the geometric mean
of its instance means, and category and overall scores weight every template equally
(including the three single-instance complex templates). All five engines agreed by RDF
value multiset on all 88 instances, without an independent source oracle.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#watdiv)
