---
description: Introduction to knowledge graphs, global identifiers, RDF, SPARQL, OWL reasoning, and shape validation for readers with a math or computer science background.
---

# Introduction to the Semantic Web

A knowledge graph represents a domain as a set of directed, typed edges between entities
and literal values. Unlike a relational database with fixed tables or a vector index over
opaque text chunks, every named entity and edge type in a Semantic Web graph carries a
global identifier, and the domain's rules sit beside the data in the same graph format.

## Knowledge graphs and global identity

Formally, a Semantic Web graph is a set of triples `(subject, predicate, object)`.
Subjects are IRIs or blank nodes, predicates are IRIs, and objects are IRIs, blank nodes,
literals, or triple terms. IRIs (Internationalized Resource Identifiers) give named
entities and edge types global identity across independent datasets.

Representing data as IRI-labeled triples changes how datasets merge, evolve, and answer
queries:

- **Schema-free merging:** independent datasets that name the same entity with the same
  IRI merge by set union, without reconciling local auto-increment keys or maintaining
  join tables.
- **Explicit typed relationships:** predicates are first-class identifiers with their own
  types and hierarchies. Variable-depth paths and transitive chains compose directly in
  queries without hand-written recursive joins or denormalized caches.
- **Exact identity beside unstructured text:** vector indexes rank similar passages by
  embedding distance, whereas a typed graph preserves exact entity identity, provenance,
  and logical constraints that a query engine evaluates deterministically.

## The Semantic Web stack

The W3C Semantic Web specifications layer four capabilities over this single graph model:
RDF for data representation, SPARQL for querying and updates, RDFS and OWL for formal
vocabularies and reasoning, and SHACL (a W3C Recommendation) or ShEx (a W3C Community
Group specification) for structural validation.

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

- **RDF graphs:** encode statements as directed triples with global IRIs, partition
  sources into named graphs, and attach provenance or edge metadata directly to statements
  with RDF 1.2 triple terms and reifiers.
- **SPARQL:** matches graph patterns with logical variables, traverses variable-depth
  property paths, computes aggregates, constructs new graphs, and applies atomic updates.
- **RDFS and OWL:** store class hierarchies, property chains, equivalences, and
  disjointness axioms as triples beside the asserted data. Under open-world semantics, a
  deterministic reasoner computes entailed facts with inspectable derivations and flags
  logical contradictions.
- **SHACL and ShEx:** apply closed-world structural contracts over a graph, verifying that
  concrete records carry required properties, datatypes, and cardinalities.

## Chapter map

The lessons below develop each layer from first principles on a shared operations graph,
and the use cases apply the same stack across five engineering domains:

- **[RDF graphs](rdf-graphs.md):** triples, global IRIs, Turtle shorthand, typed literals,
  RDF 1.2 statement annotations, named graphs, and standard vocabularies.
- **[SPARQL](sparql.md):** triple patterns, joins, filters, optional edges, property
  paths, named graphs, aggregates, graph construction, and atomic updates.
- **[Ontologies and reasoning](ontologies-and-reasoning.md):** vocabularies and OWL
  axioms, deterministic inference, proof trees, contradiction detection, open-world
  reasoning versus closed-world SHACL validation, and reasoning profiles.
- **[Use cases](../use-cases/README.md):** applied graph models for agent memory,
  document QA with GraphRAG, software operations, biomedical ontologies, and geospatial
  networks.
