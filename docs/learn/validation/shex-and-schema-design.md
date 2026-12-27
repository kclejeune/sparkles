---
description: ShEx assigns triples to constraints in a neighborhood and uses shape maps to choose the records under review.
---

# ShEx and schema design

A service record has one owner, one runbook and any number of dependencies. Shape
Expressions (ShEx) treats this record as a grammar over an unordered neighborhood.
Validation asks whether the available triples can fill the roles in that grammar.

## A schema and a shape map

The following compact ShEx schema accepts IRI values for all three fields. The
predicate and value constraint form a triple constraint. An unmarked constraint
requires one occurrence. The star permits zero or more.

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

Checkout supplies one owner edge, one runbook edge and two dependencies. Billing and
the status page also match. The refund worker lacks the required runbook. An open
shape permits the unrelated label and type predicates. Adding a second owner fails
because the shape constrains that predicate to one occurrence.

## Composition and ambiguity

The semicolon forms an EachOf expression. The matching triples must partition into
disjoint sets, one for each constituent expression. A OneOf expression uses a vertical
bar to select an alternative. The [ShEx semantics](https://shex.io/shex-semantics/)
defines this partition over sets, so file order has no effect.

Suppose a service needs two different contacts. One must be the payments team and
the other can be any IRI.

```shex
PREFIX ops: <https://ops.example/>

ops:Escalation {
    ops:contact IRI ;
    ops:contact [ ops:team-payments ]
}
```

A single payments contact satisfies either constraint in isolation. It cannot occupy
both parts of a partition. With payments and commerce contacts, assigning payments to
the first constraint leaves no match for the second. A validator must find the other
assignment before reporting failure.

At the shape level, conjunction checks two shapes against the same node. A shape
reference can require an owner to satisfy a team shape in turn. Recursion arises
when the team points back to managed services. Sparkles uses a fixed-point computation
for recursive typing and restricts cycles through negation.

## Streaming limits

For the first shape, a reader receiving all outgoing triples of each subject together
can count occurrences and inspect node kinds as the triples arrive. A second owner
proves failure immediately. Absence of a runbook becomes certain only at the end of
the subject's group.

An unsorted feed may revisit the subject later. Inverse constraints require incoming
edges, and a reference may depend on another subject whose group has already passed.
Such checks require retained state, an index or another pass. Streaming the input
alone gives no bound on the state needed for arbitrary ShEx schemas.

## Contract choice

SHACL property shapes inspect the value set for a path independently. Two such checks
can succeed using the same value. The contact example makes the partition requirement
in ShEx useful. SHACL targets and constraint components suit a report organized by
field. ShEx shape maps let the caller vary the population while keeping the grammar
fixed. Sparkles supports [both as write guards](../../reasoning/validation.md#write-time-validation).
