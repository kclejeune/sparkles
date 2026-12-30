---
description: Methodology for full-text SPARQL query and text index cost benchmarks.
---

# Full-text search

This suite runs seven BM25 queries over the 1.05M and 10.5M synthetic datasets comparing Sparkles (`text:query`, Tantivy), Fuseki (`jena-text`, Lucene), and QLever (`ql:contains-word`) under the [reference setup](../reference/README.md#setup). Sparkles and Fuseki index `foaf:name`, `ex:title` (with English stemming), and `rdfs:label`, while QLever indexes all literals, joins on predicates, and omits highlighting; see [Index builds](../loading/RESULTS.md#index-builds) for build costs.

On the Intel Core i5-13500 reference host, Sparkles beats Fuseki across all seven queries at 1.05M and 10.5M triples and leads QLever on six of seven queries at both scales, including 10.5M `common-count` (6.6 vs 13.5 ms). Only the older 10.5M peer baseline lacked CPU and cgroup isolation, and `common-top10` and `highlight` check hit counts without comparing scores or tie order.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#full-text-search)
