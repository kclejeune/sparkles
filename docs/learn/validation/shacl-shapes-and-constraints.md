---
description: SHACL targets select services, property paths collect values and validation reports identify missing or malformed runbooks.
---

# SHACL shapes and constraints

A check for missing runbooks needs a population defined independently of the property
under test. In the [operations catalog](../rdf-graphs.md#named-graphs-and-the-operations-dataset)
that population consists of the four services.

## Targets and focus nodes

The Shapes Constraint Language (SHACL) encodes a contract as an RDF graph. A node shape
applies constraints to each selected focus node, and a property shape follows a path from
that focus node to constrain the resulting value nodes.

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

A class target selects instances of `ops:Service`, including instances reached through
subclass links in the data graph, while a node target selects a specific term. By contrast,
targeting subjects of `ops:runbook` would select only the three services that already have
a runbook and overlook the refund worker.

## Cardinality and paths

Cardinality counts distinct value nodes reached by the path: repeating an identical triple
changes nothing, whereas two distinct IRIs that redirect to the same web page still count
as two values.

| Runbook values on the focus node | Count | Failing constraint |
|---|---|---|
| No value | 0 | Minimum count |
| One string containing a URL | 1 | Node kind |
| One IRI | 1 | None |
| Two distinct IRIs | 2 | Maximum count |

A sequence path such as `( ops:dependsOn ops:owner )` collects the owners of all direct
dependencies into one value set. Checkout reaches one owner through billing while the
cache has no owner, so a minimum count of one on that sequence passes even though one
dependency lacks an owner. Requiring an owner on every dependency takes a property shape
on `ops:dependsOn` paired with a nested node shape that checks each value individually.

## Closed records and cross-field checks

By default, the runbook shape ignores unrelated properties. Setting `sh:closed true` on
the node shape restricts outgoing predicates to those named in its property shapes or
explicitly ignored, so closing this shape without listing `ops:owner`, `rdfs:label` and
`rdf:type` would flag all three. Minimum cardinality still applies independently of
closure.

A [SHACL-SPARQL constraint](https://www.w3.org/TR/shacl/#sparql-constraints) expresses
rules that compare multiple fields on the same focus node. The separate shape below
rejects any service that names itself as its own owner.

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

The validator binds `$this` to each focus node before executing the query, and every
returned solution produces a violation. None of the four services owns itself, and a
service missing an owner also returns zero rows, so mandatory ownership still requires a
separate minimum count.

## Report interpretation

Running the runbook check yields one result whose focus node identifies the refund worker,
whose path names `ops:runbook`, and whose source shape and minimum-count component name
the violated rule. Because the edge is missing, the result has no offending value to show.

A [validation report](../../reasoning/validation.md#shacl) describes the selected graph
and its targets. Because an empty target set conforms vacuously, recording the target
count beside conformance separates a valid catalog from an accidentally empty selection.
