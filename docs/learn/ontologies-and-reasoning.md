---
description: What axioms are, how RDFS and the OWL 2 profiles differ, when to add SWRL rules, and how SHACL and ShEx validation complements open-world reasoning.
---

# Ontologies and reasoning

The path query on the [previous page](sparql.md#follow-a-path) found hidden nuts because its
author knew that ingredients nest. Every application that asks about allergens has to
remember the same trick. An ontology records that knowledge once, next to the data, where
every query and every agent can use it.

## Vocabulary, ontology, axiom

A **vocabulary** is a set of agreed terms, such as `ex:Product` and `ex:hasIngredient`.
Public ones include [SKOS](https://www.w3.org/TR/skos-reference/) for thesauri and
[PROV-O](https://www.w3.org/TR/prov-o/) for provenance, and reusing them makes data easier
to combine.

An **axiom** is a statement that holds everywhere in the domain, such as "butter is an
animal product" or "an ingredient of an ingredient is an ingredient". An **ontology** is a
vocabulary together with its axioms.

A **reasoner** computes what follows from the axioms and the data. It adds no opinions,
and each conclusion has a proof.

## Turn a definition into facts

This ontology gives the bakery's terms a meaning.

```sh
cat > ontology.ttl <<'TTL'
PREFIX ex:   <https://bakery.example/>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

# An ingredient of an ingredient is an ingredient.
ex:hasIngredient a owl:ObjectProperty , owl:TransitiveProperty .

ex:Allergen      a owl:Class .
ex:AnimalProduct a owl:Class .
ex:TreeNut a owl:Class ; rdfs:subClassOf ex:Allergen .
ex:Dairy   a owl:Class ; rdfs:subClassOf ex:Allergen , ex:AnimalProduct .

# Anything with a tree nut ingredient contains tree nuts.
ex:ContainsTreeNut a owl:Class .
[ a owl:Restriction ;
  owl:onProperty ex:hasIngredient ;
  owl:someValuesFrom ex:TreeNut ] rdfs:subClassOf ex:ContainsTreeNut .

ex:ContainsAnimalProduct a owl:Class .
[ a owl:Restriction ;
  owl:onProperty ex:hasIngredient ;
  owl:someValuesFrom ex:AnimalProduct ] rdfs:subClassOf ex:ContainsAnimalProduct .

# Nothing is both vegan and made with an animal product.
ex:VeganItem a owl:Class ; owl:disjointWith ex:ContainsAnimalProduct .
TTL
sparkles load --create --loc ./bakery-rules bakery.trig ontology.ttl
sparkles infer run --loc ./bakery-rules --profile owl-rl
```

The question no longer needs a path.

```sh
sparkles query --loc ./bakery-rules 'SELECT ?item WHERE { ?item a ex:ContainsTreeNut }'
```

It returns `ex:croissant` and `ex:frangipane`, neither of which anybody labelled.
Asking why returns the derivation, down to the asserted recipe lines.

```sh
sparkles infer --loc ./bakery-rules --why 'ex:croissant a ex:ContainsTreeNut'
```

```text
ex:croissant a ex:ContainsTreeNut    derived by cax-sco (owl-rl, OWL 2 RL cax-sco)
  _:b1 rdfs:subClassOf ex:ContainsTreeNut    asserted in graph default
  ex:croissant a _:b1    derived by cls-svf1 (owl-rl, OWL 2 RL cls-svf1)
    _:b1 owl:someValuesFrom ex:TreeNut    asserted in graph default
    _:b1 owl:onProperty ex:hasIngredient    asserted in graph default
    ex:almondFlour a ex:TreeNut    asserted in graph default
    ex:croissant ex:hasIngredient ex:almondFlour    derived by prp-trp (owl-rl, OWL 2 RL prp-trp)
      ex:hasIngredient a owl:TransitiveProperty    asserted in graph default
      ex:croissant ex:hasIngredient ex:frangipane    asserted in graph default
      ex:frangipane ex:hasIngredient ex:almondFlour    asserted in graph default
```

That proof is what makes a derived answer auditable. A reviewer who disagrees with the
conclusion can point at the exact axiom or recipe line to change.

## Catch a contradiction

Suppose an agent reads a marketing page and records the croissant as vegan.

```sh
sparkles update --loc ./bakery-rules 'INSERT DATA { ex:croissant a ex:VeganItem }'
sparkles infer run --loc ./bakery-rules --profile owl-rl --check
```

The statement is valid RDF with a real class and a real product, so a syntax check passes.
The reasoner knows about the butter inside the frangipane.

```text
cax-dw         ex:croissant is an instance of the disjoint classes ex:ContainsAnimalProduct and ex:VeganItem (uses inferences)
violations-found: 1 finding (19 checks; this is not a full OWL consistency check)
```

The command exits with status 1, which lets a script or a review step stop there. These
checks look for known kinds of conflict in the derived facts, and
[classification](../reasoning/owl-classification.md#owl-2-classification) tests consistency
for the axioms it covers.

## Open world, closed world

OWL assumes that data may be incomplete. If the graph says nothing about nuts in the
cinnamon bun, the reasoner concludes nothing. It does not conclude that the bun is
nut-free. This **open-world assumption** suits knowledge gathered from many sources, where
a missing fact is usually just unknown.

Applications also need the opposite check. A product page cannot render without a price,
and no OWL axiom will complain that one is missing, because the price might exist
elsewhere. Validation treats the data at hand as complete and reports what is absent.

| | Reasoning with RDFS and OWL | Validation with SHACL and ShEx |
|---|---|---|
| Question | What else must be true? | Is this data fit for use? |
| Missing value | Unknown | Violation, when the shape requires it |
| Result | New facts, or a contradiction | A report that names each failing node |

### Validate with SHACL

A SHACL shape states what each product record needs.

```sh
cat > shapes.ttl <<'TTL'
PREFIX ex:   <https://bakery.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX sh:   <http://www.w3.org/ns/shacl#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

ex:ProductShape a sh:NodeShape ;
    sh:targetClass ex:Product ;
    sh:property [ sh:path rdfs:label ; sh:minCount 1 ; sh:uniqueLang true ] ;
    sh:property [ sh:path ex:price ; sh:minCount 1 ; sh:maxCount 1 ;
                  sh:datatype xsd:decimal ; sh:minExclusive 0 ;
                  sh:message "Every product needs exactly one price above zero." ] .
TTL
sparkles shacl validate --loc ./bakery-rules --shapes shapes.ttl --format text
```

The report names `https://bakery.example/bun` and the missing price. Reasoning and
validation work well in that order, since shapes can test inferred facts as well as
asserted ones.

SHACL and ShEx overlap. SHACL suits rules and reports that live beside the data as RDF,
with targets that select what to check. ShEx describes the shape of a record in a compact
grammar and suits data exchange contracts. Sparkles can enforce either one as a
[write guard](../reasoning/validation.md#write-time-validation) that rejects bad commits.

## Choose a language

More expressive axioms cost more to reason over. OWL 2 defines three profiles that each
give up some features to keep reasoning tractable, and picking one mostly depends on where
the size and the complexity are.

| Language | Reach for it when | Example it handles | What it leaves out |
|---|---|---|---|
| **RDFS** | Class and property hierarchies are enough. | Dairy is an allergen. | Disjointness, transitivity and definitions by restriction |
| **OWL 2 RL** | Instance data is large and queries need derived facts. | The croissant contains a tree nut. | Inventing unnamed individuals, such as "some supplier exists" |
| **OWL 2 EL** | The ontology has a very large class hierarchy, as in medicine or biology. | Every almond croissant recipe is a nut recipe. | Inverse properties, unions, negation and general counting |
| **OWL 2 QL** | Facts stay as they are and queries expand to cover the schema. | Every product has a supplier, even an unrecorded one. | Transitivity, property chains and counting |
| **OWL 2 DL** | Definitions need unions, complements or counting. | A nut-free item is a product that is not a nut item. | Guaranteed fast reasoning in the worst case |

RDFS or OWL 2 RL is a sensible place to start for application data, since both add facts
that ordinary SPARQL can read. Sparkles can store those facts ahead of time or
[derive them during a query](../reasoning/README.md#choosing-a-reasoning-mode).

### Reason about definitions with EL

The RL example worked on one croissant in the data. EL reasons about the classes
themselves, before any croissant exists.

```sh
cat > recipes.ttl <<'TTL'
PREFIX ex:   <https://bakery.example/>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

ex:hasIngredient a owl:ObjectProperty , owl:TransitiveProperty .
ex:TreeNut     a owl:Class .
ex:AlmondFlour a owl:Class ; rdfs:subClassOf ex:TreeNut .

# Every frangipane contains some almond flour.
ex:Frangipane a owl:Class ; rdfs:subClassOf
    [ a owl:Restriction ; owl:onProperty ex:hasIngredient ;
      owl:someValuesFrom ex:AlmondFlour ] .

# Every almond croissant contains some frangipane.
ex:AlmondCroissant a owl:Class ; rdfs:subClassOf
    [ a owl:Restriction ; owl:onProperty ex:hasIngredient ;
      owl:someValuesFrom ex:Frangipane ] .

ex:ContainsTreeNut a owl:Class ; owl:equivalentClass
    [ a owl:Restriction ; owl:onProperty ex:hasIngredient ;
      owl:someValuesFrom ex:TreeNut ] .
TTL
sparkles ontology classify recipes.ttl --el-only
```

The output includes `SubClassOf(ex:AlmondCroissant ex:ContainsTreeNut)`, a relationship that
no line of the file states. Computing the full hierarchy this way is called
**classification**. It is how large medical ontologies keep hundreds of thousands of
classes in order.

### Add rules with SWRL

Some knowledge reads best as an if-then rule. OWL alone cannot compare two values of the
same product, but a SWRL rule can.

```text
price(?p, ?x) ∧ cost(?p, ?y) ∧ swrlb:lessThan(?x, ?y) → SoldAtALoss(?p)
```

Sparkles runs [DL-safe SWRL rules](../reasoning/README.md#dl-safe-swrl-rules) with the
OWL 2 RL profile. DL-safe means that a rule applies to individuals named in the data,
which keeps reasoning decidable.

## Put it to work with an agent

An agent that writes to a graph benefits from the same division of labour as a person. The
ontology tells it what the terms mean, the reasoner finds what its claim implies, and
validation tells it which field to fix.

1. The agent proposes changes on a [scratch branch](../ai/README.md#mcp-server) through MCP.
2. A [guard or gate](../reasoning/validation.md#choosing-a-validation-layer) checks the
   shapes and returns a report that the agent can act on.
3. An [entailment diff](../reasoning/README.md#explanations-entailment-diffs-and-justifications)
   shows a reviewer which conclusions would change.
4. The merge publishes the data and the ontology in one commit.

None of these checks depends on the model being right, which is why they are worth having.

## Go deeper in Sparkles

- [Reasoning and validation](../reasoning/README.md) covers materialization, incremental
  maintenance, query-time derivation and custom rules.
- [OWL 2 classification](../reasoning/owl-classification.md#owl-2-classification) explains
  the EL and DL tiers and how a result reports its completeness.
- [SHACL, ShEx and write guards](../reasoning/validation.md) covers validation from one-off
  reports to protected branches, and can
  [draft shapes](../reasoning/validation.md#schema-discovery-and-drafted-shapes) from
  existing data.
- The [ontology workbench](../visualization/ontology-workbench.md) edits classes, thesauri
  and shapes in the browser with asserted and inferred trees together.
- The [museum ontology tutorial](../examples/museum/ontology-and-validation.md) follows an
  unintended inference from its cause to a corrected merge.
