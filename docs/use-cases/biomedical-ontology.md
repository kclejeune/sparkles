---
description: Curate OWL 2 biomedical ontologies with consequence-based classification when an edit is classified, DL Query, unsatisfiability checks, and SHACL release gates.
---

# Biomedical ontology curation and release validation

When a curator adds or edits a logical definition in a disease or anatomy vocabulary, a
misplaced class silently drops conditions from clinical cohort queries and drug-safety
groupings. Sparkles runs a concurrent OWL 2 classifier, DL Query, SHACL metadata
validation, and ROBOT-compatible release chains over one versioned store, catching broken
axioms before a release ships.

## The problem

Managing an ontology in plain hierarchy tables, unreasoned RDF stores, or disconnected
file pipelines slows curation and lets subtle errors escape. Adding an existential
restriction or property chain reclassifies distant subclasses that asserted-only tables
never compute, while a disjointness violation makes downstream classes unsatisfiable yet
file pipelines catch it only in nightly builds. Logical consistency alone also misses
absent labels or definitions, and bouncing files between separate editors, reasoners, and
validators breaks single-commit branch traceability.

## The graph model

How does a curation edit move from logical classification to a checked ontology release?

```mermaid
flowchart TD
    edit["Ontology edit (.ofn or workbench)"] --> classify["OWL 2 classification (--strict)"]
    classify -->|"unsatisfiable class"| debug["Unsatisfiability proof and axiom fix"]
    classify -->|"no unsatisfiable classes"| shacl["SHACL metadata validation"]
    shacl -->|"conforms"| release["Merge gate and ROBOT release export"]
    shacl -->|"violations"| meta["Fix labels or annotations"]
    meta --> shacl
```

- **Anatomy and disorder classes:** named classes (such as `Heart`, `CardiacMuscleCell`,
  `CardiacDisorder`, and `Myocarditis`) live in RDF or OWL Functional Syntax alongside
  human-readable labels and curation annotations.
- **Logical axioms:** transitive `partOf` edges, a property chain composing `locatedIn`
  with `partOf`, class disjointness between cells and organs, and equivalence definitions
  encode domain semantics once in the ontology.
- **Kept OWL 2 classifications:** consequence-based classification across OWL 2 EL,
  Horn-SHIQ, and bounded disjunctive DL persists inferred hierarchies per commit for
  editors, DL Query, and Browse.
- **Release shapes and merge gates:** SHACL node shapes require every named `owl:Class` to
  carry metadata such as `rdfs:label`, paired with `chk:UnsatisfiableClassesCheck` on
  protected branches.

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

## Answers and workbench view

- **Automatic reclassification:** propagates `locatedIn` through `partOf` so `Myocarditis`
  reclassifies directly under `CardiacDisorder` without an asserted subclass edge.
- **Live DL Query:** evaluates Manchester class expressions such as
  `Disorder and (locatedIn some Heart)` against the kept taxonomy to retrieve both defined
  equivalents and inferred subclasses.
- **Unsatisfiability debugging:** catches disjointness errors when the edit is classified
  (or automatically after commit when enabled via `PUT /$/ontology/{ds}/auto`), tracing
  both the root conflict and every downstream disease class that inherits it if a curator
  also asserts `SubClassOf(:CardiacMuscleCell :Organ)`.
- **Combined release gating:** enforces zero unsatisfiable classes alongside SHACL label
  and annotation checks before a branch merges or exports a release artifact.

Ontology Workbench renders inferred parent edges beside asserted trees so curators inspect
hierarchy shifts, debug unsatisfiable classes, and review semantic diffs across commits in
one interface.

![Ontology Diff view in Workbench marking an inferred parent edge beside the asserted class tree](../images/ontology-diff.png)

## Limits

- **Completeness boundaries:** strict classification refuses incomplete runs with HTTP 422
  whenever an ontology exceeds covered tiers or budgets; partial mode returns proven
  subsumptions alongside open classes.
- **Branch classification scope:** local CLI classification targets a standalone file or
  `main`; session branches classify through the HTTP ontology endpoint, a gate suite, or
  Ontology Workbench.
- **Logical versus metadata checks:** OWL classification verifies satisfiability and
  subsumption only, so release pipelines must pair it with SHACL or ShEx validation for
  labels, annotations, and identifier rules.

## Local preview and guides

### Workbench demo

Start a local server (source builds require the optional UI build for `/ui/`):

```sh
sparkles serve
```

Open [http://localhost:3030/ui/datasets?demo=bio-demo](http://localhost:3030/ui/datasets?demo=bio-demo)
to launch the **Biomedical ontology** preset in **Load a demo dataset**. **Load demo
data** creates the `bio-demo` dataset with the heart disorder ontology and SHACL shape
graph, then offers three prefilled starter queries and a direct **Open the ontology
editor** link on `Myocarditis`:

- **The stated class hierarchy:** lists each class with the parents the ontology states,
  before any reasoning.
- **Why myocarditis is a cardiac disorder:** finds the part-of path from where a disorder
  is located to the heart.
- **Classes without a label:** returns the classes that the SHACL shape in this dataset
  reports.

### Related guides

- [OWL 2 classification](../reasoning/owl-classification.md#owl-2-classification) details
  EL, Horn-SHIQ, and disjunctive tiers, automatic post-commit classification, and kept
  results.
- [DL Query and ROBOT commands](../reasoning/owl-classification.md#dl-query-and-robot-commands)
  covers Manchester queries and in-process release chains.
- [Gate suite validation](../reasoning/validation.md#gate-suite-validation) documents
  unsatisfiability checks and SHACL merge gates.
- [Ontology editor](../visualization/ontology-workbench.md#ontology-editor) covers
  asserted versus inferred tree diffs and the Unsatisfiability debugger.
- [Ontology review](../visualization/ontology-workbench.md#ontology-review) covers
  semantic diffs across commits, axiom justifications, and refactoring previews.
