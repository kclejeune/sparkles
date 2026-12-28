---
description: A first-principles textbook covering RDF 1.2, provenance, SPARQL, RDFS, OWL 2 ontologies, description-logic reasoning profiles, SHACL, ShEx, and applied knowledge graphs.
---

# The Semantic Web book

A refund worker depends on a payments gateway. A separate telemetry feed identifies that gateway as the billing API, which reads a customer ledger. Connecting those records reveals indirect exposure to sensitive data and changes deployment policy.

Relational databases and JSON documents tie identifiers to one application schema. The W3C Semantic Web stack uses global identifiers so datasets merge by set union, attaches provenance to statements, encodes schemas as formal logic, and validates concrete snapshots with shape languages.

## Bottom-up progression

Each chapter defines its primitives before building higher layers, keeping every W3C specification independent of any single tool. Each chapter closes with a short Sparkles note linking to feature guides.

```mermaid
flowchart TD
    ch1["1. RDF Graphs and IRIs"] --> ch2["2. RDF 1.2 Provenance and Time"]
    ch2 --> ch3["3. SPARQL Queries and Updates"]
    ch1 --> ch4["4. Vocabularies, RDFS, and OWL 2"]
    ch4 --> ch5["5. Reasoning, Profiles, and Proofs"]
    ch5 --> ch3
    ch5 --> ch6["6. SHACL and ShEx Validation"]
    ch2 --> ch6
```

## Shared running example

Chapters 1 through 6 develop one software-operations graph describing services, data stores, runbooks, incidents, and a telemetry feed. Every Turtle, TriG, SPARQL, OWL, SHACL, and ShEx example follows standard W3C syntax and runs in any conformant engine, including Sparkles (see [Install](../get-started/install.md)).

## Chapter guide

| Chapter | Concepts covered |
|---|---|
| 1. [Graphs, IRIs, and triples](rdf-graphs.md) | Global IRIs, triples as sets, typed literals, existential blank nodes, Turtle, and named graphs. |
| 2. [RDF 1.2, provenance, and time](statements-and-provenance.md) | Edge metadata limits, classic reification, RDF 1.2 triple terms, reifiers, PROV-O, and bitemporal modeling. |
| 3. [Querying and updating with SPARQL](sparql.md) | Graph homomorphisms, joins, three-valued filters, optional and minus semantics, paths, aggregates, and updates. |
| 4. [Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md) | Ontologies versus schemas, open-world semantics, TBox and ABox, RDFS limits, SKOS, and OWL 2 logic. |
| 5. [Inference, profiles, and proofs](reasoning-and-proofs.md) | Classification, satisfiability, DL complexity, worked RDFS, EL, QL, RL, and DL profiles, and proofs. |
| 6. [Validation with SHACL and ShEx](validation-and-shapes.md) | Closed-world contracts, composing inference with validation, SHACL shapes, ShEx grammars, and guards. |
| 7. [Applied use cases](use-cases/README.md) | Five end-to-end architectures combining Chapters 1 through 6 across distinct engineering domains. |
