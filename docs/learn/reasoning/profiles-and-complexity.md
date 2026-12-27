---
description: RDFS and the OWL 2 profiles support different deductions and give different worst-case bounds for consistency and query answering.
---

# Reasoning profiles and complexity

The ledger is a PII store, and every PII store holds sensitive data, so a single subclass
rule classifies the ledger. Deciding whether a service several hops away requires human
approval also demands a rule that traverses the dependency chain.

## Expressing the policy

RDF Schema (RDFS) propagates types up a class hierarchy and edges up a property hierarchy.
A domain declaration infers a type for each edge's subject, and a range declaration does
the same for its object.

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
ops:PiiStore rdfs:subClassOf ops:SensitiveStore .
ops:dependsOn rdfs:domain ops:Service .
ops:ledger-db a ops:PiiStore .
ops:monitor ops:dependsOn ops:ledger-db .
```

Because RDFS treats a domain as an inference rule instead of a validation constraint, it
silently entails that `ops:monitor` is a service even if the author meant to restrict
callers. A [shape](../ontologies-and-reasoning.md#open-world-reasoning-and-closed-world-validation)
can verify explicit types before inference runs. RDFS alone also lacks any construct for
chaining two successive dependency edges into a transitive edge.

## Direction of an inclusion

In description logic, a class denotes a set of individuals and an object property denotes
a binary relation. The existential expression `∃dependsOn.SensitiveStore` denotes the set
of entities with at least one dependency in the sensitive class, and placing it on the
left or right side of an inclusion changes what the reasoner must do.

- Placing the existential on the left (`∃dependsOn.SensitiveStore ⊑ RequiresHumanApproval`)
  recognizes a service from a known dependency edge, which OWL 2 RL evaluates directly as
  a rule.
- Placing it on the right requires a witness for every member of the approval class.
  OWL 2 EL supports those existential class definitions, allowing a model to posit an
  unnamed witness even when the graph holds no matching edge.
- OWL 2 QL restricts inclusions so conjunctive queries can rewrite directly against
  asserted triples, which places transitive dependency properties outside the profile.
- OWL 2 DL admits richer combinations such as disjunction and qualified cardinality
  restrictions, subject to global syntactic limits that forbid using a transitive property
  inside a maximum cardinality restriction.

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

PTIME bounds deterministic time by a polynomial, NLogSpace bounds nondeterministic
working space by a logarithm, and N2EXPTIME allows nondeterministic time double
exponential in the input size. These asymptotic classes bound worst-case growth and do not
predict elapsed wall-clock time on a specific ontology.

Data complexity instead holds the query and schema fixed while the assertions grow. Under
that measure, conjunctive query answering in OWL 2 QL lies in AC⁰, the class computed by
polynomial-size, constant-depth circuits with unbounded fan-in. Allowing the query itself
to grow makes query complexity NP-complete even in QL, so a fixed lookup and a large join
test different scaling regimes.

## Coverage in Sparkles

Sparkles separates [rule materialization](../../reasoning/README.md#choosing-a-reasoning-mode)
from [ontology classification](../../reasoning/owl-classification.md#owl-2-classification)
and reports the coverage achieved for each input and budget. Because an incomplete run
leaves omitted subclass links undecided, any release gate that relies on a link's absence
requires complete coverage.
