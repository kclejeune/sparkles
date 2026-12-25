---
description: Curate OWL 2 biomedical ontologies with consequence-based classification on edit, DL Query, unsatisfiability checks, and SHACL release gates.
---

# Biomedical ontology curation and release validation

When a curator adds or edits a logical definition in a disease or anatomy vocabulary, a misplaced class silently drops conditions from clinical cohort queries and drug-safety groupings. Sparkles runs a concurrent OWL 2 classifier, DL Query, SHACL metadata validation, and ROBOT-compatible release chains over one versioned store, catching broken axioms before a release ships.

## Classification gaps in unreasoned stores

Managing an ontology in plain hierarchy tables, unreasoned RDF stores, or disconnected file pipelines slows curation and lets subtle errors escape.

- **Missed reclassification:** adding an existential restriction or property chain can move distant subclasses that asserted-only tables never compute.
- **Late conflict discovery:** a subclass edit that violates disjointness makes downstream classes unsatisfiable, yet file pipelines catch it only in nightly builds.
- **Unchecked release metadata:** logical consistency alone misses absent labels, definitions, or required curation annotations.
- **Disconnected review tools:** moving files between an editor, standalone reasoner, and validation script breaks single-commit branch traceability.

## OWL 2 classification and release gates

Sparkles maps RDF and `.ofn` files into structural OWL 2 axioms and classifies named classes across three consequence-based tiers: OWL 2 EL, Horn-SHIQ (a fragment without disjunction that adds inverse roles, universal restrictions, and functional roles), and bounded disjunctive DL. Kept classifications persist per commit for editors, DL Query, and Browse.

How does a curation edit move from logical classification to a checked ontology release?

```mermaid
flowchart LR
    edit["Ontology edit (.ofn or workbench)"] --> classify["OWL 2 classification (--strict)"]
    classify -->|"unsatisfiable class"| debug["Unsatisfiability proof and axiom fix"]
    classify -->|"no unsatisfiable classes"| shacl["SHACL metadata validation"]
    shacl -->|"conforms"| release["Merge gate and ROBOT release export"]
    shacl -->|"violations"| meta["Fix labels or annotations"]
    meta --> shacl
```

Protected branches enforce both `chk:UnsatisfiableClassesCheck` and pinned SHACL shapes inside a gate suite before merging a release. Ontology Workbench also renders inferred parent edges beside asserted trees so curators inspect hierarchy shifts and run the Unsatisfiability debugger directly in the editor, while the Review tab handles semantic diffs across commits and axiom justifications.

![Ontology Diff view in Workbench marking an inferred parent edge beside the asserted class tree](../images/ontology-diff.png)

## Worked example

The following synthetic cardiology ontology uses a transitive `partOf` relation, a property chain (`locatedIn` composed with `partOf`), class disjointness, and an equivalence definition. Every command runs locally with `sparkles`.

### Classifying axioms and running DL Query

Create `cardio.ofn`, load it into a local store, and classify it in strict mode while inspecting Myocarditis.

```sh
cat > cardio.ofn <<'EOF'
Prefix(:=<https://bio.example/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Prefix(rdfs:=<http://www.w3.org/2000/01/rdf-schema#>)

Ontology(<https://bio.example/cardio>
  Declaration(Class(:Cell))
  Declaration(Class(:Organ))
  Declaration(Class(:Heart))
  Declaration(Class(:CardiacMuscleCell))
  Declaration(Class(:Disorder))
  Declaration(Class(:CardiacDisorder))
  Declaration(Class(:Myocarditis))
  Declaration(ObjectProperty(:partOf))
  Declaration(ObjectProperty(:locatedIn))

  AnnotationAssertion(rdfs:label :Myocarditis "myocarditis")
  AnnotationAssertion(rdfs:label :CardiacDisorder "cardiac disorder")

  TransitiveObjectProperty(:partOf)
  SubObjectPropertyOf(ObjectPropertyChain(:locatedIn :partOf) :locatedIn)

  SubClassOf(:Heart :Organ)
  SubClassOf(:CardiacMuscleCell :Cell)
  SubClassOf(:CardiacMuscleCell ObjectSomeValuesFrom(:partOf :Heart))
  DisjointClasses(:Cell :Organ)

  EquivalentClasses(:CardiacDisorder ObjectIntersectionOf(:Disorder ObjectSomeValuesFrom(:locatedIn :Heart)))
  SubClassOf(:Myocarditis ObjectIntersectionOf(:Disorder ObjectSomeValuesFrom(:locatedIn :CardiacMuscleCell)))
)
EOF

sparkles load --create --loc ./bio cardio.ofn
sparkles ontology classify --loc ./bio --strict \
  --about https://bio.example/Myocarditis --format text
```

Although Myocarditis is never asserted under CardiacDisorder, the property chain propagates `locatedIn` from CardiacMuscleCell to Heart and places Myocarditis directly under CardiacDisorder (timing line shortened):

```text
consistent: 7 classes in 9 nodes, 0 unsatisfiable
class https://bio.example/Myocarditis
  equivalent   https://bio.example/Myocarditis
  parents      https://bio.example/CardiacDisorder
  children
  superclasses http://www.w3.org/2002/07/owl#Thing https://bio.example/CardiacDisorder https://bio.example/Disorder
```

Run a Manchester syntax DL Query to verify that the class expression retrieves both the defined class and its inferred subclass.

```sh
sparkles ontology dl-query "Disorder and (locatedIn some Heart)" --loc ./bio
```

The command reports CardiacDisorder under `equivalents` and Myocarditis under `direct subclasses`.

### Catching unsatisfiable classes and missing labels

Simulate a curation mistake by adding `SubClassOf(:CardiacMuscleCell :Organ)` to a candidate copy, violating `DisjointClasses(:Cell :Organ)`, then classify the candidate file.

```sh
awk '/SubClassOf\(:CardiacMuscleCell :Cell\)/ { print; print "  SubClassOf(:CardiacMuscleCell :Organ)"; next } 1' \
  cardio.ofn > cardio-candidate.ofn
sparkles ontology classify cardio-candidate.ofn --strict --format text
```

The classifier exits with status 1 and flags both the root conflict and the downstream disease class that inherited it:

```text
consistent: 7 classes in 7 nodes, 2 unsatisfiable
  unsatisfiable https://bio.example/CardiacMuscleCell
  unsatisfiable https://bio.example/Myocarditis
```

Next, validate release metadata with a SHACL shape requiring every named `owl:Class` to carry at least one `rdfs:label` while allowing unnamed blank-node class expressions.

```sh
cat > release-shapes.ttl <<'EOF'
@prefix : <https://bio.example/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .

:NamedClassLabelShape a sh:NodeShape ;
  sh:targetClass owl:Class ;
  sh:or (
    [ sh:nodeKind sh:BlankNode ]
    [ sh:property [ sh:path rdfs:label ; sh:minCount 1 ; sh:datatype xsd:string ] ]
  ) .
EOF

sparkles shacl validate --loc ./bio --shapes release-shapes.ttl --format text
```

The validator exits with status 1 and reports the five named classes missing `rdfs:label` (Cell, Organ, Heart, CardiacMuscleCell, and Disorder), while Myocarditis and CardiacDisorder pass.

## Limits

- **Completeness boundaries:** strict mode (`--strict`) refuses incomplete classifications with HTTP 422 `classification-incomplete` whenever an ontology exceeds covered tiers or budgets; partial mode (`--partial`) returns proven subsumptions alongside open classes and exits with status 2.
- **Branch classification scope:** local `sparkles ontology classify` checks a standalone file or a database's main head; classify session branches through the HTTP ontology classification endpoint, a gate suite, or Ontology Workbench.
- **Logical versus metadata checks:** OWL classification verifies satisfiability and subsumption only, so release pipelines must pair it with SHACL or ShEx validation for labels, annotations, and identifier rules.

## Related guides

- [OWL 2 classification](../reasoning/owl-classification.md#owl-2-classification) details EL, Horn-SHIQ, and disjunctive tiers, automatic post-commit classification (`PUT /$/ontology/{ds}/auto`), and kept results.
- [DL Query and ROBOT commands](../reasoning/owl-classification.md#dl-query-and-robot-commands) covers Manchester queries and in-process `sparkles ontology reason` release chains (`--write-back`).
- [Gate suite validation](../reasoning/validation.md#gate-suite-validation) documents `chk:UnsatisfiableClassesCheck` and SHACL merge gates.
- [Ontology editor](../visualization/ontology-workbench.md#ontology-editor) covers asserted versus inferred tree diffs and the Unsatisfiability debugger.
- [Ontology review](../visualization/ontology-workbench.md#ontology-review) covers semantic diffs across commits, axiom justifications, and refactoring previews.
