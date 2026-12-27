---
description: A change in the facts visible to a validator can add targets, satisfy a requirement or expose a new violation.
---

# Reasoning and validation

The refund worker requires human approval under the operations policy, yet a shape
targeting that approval class misses it when the validator reads only the asserted
catalog. What a validation report catches depends on which facts and inferences are
visible to the validator.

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

Equality explains the third row: `owl:sameAs` pulls the payments gateway into the approval
class and simultaneously copies billing's runbook onto it, so the gateway passes. The
refund worker depends on the gateway without sharing its identity, so it acquires the
approval requirement without inheriting a runbook and fails the shape.

## Open worlds and explicit evidence

An OWL existential axiom requiring every service to have a runbook holds in any model
that supplies each service with a runbook successor, even an unnamed one, whereas an
operational contract demands an explicit, retrievable IRI in the publisher's own graph. Validating only after inference can also mask an
omission by accepting a runbook copied across an alias.

Teams therefore separate data delivery checks over the asserted graph from policy checks
over assertions plus consequences. Adding triples can satisfy a minimum count, break a
maximum count or activate a new target that then fails, so structural conformance is
non-monotonic under graph extension even when the inference rules themselves are
monotonic.

## An ontology as data

The [biomedical preset](http://localhost:3030/ui/datasets?demo=bio-demo) isolates its
validation rules in the named graph `https://bio.example/shapes`. Its class label shape
targets OWL classes, accepting either an anonymous class expression or an explicit
`xsd:string` label. Cell and Organ fail because both lack labels, while the anonymous
intersection defining CardiacDisorder satisfies the blank node alternative.

Adding string labels to Cell and Organ clears that validation report without altering the
[subsumption proof](../reasoning/tableau-and-classification.md). Conversely, removing the
location property chain weakens OWL classification while leaving the structural label
check green.

## Reproducible checks

A reproducible audit records the data commit, shape revision, input graphs, reasoning
profile and freshness of the derived graph. Because Sparkles reports materialization
freshness separately from validation, an audit can detect when a stale closure still
reflects a withdrawn alias.

An [ad-hoc audit](../../reasoning/validation.md#choosing-a-validation-layer) can read
materialized inferences, whereas a write guard checks each candidate commit against its
configured contract without assuming that the same reasoning ran inside the guard. A
protected branch can therefore require independent ontology classification and shape
validation checks before publication.
