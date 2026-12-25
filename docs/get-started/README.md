---
description: What Sparkles is, the idea behind it, and where to begin.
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
Sparkles therefore versions the model with the data and aims to answer checks while an edit
is still open. The [design principles](../FEATURES.md#design-principles) explain the choices
behind the engine and its tools.
