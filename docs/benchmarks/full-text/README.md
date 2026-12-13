---
description: Methodology for full-text SPARQL query and text index cost benchmarks.
---

# Full-text search

Seven BM25 queries run over the 1.05M and 10.5M synthetic datasets comparing Sparkles
(`text:query`, Tantivy), Fuseki (`jena-text`, Lucene) and QLever (`ql:contains-word`)
under the [reference setup](../reference/README.md#setup). Sparkles and Fuseki index
`foaf:name`, `ex:title` (with English stemming) and `rdfs:label`, while QLever indexes all
literals, joins on predicates and does not highlight. Hit sets and counts match except on
`common-top10` and `highlight`, which verify counts only (scores and tied-hit order are
unchecked). The 10.5M run uses 5 requests after 1 warm-up without the 1.05M run's
CPU/cgroup isolation. See [Index builds](../loading/RESULTS.md#index-builds) for build
costs.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#full-text-search)
