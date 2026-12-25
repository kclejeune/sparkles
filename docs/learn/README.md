---
description: A short path through RDF graphs, SPARQL queries, ontologies, reasoning and validation, with one runnable bakery example in Sparkles.
---

# Learn the Semantic Web with Sparkles

The Semantic Web is a set of open standards for publishing facts that software can combine,
query and reason over. RDF states the facts, SPARQL asks questions of them, OWL defines
what the terms mean, and SHACL checks that the data is complete enough to use.

This track teaches all four through one small bakery. Its recipes say that an almond
croissant contains frangipane and that frangipane contains almond flour. Nobody recorded
that the croissant contains tree nuts, yet by the last page the database derives that fact,
prints the proof and flags a vegan label that contradicts the recipe.

## The path

| Step | Page | What it covers |
|---|---|---|
| 1 | [RDF graphs](rdf-graphs.md) | Write facts as triples, name things with IRIs, separate sources with named graphs and attach evidence to a single statement. |
| 2 | [SPARQL](sparql.md) | Match patterns, follow paths of any length, update the graph and query an earlier version of it. |
| 3 | [Ontologies and reasoning](ontologies-and-reasoning.md) | Define terms with axioms, derive new facts, catch contradictions and validate records. |

The pages build on each other, and the examples need only the `sparkles` command.
[Getting started](../GETTING-STARTED.md#build-from-source) covers the build. Every example
runs against a local directory without a server or a model.

## Why agents need more than a graph

A language model can read a recipe and guess that a croissant is unsafe for someone with a
nut allergy. A guess is hard to check and harder to repeat. A graph with formal semantics
gives an agent something firmer to work with.

- An ontology gives people, applications and agents **one shared definition**. An agent can
  look up what `ex:ContainsTreeNut` means, and the reasoner applies the same meaning every
  time.
- Reasoning turns conclusions into **computed answers**, so a model does not have to work
  them out again in each prompt.
- Each derived fact has **a proof** that leads back to the axioms and statements behind it,
  and a statement can cite its source.
- Validation can **reject a malformed write**, and a branch lets a reviewer inspect an
  agent's edits and their consequences before a merge.

Sparkles brings these to agents through its [MCP server](../ai/README.md#mcp-server), cited
[agent memory](../ai/README.md#agent-memory) and
[plain-language questions](../ai/README.md#questions-in-plain-language) that run as
SPARQL.

## Where to go next

- The [museum tutorial](../examples/museum/README.md) applies these ideas to a disputed
  artist attribution, using branches, write guards and citations.
- The [web UI tour](../visualization/ui-tour.md) shows the query editor, graph explorer
  and ontology workbench.
- [Core concepts](../CONCEPTS.md) explains how Sparkles organizes datasets, commits and
  indexes.
- [First dataset over HTTP](../GETTING-STARTED.md#first-dataset-over-http-and-the-web-ui)
  moves from local files to a running server and the web UI.
