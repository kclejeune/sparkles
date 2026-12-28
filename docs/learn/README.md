---
description: A first-principles textbook covering RDF 1.2, provenance, SPARQL, RDFS, OWL 2 ontologies, description-logic reasoning profiles, SHACL, ShEx, and applied knowledge graphs.
---

# The Semantic Web book

Organizations scatter facts about the same entities across relational databases, JSON APIs, spreadsheets, taxonomies, and compliance rules buried in documents or service code. Glue scripts and ETL pipelines work until two systems name the same entity differently, schemas drift, someone asks where a fact came from and when it held, or a domain rule has to be re-implemented across five services.

The Semantic Web stack answers those failure modes with one shared graph model and five layered capabilities built on W3C Recommendations and related community specifications, keeping data, provenance, shared meaning, and validation contracts together in one open format.

## The Semantic Web stack

Each layer of the stack addresses one of those problems:

- **Global identifiers and RDF graphs:** named entities and relationships carry Internationalized Resource Identifiers (IRIs) while anonymous resources use blank nodes, and every fact is a triple `(subject, predicate, object)`. Independent datasets merge cleanly by preserving graph names and standardizing blank nodes apart, without central key registries or schema migrations.
- **Provenance and time with named graphs and RDF 1.2:** named graphs separate ingestion feeds and trust boundaries, while RDF 1.2 triple terms and reifiers attach sources, citations, and validity intervals directly to individual statements.
- **Graph queries and updates with SPARQL:** pattern matching traverses variable-depth paths, joins across named graphs, handles incomplete records without outer-join boilerplate, and applies updates atomically.
- **Machine-readable meaning and inference with RDFS and OWL 2:** class hierarchies, transitive properties, aliases, and logical restrictions live as triples beside the data, letting a deterministic reasoner compute entailed facts and checkable proofs instead of duplicating policy logic across services.
- **Data contracts and validation with SHACL and ShEx:** closed-world shape languages (the W3C SHACL Recommendation and the W3C ShEx Community Group specification) validate that concrete records carry required fields, datatypes, and cardinalities; paired with a store's write-time transaction guards, they reject invalid writes before commit.

## Scope and running example

The six chapters below form a vendor-neutral, first-principles guide to these Semantic Web specifications, starting from a single triple and building up to OWL 2 profiles, computational complexity, and SHACL or ShEx validation. Each chapter closes with a short **In Sparkles** section noting how Sparkles implements the specification and linking to the corresponding feature guide.

Chapters 1 through 6 share one small operations scenario of services, data stores, runbooks, incidents, and a telemetry feed linking an external gateway alias to an internal billing API backed by a customer ledger. Snippets use standard W3C syntax; short fragments assume the chapter's prefixes, OWL declarations, loaded graphs, and explicit reasoning graph selection (Sparkles defaults reasoning to the default graph). See [Install](../get-started/install.md) to run examples locally.

## Chapters

| Chapter | Question answered |
|---|---|
| 1. [Graphs, IRIs, and triples](rdf-graphs.md) | How do global identifiers and triple sets merge independent datasets without central schemas? |
| 2. [RDF 1.2, provenance, and time](statements-and-provenance.md) | How do named graphs, triple terms, and reifiers track sources and validity over time? |
| 3. [Querying and updating with SPARQL](sparql.md) | How do graph patterns, property paths, and updates query and modify linked data? |
| 4. [Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md) | How do open-world ontologies encode shared domain meaning inside the graph itself? |
| 5. [Inference, profiles, and proofs](reasoning-and-proofs.md) | How do reasoners derive facts, trade expressiveness for speed, and justify answers? |
| 6. [Validation with SHACL and ShEx](validation-and-shapes.md) | How do closed-world shape languages enforce structural contracts over asserted and inferred graphs? |
| 7. [Applied use cases](use-cases/README.md) | How do all six chapters combine across five end-to-end engineering domains? |

[Use cases](use-cases/README.md) applies the full stack to cited agent memory, document QA with GraphRAG, software operations, biomedical ontologies, and geospatial networks.
