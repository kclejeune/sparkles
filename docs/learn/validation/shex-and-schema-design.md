---
description: ShEx assigns triples to constraints in a neighborhood and uses shape maps to choose the records under review.
---

# ShEx and schema design

A service record has one owner, one runbook and any number of dependencies. Shape
Expressions (ShEx) treats this record as a grammar over an unordered neighborhood.
Validation asks whether the available triples can fill the roles in that grammar.

## A schema and a shape map

The compact ShEx schema below accepts IRI values for all three fields. Each predicate and
value constraint forms a triple constraint, where an unmarked constraint requires exactly
one match and a star permits zero or more.

```shex
PREFIX ops: <https://ops.example/>

ops:ServiceRecord {
    ops:owner IRI ;
    ops:runbook IRI ;
    ops:dependsOn IRI*
}
```

A shape map pairs focus nodes with shape labels. The following selector uses the
prefix declared by the schema to check the explicitly typed services in the
[lesson graph](../rdf-graphs.md#named-graphs-and-the-operations-dataset).

```text
{FOCUS a ops:Service}@ops:ServiceRecord
```

Checkout supplies one owner, one runbook and two dependencies, so it conforms along with
billing and the status page, while the refund worker fails for lack of a runbook. Because
the shape is open, unrelated label and type predicates are ignored, whereas adding a
second owner fails the single-occurrence constraint on `ops:owner`.

## Composition and ambiguity

A semicolon joins constraints into an `EachOf` expression, requiring the matching triples
to partition into disjoint sets with one subset per constituent constraint, while a
vertical bar forms a `OneOf` alternative. Because the
[ShEx semantics](https://shex.io/shex-semantics/) defines that partition over sets,
statement order in a file has no effect.

Suppose an escalation record requires two distinct contacts: one must be the payments team
and the other can be any IRI.

```shex
PREFIX ops: <https://ops.example/>

ops:Escalation {
    ops:contact IRI ;
    ops:contact [ ops:team-payments ]
}
```

A single payments contact satisfies either constraint alone, yet it cannot occupy both
parts of a disjoint partition. When both payments and commerce contacts are present,
greedily assigning payments to the broad `IRI` slot leaves no match for the second slot,
so the validator must backtrack to the valid assignment before reporting failure.

At the shape level, conjunction requires one node to satisfy two shapes together, and a
shape reference can require an owner to satisfy a team shape in turn. When that team shape
points back to managed services, validation becomes recursive; Sparkles evaluates
recursive typing with a fixed-point computation and restricts cycles through negation.

## Streaming limits

For the service record shape, a stream that groups all outgoing triples by subject can
count occurrences and test node kinds in one pass. A second owner proves failure
immediately, while a missing runbook becomes certain at the end of the subject's group.

Once input arrives unsorted, or a schema adds inverse constraints or references to another
subject whose group has already passed, validation requires retained state, an index or
another pass. Streaming alone therefore places no fixed memory bound on arbitrary ShEx
schemas.

## Contract choice

SHACL property shapes evaluate each path's value set independently, allowing two checks to
pass on the same value, whereas ShEx's partition rule enforces distinct triples for cases
like the escalation contacts. SHACL targets and constraint components fit field-level
validation reports, while ShEx shape maps let callers vary the target population against a
fixed grammar. Sparkles supports [both as write guards](../../reasoning/validation.md#write-time-validation).
