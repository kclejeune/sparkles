---
description: Structural validation checks a graph against a contract, from one missing runbook to the labels required on a biomedical ontology.
---

# Structural validation with SHACL and ShEx

The refund worker has an owner and a dependency, yet the service catalog still lacks the
runbook an operator needs during an incident. Structural validation checks a specific
graph against a contract and pinpoints every record that fails.

## Two contracts

The [operations graph](../rdf-graphs.md#named-graphs-and-the-operations-dataset)
contains four services. A contract requiring one runbook IRI per service rejects the
refund worker, whereas a check targeting only subjects that already carry a runbook would
miss the omission.

The [biomedical preset](http://localhost:3030/ui/datasets?demo=bio-demo) has a different
unit of review: each named OWL class needs a string label, so the ontology can infer that
myocarditis belongs under cardiac disorder even while two class names remain unlabeled.

## Chapter sections

1. [SHACL shapes and constraints](shacl-shapes-and-constraints.md) follows the
   refund worker from target selection to a validation report.
2. [ShEx and schema design](shex-and-schema-design.md) matches the same neighborhood
   against a grammar and examines the state a streaming validator needs.
3. [Reasoning and validation](combining-reasoning-and-validation.md) compares reports
   before and after inference and separates a source defect from a policy violation.

The [validation guide](../../reasoning/validation.md) lists the report formats, write
guards and protected branch checks available in Sparkles.
