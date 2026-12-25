---
description: Curate OWL 2 biomedical ontologies with consequence-based classification on edit, DL Query, unsatisfiability checks, and SHACL release gates.
---

# Biomedical ontology curation and release validation

Biomedical vocabularies such as disease and anatomy ontologies rely on logical definitions so classes place themselves accurately across polyhierarchies. Sparkles runs a concurrent OWL 2 classifier, DL Query, SHACL validation, and ROBOT-compatible release commands over the same versioned store, catching broken axioms before a release ships.

## Failure modes in conventional stores

Managing an ontology in plain hierarchy tables, raw RDF stores without OWL reasoning, or disconnected file pipelines slows curation and lets subtle errors escape.

- **Missed reclassification:** adding an existential restriction or property chain can move distant subclasses that asserted-only tables never compute.
- **Late conflict discovery:** a subclass edit that violates disjointness makes downstream classes unsatisfiable, yet file pipelines catch it only in nightly builds.
- **Unchecked release metadata:** logical consistency alone misses absent labels, definitions, or required curation annotations.
- **Disconnected review tools:** moving files between an editor, standalone reasoner, and validation script breaks single-commit branch traceability.

## Classification on edit and pre-release gates

Sparkles maps RDF and `.ofn` files into structural OWL 2 axioms and classifies named classes across OWL 2 EL, Horn-SHIQ, and bounded disjunctive DL tiers. Kept classifications persist per commit for editors, DL Query, and Browse.

How does a curation edit move from logical classification to a checked ontology release?

```mermaid
flowchart LR
    edit["Ontology edit (.ofn or workbench)"] --> classify["OWL 2 classification (--strict)"]
    classify -->|"unsatisfiable class"| debug["Unsatisfiability proof and fix"]
    classify -->|"consistent"| shacl["SHACL metadata validation"]
    shacl -->|"conforms"| release["Merge gate and ROBOT release export"]
    shacl -->|"violations"| debug
```

Protected branches enforce both `chk:UnsatisfiableClassesCheck` and pinned SHACL shapes inside a gate suite before merging a release.

## Worked example

The following synthetic cardiology ontology uses a transitive `partOf` relation, a property chain (`locatedIn` composed with `partOf`), class disjointness, and an equivalence definition. Every command runs locally with `sparkles`.

### Classifying an ontology and running DL Query

Create `cardio.ofn`, load it into a local store, and classify it in strict mode while inspecting `Myocarditis`.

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

The command reports `CardiacDisorder` under `equivalents` and `Myocarditis` under `direct subclasses`.

### Catching unsatisfiable classes and metadata gaps

Simulate a curation mistake by asserting that `CardiacMuscleCell` is also a subclass of `Organ`, violating `DisjointClasses(:Cell :Organ)`, then classify the candidate file.

```sh
cp cardio.ofn cardio-candidate.ofn
sed -i 's/SubClassOf(:CardiacMuscleCell :Cell)/SubClassOf(:CardiacMuscleCell :Cell)\n  SubClassOf(:CardiacMuscleCell :Organ)/' cardio-candidate.ofn
sparkles ontology classify cardio-candidate.ofn --strict --format text
```

The classifier exits with status `1` and flags both the root conflict and the downstream disease class that inherited it:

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

## Release pipelines and operational limits

Ontology Workbench displays inferred parent edges beside asserted trees so curators spot hierarchy shifts before opening a release pull request.

![Ontology Diff view in Workbench marking an inferred parent edge beside the asserted class tree](../images/ontology-diff.png)

- **Automatic classification and diffs:** `PUT /$/ontology/{ds}/auto` schedules debounced classification after commits, while the Review tab runs semantic diffs between retained commits and shows unsatisfiability proofs.
- **ROBOT-compatible release exports:** `sparkles ontology reason` chains relax, materialize, and reduce steps in-process (`--write-back`) and writes OWL, OBO, functional-syntax, or JSON artifacts.
- **Completeness boundaries:** strict mode (`--strict`) refuses incomplete classifications with HTTP 422 `classification-incomplete`; partial mode (`--partial`) returns proven subsumptions with open classes and exits with status 2.
- **Branch classification scope:** local `sparkles ontology classify` checks a file or main head; classify session branches through the HTTP endpoint, a gate suite, or Ontology Workbench.

## Related guides

- [OWL 2 classification](../reasoning/owl-classification.md#owl-2-classification) details EL, Horn-SHIQ, and disjunctive tiers, strict mode, and kept classifications.
- [DL Query and ROBOT commands](../reasoning/owl-classification.md#dl-query-and-robot-commands) covers Manchester queries and in-process release chains.
- [Gate suite validation](../reasoning/validation.md#gate-suite-validation) documents `chk:UnsatisfiableClassesCheck` and SHACL merge gates.
- [Ontology editor](../visualization/ontology-workbench.md#ontology-editor) shows asserted versus inferred tree diffs and the unsatisfiability debugger.
- [Ontology review](../visualization/ontology-workbench.md#ontology-review) covers semantic diffs across commits and refactoring previews.
