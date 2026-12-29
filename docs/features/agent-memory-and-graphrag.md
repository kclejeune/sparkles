---
description: Cited PROV-O agent memory without an LLM, review inboxes, Markdown/Office/PDF ingestion, Leiden GraphRAG community reports, and evidence or valid-time profiles.
---

# Agent memory, GraphRAG, and ingestion

Unstructured transcripts and documents lose provenance the moment facts are copied into prompts or flat vector chunks. Sparkles stores cited agent facts in per-source graphs with RDF 1.2 PROV-O reifiers, ingests documents into span-verified claims, and summarizes Leiden graph communities for global and local Ask.

To inspect cited facts, supersession timelines, and span-verified passages in the browser without a model or API key, start a server and open `/ui/datasets?demo=ops-demo` or `/ui/datasets?demo=docqa-demo`.

## Cited agent memory

### Facts, recall, and libraries

Agent memory needs no LLM or API key. Each asserted fact records its source, quote, timestamp, and review status in a per-source graph so callers can audit, supersede, or retract claims independently.

```http
POST /api/v1/datasets/{ds}/memory/facts
POST /api/v1/datasets/{ds}/memory/recall
POST /api/v1/datasets/{ds}/memory/link
POST /api/v1/datasets/{ds}/memory/timeline
POST /api/v1/datasets/{ds}/memory/episode
GET  /api/v1/datasets/{ds}/memory/inbox
POST /api/v1/datasets/{ds}/memory/promote
```

Assert a cited fact against existing IRIs and recall related facts from a running server over HTTP. When introducing new entity IRIs, declare them in `entities` or pass `"allowUnknownIris": true`:

```sh
curl -X POST http://localhost:3030/api/v1/datasets/ops/memory/facts \
  -H 'Content-Type: application/json' \
  -d '{"source":{"iri":"urn:ticket:412"},"facts":[{"s":"urn:svc:billing","p":"urn:owner","o":"urn:team:payments","quote":"Payments owns billing as of Q4."}]}'

curl -X POST http://localhost:3030/api/v1/datasets/ops/memory/recall \
  -H 'Content-Type: application/json' \
  -d '{"seeds":["urn:svc:billing"],"maxTriples":10}'
```

The same operations run natively over MCP (`memory` profile) and embedded libraries without running a server:

| Operation | HTTP (`/api/v1/datasets/{ds}/memory`) | Python (`ds.agent_memory`) | TypeScript (`ds.agentMemory`) |
|---|---|---|---|
| Assert cited facts | `POST /facts` | `assert_facts` | `assertFacts` |
| Recency-weighted recall | `POST /recall` | `recall` | `recall` |
| Entity linking and coverage | `POST /link` | `link_entities` | `linkEntities` |
| Valid-time timeline | `POST /timeline` | `entity_timeline` | `entityTimeline` |
| Shape template | `POST /template` | `shape_template` | `shapeTemplate` |

### Review inboxes and sync

Dataset memory configuration isolates unreviewed assertions from `reviewedOnly` Ask queries and surfaces pending items in `/ui/memory` and `/api/v1/datasets/{ds}/memory/inbox` for promotion, rejection, relinking, or edits. Consolidation promotes corroborated facts and flags conflicts, retention prunes reviewed graphs, and recall decays older facts by recency.

The Memory views show each fact as a card with its predicate in words, its value, its confidence, author, source and time, and whether it is **active**, **disputed**, **superseded** or **retracted**. **Inspect RDF & provenance** opens the RDF 1.2 reifier behind a fact, the source it was derived from, and the intervals in which it held in the world and in the store. The Turtle is written from the recall result, so properties that recall does not return are missing from it. A source or quotation that recall shortened is left out with a comment, and a fact with a shortened term has no RDF to copy. Facts that point at the resource stand on their own cards, marked **incoming**, and each one shows its own subject.

### Entity matches

**Entity matches** on `/ui/memory` lists the possible matches that wait for a decision under a [matching policy](../API.md#evidence-identities), deferred ones included. **Show decided** adds the accepted and rejected ones. Each card marks the entity that the proposal prefers as **proposed**, lists the other names as aliases, compares the entities attribute by attribute, and counts the shared attributes that agree. The count compares values without regard to case or language and is not a probability. **Accept match**, **Reject match** and **Defer** decide that one proposal. Accepted matches form clusters, so the representative of a cluster can be an entity that another match prefers, and entities whose match was rejected stay joined while other accepted matches connect them. A decision names the commit, policy version and record digest that the reviewer saw, and a later decision supersedes it without editing it. **Underlying RDF links & evidence** shows the proposal and any `owl:sameAs` or `skos:exactMatch` statement that already links the entities. Accepting a match never asserts `owl:sameAs`.

Listing the matching policies needs `admin` on the dataset. **Load more** reads the matches after the first 50. The review always reads the head of the branch. When the Memory page shows an earlier commit, the view says so and records no decision.

For local developer workflows, `ai memory import` and `ai memory sync` synchronize Claude Code, Codex, Gemini CLI, Cursor, and Copilot files with redacted episodes into a store.

![Explore Memory tab showing cited facts, review status, quotes, and supersession timeline](../images/memory-facts.png)

## Document ingestion

Sparkles ingests Markdown, HTML, plain text, PDF, Word, PowerPoint, and OpenDocument files into chunks and span-verified proposals.

```http
POST /api/v1/datasets/{ds}/ai/ingestions
GET  /api/v1/datasets/{ds}/ai/ingestions/{task}
POST /api/v1/datasets/{ds}/ai/ingestions/{task}/approve
```

Submit a document to a running dataset for conversion, redaction, and review-branch extraction:

```sh
curl -X POST http://localhost:3030/api/v1/datasets/docs/ai/ingestions \
  -F 'file=@runbook.pdf' \
  -F 'title=Billing Failover Runbook'
```

Document conversion runs in an address-space-limited Linux child process, followed by server-side PII and secret redaction (`redact` by default, or `refuse` / `off`) before storage or any model call. The `extract` model role verifies quoted spans, links entities, and writes proposals onto a review branch; spreadsheets generate draft CSVW mappings.

## GraphRAG community reports

GraphRAG clusters a dataset projection with the Leiden algorithm and uses the `community` model role to generate hierarchical summaries tied back to facts, passages, and commits.

```http
POST /api/v1/datasets/{ds}/ai/graphrag/build
POST /api/v1/datasets/{ds}/ai/graphrag/refresh
GET  /api/v1/datasets/{ds}/ai/graphrag/communities
GET  /api/v1/datasets/{ds}/ai/graphrag/community
```

Trigger a GraphRAG community build on a running dataset:

```sh
curl -X POST http://localhost:3030/api/v1/datasets/docs/ai/graphrag/build \
  -H 'Content-Type: application/json' \
  -d '{}'
```

In `auto` Ask mode, thematic and cross-community questions route to global map-reduce over community reports, while exact lookups and aggregations stay on local SPARQL. Builds respect daily and per-build token budgets and refresh changed communities incrementally when auto-refresh is enabled.

A dataset can define multiple named report configurations (`?config=NAME`) for audiences with separate access grants, projections, and report graphs while sharing one daily token budget.

![Communities tab treemap sized by members and coloured by report status](../images/communities-map.png)

## Evidence and valid-time profiles

For strict governance over claims and temporal validity, Sparkles ships versioned Evidence (`sparkles::evidence::profile(1)`) and Valid-Time (`sparkles::valid_time::profile(1)`) profiles with bundled vocabularies, SHACL shapes, and protected graph roles.

```http
POST /api/v1/datasets/{ds}/claims
POST /api/v1/datasets/{ds}/claims/review
POST /api/v1/datasets/{ds}/claims/withdraw
POST /api/v1/datasets/{ds}/temporal/select
```

Evidence mode locks six managed graph roles (sources, proposals, decisions, supports, identities, and projections) so direct writes return HTTP 409 and changes go only through authenticated proposals, policy reviews, and withdrawals. Valid-time mode records half-open validity intervals alongside server-stamped availability timestamps, serving bounded temporal projections through `/temporal/select`, browser History controls, and embedded `project_validity` handles.

## Tradeoffs and limits

- **Ingestion media scope:** document ingestion omits images and audio; scanned PDFs require external OCR, and office conversion runs outside the query memory pool.
- **GraphRAG budgets and routing:** hitting the daily token cap defers refreshes and marks reports over ended evidence stale; auto-routing can send some global questions to local Ask.
- **Named report configurations:** HTTP and CLI accept explicit configuration names, while Ask, MCP, briefs, the UI, and automatic refresh read the dataset's `defaultConfiguration`; backups exclude report configurations.
- **Memory sync boundaries:** local transcript import skips Cursor SQLite and Copilot Chat, episode timestamps resolve only instants with explicit UTC offsets, and Sparkles ships no external agent-framework adapters.

For complete ingestion, GraphRAG, evidence, and temporal HTTP payloads, see [HTTP and protocol API](../reference/http-api.md). For Python, Node.js, and Rust handles, see [Libraries overview](../reference/libraries/README.md). For MCP tools and Ask provider setup, see [MCP server and grounded Ask](mcp-and-ask.md).
