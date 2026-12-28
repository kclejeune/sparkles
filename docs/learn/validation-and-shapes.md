---
description: Enforce closed-world data contracts alongside open-world reasoning using SHACL shapes, SHACL Compact Syntax, ShEx schemas, and write-time guards.
---

# 6. Validation with SHACL and ShEx

In [Chapter 5](reasoning-and-proofs.md), OWL reasoning derived that `ops:refund-worker` requires human approval and caught a disjoint-class contradiction. Yet `ops:refund-worker` is still missing an `ops:runbook` link, and OWL raised zero complaints because the open-world assumption treats missing facts as unknown. Enforcing required fields, datatypes, and cardinalities needs closed-world validation.

## Open-world reasoning and closed-world validation

Reasoning and validation solve complementary problems and compose cleanly when run in sequence.

```mermaid
flowchart TD
    data["Asserted graph (ops-catalog.trig)"] --> owl["1. Open-world reasoner (OWL)"]
    owl --> derived["Derived types (refund-worker a RequiresHumanApproval)"]
    data --> val["2. Closed-world validator (SHACL / ShEx)"]
    derived --> val
    val -->|"conforms"| ok["Commit accepted"]
    val -->|"violation"| err["Structured report (focus node + path)"]
```

| Question | Tool | Result on missing `ops:runbook` |
|---|---|---|
| What else follows logically from the graph? | RDFS / OWL reasoner | Unknown (no error). |
| Does this snapshot satisfy required data rules? | SHACL / ShEx validator | Violation naming focus node and path. |

Running validation over asserted data plus materialized inferences makes contracts stronger: a shape targeting `ops:RequiresHumanApproval` checks `ops:refund-worker` even though that class was inferred across two graphs.

## Authoring SHACL shapes

### SHACL in Turtle

**SHACL** (Shapes Constraint Language) defines validation rules as RDF graphs. A `sh:NodeShape` selects target nodes (for instance, every member of a class via `sh:targetClass`) and attaches `sh:property` constraints checking counts, datatypes, node kinds, patterns, or value ranges.

Save this contract as `ops-shapes.ttl` to require an English label, one owner, and one IRI runbook on every `ops:Service`:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX sh:   <http://www.w3.org/ns/shacl#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

ops:ServiceShape a sh:NodeShape ;
    sh:targetClass ops:Service ;
    sh:property [
        sh:path rdfs:label ;
        sh:minCount 1 ;
        sh:uniqueLang true
    ] ;
    sh:property [
        sh:path ops:owner ;
        sh:minCount 1 ;
        sh:maxCount 1 ;
        sh:nodeKind sh:IRI
    ] ;
    sh:property [
        sh:path ops:runbook ;
        sh:minCount 1 ;
        sh:maxCount 1 ;
        sh:nodeKind sh:IRI ;
        sh:message "Every service needs exactly one runbook IRI."
    ] .
```

Validate the local dataset from Chapter 1 against `ops-shapes.ttl`:

```sh
sparkles shacl validate --loc ./ops-book --shapes ops-shapes.ttl --format text
```

Sparkles reports a single violation naming the exact focus node and missing predicate:

```text
conforms: false (1 result)
  [Violation] MinCountConstraintComponent focus=<https://ops.example/refund-worker> path=<https://ops.example/runbook> shape=_:b2 : Every service needs exactly one runbook IRI.
```

### SHACL Compact Syntax

For hand-edited shape files, **SHACL Compact Syntax (SHACLC)** expresses the same node and property constraints concisely without nested blank nodes:

```text
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

shape ops:ServiceShape -> ops:Service {
  rdfs:label uniqueLang=true [1..*] .
  ops:owner IRI [1..1] .
  ops:runbook IRI [1..1] .
}
```

Sparkles reads `.shaclc` files directly across CLI, HTTP, write guards, and the browser shapes editor.

## Authoring ShEx schemas

### ShEx schemas and shape maps

**ShEx** (Shape Expressions) approaches validation from a grammar perspective: instead of declaring global targets inside shapes, a ShEx schema defines structural blueprints and a separate **shape map** pairs graph nodes with shapes. That separation fits data exchange and API boundaries where one graph serves multiple consumers with different structural requirements.

Here is the same service contract written in ShEx Compact Syntax (`ops-schema.shex`):

```text
PREFIX ops:  <https://ops.example/>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

ops:ServiceShape EXTRA a {
  a [ops:Service] ;
  rdfs:label rdf:langString + ;
  ops:owner IRI ;
  ops:runbook IRI ;
  ops:sloTarget xsd:decimal ? ;
  ops:dependsOn IRI *
}
```

Validate every `ops:Service` against `ops:ServiceShape` with a shape map:

```sh
sparkles shex validate --loc ./ops-book \
  --schema ops-schema.shex \
  --shape-map '{FOCUS a ops:Service}@ops:ServiceShape'
```

The repository ships a larger multi-shape example in `docs/demo/network.shex` and `docs/demo/network.smap` demonstrating nested `@ex:CityShape` references, numeric bounds (`MININCLUSIVE 1`), and intentional data errors caught by validation.

### Choosing between SHACL and ShEx

- **SHACL:** best when shapes live inside the RDF dataset alongside the data, when constraints need embedded SPARQL rules, or when targets follow class hierarchies automatically.
- **ShEx:** best when describing recursive graph grammars, validating different subsets of a graph with external shape maps, or exchanging compact structural contracts between pipelines.

## Closing the loop with write-time guards

Ad-hoc validation detects bad data after the fact. Installing the same SHACL or ShEx schema as a **write-time guard** evaluates every incoming commit incrementally before it lands, rejecting violating writes with HTTP 422 while optionally grandfathering legacy violations.

Protected branches extend that check into a **gate suite** combining SHACL, ShEx, pinned SPARQL checks, and OWL unsatisfiability or conservativity checks so schemas, ontologies, and instance data merge together only when every rule passes.

## Next steps

See [SHACL, ShEx, and write guards](../features/validation-and-guards.md) for live server guard setup, OWL-compiled guards, data quality timelines, and schema drafting.

Continue to [Chapter 7: Applied use cases](use-cases/README.md) to see how RDF 1.2, SPARQL, reasoning, and validation combine across five real-world architectures.
