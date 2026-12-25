---
description: Why formal graphs matter for evolving software and agent memory, and a three-part path through RDF 1.2, SPARQL, OWL reasoning, and SHACL validation in Sparkles.
---

# Learn the Semantic Web with Sparkles

An operations assistant is asked whether `refund-worker` is safe to auto-deploy. The
service catalog lists `refund-worker` as depending on `payments-gateway`, with no mention of
sensitive customer data. A separate telemetry feed records that `payments-gateway` is an
alias for `billing-api`, and the catalog records that `billing-api` queries `ledger-db`, a
customer PII database. Answering that one question safely requires connecting facts across
sources, resolving aliases, and catching a conflicting auto-deploy policy before the
deployment runs.

The Semantic Web is a stack of open W3C standards built for that kind of multi-source
knowledge problem. Rather than packing records into isolated schemas or raw text chunks, it
represents facts as a directed labeled graph with globally unique names, a pattern-matching
query language, and machine-checkable logical rules.

This track teaches the stack from the ground up for readers with a math or computer science
background and no prior Semantic Web familiarity. Every piece of syntax, prefix shorthand,
and standard predicate is defined the first time it appears, and every example runs locally
against the `sparkles` binary without a server or language model.

## Why graphs, and why the Semantic Web

A graph models entities as nodes and relationships as directed labeled edges. Many data
structures look like graphs, yet ordinary databases and retrieval pipelines hit predictable
walls once knowledge crosses team or tool boundaries, especially when autonomous agents read
and write shared state.

### Where relational tables hit walls

Relational tables work well when one application owns a stable schema and uniform rows.
They resist the messy edge cases of evolving operational knowledge.

- **Local keys collide across sources.** An auto-increment `service_id = 42` in a billing
  database means nothing to an incident tracker or an architecture wiki without a hand-built
  reconciliation table.
- **Schema changes lag behind new facts.** Recording that one service depends on a legacy
  alias, or attaching an audit citation to a single dependency edge, forces migrations or
  untyped JSON columns.
- **Variable-depth traversal stays awkward.** Finding every service that transitively
  depends on a regulated database requires recursive common table expressions that every
  query author must write and maintain.

### Where raw vector stores hit walls

Vector indexes excel at finding text passages with similar wording or topic. They are poor
substitutes for structured memory when correctness matters.

- **Similarity is not entailment.** Retrieving top-k chunks around a service name does not
  reliably chain three facts across separate documents, such as an ownership catalog, a
  service-mesh alias, and a deployment policy.
- **Answers carry no formal proof.** A language model reading retrieved snippets can guess
  that a service touches sensitive customer data, yet that guess is hard to verify, hard to
  reproduce across prompts, and silent when a newer fact overrides an older one.
- **Contradictions go unnoticed.** Two passages in a vector store can assert opposite
  policies about the same service without raising an error before an agent acts.

### What formal graphs and semantics unlock

The Semantic Web addresses those three gaps with four interlocking layers. RDF, SPARQL,
RDFS, OWL, and SHACL are W3C Recommendations, and ShEx is a W3C Community Group
specification.

- **RDF gives facts global identity and mergeability.** Every statement is an atomic edge
  linking a subject, a predicate, and an object. Naming resources with globally scoped
  identifiers means two independent feeds that name the same service connect automatically
  when loaded into one store, while named graphs and statement annotations preserve which
  source made each claim.
- **SPARQL queries patterns and paths across sources.** Queries match graph patterns with
  variables, follow paths of arbitrary length, isolate or combine named sources, and edit
  the graph atomically. In Sparkles, every commit is versioned, so queries can also compare
  current answers against historical snapshots.
- **RDFS and OWL turn domain policy into checked deductions.** Domain rules live in the
  graph beside the data. A reasoner derives implied edges deterministically, produces a
  step-by-step proof tree for supported conclusions, and reports logical contradictions with
  a non-zero diagnostic exit status so a caller can halt before acting on stale or
  conflicting beliefs.
- **SHACL and ShEx verify that required fields are present.** Shapes declare structural
  contracts over a graph, returning validation reports that identify failing nodes — and the
  failing path when a constraint specifies one — and rejecting non-conforming writes before
  commit when configured as a write guard or merge gate.

## The motivating scenario

All three pages follow the operations assistant scenario introduced above, tracking
services, owners, dependencies, live telemetry, and deployment policies.

In the platform catalog, `checkout` depends on `billing-api`, and `billing-api` depends on
`ledger-db`, a database holding customer personally identifiable information (PII). Another
service, `refund-worker`, has no documented runbook and depends on `payments-gateway`. In a
separate live telemetry feed, the service mesh records that `payments-gateway` is an alias
for `billing-api`, alongside an active incident.

Nobody manually tagged `refund-worker` as touching PII. Over the next three pages, the
assistant loads both sources into one graph, queries multi-hop dependencies and historical
snapshots, derives via formal reasoning that `refund-worker` requires human deployment
approval, prints the proof chain crossing both graphs, flags a conflicting auto-deploy
assertion with a non-zero diagnostic exit status so a deployment step can halt before
acting, and catches the missing runbook. Rejecting an invalid write before it commits
requires configuring a write guard or merge gate.

## The learning path

The three pages move from this deployment problem to concrete syntax and commands, layering
one concept at a time until the complete agent-memory workflow runs end to end.

1. **[RDF graphs](rdf-graphs.md)** starts from plain subject-predicate-object statements with
   full identifiers, introduces prefix shorthand from scratch, explains all four RDF 1.2 term
   kinds and named graphs, provides a cheat sheet of standard predicates, and maps out the
   vocabulary stack from RDF and RDFS through SKOS, OWL, and upper ontologies.
2. **[SPARQL](sparql.md)** queries and updates the operations graph from simple triple
   patterns through filters, optional edges, unions, property paths, named graphs,
   aggregates, multi-resource `DESCRIBE`, `CONSTRUCT`, atomic updates, time travel, and
   Sparkles search extensions.
3. **[Ontologies and reasoning](ontologies-and-reasoning.md)** turns deployment policy into
   OWL axioms, materializes inferred facts with step-by-step proofs, catches a contradictory
   agent write before action, contrasts open-world reasoning with closed-world SHACL
   validation, and maps out when to choose RDFS, OWL 2 RL, EL, QL, DL, or SWRL.

Every command requires only the `sparkles` CLI run from an empty working directory. See
[Build from source](../GETTING-STARTED.md#build-from-source) if `sparkles` is not yet
installed.

## Where to go next

- The [museum catalog tutorial](../examples/museum/README.md) applies branches, write-time
  SHACL guards, cited claim replacement, and snapshot comparisons to a disputed attribution.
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
