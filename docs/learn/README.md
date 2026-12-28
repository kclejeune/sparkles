---
description: A sequential six-chapter guide to RDF 1.2, SPARQL, RDFS, OWL 2, deterministic reasoning, SHACL, ShEx, and applied knowledge graph designs.
---

# The Semantic Web book

A refund worker depends on a payments gateway. A separate telemetry feed identifies that gateway as the billing API, which reads a customer ledger. Connecting those records reveals a dependency on sensitive data and changes the deployment rule.

Traditional schemas bind identifiers to one table or service. The Semantic Web assigns global identifiers to entities and relationships so independent systems merge facts without a central mapping table, and stores schemas as triples alongside the data they describe.

## The Semantic Web stack

Four layers turn raw graph edges into verified query answers and enforced contracts.

```mermaid
flowchart TD
    data["1. RDF 1.2 Graphs and Provenance"] --> sparql["2. SPARQL Queries and Updates"]
    vocab["3. RDFS and OWL Vocabularies"] --> reasoner["4. Reasoner (Profiles and Proofs)"]
    data --> reasoner
    reasoner --> sparql
    data --> shapes["4. SHACL and ShEx Shapes"]
    reasoner --> shapes
```

Because reasoning derives new facts before queries or shape checks run, a contract requiring a runbook catches gaps on services inferred from indirect dependencies.

## Shared running example

Chapters 1 through 6 build on one small software-operations graph: services, data stores, runbooks, and a telemetry feed. Every Turtle, TriG, SPARQL, OWL, SHACL, and ShEx snippet runs directly in Sparkles. Install the binary from [Install](../get-started/install.md), or start a server and open `/ui/datasets?demo=ops-demo` to explore a preset operations graph in the browser.

## Chapter guide

| Chapter | Topic |
|---|---|
| 1. [Graphs, IRIs, and triples](rdf-graphs.md) | Triples, global IRIs, Turtle, literals, blank nodes, named graphs, and standard vocabularies. |
| 2. [RDF 1.2, provenance, and time](statements-and-provenance.md) | Triple terms, reifiers, annotation syntax, PROV-O citations, and valid time. |
| 3. [Querying and updating with SPARQL](sparql.md) | Patterns, joins, filters, paths, named graphs, aggregates, and atomic updates. |
| 4. [Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md) | Schema-as-data, RDFS hierarchies, SKOS, OWL 2 axioms, and the open-world assumption. |
| 5. [Inference, profiles, and proofs](reasoning-and-proofs.md) | Materialization versus query-time rules, proof trees, contradictions, and OWL 2 profiles. |
| 6. [Validation with SHACL and ShEx](validation-and-shapes.md) | Closed-world contracts, SHACL shapes, ShEx schemas, and write-time guards. |
| 7. [Applied use cases](../use-cases/README.md) | Five complete architectures tying Chapters 1 through 6 together. |
