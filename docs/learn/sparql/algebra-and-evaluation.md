---
description: Solution mappings explain duplicate rows, optional matches, expression errors and the difference between two forms of negation in SPARQL.
---

# SPARQL algebra and evaluation

Checkout has two labels and two direct dependencies. A query for its labels and
dependencies returns four rows. Projecting away the label still leaves four rows, even
though the [RDF graph](../rdf-graphs.md#named-graphs-and-the-operations-dataset) contains
each edge once.

## Basic graph patterns and joins

A solution mapping is a partial function from variables to RDF terms. An unbound variable
lies outside its domain. Two mappings are compatible when they agree on every variable
they both bind. A join emits the union of each compatible pair.

```sparql
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
SELECT ?label ?dep WHERE {
  ops:checkout rdfs:label ?label ;
               ops:dependsOn ?dep .
}
ORDER BY ?dep ?label
```

The two triple patterns form a basic graph pattern, or BGP. Each label binding is
compatible with each dependency binding because their variable domains are disjoint.

| Label language | Billing rows | Cache rows |
|---|---|---|
| English | 1 | 1 |
| French | 1 | 1 |

SPARQL keeps a multiset of solutions. Within a join, multiplicities multiply for each
pair and add when several pairs produce the same mapping. Projection onto the dependency
variable adds the two language contributions. Selecting distinct dependencies reduces
each multiplicity to one. Adding a shared variable instead constrains which pairs join.

## Optional bindings

An optional pattern acts as a left outer join. For each service, a matching runbook
extends the mapping. A service without a match survives with the original bindings.

```sparql
PREFIX ops: <https://ops.example/>
SELECT ?service ?book WHERE {
  ?service a ops:Service .
  OPTIONAL {
    ?service ops:runbook ?book .
    FILTER(CONTAINS(STR(?book), "billing"))
  }
}
ORDER BY ?service
```

All four services survive. Only billing binds the second column. Moving the filter after
the optional group tests every resulting row. Checkout and the status page fail the
string test. The refund worker has no book, so evaluating the expression raises an error.
The outer filter retains only billing.

## Effective boolean value

A filter accepts a mapping when its expression has effective boolean value true.
False, numeric zero, numeric NaN and an empty string evaluate to false. An unbound
variable used as a value raises an expression error. Applying the boolean test directly
to an IRI also raises an error.

Logical operators have three possible outcomes. A decisive operand can determine the
answer even if the other operand raises an error.

| Left operand | Conjunction with an error | Disjunction with an error |
|---|---|---|
| True | Error | True |
| False | False | Error |
| Error | Error | Error |

For example, the expression `!BOUND(?book) || isIRI(?book)` accepts a missing book or
an IRI. A later join may still bind a missing variable because the earlier mapping
places no restriction on it.

## Two forms of negation

A correlated absence test substitutes the current service into the inner pattern.

```sparql
PREFIX ops: <https://ops.example/>
SELECT ?service WHERE {
  ?service a ops:Service .
  FILTER NOT EXISTS { ?service ops:runbook ?book }
}
```

Only the refund worker remains. Replacing the filter with
`MINUS { ?service ops:runbook ?book }` gives the same result here. The right side
produces mappings independently and removes compatible left rows that share at least
one bound variable.

Renaming the inner service variable to a fresh name separates the two cases. The
absence test now asks whether any runbook exists in the graph. It removes all four
rows. The subtraction has disjoint variable domains and removes none. The
[SPARQL algebra](https://www.w3.org/TR/sparql11-query/#negation) makes this distinction
observable even with a single triple on each side.
