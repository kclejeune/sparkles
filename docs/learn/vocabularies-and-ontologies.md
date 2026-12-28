---
description: Model schemas as RDF triples using RDFS hierarchies, SKOS concept schemes, OWL 2 axioms, and the open-world assumption.
---

# 4. Vocabularies, RDFS, and OWL

In [Chapter 3](sparql.md), checking whether `ops:refund-worker` touches sensitive data required writing a custom property path that explicitly followed `ops:dependsOn` and `owl:sameAs`. Repeating that logic in every query makes domain policy brittle. Storing vocabularies and logical axioms as RDF triples lets every query and tool share one formal definition of the domain.

## Schemas as triples with RDFS

In relational databases, schema definitions live in separate DDL tables. In RDF, schemas are ordinary triples stored beside instance data. **RDF Schema (RDFS)** provides four core primitives for lightweight vocabularies:

- **Class hierarchy (`rdfs:subClassOf`):** states that every member of a narrower class is also a member of a broader class.
- **Property hierarchy (`rdfs:subPropertyOf`):** states that a specific edge implies a more general edge.
- **Domain (`rdfs:domain`):** implies the class of a triple's subject whenever a predicate is used.
- **Range (`rdfs:range`):** implies the class (or datatype) of a triple's object whenever a predicate is used.

Extending the operations catalog with RDFS classifies `ops:ledger-db` as a sensitive store automatically:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

ops:SensitiveStore a rdfs:Class .
ops:PiiStore rdfs:subClassOf ops:SensitiveStore .
ops:CacheStore rdfs:subClassOf ops:DataStore .
ops:SensitiveStore rdfs:subClassOf ops:DataStore .

ops:readsFrom rdfs:subPropertyOf ops:dependsOn .
ops:dependsOn rdfs:domain ops:Component ;
              rdfs:range ops:Component .
```

Notice that `rdfs:domain` and `rdfs:range` act as **inference rules** rather than validation errors. If a triple asserts that `ops:worker-9` depends on the ledger database, RDFS never rejects the subject for lacking a type; it infers `ops:worker-9 a ops:Component`.

## SKOS taxonomies versus OWL classes

Teams often conflate editorial taxonomies with formal class logic. **SKOS** (Simple Knowledge Organization System) models controlled vocabularies, search facets, and synonyms without committing to strict set-theoretic inheritance.

| Dimension | SKOS (`skos:Concept`) | OWL (`owl:Class`) |
|---|---|---|
| Primary purpose | Human navigation, tagging, synonyms, multilingual labels. | Logical inference, classification, contradiction detection. |
| Hierarchy relation | `skos:broader` and `skos:narrower` (informal topic containment). | `rdfs:subClassOf` (strict mathematical subset). |
| Instance relationship | Items link to concepts via domain predicates like `dcterms:subject`. | Individuals belong to classes via `rdf:type`. |

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX skos: <http://www.w3.org/2004/02/skos/core#>

ops:topic-pci a skos:Concept ;
    skos:prefLabel "PCI compliance"@en ;
    skos:altLabel "Cardholder data"@en ;
    skos:broader ops:topic-security .
```

Use SKOS for tagging schemes and thesauri where "broader" means "related higher-level topic" (such as "Databases" broader than "Backup strategy"). Use OWL classes when every instance of the subclass must strictly satisfy every axiom of the superclass.

## OWL 2 axioms

**OWL 2** (Web Ontology Language) expresses logical rules that RDFS cannot state. On the operations graph, five axiom patterns capture deployment policy directly:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

# 1. Transitivity and inverse properties
ops:dependsOn a owl:ObjectProperty , owl:TransitiveProperty .
ops:dependedOnBy a owl:ObjectProperty ;
    owl:inverseOf ops:dependsOn .

# 2. Property chain: an incident affecting a dependency impacts the caller
ops:impactedBy a owl:ObjectProperty ;
    owl:propertyChainAxiom ( ops:dependsOn ops:affectedBy ) .
ops:affectedBy owl:inverseOf ops:affects .

# 3. Existential restriction and class equivalence
ops:RequiresHumanApproval a owl:Class ;
    owl:equivalentClass [
        a owl:Restriction ;
        owl:onProperty ops:dependsOn ;
        owl:someValuesFrom ops:SensitiveStore
    ] .

# 4. Disjointness: mutually exclusive classes
ops:AutoDeployEligible a owl:Class ;
    owl:disjointWith ops:RequiresHumanApproval .
```

- **Transitivity and inverses:** `owl:TransitiveProperty` closes multi-hop dependency chains, while `owl:inverseOf` exposes reverse impact edges without storing duplicates.
- **Property chains:** `owl:propertyChainAxiom` composes multi-predicate paths into one named predicate (`ops:impactedBy`).
- **Restrictions and equivalence:** `owl:someValuesFrom` defines a class by what its members connect to; `owl:equivalentClass` makes the condition both necessary and sufficient.
- **Disjointness:** `owl:disjointWith` declares that no individual may belong to both classes, turning conflicting assertions into detectable logical contradictions.

## Open-world assumption and identity

OWL 2 reasons under the **Open-World Assumption (OWA)** and without the **Unique Name Assumption (UNA)**. Both defaults surprise engineers accustomed to relational schemas:

```mermaid
flowchart TD
    missing["Missing triple: ops:refund-worker ops:runbook ?x"] --> owa["Open-World Assumption (OWL)"]
    owa --> unknown["Treated as unknown (another feed may supply it)"]
    alias["Two IRIs: ops:payments-gateway and ops:billing-api"] --> una["No Unique Name Assumption"]
    una --> same["owl:sameAs merges their facts; owl:differentFrom separates them"]
```

Under OWA, an omitted `ops:runbook` triple never violates a minimum-cardinality axiom; the reasoner assumes the runbook exists somewhere outside the current graph. Without UNA, two distinct IRIs can name the same real-world service (as the payments gateway and billing API do in telemetry), so `owl:sameAs` merges facts about both names unless `owl:differentFrom` or disjointness forbids it.

## Next steps

Sparkles edits OWL classes, SKOS concept schemes, and Manchester axioms visually in the [Ontology and schema workbench](../features/ui-ontology-workbench.md).

Continue to [Chapter 5: Inference, profiles, and proofs](reasoning-and-proofs.md) to run deterministic reasoning over these axioms, inspect proof trees, and choose the right OWL 2 profile.
