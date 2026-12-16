---
description: Overview of OWL 2 EL, OWL 2 DL, OWL 2 RL and OWL 2 QL benchmark reports.
---

# Reasoning and classification

A reference check compares the output of a specific reasoning task. Two reasoners can agree
on a class hierarchy while differing on individual assertions or query rewrites.

| OWL 2 profile | Published report | What the comparison establishes |
|---|---|---|
| OWL 2 EL | [OWL 2 EL classification](owl-el.md) | All 298 ORE 2015 EL hierarchies match ELK 0.6.0 and Konclude in dedicated agreement runs, and GO, ChEBI lite and ROBOT workflows match axiom for axiom. |
| OWL 2 DL | [OWL 2 DL classification](owl-dl.md) | Full 591-ontology ORE 2015 DL sweep on `forge` completes all 591/591 within 120 s at 4 threads (588 strict plus 3 lenient); 4.91× total wall and 2.79× geomean speedup over Konclude on 580 common strict completions (4.90× total and 2.80× geomean on 583 including lenient). |
| OWL 2 RL | [OWL 2 RL and QL](owl-rl-ql.md#owl-2-rl-materialization-against-nemo-0101) | LUBM(10), OWL2Bench(1), LUBM(100) and OWL2Bench(5) match Nemo 0.10.1 triple for triple at 13.7× to 23.6× speedup. |
| OWL 2 QL | [OWL 2 RL and QL](owl-rl-ql.md#owl-2-ql-query-answering-against-ontop-550) | LUBM (14/14), NPD (26/31 exact bag agreement) and OWL2Bench (9/10) run 20.16× to 71.35× faster than Ontop 5.5.0 on `forge`. |

[Comparison methods](reference/README.md) · [All benchmarks](../BENCHMARKS.md)
