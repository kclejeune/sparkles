---
description: Seven chapters connect RDF graphs, SPARQL, reasoning, validation, graph analytics, Sparkles storage and applied use cases through a service catalog and a biomedical ontology.
---

# Introduction to the Semantic Web

A refund worker depends on a payments gateway. A telemetry feed identifies that
gateway as the billing API. Connecting those names reveals a dependency on a sensitive
database and changes the deployment decision.

## Knowledge graphs and global identity

A knowledge graph represents entities and their relationships. The Semantic Web
uses global identifiers for both. Independent publishers can describe the same
service in separate graphs and join their records through its identifier.

## The Semantic Web stack

RDF encodes facts as triples, SPARQL matches patterns across them, and an ontology's
rules can supply additional facts before a query or shape check runs. Because inference
expands the graph, the choice of inputs changes what both tools see.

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

A shape requiring a runbook can therefore detect a gap on a service that the
reasoner classified from its dependencies.

## Try the lessons live

The [operations preset](http://localhost:3030/ui/datasets?demo=ops-demo) ships with
starter queries, while reproducing the exact lesson results requires loading the separate
[39-quad catalog](rdf-graphs.md#named-graphs-and-the-operations-dataset). The
[biomedical preset](http://localhost:3030/ui/datasets?demo=bio-demo) provides the class
hierarchy and label checks, and both presets run in the
[local web UI](../GETTING-STARTED.md#first-dataset-over-http-and-the-web-ui).

## Chapter map

| Chapter | First section | Second section | Third section |
|---|---|---|---|
| 1. [RDF and knowledge graphs](rdf-graphs.md) | [Serialization](rdf/serialization-and-syntax.md) | [RDF 1.2 provenance](rdf/rdf-12-and-provenance.md) | [Modeling and vocabularies](rdf/modeling-and-vocabularies.md) |
| 2. [SPARQL queries and updates](sparql.md) | [Algebra](sparql/algebra-and-evaluation.md) | [Paths and aggregates](sparql/property-paths-and-aggregates.md) | [Updates, federation and time](sparql/updates-federation-and-time.md) |
| 3. [Ontologies and reasoning](ontologies-and-reasoning.md) | [Profiles and complexity](reasoning/profiles-and-complexity.md) | [Tableaux and classification](reasoning/tableau-and-classification.md) | [Proof maintenance](reasoning/proofs-and-maintenance.md) |
| 4. [Structural validation](validation/README.md) | [SHACL constraints](validation/shacl-shapes-and-constraints.md) | [ShEx schemas](validation/shex-and-schema-design.md) | [Inference and validation](validation/combining-reasoning-and-validation.md) |
| 5. [Search and analytics](analytics/README.md) | [Text and vectors](analytics/full-text-and-vector-search.md) | [Spatial graphs](analytics/geosparql-and-spatial-graphs.md) | [Graph algorithms](analytics/graph-algorithms.md) |
| 6. [Storage and governance](internals/README.md) | [Indexes and execution](internals/indexing-and-query-execution.md) | [Transactions and branches](internals/mvcc-wal-and-branches.md) | [Views and access control](internals/incremental-views-and-access-control.md) |

Chapter 7, [Applied use cases](../use-cases/README.md), applies these concepts to
[cited agent memory](../use-cases/agent-memory.md),
[document QA and GraphRAG](../use-cases/document-qa-graphrag.md),
[software operations](../use-cases/software-operations.md),
[biomedical ontologies](../use-cases/biomedical-ontology.md) and
[geospatial networks](../use-cases/geospatial-network.md).
