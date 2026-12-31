---
description: A practical, first-principles guide to RDF graphs, provenance, SPARQL queries, ontologies, reasoning, data validation, and applied knowledge graphs.
---

# The Semantic Web book

A Semantic Web stack merges facts across independent sources under global identifiers, tracks provenance, derives classifications with auditable proofs, enforces structural contracts, and aligns vocabularies on one graph model. No prior background is required. Each guide builds one layer from first principles.

## End-to-end example

Teams ship services built from shared libraries, while vulnerability notices arrive from external feeds. Older package aliases hide exposure from string lookups. Release gates require every affected service to carry a review ticket and forbid conflicting verified-clean marks.

A Software Bill of Materials (SBOM) lists each service and its library dependencies. The foundational guides model this scenario in `sbom-kb.trig`, adding one layer per chapter.

### Components in the example

| Component | Kind | Role in the example |
|---|---|---|
| TLS Core, ASN.1 Parser, Metrics SDK, `libasn1-legacy` | Libraries and alias | TLS Core depends on ASN.1 Parser, Metrics SDK is a utility library, and `libasn1-legacy` aliases ASN.1 Parser. |
| Gateway API | Service | Gateway API depends on TLS Core and Metrics SDK and carries review ticket `SEC-1042`. |
| Billing Worker | Service | Billing Worker depends directly on ASN.1 Parser and carries review ticket `SEC-1043`. |
| Auth Proxy | Service | Auth Proxy depends on `libasn1-legacy` and omits a security review ticket. |
| `adv-example-1` | Default-graph report | Synthetic vulnerability report `adv-example-1` is recorded in the default graph and affects ASN.1 Parser. |
| `sbom:advisory-feed` | External named graph | This separate named graph equates `libasn1-legacy` with ASN.1 Parser and carries a revocation notice for ASN.1 Parser. |
| Affected status, clean status, review tickets | Gate outcomes | Affected services require a review ticket to ship. A later import marking an affected service verified clean triggers a contradiction. |

```mermaid
flowchart TD
    subgraph inv["Internal SBOM inventory and report (default graph)"]
        gw["Gateway API<br/>(ticket SEC-1042)"] -->|"depends on"| tls["TLS Core"]
        gw -->|"depends on"| metrics["Metrics SDK"]
        tls -->|"depends on"| asn1["ASN.1 Parser"]
        bw["Billing Worker<br/>(ticket SEC-1043)"] -->|"depends on"| asn1
        ap["Auth Proxy<br/>(no review ticket)"] -->|"depends on"| legacy["libasn1-legacy<br/>(legacy alias)"]
        asn1 -->|"affected by"| adv["Synthetic report<br/>adv-example-1"]
    end
    subgraph feed["External advisory feed (sbom:advisory-feed named graph)"]
        eq["Same library<br/>(libasn1-legacy = ASN.1 Parser)"]
        notice["Revocation notice<br/>(for ASN.1 Parser)"]
    end
    legacy -.->|"equated by feed"| eq
    eq -.-> asn1
    notice -->|"targets"| asn1
    subgraph gate["Release-gate outcomes"]
        aff["All 3 services inferred<br/>AffectedArtifact"]
        clean["Contradiction if a later import<br/>asserts VerifiedClean"]
        ticket["Auth Proxy blocked:<br/>missing reviewTicket"]
    end
    adv -->|"propagates exposure"| aff
    eq -->|"resolves alias"| aff
    aff -.->|"if marked clean later"| clean
    aff -->|"validated now"| ticket
```

### Chapter progression

- [Graphs, IRIs, and triples](rdf-graphs.md) records services, shared libraries, and `adv-example-1` in the default graph and isolates `sbom:advisory-feed` in a named graph.
- [RDF 1.2, provenance, and time](statements-and-provenance.md) attaches bulletin citations, confidence scores, revision history, and effective dates to vulnerability links while keeping retired claims inactive.
- [Querying and updating with SPARQL](sparql.md) traces multi-hop dependencies, reads the feed and citations, finds missing review tickets, and updates links atomically.
- [Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md) and [Logic foundations](logic-foundations.md) define component hierarchies, transitive dependencies, and exposure rules under open-world logic and explain why reasoning stays decidable.
- [Inference, profiles, and proofs](reasoning-and-proofs.md) closes both graphs, classifies all three services as affected, traces Auth Proxy's six-step proof, and flags a contradiction if a later import marks an affected service as verified clean.
- [Validation with SHACL and ShEx](validation-and-shapes.md) enforces closed-world structural rules on the inferred graph, blocking Auth Proxy for lacking a review ticket.
- [Ontology alignment](ontology-alignment.md) aligns inventory, advisory, and build vocabularies with an upper ontology and mapping metadata, catching category mistakes such as equating a process with a document.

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

The first seven guides share `sbom-kb.trig`, which [Ontology alignment](ontology-alignment.md) extends with external advisory and build vocabularies. Examples use W3C syntax. RDF 1.2, SPARQL 1.2, reasoning, and ShEx require a store supporting those features. Each guide ends with an **In Sparkles** section linking to its feature guide. See [Install](../get-started/install.md) to run examples locally.
