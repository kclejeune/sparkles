---
description: RDFS and the OWL 2 profiles support different deductions and give different worst-case bounds for consistency and query answering.
---

# Reasoning profiles and complexity

The ledger is a PII store, and every PII store holds sensitive data. A subclass rule
suffices to classify the ledger. Deciding whether a service several hops away needs
approval also requires a rule about the dependency chain.

## Expressing the policy

RDF Schema (RDFS) propagates types up a class hierarchy and statements up a property
hierarchy. A domain declaration infers a type for the subject of an edge. A range
declaration does the same for the object.

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
ops:PiiStore rdfs:subClassOf ops:SensitiveStore .
ops:dependsOn rdfs:domain ops:Service .
ops:ledger-db a ops:PiiStore .
ops:monitor ops:dependsOn ops:ledger-db .
```

RDFS entails that the monitor is a service, even if the publisher intended the domain
as a constraint on callers. A [shape](../ontologies-and-reasoning.md#open-world-reasoning-and-closed-world-validation)
can check the explicit types before that inference. RDFS alone supplies no rule
for inferring a dependency from two successive edges of this predicate.

## Direction of an inclusion

In description logic, a class denotes a set and an object property a binary relation.
The expression `∃dependsOn.SensitiveStore` denotes the set of things with at least one
dependency in the sensitive class. The position of this expression changes the work.

- The inclusion `∃dependsOn.SensitiveStore ⊑ RequiresHumanApproval` recognizes a service
  from a known dependency. OWL 2 RL supports this direction as a rule.
- The converse requires a witness for every member of the approval class. OWL 2 EL
  supports such existential requirements in class definitions. A model can supply an
  unnamed witness even when the data contains no corresponding edge.
- OWL 2 QL restricts inclusions so a query can be rewritten against assertions. A
  transitive dependency property falls outside that language.
- OWL 2 DL admits richer combinations including disjunction and qualified cardinalities.
  Its global restrictions still apply. For example, a transitive property cannot serve
  as the property in a maximum cardinality restriction.

The profiles overlap. The transitive rule in the
[operations policy](../ontologies-and-reasoning.md#derived-facts-and-proofs) and the
existential definitions in the biomedical ontology call for different reasoning tasks.

## A bound needs a problem

For ontology consistency, combined complexity lets the axioms and assertions grow
together. The [W3C complexity table](https://www.w3.org/TR/owl2-profiles/#Computational_Properties)
gives these worst-case bounds under the profile restrictions.

| Language | Combined complexity of consistency | Example source of work |
|---|---|---|
| OWL 2 QL | NLogSpace-complete | Following inclusions to a conflict |
| OWL 2 EL | PTIME-complete | Propagating existential and class constraints |
| OWL 2 RL | PTIME-complete | Closing rules over named facts |
| OWL 2 DL under direct semantics | N2EXPTIME-complete | Considering alternative models under interacting restrictions |

PTIME bounds deterministic time by a polynomial. NLogSpace bounds nondeterministic
working space by a logarithm. N2EXPTIME allows nondeterministic time double exponential
in the input size. These bounds give no elapsed time for a particular ontology.

Data complexity holds the query and schema fixed. Conjunctive query answering in QL
then lies in AC⁰, the class computed by polynomial-size, constant-depth circuits with
unbounded fan-in. Allowing the query to grow makes query complexity NP-complete even
in QL. A large join and a fixed lookup test different claims.

## Coverage in Sparkles

Sparkles separates [rule materialization](../../reasoning/README.md#choosing-a-reasoning-mode)
from [ontology classification](../../reasoning/owl-classification.md#owl-2-classification).
The classifier reports coverage for its input and budget. A missing subclass in an
incomplete result leaves the relationship undecided. A release check that depends on
its absence needs complete coverage.
