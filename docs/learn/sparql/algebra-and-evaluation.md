---
description: Solution mappings explain duplicate rows, optional matches, expression errors and the difference between two forms of negation in SPARQL.
---

# SPARQL algebra and evaluation

Checkout carries two labels and two direct dependencies, so querying for both returns
four rows. Projecting away the label still leaves four rows, even though the
[RDF graph](../rdf-graphs.md#named-graphs-and-the-operations-dataset) stores each
dependency edge once.

## Basic graph patterns and joins

A solution mapping is a partial function from variables to RDF terms, with unbound
variables lying outside its domain. Two mappings are compatible when they agree on every
variable they both bind, and a join emits the union of each compatible pair.

```sparql
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
SELECT ?label ?dep WHERE {
  ops:checkout rdfs:label ?label ;
               ops:dependsOn ?dep .
}
ORDER BY ?dep ?label
```

The two triple patterns form a basic graph pattern, or BGP. Because their variable
domains are disjoint, every label binding is compatible with every dependency binding.

| Label language | Billing rows | Cache rows |
|---|---|---|
| English | 1 | 1 |
| French | 1 | 1 |

SPARQL operates on multisets of solutions. Inside a join, multiplicities multiply for
each compatible pair and add when distinct pairs yield the same mapping. Projecting onto
the dependency variable sums the two language contributions, whereas `SELECT DISTINCT`
reduces every multiplicity to one and introducing a shared variable constrains which pairs
join.

## Optional bindings

An optional pattern acts as a left outer join: each matching runbook extends the service's
mapping, while a service with no match survives with its original bindings.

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

All four services survive, and only billing binds the second column. Moving the filter
outside the optional group tests every resulting row instead: checkout and the status
page fail the string test, and the refund worker has no bound book, which raises an
expression error and drops the row. An outer filter therefore retains only billing.

## Effective boolean value

A filter keeps a mapping only when its expression has an effective boolean value of true.
False, numeric zero, numeric NaN and an empty string evaluate to false, whereas reading an
unbound variable or testing an IRI directly as a boolean raises an expression error.

Because logical operators are three-valued, a decisive operand can still determine the
outcome when the other operand raises an error.

| Left operand | Conjunction with an error | Disjunction with an error |
|---|---|---|
| True | Error | True |
| False | False | Error |
| Error | Error | Error |

For example, `!BOUND(?book) || isIRI(?book)` accepts either a missing book or an IRI.
Because an unbound variable lies outside a mapping's domain, a later join remains
compatible with any binding for that variable.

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
`MINUS { ?service ops:runbook ?book }` yields the same row here, because the right side
evaluates independently and subtracts compatible left rows that share at least one bound
variable.

Renaming the inner service variable to a fresh name exposes the difference. The correlated
absence test then asks whether any runbook exists anywhere in the graph and eliminates all
four rows, whereas `MINUS` shares no bound variables with the left side and removes none.
The [SPARQL algebra](https://www.w3.org/TR/sparql11-query/#negation) makes this contrast
observable even with a single triple on each side.
