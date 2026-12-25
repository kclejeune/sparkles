---
description: What Sparkles is, the principles behind it, and where to begin.
---

# Sparkles overview

Teams that share knowledge need software to agree on what the facts mean. Sparkles keeps a
graph of facts, the model that defines their terms and the history of both in one
database. People and agents can ask a question, see which facts support the answer and
preview what a change would imply.

One binary contains the RDF database, the OWL 2 reasoner, the validators, the search
indexes and a browser workbench. It speaks SPARQL and the HTTP protocols of Apache Jena
Fuseki. The same engine also runs inside Rust, Python, JVM and Node.js applications.

Sparkles is experimental and is built from source. Keep the original data and the steps
that load it, since formats and APIs can change without a migration path.

## Starting points

- [Follow the quick start](../GETTING-STARTED.md) to load and query a first dataset.
- [Install a server or library](install.md) with Docker, Kubernetes, Nix or a source build.
- [See how it works](how-it-works.md) in one page.
- [Tour the workbench](../visualization/ui-tour.md) in screenshots.
- [Learn the Semantic Web](../learn/README.md) if RDF is new.
- [Compare Sparkles](../COMPARISON.md) with the system already in use.

## Engineering philosophy

A shared model is useful when people can change it without guessing at the consequences.

### Shared engine

The command line, the server and the language bindings call the same Rust core, so they
share its query and reasoning rules. The JVM binding can still hand a query to Jena's own
engine. [Architecture](../ARCHITECTURE.md) shows where the layers meet.

### Versioned meaning

An edit to a class can change an answer as surely as an edit to a fact. Axioms, shapes and
data move through the same commits and branches, so a reviewer can
[compare all of them](../storage/versioning.md) before a merge.

### Interactive checks

A check that takes a minute runs before a release. A check that finishes during an edit
becomes part of the edit. The [benchmarks](../BENCHMARKS.md) record the gains and the costs.

### Streaming scale

A workflow built on a sample should keep working on the full graph. Sparkles prefers
streaming execution and explicit memory limits, and
[eligible operators spill to disk](../querying/README.md#planning-and-execution).

### Explainable answers

A derived fact can lead back to the
[rules and statements behind it](../reasoning/README.md#explanations-entailment-diffs-and-justifications),
and a claim can lead back to [its source](../ai/graphrag-and-ingestion.md#evidence-profile).

### Open standards

Data and models enter and leave in [standard formats](../querying/formats-and-tooling.md),
so existing clients keep working and a dataset can move to another tool.
