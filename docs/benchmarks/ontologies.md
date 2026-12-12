---
description: How long does it take to build the class hierarchy after parsing an ontology?
---

# Reasoning and classification

How long does it take to build the class hierarchy after parsing an ontology?

![Single-thread classification of GO took 279 ms in Sparkles and 1,182 ms in ELK.](../images/benchmark-ontologies.svg)

Both classifiers returned the same hierarchy for [51,986 Gene Ontology classes](el-classification/RESULTS.md#against-elk).
With eight threads the medians fell to 77 ms for Sparkles and 579 ms for ELK.
For an editor, the more relevant cost may be [reclassifying after an edit](el-classification/RESULTS.md#incremental-classification-against-elk-item-793).

## When queries need inferred facts

[Materializing OWL 2 RL on LUBM-100](reasoning/RESULTS.md#against-nemo) added 10.9 million
triples in 21.1 seconds on 20 threads. Sparkles started with loaded data.
Nemo included parsing and used less peak memory in seven of eight cases.

The [LUBM query results](reasoning/RESULTS.md) measure requests against the completed graph.

[Comparison methods](reference/README.md) · [All benchmarks](../BENCHMARKS.md)
