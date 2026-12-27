---
description: SHACL targets select services, property paths collect values and validation reports identify missing or malformed runbooks.
---

# SHACL shapes and constraints

A check for missing runbooks needs a population defined independently of the property
under test. In the [operations catalog](../rdf-graphs.md#named-graphs-and-the-operations-dataset)
that population consists of the four services.

## Targets and focus nodes

The Shapes Constraint Language (SHACL) represents a contract as an RDF graph. A node
shape applies constraints to each selected focus node. A property shape follows a path
from that node and constrains the resulting values.

```turtle
PREFIX ops: <https://ops.example/>
PREFIX sh:  <http://www.w3.org/ns/shacl#>

ops:ServiceRecord a sh:NodeShape ;
    sh:targetClass ops:Service ;
    sh:property ops:RunbookField .

ops:RunbookField a sh:PropertyShape ;
    sh:path ops:runbook ;
    sh:minCount 1 ;
    sh:maxCount 1 ;
    sh:nodeKind sh:IRI ;
    sh:message "Each service needs one runbook IRI." .
```

The class target selects instances, including instances reached through subclass
links in the data graph. A node target selects a specific term. A subjects-of target
on the runbook predicate would select three subjects and overlook the refund worker.

## Cardinality and paths

Cardinality counts distinct value nodes at the end of the path. Repeating an identical
triple changes nothing. Two IRIs that redirect to the same page count as two values.

| Runbook values on the focus node | Count | Failing constraint |
|---|---|---|
| No value | 0 | Minimum count |
| One string containing a URL | 1 | Node kind |
| One IRI | 1 | None |
| Two distinct IRIs | 2 | Maximum count |

A sequence path such as `( ops:dependsOn ops:owner )` reaches the owners of direct
dependencies. Checkout reaches one owner through billing. The cache has no owner.
A minimum of one on the sequence therefore passes even though one dependency lacks
an owner. To require an owner on every dependency, a property shape follows the first
edge and applies a nested node shape to each value.

## Closed records and cross-field checks

The runbook shape permits unrelated properties. Setting `sh:closed true` on the node
shape restricts outgoing predicates to those allowed by its property shapes and ignored
properties. Closing this shape without expanding it would flag the owner and labels
as well as the type. A minimum count works independently of closure.

A [SHACL-SPARQL constraint](https://www.w3.org/TR/shacl/#sparql-constraints) handles
conditions that compare several fields. This separate shape rejects services that name
themselves as their own owner.

```turtle
PREFIX ops: <https://ops.example/>
PREFIX sh:  <http://www.w3.org/ns/shacl#>

ops:IndependentOwner a sh:NodeShape ;
    sh:targetClass ops:Service ;
    sh:sparql [
        sh:message "The owner must differ from the service." ;
        sh:select """
            SELECT $this WHERE {
              $this <https://ops.example/owner> $this .
            }
        """
    ] .
```

The validator binds the focus node before evaluation. Each returned solution reports
a violation. None of the four services owns itself. A missing owner also produces no
solution, so a separate minimum count is necessary when ownership is mandatory.

## Report interpretation

The runbook check produces one result. Its focus node identifies the refund worker,
its path names the runbook predicate and its source shape identifies the field rule.
The minimum-count component explains the failure. There is no offending value to
display for a missing edge.

A [validation report](../../reasoning/validation.md#shacl) describes the selected
graph and targets. An empty target set passes vacuously. Recording the target count
alongside conformance distinguishes a complete catalog from an accidentally empty one.
