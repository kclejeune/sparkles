---
description: In-process JVM, Python and Node.js binding benchmarks and natural-language Ask evaluations.
---

# Client libraries and Ask

The [language binding benchmarks](bindings/RESULTS.md) measure in-process queries and graph
operations over 1,052,807 triples through [JVM (Jena)](bindings/RESULTS.md#jvm),
[Python](bindings/RESULTS.md#python) and [Node.js](bindings/RESULTS.md#nodejs). Every
timing includes consuming all returned rows and terms. Native-binding call overhead favors
host-language in-memory stores such as Jena TIM on the smallest single lookups, while larger
joins favor Sparkles. `export-500k` verifies row counts only.

## Natural-language questions

The [provider comparison](natural-language/RESULTS.md#ask-across-providers) measures
accuracy and cost on 150 held-out QALD-9-plus questions about DBpedia. Regression checks
use the QALD test set and Text2SPARQL’25; scoring rules live in
[natural-language methodology](natural-language/README.md).

[Comparison methods](reference/README.md) · [All benchmarks](../BENCHMARKS.md)
