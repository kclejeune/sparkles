---
description: Cited PROV-O agent memory without an LLM, review inboxes, Markdown/Office/PDF ingestion, Leiden GraphRAG community reports, and evidence or valid-time profiles.
---

# Agent memory, GraphRAG, and ingestion

Unstructured transcripts and documents lose provenance when facts are copied into prompts or flat vector chunks. Sparkles stores cited agent facts in per-source graphs with RDF 1.2 PROV-O reifiers, ingests documents into span-verified claims, and summarizes Leiden graph communities for global and local Ask.

Start a server and open `/ui/datasets?demo=ops-demo` or `/ui/datasets?demo=docqa-demo` to inspect cited facts, supersession timelines, and span-verified passages without a model or API key.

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

Dataset memory settings exclude unreviewed assertions from `reviewedOnly` Ask queries. Pending items appear in `/ui/memory` and `/api/v1/datasets/{ds}/memory/inbox` for promotion, rejection, relinking, or editing. Consolidation promotes corroborated facts and flags conflicts, retention prunes reviewed graphs, and recall weights newer facts higher by recency.

Memory views render recalled facts as structured cards:

- **Fact cards:** display the predicate in words, value, confidence, author, source, time, and status (**active**, **disputed**, **superseded**, or **retracted**).
- **Incoming facts:** place facts pointing at the current resource on separate cards marked **incoming**, each showing its own subject.
- **Inspect RDF & provenance:** opens the RDF 1.2 reifier, derived source, and valid-time and store-time intervals. Because the Turtle comes from the recall payload, properties it omits are absent, shortened sources or quotations are left out with explanatory comments, and facts with shortened terms omit copyable RDF.

### Entity matches

**Entity matches** on `/ui/memory` lists open and deferred match proposals under a [matching policy](../API.md#evidence-identities). **Show decided** includes accepted and rejected proposals, and **Load more** pages past the first 50.

- **Comparison cards:** mark the preferred entity as **proposed**, list other names as aliases, compare attributes side by side, and count agreeing shared attributes. The count ignores case and language and is not a probability.
- **Decisions and clusters:** **Accept match**, **Reject match**, and **Defer** act on one proposal. Accepted matches form clusters, so another accepted match can pick a cluster's representative or keep rejected entities connected. Each decision records the commit, policy version, and record digest, and later decisions supersede earlier ones without editing history.
- **Underlying RDF links & evidence:** shows the proposal alongside any existing `owl:sameAs` or `skos:exactMatch` statements. Accepting a match never asserts `owl:sameAs`.

Listing matching policies requires `admin` access on the dataset. Reviews always read the branch head; when the Memory page displays an earlier commit, the view says so and records no decision.

For local developer workflows, `ai memory import` and `ai memory sync` import Claude Code, Codex, Gemini CLI, Cursor, and Copilot files with redacted episodes into a store.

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

Document conversion runs in an address-space-limited Linux child process. Server-side redaction checks configured secret patterns, exact known secrets (on by default), optional high-entropy detection, and opt-in personal-data categories (email, phone, payment card, IBAN, and IP address). In `redact` mode (the default), matches are masked before chunking, storage, or model calls; `refuse` rejects matching documents with `secret-detected` before writing or calling a model; `off` skips redaction and leaves text unchanged.

The `extract` model role proposes facts and quotations while Sparkles verifies quoted spans and links entities, and spreadsheets generate draft CSVW mappings. By default (`branch` mode), proposals land on a review branch for inspection and merge into the target branch; in `preview` mode, the task holds a pending preview until `POST .../approve` commits it.

```mermaid
flowchart TD
    upload["Upload file"] --> convert["Sandboxed convert"]
    convert --> redact["Redaction (redact / refuse / off)"]
    redact --> extract["Extract and verify spans"]
    extract -->|"branch mode (default)"| review["Review branch"]
    extract -->|"preview mode"| preview["Pending preview"]
    review -->|"review and merge"| target["Target branch"]
    preview -->|"POST /approve"| target
```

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

In `auto` Ask mode, thematic and cross-community questions route to global map-reduce over community reports, while exact lookups and aggregations stay on local SPARQL. Builds honor daily and per-build token budgets and refresh changed communities incrementally when auto-refresh is enabled.

A dataset can hold multiple named report configurations (`?config=NAME`) for audiences with separate grants, projections, and report graphs while sharing one daily token budget.

![Communities tab treemap sized by members and coloured by report status](../images/communities-map.png)

## Evidence and valid-time profiles

For strict governance over claims and temporal validity, Sparkles ships versioned Evidence (`sparkles::evidence::profile(1)`) and Valid-Time (`sparkles::valid_time::profile(1)`) profiles with bundled vocabularies, SHACL shapes, and protected graph roles.

```http
POST /api/v1/datasets/{ds}/claims
POST /api/v1/datasets/{ds}/claims/review
POST /api/v1/datasets/{ds}/claims/withdraw
POST /api/v1/datasets/{ds}/temporal/select
```

- **Evidence mode:** locks six managed graph roles (sources, proposals, decisions, supports, identities, and projections) so direct writes return HTTP 409. Changes enter only through authenticated proposals, policy reviews, and withdrawals.
- **Valid-time mode:** records half-open validity intervals alongside server-stamped availability timestamps. Bounded temporal projections serve through `/temporal/select`, browser History controls, and embedded `project_validity` handles.

## Tradeoffs and limits

- **Ingestion media scope:** document ingestion omits images and audio; scanned PDFs require external OCR, and office conversion runs outside the query memory pool.
- **GraphRAG budgets and routing:** hitting the daily token cap defers refreshes and marks reports over ended evidence stale; auto-routing can send some global questions to local Ask.
- **Named report configurations:** HTTP and CLI accept explicit configuration names, while Ask, MCP, briefs, the UI, and automatic refresh read the dataset's `defaultConfiguration`; backups exclude report configurations.
- **Memory sync boundaries:** local transcript import skips Cursor SQLite and Copilot Chat, episode timestamps resolve only instants with explicit UTC offsets, and Sparkles ships no external agent-framework adapters.

For complete ingestion, GraphRAG, evidence, and temporal HTTP payloads, see [HTTP and protocol API](../reference/http-api.md). For Python, Node.js, and Rust handles, see [Libraries overview](../reference/libraries/README.md). For MCP tools and Ask provider setup, see [MCP server and grounded Ask](mcp-and-ask.md).
