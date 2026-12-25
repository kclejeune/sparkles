---
description: RDF 1.2 graphs, SPARQL queries, OWL 2 reasoning, and SHACL validation taught through a local Sparkles workflow and five worked use cases.
---

# The Semantic Web with Sparkles

A semantic graph stores entities and labeled relationships as atomic triples using global
identifiers (IRIs). Independent feeds merge without foreign-key reconciliation, shared
vocabularies store meaning beside the data, and logical rules turn domain policy into
checked deductions and structural validation.

## Semantic Web stack

RDF, SPARQL, RDFS, OWL, and SHACL are W3C Recommendations, and ShEx is a W3C Community
Group specification.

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

- **RDF:** stores statements as directed edges with global identifiers, named graphs, and
  RDF 1.2 statement annotations for provenance.
- **SPARQL:** matches graph patterns, follows variable-depth property paths, updates
  atomically, and reads historical commits in Sparkles.
- **RDFS and OWL:** store domain rules as triples beside the data so Sparkles derives
  implied facts deterministically, prints step-by-step proofs, and exits non-zero when
  `--check` finds a contradiction.
- **SHACL and ShEx:** check closed-world structural contracts, report failing nodes and
  paths, and block invalid writes when configured as a write guard.

## Lessons

All three lessons run locally against the `sparkles` binary with no server or language
model. Together they build one operations graph (`ops-memory`) where a service catalog, a
telemetry alias, and OWL policy rules reveal a hidden personally identifiable information
(PII) dependency and flag a conflicting auto-deploy claim. See
[source build](../get-started/install.md#source-build) to install the CLI.

1. **[RDF graphs](rdf-graphs.md):** triples, global IRIs, Turtle prefixes, RDF 1.2 term
   kinds, statement annotations, named graphs, common predicates, and the vocabulary stack.
2. **[SPARQL](sparql.md):** triple patterns, filters, optional edges, unions, property
   paths, named graphs, aggregates, `CONSTRUCT`, `DESCRIBE`, atomic updates, snapshots, and
   search extensions.
3. **[Ontologies and reasoning](ontologies-and-reasoning.md):** OWL policy axioms,
   materialization, proof trees, contradiction checks, SHACL validation, and reasoning
   profiles (RDFS, OWL 2 RL/EL/QL/DL, and DL-safe SWRL).

## Worked use cases

Each [use case](../use-cases/README.md) pairs an architecture diagram with runnable
commands:

- **[Cited agent memory](../use-cases/agent-memory.md):** per-source named graphs, PROV-O
  reifiers, and claim supersession.
- **[Document QA with GraphRAG](../use-cases/document-qa-graphrag.md):** span-cited claims,
  community summaries, and graph-level grants.
- **[Software operations](../use-cases/software-operations.md):** transitive dependency
  triage, branch patches, and pre-patch snapshots.
- **[Biomedical ontology curation](../use-cases/biomedical-ontology.md):** OWL 2
  classification, DL Query, unsatisfiability proofs, and SHACL release gates.
- **[Geospatial networks](../use-cases/geospatial-network.md):** Hilbert R-tree spatial
  lookups combined with weighted shortest-path search.

## Next steps

- **[First dataset over HTTP](../GETTING-STARTED.md#first-dataset-over-http-and-the-web-ui):**
  run a local server and load graphs over the Graph Store Protocol.
- **[Web UI tour](../visualization/ui-tour.md):** inspect the query editor, graph explorer,
  and ontology workbench.
- **[Core concepts](../CONCEPTS.md):** datasets, commits, branches, and on-disk indexes.
- **[AI and agents](../ai/README.md#mcp-server):** scoped MCP tools, cited agent memory,
  and grounded question answering.
