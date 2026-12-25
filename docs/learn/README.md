---
description: What a semantic graph is, why W3C standards matter for evolving knowledge, and a three-part path through RDF 1.2, SPARQL, OWL reasoning, and SHACL validation in Sparkles.
---

# The Semantic Web with Sparkles

A graph models entities as nodes and relationships as directed, labeled edges. Connections
are stored as first-class records beside the entities they link, so new facts and multi-hop
relationships join directly without foreign-key tables or custom join code.

The Semantic Web builds a stack of open W3C standards on top of that graph model. Global
identifiers prevent name collisions across sources, shared vocabularies store meaning beside
the data, a pattern language queries paths of any depth, and logical rules turn domain
policy into checked deductions and structural validation.

This track is written for readers with a math or computer science background and no prior
Semantic Web familiarity. Every piece of syntax, prefix shorthand, and standard predicate is
defined on first use, and every command runs locally against the `sparkles` binary without a
server or language model.

## Graphs and the Semantic Web

Ordinary databases and retrieval pipelines work well inside one schema or one document
collection, then hit predictable walls once operational knowledge crosses team, tool, or
agent boundaries.

### Limits of relational tables

- **Local keys collide:** an auto-increment ID in a billing table means nothing in an
  incident tracker or wiki without hand-built reconciliation tables.
- **Schema changes lag behind new facts:** recording a legacy service alias or an audit
  citation on one dependency edge forces migrations or untyped JSON columns.
- **Variable-depth traversal stays awkward:** finding transitive dependencies requires
  recursive queries that every caller must write and maintain.

### Limits of raw vector stores

- **Similarity is not entailment:** top-k text retrieval does not reliably chain facts split
  across an ownership catalog, a telemetry feed, and a deployment policy.
- **Answers carry no proof:** a language model reading snippets produces guesses that are
  hard to verify across prompts and silent when a newer fact overrides an older one.
- **Contradictions go unnoticed:** two passages can assert opposite policies for the same
  service without raising an error before an automated action runs.

### The Semantic Web stack

Four W3C layers address those gaps together. RDF, SPARQL, RDFS, OWL, and SHACL are W3C
Recommendations, and ShEx is a W3C Community Group specification.

```mermaid
flowchart LR
    data["Asserted Facts (RDF Graphs)"] --> reasoner["Reasoner (RDFS / OWL)"]
    vocab["Vocabulary and Axioms"] --> reasoner
    reasoner --> derived["Derived Facts and Proofs"]
    reasoner --> checks["Contradiction Checks"]
    data --> query["SPARQL Queries"]
    derived --> query
    data --> shapes["SHACL / ShEx Validation"]
    derived --> shapes
```

Asserted graphs and domain axioms feed the same engine, so queries and validation see both
explicit facts and their logical consequences.

- **RDF:** stores every statement as an atomic edge with global identifiers, merging
  independent feeds automatically while named graphs and annotations preserve provenance.
- **SPARQL:** matches graph patterns with variables, follows paths of arbitrary length,
  scopes reads across named graphs, updates atomically, and queries historical commits in
  Sparkles.
- **RDFS and OWL:** store domain rules as triples beside the data so a reasoner derives
  implied edges deterministically, prints step-by-step proofs, and exits non-zero on
  contradictions.
- **SHACL and ShEx:** verify closed-world structural contracts, returning reports with each
  failing node and constraint path and blocking invalid writes when enabled as a guard.

## The running example

All three pages follow an operations assistant managing a local store named `ops-memory`
with services, dependencies, live telemetry, and deployment policy. In the platform catalog,
`checkout` depends on `billing-api`, which queries `ledger-db`, a customer personally
identifiable information (PII) store.

Another catalog service, `refund-worker`, lacks a documented runbook and depends on
`payments-gateway`. In a separate telemetry feed, the service mesh records an active
incident and links `payments-gateway` as an alias for `billing-api`.

No catalog entry tags `refund-worker` as touching PII. Across the three lessons, Sparkles
loads both sources into one graph, queries multi-hop paths and past snapshots, derives that
`refund-worker` requires human deployment approval, prints the cross-graph proof, flags a
conflicting auto-deploy write with a non-zero exit status, and catches the missing runbook.
Blocking non-conforming writes before commit requires a configured write guard or merge
gate.

## The learning path

Each lesson builds on the previous one until the complete operations workflow runs end to
end:

1. **[RDF graphs](rdf-graphs.md):** builds triples from full identifiers, introduces Turtle
   prefixes, all four RDF 1.2 term kinds, statement annotations, named graphs, common
   predicates, and the vocabulary stack.
2. **[SPARQL](sparql.md):** queries and updates the graph from basic triple patterns through
   filters, optional edges, unions, property paths, named graphs, aggregates, `CONSTRUCT`,
   `DESCRIBE`, atomic updates, snapshots, and search extensions.
3. **[Ontologies and reasoning](ontologies-and-reasoning.md):** turns deployment policy into
   OWL axioms, materializes inferred facts with proofs, catches a contradictory write,
   contrasts open-world reasoning with SHACL validation, and compares RDFS, OWL 2 profiles,
   and SWRL.

Every command requires only the `sparkles` CLI in an empty working directory. See
[Source build](../get-started/install.md#source-build) if `sparkles` is not installed.

## Next steps

- The [museum catalog tutorial](../examples/museum/README.md) applies branches, write-time
  SHACL guards, cited claim replacement, and snapshot diffs to a disputed attribution.
- [AI and agents](../ai/README.md#mcp-server) covers the Sparkles MCP server, cited
  [agent memory](../ai/README.md#agent-memory), and
  [questions in plain language](../ai/README.md#questions-in-plain-language) grounded in
  SPARQL.
- The [web UI tour](../visualization/ui-tour.md) introduces the browser query editor, visual
  graph explorer, and ontology workbench.
- [Core concepts](../CONCEPTS.md) explains how Sparkles structures datasets, commits,
  branches, and on-disk indexes.
- [First dataset over HTTP](../GETTING-STARTED.md#first-dataset-over-http-and-the-web-ui)
  moves from local CLI stores to a running HTTP server.
