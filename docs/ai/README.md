---
description: Scoped MCP server profiles, grounded plain-language Ask queries, cited agent memory, sparql_update approval queues, and scratch-branch handoffs.
---

# AI and agents

Models hallucinate when querying graphs without grounding or writing unverified facts into canonical data. Sparkles connects assistants over MCP, turns plain-language Ask questions into checked SPARQL, and stores cited [agent memory](#agent-memory) with review queues and scratch branches (no model required for memory).

```mermaid
flowchart TD
    inputs["Documents and Agents"] --> intake["MCP, Claims and Evidence"]
    intake --> index["GraphRAG and Hybrid Retrieval"]
    index --> ask["Grounded Ask and Repair"]
    ask -->|"citations"| inputs
```

## MCP server

Sparkles serves MCP over stdio, Streamable HTTP via `serve --mcp` at `/$/mcp` (revisions 2026-07-28, 2025-11-25, and 2025-06-18 with completions, subscriptions, and tasks), and a stdio bridge ([USAGE.md](../USAGE.md#mcp-server-llm-agents)).

- **Profiles:** CLI and server flags select `all` (default), `explore`, `memory`, or admin subsets spanning schemas, SPARQL, plans, paths, semantic search, Ask, validation, algorithms, GraphQL, OWL 2, views, gates, and catalog tools ([tool profiles](../API.md#tool-profiles)).
- **Grounding and auth:** grounding checks (query verification, entity linking, recall, and similar-query lookup) run bounded with `SERVICE` disabled. HTTP runs as the authenticated caller; OAuth 2.1 publishes RFC 9728 metadata and enforces sign-in with `--mcp-require-auth` ([OAuth guide](../USAGE.md#connecting-with-oauth)).
- **Guarded writes:** writes require opt-in flags and grants, reject `LOAD`, enforce validation guards, and support dry-run, `ifHead`, and RDF Patch. Setting `sparqlUpdates` to review mode redirects `main` updates, including stored updates, to a per-agent proposal branch.
- **Typed actions:** a stored update is a tool of its own, and its definition can require ASK or SHACL [preconditions](../API.md#guarded-stored-updates) and review on a branch. `ifHead`, `ifVersion` and `ifDigest` pin what the agent reviewed.
- **Governed metrics:** an approved [metric](../API.md#governed-metrics) is a tool whose result carries the metric version and the commit. Ask answers a question that names one, such as "net revenue by country", with that metric and without a model call.
- **Scratch branches and resources:** branch tools create, preview-merge, delete, and hand off branches to up to 16 reviewers, expiring idle branches via TTL unless kept. The server also exposes schemas, prefixes, stored queries, inboxes, change URIs, and 8 workflow prompts.

## Questions in plain language

Ask translates plain-language questions into verified SPARQL across CLI, HTTP, MCP, and the UI thread ([spec](../specs/C18-natural-language-questions-and-ingest/README.md), [API](../API.md#natural-language-questions), [benchmarks](../benchmarks/natural-language/RESULTS.md)).

```mermaid
sequenceDiagram
    participant C as Caller
    participant A as Ask pipeline
    participant S as Pinned snapshot
    participant M as Model provider
    C->>A: Question and optional about IRI
    A->>S: Ground redirects, aliases, schema, graphs
    S-->>A: Bounded context and links
    A->>M: Prompt with cached prefix
    M-->>A: Draft SPARQL
    A->>S: Check and execute query
    alt Empty, error, or missing GRAPH
        A->>M: Repair or escalate stronger role
        M-->>A: Revised SPARQL
        A->>S: Re-check and execute
    end
    A-->>C: Cited answer, SPARQL, and History pin
```

### Model providers, grounding, and repair

Ask pins one snapshot across the pipeline. History re-checks Query and Info grants against that snapshot's visible graphs; if backing GraphRAG reports or a policy view cannot be verified, reading the stored answer requires unrestricted access.

- **Providers and caching:** Ollama, OpenAI-compatible, and Anthropic providers configure named secrets and ordered role lists via `--model-config` and `/$/models` ([providers API](../API.md#model-providers)). Anthropic caches system, grounding, repair, and vocabulary prefixes by default; OpenAI sends repairs as follow-up turns.
- **Grounding and linking:** exact matches follow up to three visible redirect or alias links (cycles, multiple targets, or incomplete lookups stay unchanged). Enabling `groundAbout` (default `false`) grounds the `about` page IRI in local and auto modes. Ask shares common schema terms, demotes unlabelled Wikidata and DUL ties, keeps top-two plus 2%+ object kinds on predicates with 100+ triples, and declares missing familiar prefixes in drafts.
- **Named graphs and repair:** when readable, Ask supplies a bounded named-graph inventory (labels and comments only if the provider may receive rows) and flags missing `GRAPH` patterns on empty default-graph results. Assistant settings at `/$/settings/{ds}/assistant` set egress, budgets, deadlines, and retention.
- **Repair switches and escalation:** four switches (`explore` default on, `shapeCheck`, `drafts`, and `typeHints`) steer repair and voting ([repair benchmarks](../benchmarks/natural-language/RESULTS.md#ask-repair-options)). Escalation runs only on verified signals such as empty-result diagnostics, errors, failed repairs, or **Try harder**.

### The Ask thread

The UI thread lives at `/ui/ask` and `Shift+A`. Pages attach active resources and queries as context chips, showing cited answers, SPARQL, result views, live progress, **Stop**, follow-ups, feedback, and grant-checked **History** ([Ask history API](../API.md#ask-history), [UI tour](../visualization/ui-tour.md#ask-graphrag-and-agent-memory)).

### Ask stage diagnostics

The OpenAI preset enables prompt caching. Running with `RUST_LOG=warn,sparkles::models::cache=debug` logs token counts and a cache-hit flag without prompt text; `scripts/eval-ask-paid --anthropic-cache-diagnostics` compares Anthropic requests against the prior successful message for the same model.

Running with `RUST_LOG=warn,sparkles::ask::profile=debug` emits bounded JSON stage timings without questions, IRIs, prompts, or errors ([logging](../ENVIRONMENT.md#logging-and-opentelemetry), [cost and accuracy](../benchmarks/natural-language/RESULTS.md#ask-on-the-cheapest-models)).

## Agent memory

Sparkles stores cited facts in per-source graphs with RDF 1.2 PROV-O reifiers, review inboxes, agent sync, and recency-weighted recall without requiring a model. Rust (`AgentMemory`), Python (`ds.agent_memory`), and Node.js (`ds.agentMemory`) run these tools directly on an open dataset without `sparkles-mcp`.

| Python (`ds.agent_memory`) | TypeScript (`ds.agentMemory`) | CLI (`sparkles memory`) | HTTP (`/{ds}`) |
|---|---|---|---|
| `link_entities` | `linkEntities` | `link --file request.json` | `POST /memory/link` |
| `entity_timeline` | `entityTimeline` | `timeline --file request.json` | `POST /memory/timeline` |
| `shape_template` | `shapeTemplate` | `template --file request.json` | `POST /memory/template` |
| `assert_facts` | `assertFacts` | `assert --file request.json` | `POST /facts` |
| `recall` | `recall` | `recall --seed IRI --json` | `POST /recall` |

Embedded calls default to 30 s (max 60 s, bounded by any earlier binding deadline) and return JSON for recall; finish manual transactions before selecting a historical revision or branch, and pass `branch` on the main handle for scratch branches. The `memory` profile includes shape templates ([replay fixture](../../testsuite/memory/demo21-core.json)); omitting the file on `sparkles memory template` lists write-guard target classes. The `explore` profile adds read-only impact analysis, recommendations, and path explanations.

The **Service operations and agent memory** preset loads a superseded runbook claim, its replacement ticket claim with PROV-O reifiers and quotes, four starter queries, and a direct link to Explore's Memory tab without a model or API key. Start the server and open [http://localhost:3030/ui/datasets?demo=ops-demo](http://localhost:3030/ui/datasets?demo=ops-demo) (source builds need the optional UI build):

```sh
sparkles serve
```

Programmatic callers post JSON citations to `POST /{ds}/facts` and retrieve them with `POST /{ds}/recall` ([writes API](../API.md#memory-writes)); HTTP MCP uses the `memory` profile, `--mcp-allow-update`, and [write grants](../USAGE.md#agent-memory-grants).

- **Review and sync:** `memory.json` isolates unreviewed facts from `reviewedOnly` Ask and reports inbox counts in metrics, UI badges, briefs, and review resources. CLI `import`, `sync`, and `setup` synchronize Claude Code, Codex, Gemini CLI, Cursor, and Copilot files plus redacted episodes; the brief command writes cited briefs ([agent memory guide](../USAGE.md#agent-memory)).
- **Coverage:** `link_entities` and Ask report how many facts the caller's view holds about each entity and [their review state](../API.md#coverage-and-review-state).
- **Timelines and episodes:** [`entity_timeline`](../API.md#entity-timelines) separates recorded time from the time a source says a fact held. [`ingest_episode`](../API.md#episodes) records a message and its facts as claims for review, over MCP, HTTP and the CLI.
- **Maintenance:** consolidation promotes corroborated facts and flags conflicts, retention prunes reviewed graphs, recall decays by recency, and scratch branches expire via TTL ([maintenance API](../API.md#memory-maintenance)).

![Explore Memory tab showing cited facts, review status, quotes, and supersession timeline](../images/memory-facts.png)

## Status and limits

| Area | Status | Current boundaries |
|---|---|---|
| MCP server | Core complete | Profiles, OAuth 2.1, review redirects, and scratch branches; deleting a broken branch without admin scope returns `503`. |
| Ask | Core complete | Needs a configured model provider; valid SPARQL can still misread questions, and homonyms can collide. |
| Agent memory | Core complete | Embedded handles, PROV-O citations, and review inboxes without a model. |

- **Ask limits:** fresh CLI runs rebuild schema context, ChatGPT plans cannot replace API keys, and [benchmarks](../benchmarks/natural-language/RESULTS.md#ask-across-providers) omit local models, LC-QuAD 2.0, and Anthropic cache hit rates.
- **Memory limits:** Briefs are compiled on each request. `ingest_episode` resolves only instants with an offset and keeps other time expressions as written. Import skips Cursor SQLite and Copilot Chat, and Sparkles ships no framework adapters or A2A skills.
- **Related guides:** [GraphRAG and ingestion](graphrag-and-ingestion.md), [MCP setup](../USAGE.md#mcp-server-llm-agents), [tool profiles](../API.md#tool-profiles), and [environment variables](../ENVIRONMENT.md#models-embeddings-and-agent-memory).
