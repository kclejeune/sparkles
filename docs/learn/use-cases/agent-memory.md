---
description: Store cited agent memory in per-source graphs with RDF 1.2 provenance, supersession chains, review queues, and time-travel audits.
---

# Cited agent memory

Assistants reading flat Markdown notes repeat stale instructions as soon as infrastructure moves. Sparkles stores every agent claim in a per-source named graph with an [RDF 1.2](https://www.w3.org/TR/rdf12-concepts/) provenance reifier (introduced in [RDF 1.2, provenance, and time](../statements-and-provenance.md)), letting teams verify, supersede, and audit facts without a large language model (LLM) on the memory path.

## Problem and graph model

Flat files, key-value stores, and chunk-only vector indexes (which store text fragments as numeric embeddings) mix outdated runbooks with newer tickets, overwrite prior quotes silently, and leak unreviewed extractions into live prompts. Separating each source into its own named graph and attaching [W3C PROV-O](https://www.w3.org/TR/prov-o/) (Provenance Ontology) reifiers keeps every claim traceable:

```mermaid
flowchart TD
    extract["Agent claim and quote"] --> check["Schema and<br/>entity checks"]
    check -->|"unknown predicate"| reject["HTTP 422<br/>(nothing written)"]
    check -->|"valid"| claims["Per-source graph<br/>+ PROV-O reifier"]
    claims -->|"later replace"| supersede["Invalidate old reifier<br/>+ wasRevisionOf"]
    claims --> recall["Cited recall or<br/>review inbox"]
    supersede --> recall
```

- **Vocabulary checks:** write-time guards reject undeclared predicates with [HTTP 422 Unprocessable Content](https://www.rfc-editor.org/rfc/rfc9110.html#status.422) before commit.
- **Per-source named graphs:** each runbook, ticket, or agent session writes its own graph, isolating unreviewed drafts from reviewed knowledge.
- **PROV-O reifiers:** each triple links to its source IRI, principal (authenticated user or service identity), timestamp, and verbatim quote (`spk:quote`).
- **Supersession chains:** replacing a fact deletes the old asserted triple, stamps `prov:invalidatedAtTime` on the retired reifier, and links `prov:wasRevisionOf` to the replacement.

```trig
PREFIX ops:  <https://ops.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX spk:  <urn:x-sparkles:>

GRAPH <urn:ticket:ops-418> {
  ops:billing ops:primaryRegion "eu-central-1" .
  _:rev2 rdf:reifies <<( ops:billing ops:primaryRegion "eu-central-1" )>> ;
         prov:wasDerivedFrom <urn:ticket:ops-418> ;
         prov:wasRevisionOf _:rev1 ;
         spk:quote "Migrated billing primary region to eu-central-1" .
}
```

## Server workflow and workbench

Agents and services write cited claims and run recency-weighted recall (retrieval scoring recent claims ahead of older ones) over HTTP or through the [Model Context Protocol (MCP)](https://modelcontextprotocol.io/) `memory` profile (an open protocol connecting AI assistants to external tools and data sources):

```http
POST /api/v1/datasets/{ds}/memory/facts
POST /api/v1/datasets/{ds}/memory/recall
POST /api/v1/datasets/{ds}/memory/timeline
GET  /api/v1/datasets/{ds}/memory/inbox
```

```sh
curl -X POST http://localhost:3030/api/v1/datasets/ops-demo/memory/recall \
  -H 'Content-Type: application/json' \
  -d '{"seeds":["https://ops.example/billing"],"maxTriples":10}'
```

The browser Memory tab displays live values beside retired supersession chains, quotes, and review actions, while historical `--at` queries replay what an agent knew at any earlier commit.

![Explore Memory tab showing cited facts, review status, quotes, and supersession timeline](../../images/memory-facts.png)

## Tradeoffs and limits

- **Cross-graph permissions:** replacing a claim leaves an older triple intact and reports `not-writable` if the caller lacks write grants on the original source graph.
- **Draft isolation:** callers opt into `reviewedOnly` filtering to exclude unreviewed session and import graphs from answers.
- **Scratch-branch retention:** MCP proposal branches persist until merged, deleted, or expired by a configured time-to-live (TTL).

## Demo preset and related guides

Open `/ui/datasets?demo=ops-demo` on a running server to seed `ops-demo` (shared with software operations) with superseded billing-region claims, starter queries, and a direct link to Billing's Memory tab.

- [Agent memory, GraphRAG, and ingestion](../../features/agent-memory-and-graphrag.md)
- [MCP server and grounded Ask](../../features/mcp-and-ask.md)
- [Versions and branches](../../features/versions-and-branches.md)
- [SHACL, ShEx, and write guards](../../features/validation-and-guards.md)
