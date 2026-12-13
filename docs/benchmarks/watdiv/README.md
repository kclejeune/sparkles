---
description: Methodology for WatDiv query template and instance benchmarks over HTTP.
---

# WatDiv

WatDiv v0.6 at scale 100 generates 10,973,381 triples. The 20 templates
produce 88 instances. Each instance gets two warm-up requests and ten timed
HTTP requests. The geometric mean of instance means gives the template time,
so the overall score weights each template equally, including the three
complex templates with only one instance each.

All five engines returned the same multiset of RDF values for each instance.
That agreement preserves duplicate counts but provides no independent check
against the input. The [L1, L3 and S7 rerun](RESULTS.md#l1-l3-and-s7-rerun)
compares two engines on just those three templates.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#watdiv)
