---
description: Triples, IRIs, literals, blank nodes, named graphs and RDF 1.2 triple terms in Turtle and TriG, compared with tables and property graphs.
---

# RDF graphs

RDF represents knowledge as a set of small statements. Each statement links two things
with a named relationship, and the statements join into a graph wherever they mention the
same thing.

## Triples

A triple has a subject, a predicate and an object. In Turtle, the most readable RDF
syntax, a recipe looks like this.

```turtle
PREFIX ex:   <https://bakery.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

ex:croissant a ex:Product ;
    rdfs:label "Almond croissant"@en , "Croissant aux amandes"@fr ;
    ex:hasIngredient ex:frangipane .

ex:frangipane ex:hasIngredient ex:almondFlour .
```

That block holds five triples. A semicolon keeps the subject, a comma keeps the subject
and predicate, and `a` is shorthand for `rdf:type`. The last statement mentions
`ex:frangipane` again, which is all it takes to connect the two recipes.

```mermaid
flowchart LR
    croissant["ex:croissant"] -->|"rdf:type"| product["ex:Product"]
    croissant -->|"ex:hasIngredient"| frangipane["ex:frangipane"]
    frangipane -->|"ex:hasIngredient"| almond["ex:almondFlour"]
```

## The four kinds of term

RDF 1.2 builds every triple from four kinds of term. Subjects are IRIs or blank nodes,
predicates are IRIs, and objects can be any of the four.

| Term | Example | Use |
|---|---|---|
| IRI | `ex:croissant` | A global name. Two datasets that use the same IRI are talking about the same thing. |
| Literal | `"2026-03-01"^^xsd:date` | A value such as text, a number or a date. |
| Blank node | `[ ex:grams 40 ]` or `_:b1` | A thing without a global name. Its label has meaning only inside one document. |
| Triple term | `<<( ex:frangipane ex:hasIngredient ex:butter )>>` | A triple used as the object of another triple, which lets a graph describe its own statements. |

**IRIs** make merging cheap. `ex:croissant` expands to
`https://bakery.example/croissant`, so a supplier, a shop and an agent can publish facts
about it separately and load them into one graph without agreeing on a schema first.
Predicates are IRIs too, which means a relationship can have its own label, documentation
and rules.

**Literals** carry a datatype or a language tag. In Turtle `4` is an `xsd:integer`, `4.50`
is an `xsd:decimal` and `"Butter"@en` is English text. The terms `4.5` and `4.50` are
spelled differently but compare as equal numbers.

**Blank nodes** suit structure that nobody needs to reference from elsewhere, such as one
line of a recipe. An IRI is the better choice for anything that another file, query or
person will mention.

**Triple terms** carry evidence and other details about a statement.
[Statements about statements](#statements-about-statements) shows one in use.

## Named graphs

A named graph pairs a set of triples with a name, which is an IRI or a blank node. An IRI
lets other files and queries refer to the graph. A triple together with its graph name is
called a quad. Named graphs commonly separate facts by source, tenant or review status.
RDF leaves the meaning of the grouping to the application.

TriG extends Turtle with `GRAPH` blocks. This command writes the complete bakery, with the
shop's own recipes in the default graph and a supplier's claims in `ex:supplier-feed`.

```sh
cat > bakery.trig <<'TRIG'
PREFIX ex:   <https://bakery.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

ex:croissant a ex:Product ;
    rdfs:label "Almond croissant"@en , "Croissant aux amandes"@fr ;
    ex:price 4.50 ;
    ex:launched "2026-03-01"^^xsd:date ;
    ex:hasIngredient ex:frangipane .

ex:tart a ex:Product ;
    rdfs:label "Chocolate tart"@en ;
    ex:price 6.00 ;
    ex:hasIngredient ex:darkChocolate .

ex:bun a ex:Product ;
    rdfs:label "Cinnamon bun"@en ;
    ex:hasIngredient ex:cinnamon .

ex:frangipane rdfs:label "Frangipane"@en ;
    ex:hasIngredient ex:butter ,
        ex:almondFlour {| prov:wasDerivedFrom ex:spec-12 ;
                          ex:checked "2026-09-30"^^xsd:date |} .

ex:almondFlour a ex:TreeNut ; rdfs:label "Almond flour"@en .
ex:butter      a ex:Dairy ;   rdfs:label "Butter"@en .

GRAPH ex:supplier-feed {
    ex:darkChocolate ex:hasIngredient ex:hazelnutPaste .
    ex:hazelnutPaste a ex:TreeNut ; rdfs:label "Hazelnut paste"@en .
}
TRIG
sparkles load --create --loc ./bakery bakery.trig
```

Sparkles loads 26 quads. The bun has no price, and the supplier knows something about the
chocolate that the shop does not. Both gaps matter on the next pages.

## Statements about statements

Real knowledge needs evidence. The `{| … |}` block in the frangipane recipe annotates one
triple with the document behind it and the date somebody checked it.

RDF 1.2 models this with a triple term, written `<<( s p o )>>`. The annotation above is shorthand for the
following statements.

```turtle
PREFIX ex:   <https://bakery.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

ex:frangipane ex:hasIngredient ex:almondFlour .
_:r rdf:reifies <<( ex:frangipane ex:hasIngredient ex:almondFlour )>> ;
    prov:wasDerivedFrom ex:spec-12 ;
    ex:checked "2026-09-30"^^xsd:date .
```

The node `_:r` is a **reifier**. One triple can have several, so two inspectors can each
record their own check. A triple term does not assert the triple it describes, which makes
it possible to record a disputed claim without accepting it. This feature grew out of a
proposal known as RDF-star, and older material uses that name.

Named graphs suit evidence that covers a whole batch, and reifiers suit evidence that
varies from one fact to the next.

## RDF, tables and property graphs

| Question | Relational tables | Property graphs | RDF |
|---|---|---|---|
| What identifies a thing? | A key within one table | An ID within one database | An IRI that any dataset can use |
| How does a new kind of fact arrive? | A schema change | A new label or property | Another triple |
| Where do facts about a relationship go? | Columns of a join table | Properties on the edge | A reifier with its own triples |
| Where does meaning live? | Application code and constraints | Application code and constraints | Shared vocabularies and axioms stored as RDF |

Tables remain a good fit for uniform records with a stable schema, and property graphs are
convenient when one application owns the data. RDF earns its place when data crosses
team, tool or company boundaries, or when the definitions matter as much as the records.

RDF also stores its schema in the same form as its data. A class definition is a set of
triples that the same query can read, the same commit can change and the same agent can
inspect.

## Go deeper in Sparkles

- [Formats](../querying/formats-and-tooling.md#rdf-12-and-result-formats) lists the RDF
  syntaxes that Sparkles reads and writes.
- [Loading data](../storage/README.md#loading-data) covers bulk loads and mappings from
  CSV, JSON, Parquet and SQLite.
- [Versioning and history](../storage/versioning.md) explains commits, snapshots, diffs and
  [branches](../storage/versioning.md#branches-and-merges) for a whole dataset.
- [Terms and indexes](../CONCEPTS.md#terms-and-indexes) shows how a graph becomes sorted
  64-bit IDs on disk.
- [Explore](../visualization/explore-and-query.md#explore) draws a resource and its
  neighbours in the browser.

Next, [ask the graph questions with SPARQL](sparql.md).
