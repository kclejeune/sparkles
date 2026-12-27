---
description: A model of the biomedical ontology shows how satisfiability, subsumption and completion rules determine an inferred class hierarchy.
---

# Tableau reasoning and classification

The [biomedical preset](http://localhost:3030/ui/datasets?demo=bio-demo) lists
myocarditis under disorder. Its definitions also imply that myocarditis belongs under
cardiac disorder. Classification finds that relationship without a single patient record.

## A model of the definitions

An interpretation assigns a set of individuals to each class and a set of ordered pairs
to each object property. A model is an interpretation satisfying every axiom. A class is
satisfiable if it has at least one member in some model. Class D subsumes C if every
model places every C in D.

The preset uses the following axioms, written here in abbreviated description logic.
The dot binds a property to its required filler class. The intersection symbol requires
both conditions and the composition symbol joins two successive edges.

```text
Myocarditis ⊑ Disorder
Myocarditis ⊑ ∃locatedIn.CardiacMuscleCell
CardiacMuscleCell ⊑ ∃partOf.Heart
locatedIn ∘ partOf ⊑ locatedIn
CardiacDisorder ≡ Disorder ⊓ ∃locatedIn.Heart
```

Take any member of Myocarditis. Its location includes a cardiac muscle cell, which is
part of some heart. The property chain places the disorder in that heart. Both parts of
the equivalent class definition hold, so CardiacDisorder subsumes Myocarditis.
Dropping the chain admits a model where the only recorded location is the cell and the
conclusion fails.

## A search for a counterexample

A tableau tests whether a set of conditions can hold together by expanding a candidate
model. To test `C ⊑ D`, the search starts with one node labeled `C ⊓ ¬D`. A model for
that node would refute the inclusion. The following completion rules describe the
basic search for a fragment of description logic.

| Condition at a node | Expansion |
|---|---|
| An intersection | Add both conjuncts at the node. |
| A union | Branch on the alternatives. |
| An existential restriction | Supply a successor satisfying the filler if no witness exists. |
| A universal restriction | Add its filler to every matching successor, including later ones. |
| A class and its complement | Close this branch on a clash. |

For the preset, denying membership in CardiacDisorder requires either denying Disorder
or ruling out every heart location. The first branch clashes with the stated superclass.
The second clashes with the location derived by the chain. Closing both branches rules
out the counterexample.

Recursive restrictions can demand another successor at each step. Blocking stops an
expansion when a previous configuration already represents its continuation. The
conditions for safe blocking depend on the logic, especially inverses and counting.

## Missing names and impossible classes

Under the open-world assumption an existential witness can remain unnamed. OWL also
makes no unique-name assumption. If a service has at most one owner and two owner
IRIs, a model can interpret both names as one individual. An explicit inequality between
the owners rules out that solution.

The preset declares Cell and Organ disjoint. A class below both must be empty in every
model. The ontology can remain consistent until another axiom requires such a member.
Asserting an individual in that class makes the whole ontology inconsistent.

## Classification results

A classifier organizes named classes by subsumption, groups mutually subsuming names
and removes redundant parent links from the direct hierarchy. A missing direct link
can therefore coexist with an inferred ancestor.

The tableau is a model of the decision problem. Sparkles uses
[EL, Horn and bounded disjunctive tiers](../../reasoning/owl-classification.md#owl-2-classification)
with coverage reports. Exhausting a budget differs from closing a branch. Strict
classification refuses an incomplete result.
