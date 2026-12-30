---
description: A practical, first-principles guide to RDF graphs, provenance, SPARQL queries, ontologies, reasoning, data validation, and applied knowledge graphs.
---

# The Semantic Web book

Software teams scatter facts about the same entities across databases, APIs, spreadsheets, and service code. Brittle glue scripts break once two systems use different IDs for one record, schemas drift, or a policy rule has to be duplicated across services. These chapters require no prior Semantic Web background and build every idea from scratch on one shared operations example.

## Chapters

Start at Chapter 1 for the fundamentals and read straight through to follow the running example. Readers who already know RDF and SPARQL may jump to Chapter 4 for ontologies, Chapter 5 for formal logic, Chapter 7 for validation, or Chapter 9 for applied architectures.

| Chapter | Topics |
|---|---|
| 1. [Graphs, IRIs, and triples](rdf-graphs.md) | Modeling facts as labeled edges with global IDs that merge across teams. |
| 2. [RDF 1.2, provenance, and time](statements-and-provenance.md) | Tracking who stated each fact, where it came from, and when it applied. |
| 3. [Querying and updating with SPARQL](sparql.md) | Matching graph patterns, following multi-hop paths, aggregating results, and updating data atomically. |
| 4. [Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md) | Defining shared categories, relationships, and domain rules directly inside the graph. |
| 5. [Logic foundations](logic-foundations.md) | Grounding ontologies in model theory, entailment vs. derivation, soundness, completeness, and complexity regimes. |
| 6. [Inference, profiles, and proofs](reasoning-and-proofs.md) | Computing implied facts across RDFS and OWL 2 profiles, optimizing reasoners, and inspecting proofs. |
| 7. [Validation with SHACL and ShEx](validation-and-shapes.md) | Checking required fields, types, and counts to block invalid writes before commit. |
| 8. [Ontology alignment](ontology-alignment.md) | Connecting independent vocabularies safely across teams without breaking shared definitions or versions. |
| 9. [Applied use cases](use-cases/README.md) | Applying the stack to agent memory, document QA, operations, biomedicine, and geospatial data. |

## Stack overview

Every layer operates on the same graph model. When reasoning is enabled and the relevant graphs are selected, inferred facts feed into queries and entailed-graph validation.

```mermaid
flowchart TD
    facts["Facts and provenance (Ch. 1-2)"] --> queries["Queries and updates (Ch. 3)"]
    facts --> rules["Logic and inference (Ch. 4-6)"]
    rules -->|"derived facts"| queries
    facts --> shapes["Validation shapes (Ch. 7)"]
    rules -->|"inferred types"| shapes
```

## Familiar equivalents

Each core standard parallels a familiar database or schema tool and extends it for connected data.

| Standard | Familiar equivalent | What it adds |
|---|---|---|
| RDF triples and IRIs | Database rows with global keys | Merges independent datasets without fixed tables, local key collisions, or schema migrations. |
| Named graphs and provenance | Source partitions and audit tables | Stores feed boundaries, sources, and effective dates directly in the graph for querying. |
| SPARQL | SQL with graph traversal | Matches variable-length paths and incomplete records without hand-written recursive joins or `NULL` padding. |
| RDFS and OWL | Type systems and rule engines | Derives implicit categories and flags contradictions under open-world assumptions where missing data is unknown. |
| SHACL and ShEx | JSON Schema or SQL `CHECK` | Enforces closed-world field, type, and count contracts over both stored and inferred facts. |

## Running the examples

Chapters 1 through 7 share one software operations dataset of services, data stores, runbooks, incidents, and a telemetry feed. The examples use standard W3C syntax, though the RDF 1.2, SPARQL 1.2, reasoning, and ShEx examples require a store that implements those features. Chapters 1 through 8 each end with an **In Sparkles** section linking to the matching feature guide. See [Install](../get-started/install.md) to set up Sparkles and run the examples locally.
