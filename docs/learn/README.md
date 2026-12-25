---
description: Introduction to knowledge graphs, global identifiers, RDF, SPARQL, OWL reasoning, and shape validation for readers with a math or computer science background.
---

# Introduction to the Semantic Web

Operational knowledge breaks down when relational tables lock schemas inside one team and
vector indexes store opaque text chunks without identity or rules. A Semantic Web
knowledge graph models a domain as directed, typed edges where every entity and edge type
carries a global identifier, and domain rules live beside the data in the same format.

## Knowledge graphs and global identity

Formally, a Semantic Web graph is a set of triples `(subject, predicate, object)`.
Subjects are IRIs or blank nodes, predicates are IRIs, and objects are IRIs, blank nodes,
literals, or triple terms. IRIs (Internationalized Resource Identifiers) give named
entities and edge types global identity across independent datasets.

That single representation changes how systems merge, evolve, and query data:

- **Schema-free merging:** independent datasets naming the same entity with the same IRI
  merge by set union, without reconciling local numeric keys or maintaining join tables.
- **Explicit typed relationships:** predicates are first-class identifiers with hierarchies
  and definitions, so queries traverse variable-depth paths without recursive SQL joins.
- **Exact identity beside unstructured text:** vector indexes rank passages by embedding
  distance, while a typed graph preserves exact entity identity, provenance, and
  deterministic constraints.

## The Semantic Web stack

Four W3C layers build on the same triple model: RDF for data, SPARQL for queries and
updates, RDFS and OWL for vocabularies and inference, and SHACL (a W3C Recommendation) or
ShEx (a W3C Community Group specification) for structural validation.

```mermaid
flowchart TD
    data["Asserted Facts (RDF Graphs)"] --> reasoner["Reasoner (RDFS / OWL)"]
    vocab["Vocabulary and Axioms"] --> reasoner
    reasoner --> derived["Derived Facts and Proofs"]
    reasoner --> checks["Contradiction Checks"]
    data --> query["SPARQL Queries"]
    derived --> query
    data --> shapes["SHACL / ShEx Validation"]
    derived --> shapes
```

- **RDF graphs:** encode statements with global IRIs, isolate feeds in named graphs, and
  attach provenance directly to statements with RDF 1.2 triple terms and reifiers.
- **SPARQL:** matches patterns with variables, follows property paths, computes
  aggregates, constructs graphs, and commits atomic updates.
- **RDFS and OWL:** store hierarchies, property chains, aliases, and disjointness axioms
  as triples. Under open-world semantics, a reasoner derives entailed facts with proofs
  and flags contradictions.
- **SHACL and ShEx:** enforce closed-world contracts checking required properties,
  datatypes, and cardinalities.

## Try the lessons live

The lessons share a small operations dataset so every concept builds on the previous one.
To experiment in the browser without preparing files, start `sparkles serve` (source
builds need the optional UI build) and open
[http://localhost:3030/ui/datasets?demo=ops-demo](http://localhost:3030/ui/datasets?demo=ops-demo)
for the service operations and agent-memory preset, or
[http://localhost:3030/ui/datasets?demo=bio-demo](http://localhost:3030/ui/datasets?demo=bio-demo)
for an OWL 2 ontology and SHACL shape preset. Both load with starter queries and guided
steps.

## Chapter map

- **[RDF graphs](rdf-graphs.md):** triples, global IRIs, Turtle shorthand, RDF 1.2 term
  kinds, statement annotations, named graphs, and standard vocabularies.
- **[SPARQL](sparql.md):** triple patterns, joins, filters, optional edges, property
  paths, result forms, named graphs, aggregates, updates, and time travel.
- **[Ontologies and reasoning](ontologies-and-reasoning.md):** OWL axioms, deterministic
  inference, proofs, contradiction checks, open-world reasoning versus SHACL validation,
  and reasoning profiles.
- **[Use cases](../use-cases/README.md):** applied graph models for agent memory,
  document QA with GraphRAG, software operations, biomedical ontologies, and geospatial
  networks.
