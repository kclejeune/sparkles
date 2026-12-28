---
description: Overview of OWL 2 EL, OWL 2 DL, OWL 2 RL and OWL 2 QL benchmark reports.
---

# Reasoning and classification

A reference check compares the output of a specific reasoning task. Two reasoners can agree
on a class hierarchy while differing on individual assertions or query rewrites.

| OWL 2 profile | Workloads and peers | Measured result |
|---|---|---|
| [OWL 2 EL](owl-el.md) | GO, ChEBI lite, 298 ORE 2015 EL vs. ELK 0.6.0, Konclude, Whelk, HermiT, ROBOT | All 298 ORE hierarchies match ELK and Konclude in dedicated agreement runs; Sparkles matches ROBOT axiom for axiom on GO and ChEBI lite. |
| [OWL 2 DL](owl-dl.md) | 591 ORE 2015 DL vs. Konclude 0.7.0-1138 and HermiT 1.4.5.519 | 591/591 finish within 120 s at 4T on `forge` (588 strict, 3 lenient); 4.91× total and 2.79× geomean speedup over Konclude on 580 common strict files. |
| [OWL 2 RL](owl-rl-ql.md#owl-2-rl-materialization-against-nemo-0101) | LUBM(10), OWL2Bench(1), LUBM(100), OWL2Bench(5) vs. Nemo 0.10.1 | All four workloads match Nemo triple for triple at 13.7× to 23.6× speedup. |
| [OWL 2 QL](owl-rl-ql.md#owl-2-ql-query-answering-against-ontop-550) | LUBM, NPD, OWL2Bench vs. Ontop 5.5.0 | LUBM (14/14), NPD (26/31 exact bag agreement), and OWL2Bench (9/10) run 20.16× to 71.35× faster on `forge`. |

[Comparison methods](reference/README.md) · [All benchmarks](../BENCHMARKS.md)
