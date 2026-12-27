---
description: A change in the facts visible to a validator can add targets, satisfy a requirement or expose a new violation.
---

# Reasoning and validation

The refund worker needs human approval under the operations policy. A shape targeting
services that need approval misses it when the validator sees only the asserted catalog.
The report depends on the evidence supplied to the validator.

## An inferred target

The [operations policy](../ontologies-and-reasoning.md#derived-facts-and-proofs)
derives approval from dependencies, aliases and store types. The following contract
requires a runbook for every resource in that class.

```turtle
PREFIX ops: <https://ops.example/>
PREFIX sh:  <http://www.w3.org/ns/shacl#>

ops:ApprovalEvidence a sh:NodeShape ;
    sh:targetClass ops:RequiresHumanApproval ;
    sh:property [ sh:path ops:runbook ; sh:minCount 1 ] .
```

Consider the original catalog and policy before the migration or any proposed
auto-deployment claim. Each row uses the selected assertions and, where specified,
their fresh OWL 2 RL consequences.

| Input | Approval targets | Missing runbooks |
|---|---|---|
| Catalog and policy assertions | None | None |
| Catalog and policy with inference | Billing and checkout | None |
| Catalog, policy and telemetry with inference | Billing, checkout, payments gateway and refund worker | Refund worker |

Equality explains the last row. Substituting the gateway for billing also supplies its
runbook. The refund worker depends on the gateway but has no identity link to it.
Dependency does not transfer ownership of a runbook.

## Open worlds and explicit evidence

An existential axiom requiring every service to have a runbook can hold in a model
with an unnamed runbook. An operational contract may require an explicit, retrievable
IRI in the publisher's own graph. Checking only after inference risks accepting a
runbook copied through an alias that the publisher omitted.

A data delivery test therefore checks the original graph. A policy test checks the
selected assertions plus consequences. Adding facts can fix a minimum count, break
a maximum count or introduce new targets. Conformance is not monotonic under graph
extension even when the inference rules are monotonic.

## An ontology as data

The [biomedical preset](http://localhost:3030/ui/datasets?demo=bio-demo) separates
its shapes in the named graph `https://bio.example/shapes`. The class label shape
targets OWL classes. It accepts an anonymous class expression or requires a label
of datatype `xsd:string`. Cell and Organ lack labels. The anonymous intersection
in the definition of CardiacDisorder passes the blank node alternative.

Adding string labels for Cell and Organ repairs that report without changing the
[subsumption proof](../reasoning/tableau-and-classification.md). Conversely, removing
the location chain weakens the classification while leaving the label check unchanged.

## Reproducible checks

An audit records the data commit, shape revision, input graphs, reasoning profile and
freshness of the derived graph. Sparkles reports materialization status separately
from validation. A stale closure can still represent an alias a publisher withdrew.

An [ad-hoc audit](../../reasoning/validation.md#choosing-a-validation-layer) can include
materialized facts. A write guard checks a candidate commit under its configured
contract. An audit with inferred targets gives no guarantee that the same inference
ran inside the guard. A protected branch can require independent checks of the
ontology and the shape report before publication.
