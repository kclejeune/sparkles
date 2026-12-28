---
description: Understand deterministic inference, materialization versus query-time reasoning, proof trees, contradiction detection, and OWL 2 profiles.
---

# 5. Inference, profiles, and proofs

An ontology written in [Chapter 4](vocabularies-and-ontologies.md) sits inert until a **reasoner** applies its axioms to the graph. A deterministic reasoner computes every fact logically entailed by the chosen profile, explains how each derived triple follows from asserted premises, and flags contradictions before bad assumptions reach production.

## Deriving facts on the operations policy

Combining `ops-catalog.trig` (the default graph plus the telemetry named graph) with the OWL policy from Chapter 4 entails that `ops:refund-worker` belongs to `ops:RequiresHumanApproval`, even though no asserted triple links the worker directly to `ops:ledger-db`.

```mermaid
flowchart TD
    a1["ops:refund-worker ops:dependsOn ops:payments-gateway"] --> s1["eq-rep-o: refund-worker dependsOn billing-api"]
    a2["ops:payments-gateway owl:sameAs ops:billing-api"] --> s1
    s1 --> s2["prp-trp: refund-worker dependsOn ledger-db"]
    a3["ops:billing-api ops:dependsOn ops:ledger-db"] --> s2
    a4["ops:ledger-db a ops:PiiStore"] --> s3["cax-sco: ledger-db a SensitiveStore"]
    a5["ops:PiiStore rdfs:subClassOf ops:SensitiveStore"] --> s3
    s2 --> s4["cls-svf1 + cax-sco: refund-worker a RequiresHumanApproval"]
    s3 --> s4
```

Once those rules run, a plain SPARQL query finds all four approval-gated services (`ops:billing-api`, `ops:checkout`, `ops:payments-gateway`, and `ops:refund-worker`) without property paths or alias handling:

```sparql
PREFIX ops: <https://ops.example/>

SELECT ?service WHERE {
  ?service a ops:RequiresHumanApproval .
}
ORDER BY ?service
```

## Materialization versus query-time reasoning

Reasoners trade write-time work against query-time work across two primary execution models:

- **Materialization (forward chaining):** computes all derived triples ahead of time and stores them in a dedicated inferred graph (`urn:x-sparkles:inferred` in Sparkles). Queries read derived facts at native index speed, while ontology edits or data writes require refreshing the closure.
- **Query-time reasoning (demand or rewriting):** stores zero inferred triples. Each query either rewrites patterns into a union over asserted triples (as in OWL 2 QL) or evaluates only the rule chains needed to answer the query (demand derivation). Writes stay cheap, while complex queries pay derivation cost per request.

Materialization fits read-heavy catalogs, BI dashboards, and workflows where validation checks run against derived types. Query-time reasoning fits high-write graphs, ad-hoc exploration, and access-controlled views where different callers see different subsets of the premises.

## Proofs, diagnostics, and contradictions

### Derivation trees and Why-not explanations

Derived facts must remain auditable. A **derivation tree** traces an inferred triple back to the exact rules and asserted graphs that produced it:

```text
derivation 1 of 1 (depth 4):
  ops:refund-worker a ops:RequiresHumanApproval   [cax-sco]
    ops:refund-worker a _:r1                      [cls-svf1]
      ops:ledger-db a ops:SensitiveStore          [cax-sco]
        ops:ledger-db a ops:PiiStore              (asserted in default)
      ops:refund-worker ops:dependsOn ops:ledger-db [prp-trp]
        ops:refund-worker ops:dependsOn ops:billing-api [eq-rep-o]
          ops:payments-gateway owl:sameAs ops:billing-api (asserted in ops:telemetry-feed)
          ops:refund-worker ops:dependsOn ops:payments-gateway (asserted in default)
        ops:billing-api ops:dependsOn ops:ledger-db (asserted in default)
```

Retracting `ops:telemetry-feed` removes the `owl:sameAs` premise and invalidates the proof immediately. Conversely, a **Why-not** explanation lists which rules were blocked and which missing premise prevented a triple from deriving.

### Catching contradictions and unsatisfiable classes

Suppose an automation script writes a stale assertion claiming `ops:refund-worker` is safe for automatic deployment:

```sparql
PREFIX ops: <https://ops.example/>
INSERT DATA { ops:refund-worker a ops:AutoDeployEligible }
```

The triple is valid RDF syntax, so parsers accept it. Because `ops:AutoDeployEligible` is declared `owl:disjointWith ops:RequiresHumanApproval`, the reasoner flags a `cax-dw` inconsistency citing both class memberships.

At the schema level, **classification** checks whether a class definition itself can never have any valid instance (an **unsatisfiable class**, equivalent to `owl:Nothing`). A minimal justification isolates the smallest subset of ontology axioms causing the contradiction so engineers fix the root axiom instead of scanning thousands of lines.

## Choosing an OWL 2 profile

Full OWL 2 DL reasoning is worst-case doubly exponential, so W3C defines tractable profiles tailored to specific workloads.

| Profile | Primary strength | Key constructs excluded |
|---|---|---|
| RDFS | Fast class and property inheritance. | Transitivity, inverses, equality, disjointness, restrictions. |
| OWL 2 EL | Polynomial-time classification of huge class hierarchies (biomedicine, SNOMED, GO). | Universal restrictions, disjunction, inverses, cardinality maxima. |
| OWL 2 QL | Query rewriting over large asserted datasets with existential queries. | Transitivity, property chains, equality, right-hand conjunction. |
| OWL 2 RL | Rule-based forward chaining over instance graphs (`owl:sameAs`, transitivity, disjointness). | Right-hand existentials, arbitrary disjunction. |
| OWL 2 DL | Expressive class definitions with unions, complements, inverses, and counting. | Worst-case exponential complexity; requires bounded budgets on hard graphs. |

Pick RDFS or OWL 2 RL when instance data drives rule derivation (such as service catalogs and agent memory), OWL 2 QL when rewriting queries directly over asserted triples, and OWL 2 EL or DL when classifying complex class hierarchies.

## Next steps

See [Reasoning and rules](../features/reasoning-and-rules.md) to run materialization, demand reasoning, and explanations in Sparkles, and [OWL 2 classification](../features/owl-classification.md) for tiered EL/DL classification and Manchester DL queries.

Continue to [Chapter 6: Validation with SHACL and ShEx](validation-and-shapes.md) to pair open-world inference with closed-world structural contracts that reject incomplete writes.
