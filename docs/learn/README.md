---
description: A first-principles textbook covering RDF 1.2, provenance, SPARQL, RDFS, OWL 2 ontologies, description-logic reasoning profiles, SHACL, ShEx, ontology alignment, and applied knowledge graphs.
---

# The Semantic Web book

Organizations scatter facts about the same entities across databases, JSON APIs, spreadsheets, and service code. Glue scripts hold up until two systems name the same entity differently, schemas drift, provenance goes missing, or one policy rule must be rewritten across five services.

W3C Recommendations and companion specifications solve those failures with one open graph model. It covers global identity, statement provenance, graph queries, formal ontologies, and structural validation.

## Core standards

- **Global identifiers and RDF graphs:** named entities and relationships use Internationalized Resource Identifiers (IRIs), anonymous resources use blank nodes, and every fact is a triple `(subject, predicate, object)`. Independent datasets merge by keeping graph names and renaming blank nodes apart, with no central key registry or schema migration.
- **Provenance and time with named graphs and RDF 1.2:** named graphs separate ingestion feeds and trust boundaries. RDF 1.2 triple terms and reifiers attach sources, citations, and validity intervals to individual statements.
- **Graph queries and updates with SPARQL:** pattern matching walks variable-depth paths, joins across named graphs, handles incomplete records without outer-join boilerplate, and applies updates atomically.
- **Machine-readable meaning and inference with RDFS and OWL 2:** class hierarchies, transitive properties, aliases, and logical restrictions live as triples beside the data. A deterministic reasoner derives entailed facts and checkable proofs instead of duplicating policy logic in application code.
- **Data contracts and validation with SHACL and ShEx:** closed-world shape languages (W3C SHACL and the W3C ShEx Community Group specification) check required fields, datatypes, and cardinalities. Paired with write guards, they reject invalid commits.

```mermaid
flowchart TD
    rdf["RDF 1.2 and<br/>Named Graphs<br/>(Ch. 1-2)"] --> reason["Open-World Reasoner<br/>RDFS / OWL 2<br/>(Ch. 5)"]
    owl["RDFS and OWL 2<br/>Ontologies<br/>(Ch. 4)"] --> reason
    align["Upper and Bridge<br/>Alignments<br/>(Ch. 7)"] --> owl
    rdf --> sparql["SPARQL 1.2<br/>Query and Update<br/>(Ch. 3)"]
    reason -->|"entailed facts<br/>+ proofs"| sparql
    rdf --> val["Closed-World Shapes<br/>SHACL / ShEx<br/>(Ch. 6)"]
    reason -->|"inferred types"| val
```

## Engineering analogies

Each standard maps to a familiar database, type-system, or build construct, with clear differences in graph and logic semantics.

| Standard | Familiar equivalent | Shared behavior | Difference |
|---|---|---|---|
| RDF triples and IRIs | Normalized rows with global keys | Independent datasets merge without a central key registry. | No fixed columns; anonymous blank nodes exist; schemas live as triples. |
| Named graphs and RDF 1.2 | Source partitions and row provenance tags | Isolates feeds and attaches source, confidence, and valid time to claims. | Provenance is queryable graph data instead of a sidecar audit table. |
| SPARQL | SQL plus recursive CTEs | Joins, aggregates, filters, subqueries, and atomic updates behave like SQL. | Adds variable predicates, property paths, and incomplete records without `NULL` padding. |
| RDFS and OWL 2 | Type system plus Datalog rules | Derives classifications and catches logical contradictions across modules. | Uses Open-World Assumption and No Unique-Name Assumption instead of closed checks. |
| SHACL and ShEx | JSON Schema, Protobuf, or SQL `CHECK` | Enforces closed-world required properties, datatypes, cardinalities, and patterns. | Validates asserted or inferred graph neighborhoods; SHACL adds paths, ShEx adds recursion. |
| BFO and upper ontologies | Standard-library base interfaces | Domain models share foundational categories across teams. | Enforces formal ontological disjointness instead of method signatures. |
| SSSOM and SLME | Crosswalk tables and tree-shaking | SSSOM maps terms loosely; SLME slices a module for a seed signature. | SLME preserves logical entailments over the seed beyond syntactic symbol references. |

## Scope and running example

The seven chapters below teach these standards from first principles, from triples through OWL 2 profiles, SHACL and ShEx validation, and ontology alignment. Each chapter ends with an **In Sparkles** section linking to its feature guide.

Chapters 1 through 6 share one operations dataset of services, data stores, runbooks, incidents, and a telemetry feed linking an external gateway alias to an internal billing API backed by a customer ledger.

Examples use standard W3C syntax. Short snippets assume the chapter's prefixes, OWL declarations, loaded graphs, and explicit reasoning graph selection (Sparkles reasons over the default graph unless configured otherwise). See [Install](../get-started/install.md) to run examples locally.

## Chapters

| Chapter | Core topics |
|---|---|
| 1. [Graphs, IRIs, and triples](rdf-graphs.md) | Global IRIs, triple sets, literals, blank nodes, Turtle syntax, and named graphs. |
| 2. [RDF 1.2, provenance, and time](statements-and-provenance.md) | Classic reification limits, triple terms, reifiers, PROV-O lineage, and bitemporal timelines. |
| 3. [Querying and updating with SPARQL](sparql.md) | Graph patterns, joins, three-valued filters, property paths, named graphs, and updates. |
| 4. [Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md) | Open-world semantics, No-UNA, TBox and ABox, RDFS, SKOS, and OWL 2 axioms. |
| 5. [Inference, profiles, and proofs](reasoning-and-proofs.md) | Logic foundations, Description Logic complexity, OWL 2 profiles, optimizations, and proofs. |
| 6. [Validation with SHACL and ShEx](validation-and-shapes.md) | Closed-world validation over asserted and inferred graphs, SHACL, ShEx, and write guards. |
| 7. [Ontology alignment](ontology-alignment.md) | Category collisions, BFO, SSSOM and SKOS mappings, locality modules, and version governance. |
| 8. [Applied use cases](use-cases/README.md) | End-to-end architectures combining graphs, reasoning, validation, and snapshots across five domains. |

[Applied use cases](use-cases/README.md) applies these standards to cited agent memory, document QA with GraphRAG, software operations, biomedical ontologies, and geospatial networks.
