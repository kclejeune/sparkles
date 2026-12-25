---
description: Store cited agent memory in per-source graphs with RDF 1.2 provenance, supersession chains, review queues, and time-travel audits.
---

# Cited agent memory

An assistant that saves unverified notes into flat storage repeats stale instructions
after an infrastructure change. Sparkles records each remembered claim in a per-source
named graph with an RDF 1.2 provenance record, so operators and agents verify, supersede,
and audit facts without losing history.

## The problem

Flat memory files, relational key-value tables, and chunk-only vector indexes lose track
of operational state as agents accumulate notes over weeks. Vector retrieval surfaces an
outdated runbook beside a newer ticket and leaves the model guessing which value holds,
while updating a table row destroys the prior quote and timestamp needed to audit bad
actions. Free-form JSON writers also invent near-duplicate keys across sessions, and
unreviewed extractions leak into live answers unless pending claims stay isolated from
reviewed graphs.

## The graph model

How does a remembered claim move from extraction to audited recall and later replacement?

```mermaid
flowchart TD
    extract["Agent claim and quote"] --> check["Schema and entity checks"]
    check -->|"unknown predicate"| reject["422 error (nothing written)"]
    check -->|"valid"| claims["Per-source named graph + PROV-O reifier"]
    claims -->|"later replace"| supersede["Invalidate old reifier + link wasRevisionOf"]
    claims --> recall["Cited recall or review inbox"]
    supersede --> recall
```

- **Entities and vocabulary:** typed domain resources such as `ops:Service` and declared
  predicates such as `ops:primaryRegion` keep vocabulary control with humans and cause
  undeclared predicates to fail with HTTP 422 before commit.
- **Per-source named graphs:** each document, ticket, or session writes into its own named
  graph (for example `urn:doc:runbook-2026-01` or `urn:ticket:ops-418`), separating
  reviewed facts from pending session drafts.
- **RDF 1.2 PROV-O reifiers:** every asserted triple attaches to a reifier carrying its
  source IRI, generating activity, principal, timestamp, and verbatim quote.
- **Supersession chains:** replacing a drifted fact deletes the active triple, stamps
  `prov:invalidatedAtTime` on the retired reifier, and links the replacement via
  `prov:wasRevisionOf`.

```trig
GRAPH <urn:ticket:ops-418> {
  ops:billing ops:primaryRegion "eu-central-1" .
  _:rev2 rdf:reifies <<( ops:billing ops:primaryRegion "eu-central-1" )>> ;
         prov:wasDerivedFrom <urn:ticket:ops-418> ;
         prov:wasRevisionOf _:rev1 ;  # retired runbook claim
         spk:quote "Migrated billing primary region to eu-central-1" .
}
```

## Answers and workbench view

- **Active cited recall:** returns only the live value for an entity with numbered
  citations pointing to the winning source graph and verbatim quote.
- **Full supersession audit:** joins reifiers across named graphs to list both retired
  claims with their invalidation timestamps and active replacements side by side.
- **Point-in-time replay:** reads any earlier commit directly to reconstruct what the
  agent believed before a migration or incident.
- **Review inbox gating:** holds newly extracted session claims out of reviewed recall
  until a human approves or edits them in the workbench.

Explore displays cited facts, review status, supporting quotes, and supersession history
beside each entity so reviewers inspect claims without writing SPARQL.

![Explore Memory tab showing cited facts, review status, quotes, and supersession timeline](../images/memory-facts.png)

## Limits

- **Cross-graph conflict boundaries:** replacement writes leave an older triple intact and
  report a `not-writable` conflict when the caller lacks write permission on that graph.
- **Unreviewed claims:** session and import graphs remain unreviewed until promoted from
  the inbox; callers must opt into reviewed-only filtering to exclude draft claims.
- **Scratch-branch expiry:** MCP scratch branches persist indefinitely until a retention
  TTL is configured in server or memory settings.

## Local preview and guides

### Workbench demo

Start a local server (source builds require the optional UI build for `/ui/`):

```sh
sparkles serve
```

Open [http://localhost:3030/ui/datasets?demo=ops-demo](http://localhost:3030/ui/datasets?demo=ops-demo)
to launch the **Service operations and agent memory** preset in **Load a demo dataset**.
**Load demo data** creates the `ops-demo` dataset with the runbook and migration-ticket
claim graphs for `ops:billing` alongside the service catalog, then offers four prefilled
starter queries and a **See what is known about Billing** link straight to Explore's Memory
tab:

- **What the agent claimed, and when it changed:** lists each claim about the billing
  region with its source, quote, and end time.
- **Services exposed to the advisory:** follows dependencies and library aliases from each
  service to the affected library.
- **One service under its monitoring names:** joins the metrics and traces graphs to the
  catalog through their aliases.
- **Regulated services and their regions:** checks where each regulated service runs
  against the approved regions.

### Related guides

- [Agent memory](../ai/README.md#agent-memory) covers embedded bindings, recall
  parameters, review inboxes, and harness sync.
- [MCP server](../ai/README.md#mcp-server) documents tool profiles, OAuth 2.1, and
  scratch-branch handoffs.
- [Time travel and snapshots](../storage/versioning.md#time-travel-and-snapshots) details
  commit selectors and retention windows.
- [Write-time validation](../reasoning/validation.md#write-time-validation) explains SHACL
  and ShEx commit guards for agent writes.
