---
description: Choose a short Sparkles exercise or follow a change from a draft graph to a query result and its supporting evidence.
---

# Choose a learning path

Start with the question you need to answer. If Sparkles is new to you,
[build the CLI and run a first query](GETTING-STARTED.md) before trying
an exercise. Each exercise below uses a small local dataset.

## How does a query read the graph?

[Load one book and query it twice](GETTING-STARTED.md#quickstart), first
from the command line and then over HTTP. Add a second title and check
that the count changes. The [query guide](querying/README.md) explains
how to select facts and combine patterns in SPARQL.

## What can the model tell me?

[Classify a university ontology](GETTING-STARTED.md#browse-and-curate-an-ontology)
to see why a professor counts as a person even when the file only says
that professors are staff. Then [try a write guard](GETTING-STARTED.md#optional-write-guard).
[Reasoning](reasoning/README.md) finds consequences of the model.
[Validation](reasoning/validation.md) checks whether a proposed change
meets a constraint.

## How do I explain a changed answer?

The [museum tutorial](examples/museum/README.md) combines SPARQL, validation
and version history.
Linking two names changes which works appear in a catalog. Test the link
on a branch, correct an engraving credit and use snapshots to recover
the evidence behind both answers. The exercise runs offline without a model.

## Where do I look up an option?

Use the [command reference](USAGE.md) for flags and configuration or the
[HTTP API](API.md) for requests and responses. The [environment variable
reference](ENVIRONMENT.md) lists runtime overrides. For an overview of how
datasets, graphs and versions fit together, read [Core concepts](CONCEPTS.md).
