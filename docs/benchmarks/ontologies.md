---
description: Compare OWL 2 QL query answers, RL derived facts and EL and DL class hierarchies.
---

# Reasoning and classification

A reference check compares the output of a specific task. Two reasoners can
agree on the class hierarchy while returning different sets of facts about individuals.

| OWL 2 profile | What the comparison established |
|---|---|
| [QL](reasoning/RESULTS.md#owl-2-ql-query-answers) | All 14 LUBM(1) queries matched Sparkles' own materialization of the QL fragment. The benchmark has no independent Ontop result. |
| [RL](reasoning/RESULTS.md#against-nemo) | All four materialization workloads finished at both thread counts. The first-round graphs matched Nemo triple for triple with aligned rules. |
| [EL](el-classification/RESULTS.md#agreement) | All 298 ORE EL class hierarchies matched both ELK and Konclude. |
| [DL](el-classification/RESULTS.md#the-horn-rules-with-individuals-against-konclude) | All 47 Horn ontologies with individuals matched Konclude. HermiT completed 44 and agreed on all 44. |

The [classification checks](el-classification/RESULTS.md#classification-coverage)
found a complete hierarchy for MONDO and partial hierarchies for both OWL2Bench DL sizes.
The [RL scale tests](reasoning/RESULTS.md#owl2bench)
measure how much data fits in memory.

## Class hierarchies and ontology edits

[Classification](el-classification/RESULTS.md#against-elk) builds a class hierarchy.
The tests compare time, memory and agreement with ELK, Konclude, Whelk and HermiT.
The ROBOT comparison times the whole workflow, including file I/O. For editing workflows,
see [incremental EL classification](el-classification/RESULTS.md#incremental-classification-against-elk),
[incremental native DL](el-classification/RESULTS.md#incremental-native-dl-classification) and
[restart reload](el-classification/RESULTS.md#kept-classification-reload).

## When queries need inferred facts

[Materialization](reasoning/RESULTS.md#against-nemo) derives facts before queries run.
[LUBM](reasoning/RESULTS.md#lubm100) tests queries over a university graph with those
facts stored. [Query-time reasoning](reasoning/RESULTS.md#query-time-reasoning-latency)
derives facts as queries need them.

[Comparison methods](reference/README.md) · [All benchmarks](../BENCHMARKS.md)
