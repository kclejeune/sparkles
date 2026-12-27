---
description: A model of the biomedical ontology shows how satisfiability, subsumption and completion rules determine an inferred class hierarchy.
---

# Tableau reasoning and classification

The [biomedical preset](http://localhost:3030/ui/datasets?demo=bio-demo) asserts
myocarditis directly under disorder, yet its class definitions also entail that
myocarditis is a cardiac disorder. Classification discovers that relationship without a
single patient record.

## A model of the definitions

An interpretation assigns a set of individuals to each class and a set of ordered pairs
to each object property, and a model is any interpretation that satisfies every axiom. A
class is satisfiable when it has at least one member in some model, and class D subsumes
C when every model places every member of C inside D.

Five relevant axioms from the preset appear below in abbreviated description logic, where
the dot binds a property to its required filler class, intersection (`⊓`) requires both
conditions, and composition (`∘`) chains two successive edges.

```text
Myocarditis ⊑ Disorder
Myocarditis ⊑ ∃locatedIn.CardiacMuscleCell
CardiacMuscleCell ⊑ ∃partOf.Heart
locatedIn ∘ partOf ⊑ locatedIn
CardiacDisorder ≡ Disorder ⊓ ∃locatedIn.Heart
```

Take any individual in Myocarditis: its location includes a cardiac muscle cell, which is
part of some heart, and the property chain places the disorder inside that heart. Because
both halves of the equivalent class definition hold, CardiacDisorder subsumes Myocarditis.
Dropping the property chain admits a model where the disorder is located only in the cell,
so the subsumption no longer follows.

## A search for a counterexample

A tableau algorithm tests satisfiability by trying to build a finite representation of a
model. To decide `C ⊑ D` by refutation, the search creates one root node labeled `C ⊓ ¬D`,
because any model containing that node refutes the inclusion. The completion rules below
govern expansion for a core fragment of description logic.

| Condition at a node | Expansion |
|---|---|
| An intersection | Add both conjuncts at the node. |
| A union | Branch on the alternatives. |
| An existential restriction | Supply a successor satisfying the filler if no witness exists. |
| A universal restriction | Add its filler to every matching successor, including later ones. |
| A class and its complement | Close this branch on a clash. |

For the preset, denying membership in CardiacDisorder splits into two branches: denying
Disorder or ruling out every heart location. The first branch clashes with the stated
superclass and the second clashes with the location derived by the property chain, so
closing both branches rules out any counterexample.

Recursive restrictions can demand fresh successors indefinitely. Blocking halts expansion
once an earlier ancestor node already captures the same label configuration, with the
exact blocking conditions depending on whether the logic includes inverses and counting.

## Missing names and impossible classes

Under the open-world assumption, an existential witness can remain unnamed. OWL also makes
no unique-name assumption: if a service may have at most one owner yet carries two owner
IRIs, a model can interpret both IRIs as the same individual until an explicit inequality
rules out that merger.

The preset declares Cell and Organ disjoint, so any class defined beneath both must stay
empty in every model. The ontology itself remains consistent while that class stays
uninstantiated, but asserting even one individual in the unsatisfiable class leaves no
valid model and makes the entire ontology inconsistent.

## Classification results

A classifier orders named classes by subsumption, groups mutually subsuming names into
equivalence sets and strips redundant ancestor links from the direct hierarchy, so an
omitted direct link can still represent an inferred ancestor.

While the tableau frames the decision problem, Sparkles runs
[EL, Horn and bounded disjunctive tiers](../../reasoning/owl-classification.md#owl-2-classification)
with explicit coverage reports. Exhausting a budget differs from closing every branch,
and strict classification refuses an incomplete result.
