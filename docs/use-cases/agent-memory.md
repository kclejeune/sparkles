---
description: Store cited agent memory in per-source graphs with RDF 1.2 provenance, supersession chains, review queues and time-travel audits.
---

# Cited agent memory

Assistants using flat notes repeat stale instructions after infrastructure changes.
Sparkles stores each claim in a per-source named graph with an RDF 1.2 provenance record
so operators verify, supersede and audit facts with full history.

## Problem

Flat files, key-value tables and chunk-only vector indexes mix outdated runbooks with
newer tickets, erase prior quotes on update and invent duplicate keys across sessions.
Unreviewed extractions leak into live answers unless pending drafts stay separated from
reviewed graphs.

## Graph model

Every claim passes schema checks before entering a source graph, where updates retire
the prior reifier instead of overwriting it.

```mermaid
flowchart TD
    extract["Agent claim and quote"] --> check["Schema and entity checks"]
    check -->|"unknown predicate"| reject["422 error (nothing written)"]
    check -->|"valid"| claims["Per-source graph + PROV-O reifier"]
    claims -->|"later replace"| supersede["Invalidate old reifier + wasRevisionOf"]
    claims --> recall["Cited recall or review inbox"]
    supersede --> recall
```

- **Vocabulary checks:** undeclared predicates fail with HTTP `422` before commit.
- **Per-source graphs:** each runbook, ticket or session writes its own named graph,
  separating reviewed facts from pending drafts.
- **RDF 1.2 PROV-O reifiers:** each triple carries source IRI, activity, principal,
  timestamp and verbatim quote.
- **Supersession chains:** replacement deletes the active triple, stamps
  `prov:invalidatedAtTime` on the retired reifier and links `prov:wasRevisionOf`.

```trig
GRAPH <urn:ticket:ops-418> {
  ops:billing ops:primaryRegion "eu-central-1" .
  _:rev2 rdf:reifies <<( ops:billing ops:primaryRegion "eu-central-1" )>> ;
         prov:wasDerivedFrom <urn:ticket:ops-418> ;
         prov:wasRevisionOf _:rev1 ;
         spk:quote "Migrated billing primary region to eu-central-1" .
}
```

## Queries and workbench

- **Cited recall:** returns live values with numbered citations to source graph and quote.
- **Supersession audit and replay:** joins active and retired reifiers across graphs, or
  reads an earlier commit directly.
- **Review inbox:** keeps session drafts out of reviewed recall until approved.

![Explore Memory tab showing cited facts, review status, quotes, and supersession timeline](../images/memory-facts.png)

## Status and limits

- **Cross-graph permissions:** replacements leave an older triple intact and report
  `not-writable` if the caller lacks write access to that graph.
- **Draft visibility:** callers must opt into reviewed-only filtering to exclude unreviewed
  session and import graphs.
- **Scratch-branch expiry:** MCP scratch branches persist until a retention TTL is set.

## Demo and guides

Start a server with UI assets, then open
[http://localhost:3030/ui/datasets?demo=ops-demo](http://localhost:3030/ui/datasets?demo=ops-demo)
to load `ops-demo` (shared with software operations). It includes starter queries for
claimed billing regions, advisory exposure, monitoring aliases and regulated regions, plus
a direct link to Billing's Memory tab.

```sh
sparkles serve
```

- [Agent memory](../ai/README.md#agent-memory)
- [MCP server](../ai/README.md#mcp-server)
- [Time travel and snapshots](../storage/versioning.md#time-travel-and-snapshots)
- [Write-time validation](../reasoning/validation.md#write-time-validation)
