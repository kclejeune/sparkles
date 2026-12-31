---
description: A practical, first-principles guide to RDF graphs, provenance, SPARQL queries, ontologies, reasoning, data validation, and applied knowledge graphs.
---

# The Semantic Web book

A Semantic Web stack merges facts across independent sources under global identifiers, tracks provenance, derives classifications with auditable proofs, enforces structural contracts, and aligns vocabularies on one graph model. No prior background is required; each guide builds one layer from first principles.

## End-to-end example

Software teams ship services built from shared libraries, while vulnerability reports arrive from external feeds. Some services reference a vulnerable library under an older package alias, hiding exposure from string lookups. Release gates require every affected service to carry a security review ticket and never hold a conflicting clean-bill-of-health mark.

A Software Bill of Materials (SBOM) lists each software service and the libraries it depends on. The foundational guides model this scenario in one shared dataset (`sbom-kb.trig`) and add one Semantic Web layer per chapter.

### Components in the example

| Component | Kind | Role in the example |
|---|---|---|
| Gateway API | Service | Depends on TLS Core and Metrics SDK; carries review ticket `SEC-1042`. |
| Billing Worker | Service | Depends directly on ASN.1 Parser; carries review ticket `SEC-1043`. |
| Auth Proxy | Service | Depends on legacy alias `libasn1-legacy`; omits a security review ticket. |
| TLS Core, ASN.1 Parser, `libasn1-legacy` | Shared libraries and alias | TLS Core depends on ASN.1 Parser; `libasn1-legacy` names ASN.1 Parser under an older package name. |
| Advisory feed and `adv-example-1` | External security data | External feed equates `libasn1-legacy` with ASN.1 Parser and carries a revocation notice; synthetic report `adv-example-1` affects ASN.1 Parser. |
| Affected status, clean status, review tickets | Release-gate outcomes | Affected services conflict with a verified-clean mark and require a security review ticket to ship. |

```mermaid
flowchart TD
    subgraph inv["Internal SBOM inventory (default graph)"]
        gw["Gateway API<br/>(ticket SEC-1042)"] -->|"depends on"| tls["TLS Core"]
        tls -->|"depends on"| asn1["ASN.1 Parser"]
        bw["Billing Worker<br/>(ticket SEC-1043)"] -->|"depends on"| asn1
        ap["Auth Proxy<br/>(no review ticket)"] -->|"depends on"| legacy["libasn1-legacy<br/>(legacy alias)"]
        asn1 -->|"affected by"| adv["Vulnerability report<br/>adv-example-1"]
    end
    subgraph feed["External advisory feed (named graph)"]
        eq["Same library<br/>(libasn1-legacy = ASN.1 Parser)"]
        notice["Revocation notice<br/>(for ASN.1 Parser)"]
    end
    legacy -.->|"equated by feed"| eq
    eq -.-> asn1
    notice -->|"targets"| asn1
    subgraph gate["Release-gate outcomes"]
        aff["All 3 services inferred<br/>AffectedArtifact"]
        clean["Conflicts with<br/>VerifiedClean mark"]
        ticket["Auth Proxy blocked:<br/>missing reviewTicket"]
    end
    adv -->|"propagates exposure"| aff
    eq -->|"resolves alias"| aff
    aff --> clean
    aff --> ticket
```

### Chapter progression

- [Graphs, IRIs, and triples](rdf-graphs.md) records the services, shared libraries, and vulnerability report under global identifiers and separates the external advisory feed into a named graph.
- [RDF 1.2, provenance, and time](statements-and-provenance.md) attaches external security-bulletin citations, confidence scores, revision history, and effective dates to vulnerability links while keeping retired claims inactive.
- [Querying and updating with SPARQL](sparql.md) traces multi-hop dependency chains, reads the external feed and citations, finds services missing review tickets, and updates graph links atomically.
- [Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md) and [Logic foundations](logic-foundations.md) define component hierarchies, transitive dependencies, and exposure rules under open-world logic and explain why reasoning stays decidable.
- [Inference, profiles, and proofs](reasoning-and-proofs.md) closes both graphs with a rule-based reasoner, classifying Gateway API, Billing Worker, and Auth Proxy as affected, showing Auth Proxy's six-step proof, and flagging conflicting verified-clean marks.
- [Validation with SHACL and ShEx](validation-and-shapes.md) runs closed-world structural rules over the inferred graph to block Auth Proxy for lacking a security review ticket.
- [Ontology alignment](ontology-alignment.md) connects external inventory, advisory, and build vocabularies with a shared upper ontology and mapping metadata, catching category mistakes such as equating a disclosure process with a published document.

## Applied architectures

[Applied use cases](use-cases/README.md) applies the full stack to five production workloads.

- [Biomedical ontologies](use-cases/biomedical-ontology.md) classifies anatomy and disease axioms with OWL 2 EL and DL, isolates unsatisfiability justifications, and enforces SHACL release gates.
- [Cited agent memory](use-cases/agent-memory.md) stores PROV-O claims in per-source graphs with revision chains, review inboxes, and cited recall.
- [Document QA and GraphRAG](use-cases/document-qa-graphrag.md) pairs span-verified claims in audience-scoped graphs with BM25, vector retrieval, and Leiden reports.
- [Geospatial networks](use-cases/geospatial-network.md) chains GeoSPARQL proximity lookups into weighted RDF 1.2 shortest-path routing.
- [Software operations](use-cases/software-operations.md) traces vulnerability blast radius across service dependencies and package aliases on staged patch branches.

## Reading order

The guides proceed bottom-up from triples to applied architectures. Readers familiar with RDF and SPARQL can start at [Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md), [Logic foundations](logic-foundations.md), [Validation with SHACL and ShEx](validation-and-shapes.md), or [Applied use cases](use-cases/README.md).

| Guide | Topics |
|---|---|
| [Graphs, IRIs, and triples](rdf-graphs.md) | Labeled edges, global identifiers, and named graphs. |
| [RDF 1.2, provenance, and time](statements-and-provenance.md) | Citations, revision chains, and validity intervals on statements. |
| [Querying and updating with SPARQL](sparql.md) | Graph patterns, multi-hop paths, aggregates, and atomic updates. |
| [Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md) | Shared terminology, class hierarchies, properties, and axioms. |
| [Logic foundations](logic-foundations.md) | Model theory, entailment, soundness, completeness, and complexity. |
| [Inference, profiles, and proofs](reasoning-and-proofs.md) | RDFS and OWL 2 profiles, optimizations, and derivation proofs. |
| [Validation with SHACL and ShEx](validation-and-shapes.md) | Closed-world field, datatype, and count contracts. |
| [Ontology alignment](ontology-alignment.md) | Upper ontologies, mappings, modules, and vocabulary governance. |
| [Applied use cases](use-cases/README.md) | Agent memory, GraphRAG, operations, biomedicine, and geospatial data. |

## Stack overview

### Layer data flow

Every layer shares one graph model. With reasoning enabled, inferred facts feed queries and validation.

```mermaid
flowchart TD
    facts["Facts and provenance (RDF 1.2)"] --> queries["Queries and updates (SPARQL)"]
    facts --> rules["Logic and inference (RDFS / OWL 2)"]
    rules -->|"derived facts"| queries
    facts --> shapes["Validation shapes (SHACL / ShEx)"]
    rules -->|"inferred types"| shapes
```

### Familiar equivalents

| Layer | Familiar equivalent | What it adds |
|---|---|---|
| RDF triples and IRIs | Database rows with global keys | Merges independent datasets without fixed tables or local key collisions. |
| Named graphs and provenance | Source partitions and audit tables | Stores feed boundaries, citations, and effective dates in the graph. |
| SPARQL | SQL with graph traversal | Matches variable-length paths and incomplete records without recursive joins. |
| RDFS and OWL | Type systems and rule engines | Derives implicit classes and flags contradictions under open-world logic. |
| SHACL and ShEx | JSON Schema or SQL `CHECK` | Enforces closed-world field, type, and count contracts on asserted and inferred data. |

## Running the examples

The first seven guides share `sbom-kb.trig`, which [Ontology alignment](ontology-alignment.md) extends with external advisory and build vocabularies. Examples use W3C syntax; RDF 1.2, SPARQL 1.2, reasoning, and ShEx require a store supporting those features. Each guide ends with an **In Sparkles** section linking to its feature guide. See [Install](../get-started/install.md) to run examples locally.
