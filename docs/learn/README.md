---
description: A practical, first-principles guide to RDF graphs, provenance, SPARQL queries, ontologies, reasoning, data validation, and applied knowledge graphs.
---

# The Semantic Web book

Knowledge graphs connect facts authored across independent sources using global identifiers, formal vocabularies, and logical rules stored alongside the data. Standard W3C specifications separate data representation, statement provenance, graph querying, ontological inference, structural validation, and cross-vocabulary alignment into composable layers. These guides require no prior Semantic Web background and build each layer from first principles on one shared running dataset.

## Reading order

The guides below follow a recommended bottom-up reading order, starting from atomic triples and progressing through provenance, querying, ontologies, formal logic, reasoning, validation, alignment, and applied architectures. Readers who already know RDF and SPARQL can start at [Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md), [Logic foundations](logic-foundations.md), [Validation with SHACL and ShEx](validation-and-shapes.md), or [Applied use cases](use-cases/README.md).

| Guide | Topics |
|---|---|
| [Graphs, IRIs, and triples](rdf-graphs.md) | Modeling facts as labeled edges with global IDs that merge across independent sources. |
| [RDF 1.2, provenance, and time](statements-and-provenance.md) | Attaching sources, citations, revision chains, and validity intervals to individual statements. |
| [Querying and updating with SPARQL](sparql.md) | Matching graph patterns, traversing multi-hop paths, aggregating results, and updating graphs atomically. |
| [Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md) | Separating shared terminology from instance data with class hierarchies, properties, and logical axioms. |
| [Logic foundations](logic-foundations.md) | Grounding ontologies in model theory, entailment vs. derivation, soundness, completeness, and complexity regimes. |
| [Inference, profiles, and proofs](reasoning-and-proofs.md) | Computing implied facts across RDFS and OWL 2 profiles, optimizing reasoners, and inspecting proofs. |
| [Validation with SHACL and ShEx](validation-and-shapes.md) | Enforcing closed-world field, datatype, and cardinality contracts on asserted and inferred graphs. |
| [Ontology alignment](ontology-alignment.md) | Connecting overlapping domain ontologies safely with upper ontologies, mappings, modules, and release governance. |
| [Applied use cases](use-cases/README.md) | Applying the stack to agent memory, document QA, operations, biomedicine, and geospatial data. |

## Stack overview

Every layer operates on the same graph model. When reasoning is enabled and the relevant graphs are selected, inferred facts feed into queries and entailed-graph validation.

```mermaid
flowchart TD
    facts["Facts and provenance (RDF 1.2)"] --> queries["Queries and updates (SPARQL)"]
    facts --> rules["Logic and inference (RDFS / OWL 2)"]
    rules -->|"derived facts"| queries
    facts --> shapes["Validation shapes (SHACL / ShEx)"]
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

The foundational guides from [Graphs, IRIs, and triples](rdf-graphs.md) through [Validation with SHACL and ShEx](validation-and-shapes.md) share one biomedical and clinical pharmacology knowledge graph (`bio-kb.trig`) covering drugs, molecular targets, signaling pathways, literature provenance, and regulatory approvals, and [Ontology alignment](ontology-alignment.md) extends it with pharmacovigilance registry and clinical terminology vocabularies. The examples use standard W3C syntax, though the RDF 1.2, SPARQL 1.2, reasoning, and ShEx examples require a store that implements those features. Each foundational guide ends with an **In Sparkles** section linking to the matching feature guide. See [Install](../get-started/install.md) to set up Sparkles and run the examples locally.
