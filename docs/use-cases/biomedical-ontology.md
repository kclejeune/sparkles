---
description: Curate OWL 2 biomedical ontologies with consequence-based classification, DL Query, unsatisfiability checks and SHACL release gates.
---

# Biomedical ontology curation and release validation

A misplaced logical axiom in a disease or anatomy ontology silently drops conditions from
clinical cohorts and drug-safety queries. Sparkles combines OWL 2 classification, DL
Query, SHACL metadata validation and ROBOT-compatible release chains in one versioned
store.

## Problem

Plain hierarchy tables miss existential restrictions and property chains, while
disconnected file pipelines catch unsatisfiable classes only in nightly builds. Logical
consistency still misses absent labels or definitions, and shuffling files across tools
breaks single-commit branch traceability.

## Graph model

Every ontology edit runs classification and metadata checks before a protected merge or
release export proceeds.

```mermaid
flowchart TD
    edit["Ontology edit (.ofn or workbench)"] --> classify["OWL 2 classification (--strict)"]
    classify -->|"unsatisfiable class"| debug["Unsatisfiability proof and axiom fix"]
    classify -->|"no unsatisfiable classes"| shacl["SHACL metadata validation"]
    shacl -->|"conforms"| release["Merge gate and ROBOT release export"]
    shacl -->|"violations"| meta["Fix labels or annotations"]
    meta --> shacl
```

- **Anatomy and disorder axioms:** transitive `partOf`, a `locatedIn`/`partOf` property
  chain, disjoint cells and organs, and equivalence definitions live in RDF or OWL
  Functional Syntax.
- **Kept OWL 2 classifications:** OWL 2 EL, Horn-SHIQ and bounded disjunctive DL persist
  inferred hierarchies per commit for editors, DL Query and Browse.
- **Release gates:** SHACL shapes require metadata such as `rdfs:label`, paired with
  `chk:UnsatisfiableClassesCheck` on protected branches.

```text
TransitiveObjectProperty(:partOf)
SubObjectPropertyOf(ObjectPropertyChain(:locatedIn :partOf) :locatedIn)
SubClassOf(:CardiacMuscleCell :Cell)
SubClassOf(:CardiacMuscleCell ObjectSomeValuesFrom(:partOf :Heart))
DisjointClasses(:Cell :Organ)
EquivalentClasses(:CardiacDisorder
  ObjectIntersectionOf(:Disorder ObjectSomeValuesFrom(:locatedIn :Heart)))
SubClassOf(:Myocarditis
  ObjectIntersectionOf(:Disorder ObjectSomeValuesFrom(:locatedIn :CardiacMuscleCell)))
```

## Queries and workbench

- **Reclassification and DL Query:** `Myocarditis` infers under `CardiacDisorder`, and
  Manchester expressions query the kept taxonomy directly.
- **Unsatisfiability debugging:** catches disjointness clashes (on classify or post-commit
  via `PUT /$/ontology/{ds}/auto`) and separates root conflicts from inheriting classes.
- **Semantic diffs:** Ontology Workbench compares asserted and inferred trees alongside
  commit-pinned diffs.

![Ontology Diff view in Workbench marking an inferred parent edge beside the asserted class tree](../images/ontology-diff.png)

## Status and limits

- **Completeness bounds:** strict mode returns HTTP `422` when an ontology exceeds
  covered DL tiers or budgets; partial mode returns proven subsumptions and open classes.
- **Branch scope:** local CLI classification targets a file or `main`; session branches
  classify through HTTP, gate suites or Workbench.
- **Metadata checks:** OWL checks logic only; pair it with SHACL or ShEx for labels and
  identifier rules.

## Demo and guides

Start a server with UI assets, then open
[http://localhost:3030/ui/datasets?demo=bio-demo](http://localhost:3030/ui/datasets?demo=bio-demo)
to load `bio-demo`. It provides the heart disorder ontology, SHACL shape graph, starter
queries (stated hierarchy, `Myocarditis` path, missing labels) and a link straight to
`Myocarditis` in the ontology editor.

```sh
sparkles serve
```

- [OWL 2 classification](../reasoning/owl-classification.md#owl-2-classification)
- [DL Query and ROBOT commands](../reasoning/owl-classification.md#dl-query-and-robot-commands)
- [Gate suite validation](../reasoning/validation.md#gate-suite-validation)
- [Ontology editor](../visualization/ontology-workbench.md#ontology-editor)
- [Ontology review](../visualization/ontology-workbench.md#ontology-review)
