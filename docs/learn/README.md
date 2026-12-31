---
description: A practical, first-principles guide to RDF graphs, provenance, SPARQL queries, ontologies, reasoning, data validation, and applied knowledge graphs.
---

# The Semantic Web book

A Semantic Web stack merges facts across independent sources under global identifiers, tracks statement provenance, derives implied classifications with auditable proofs, enforces structural contracts, and aligns external vocabularies on one graph model. These layers store rules beside the data. No prior background is required. The guides build every layer from first principles on one dataset.

## End-to-end example

The foundational guides build a clinical pharmacology graph (`bio-kb.trig`) to answer one multi-layer question: which drugs reach an oncogenic signaling pathway, carry audited clinical evidence and required registry references, and align safely with external regulatory and clinical vocabularies?

In `bio-kb.trig`, the default graph links imatinib through BCR-ABL1 to the STAT5 oncogenic pathway, links pimozide directly to that pathway, and links asciminib to the alias `bio:abl1-fusion` without a registry reference. Named graph `bio:literature-feed` equates that alias with BCR-ABL1 via `owl:sameAs` and records a cardiotoxicity signal.

- [Graphs, IRIs, and triples](rdf-graphs.md) stores drugs, targets, and pathways under global IRIs and isolates `bio:literature-feed` in a named graph.
- [RDF 1.2, provenance, and time](statements-and-provenance.md) attaches PubMed citations, confidence scores, revision chains, and valid-time bounds to indication and approval edges while keeping retired claims unasserted.
- [Querying and updating with SPARQL](sparql.md) traces `bio:affects+` paths, queries named graphs and annotations, surfaces missing registry links, and shows atomic alias normalization in a separate mutation example.
- [Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md) and [Logic foundations](logic-foundations.md) define pathway hierarchies, transitive targeting, safety-signal chains, and `bio:OncologyCandidate` rules grounded in open-world model theory and complexity bounds.
- [Inference, profiles, and proofs](reasoning-and-proofs.md) closes both original `bio-kb.trig` graphs combined with the pharmacology ontology under OWL 2 RL when reasoning is enabled, classifying imatinib, pimozide, and asciminib as `bio:OncologyCandidate`, tracing asciminib's six-rule proof, and flagging disjoint `bio:NonOncologyAgent` conflicts.
- [Validation with SHACL and ShEx](validation-and-shapes.md) catches asciminib's missing `bio:registryRef` and checks `bio:clinicalTrial` links on inferred candidates when reasoning is enabled over the selected graphs.
- [Ontology alignment](ontology-alignment.md) aligns pharmacology, pharmacovigilance, and clinical vocabularies with Basic Formal Ontology (BFO), SKOS, SSSOM, and locality modules. Classifying the combined ontologies and bridge axioms detects an erroneous equivalence between reaction processes and safety reports under BFO disjointness.

## Applied architectures

[Applied use cases](use-cases/README.md) applies the full stack to five production workloads.

- [Biomedical ontologies](use-cases/biomedical-ontology.md) classifies anatomy and disease axioms with OWL 2 EL and DL, runs Manchester DL queries, isolates unsatisfiability justifications, and enforces SHACL gates on ROBOT-compatible releases.
- [Cited agent memory](use-cases/agent-memory.md) stores PROV-O claims in per-source graphs with revision chains, review inboxes, and cited recall.
- [Document QA and GraphRAG](use-cases/document-qa-graphrag.md) pairs span-verified claims in audience-scoped graphs with BM25, vector retrieval, and Leiden reports.
- [Geospatial networks](use-cases/geospatial-network.md) chains GeoSPARQL proximity lookups into weighted RDF 1.2 shortest-path routing.
- [Software operations](use-cases/software-operations.md) traces vulnerability blast radius across service dependencies and package aliases on staged patch branches.

## Reading order

The guides proceed bottom-up from triples to applied architectures. Readers familiar with RDF and SPARQL can start at [Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md), [Logic foundations](logic-foundations.md), [Validation with SHACL and ShEx](validation-and-shapes.md), or [Applied use cases](use-cases/README.md).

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

### Layer data flow

Every layer shares the same graph model. When reasoning is enabled over selected graphs, inferred facts feed queries and entailed-graph validation.

```mermaid
flowchart TD
    facts["Facts and provenance (RDF 1.2)"] --> queries["Queries and updates (SPARQL)"]
    facts --> rules["Logic and inference (RDFS / OWL 2)"]
    rules -->|"derived facts"| queries
    facts --> shapes["Validation shapes (SHACL / ShEx)"]
    rules -->|"inferred types"| shapes
```

### Familiar equivalents

Each layer has a familiar database or schema counterpart.

| Layer | Familiar equivalent | What it adds |
|---|---|---|
| RDF triples and IRIs | Database rows with global keys | Merges independent datasets without fixed tables, local key collisions, or schema migrations. |
| Named graphs and provenance | Source partitions and audit tables | Stores feed boundaries, sources, and effective dates directly in the graph for querying. |
| SPARQL | SQL with graph traversal | Matches variable-length paths and incomplete records without hand-written recursive joins or `NULL` padding. |
| RDFS and OWL | Type systems and rule engines | Derives implicit categories and flags contradictions under open-world assumptions where missing data is unknown. |
| SHACL and ShEx | JSON Schema or SQL `CHECK` | Enforces closed-world field, type, and count contracts over both stored and inferred facts. |

## Running the examples

[Graphs, IRIs, and triples](rdf-graphs.md) through [Validation with SHACL and ShEx](validation-and-shapes.md) share `bio-kb.trig`, which [Ontology alignment](ontology-alignment.md) extends with pharmacovigilance and clinical vocabularies. Examples use W3C syntax, though RDF 1.2, SPARQL 1.2, reasoning, and ShEx require a store supporting those features. Each foundational guide ends with an **In Sparkles** section linking to its feature guide. See [Install](../get-started/install.md) to run the examples locally.
