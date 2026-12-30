---
description: Curate OWL 2 biomedical ontologies with tiered classification, Manchester DL Query, unsatisfiability proofs, and SHACL release gates.
---

# Biomedical ontologies

A single misplaced logical axiom in a disease or anatomy ontology silently drops conditions from clinical cohorts and drug-safety queries. Sparkles combines native [OWL 2](https://www.w3.org/TR/owl2-overview/) classification ([Inference, profiles, and proofs](../reasoning-and-proofs.md)), [SHACL](https://www.w3.org/TR/shacl/) metadata validation ([Validation with SHACL and ShEx](../validation-and-shapes.md)), and class-expression queries written in human-readable [OWL 2 Manchester Syntax](https://www.w3.org/TR/owl2-manchester-syntax/) (Manchester DL Query). It also runs [ROBOT](https://robot.obolibrary.org/)-compatible release chains, matching the [OBO Foundry](https://obofoundry.org/) automation tool, inside one versioned store.

## Problem and graph model

Flat hierarchy tables miss existential definitions, which require class members to link to at least one instance of another class, and property chains, which compose sequential relationships into one inferred edge. Offline file pipelines catch unsatisfiable classes (classes whose axioms contradict so no individual can belong to them) only in nightly continuous integration (CI) runs. Pure OWL reasoning still overlooks missing human labels or definitions, and bouncing files across separate tools breaks branch-level commit history.

```mermaid
flowchart TD
    edit["Ontology edit (.ofn or workbench)"] --> classify["OWL 2 classification<br/>(strict)"]
    classify -->|"unsatisfiable class"| debug["Minimal justification<br/>+ axiom fix"]
    classify -->|"clean"| shacl["SHACL metadata<br/>validation"]
    shacl -->|"conforms"| release["Protected merge gate<br/>+ ROBOT export"]
    shacl -->|"violations"| meta["Fix labels or<br/>annotations"]
    meta --> shacl
```

- **Anatomy and disorder axioms:** transitive `partOf`, a property chain linking `locatedIn` over `partOf`, disjoint cells and organs, and equivalence definitions live in RDF or [OWL 2 Functional-Style Syntax](https://www.w3.org/TR/owl2-syntax/).
- **Kept OWL 2 taxonomies:** tiered [OWL 2 EL](https://www.w3.org/TR/owl2-profiles/#OWL_2_EL) (a polynomial-time profile for large biomedical taxonomies), Horn-SHIQ (a Description Logic fragment adding inverse roles and cardinality constraints without arbitrary disjunction), and bounded Description Logic (DL) classification persist inferred hierarchies per commit for instant Workbench trees and DL queries.
- **Combined release gates:** SHACL shapes enforce required `rdfs:label` annotations alongside `chk:UnsatisfiableClassesCheck` and `chk:ConservativityCheck` on protected branches. `chk:ConservativityCheck` compares additions and removals of named-class subsumptions, unsatisfiable classes, and named individual types over existing names (excluding property hierarchies, property assertions, and anonymous expressions) rather than guaranteeing the absence of all unintended inferences.

```text
TransitiveObjectProperty(:partOf)
SubObjectPropertyOf(ObjectPropertyChain(:locatedIn :partOf) :locatedIn)
SubClassOf(:CardiacMuscleCell :Cell)
SubClassOf(:CardiacMuscleCell ObjectSomeValuesFrom(:partOf :Heart))
DisjointClasses(:Cell :Organ)
EquivalentClasses(:CardiacDisorder
  ObjectIntersectionOf(:Disorder ObjectSomeValuesFrom(:locatedIn :Heart)))
SubClassOf(:Myocarditis
  ObjectIntersectionOf(:Disorder
    ObjectSomeValuesFrom(:locatedIn :CardiacMuscleCell)))
```

## Classification, queries, and release workflow

On a running server, classify the ontology strictly, run Manchester DL queries, and inspect diffs across commits over HTTP:

```http
POST /api/v1/datasets/{ds}/ontology/classify
POST /api/v1/datasets/{ds}/ontology/dl-query
GET  /api/v1/datasets/{ds}/ontology/diff
PUT  /api/v1/datasets/{ds}/branches/{name}/gate
```

From the axioms above, classification infers `Myocarditis` as a subclass of `CardiacDisorder` without manual parent edges.

For release artifacts, chain ROBOT-compatible operations in memory without temporary files using `sparkles robot` or `sparkles graph ontology` (invoking [ELK](https://github.com/liveontologies/elk-reasoner)-style OWL 2 EL reasoning, then `relax` to add weaker subclass axioms while retaining the original equivalences, and `reduce` to prune redundant subclass links):

```sh
sparkles robot reason --reasoner ELK --input bio.owl relax reduce --output release.ofn
sparkles graph ontology reason --server http://localhost:3030 --dataset bio-demo \
  relax reduce -o release.ofn
```

The browser Ontology Workbench compares stated and inferred trees side by side and highlights minimal justifications for unsatisfiable classes.

![Ontology Diff view in Workbench marking an inferred parent edge beside the asserted class tree](../../images/ontology-diff.png)

## Tradeoffs and limits

- **Completeness boundaries:** strict classification returns HTTP 422 if an ontology exceeds covered DL tiers or budgets; partial mode returns proven subsumptions alongside unresolved classes.
- **Branch classification:** local CLI classification targets a file or `main`; session branches classify through HTTP, gate suites, or the Ontology Workbench.
- **Metadata enforcement:** OWL checks logical consistency under the open-world assumption (treating missing triples as unknown instead of false); always pair it with SHACL or ShEx gates for labels, identifiers, and required annotations.

## Demo preset and related guides

Open `/ui/datasets?demo=bio-demo` on a running server to seed `bio-demo` with the heart-disorder ontology, a `NamedClassLabelShape` SHACL graph, starter queries, and a direct link to `Myocarditis` in the ontology editor.

- [OWL 2 classification](../../features/owl-classification.md)
- [SHACL, ShEx, and write guards](../../features/validation-and-guards.md)
- [Ontology and schema workbench](../../features/ui-ontology-workbench.md)
- [OWL 2 EL benchmarks](../../benchmarks/owl-el.md)
