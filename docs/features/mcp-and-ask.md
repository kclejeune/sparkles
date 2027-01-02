---
description: Scoped MCP server over stdio and Streamable HTTP, grounded plain-language Ask queries, model provider routing, and write approval queues.
---

# MCP server and grounded Ask

Language models guess predicates and fabricate facts when querying a knowledge graph without schema grounding or write controls. Sparkles exposes datasets to coding and research agents over the Model Context Protocol (MCP) and translates plain-language Ask questions into checked, cited SPARQL queries.

To inspect grounded answers and cited steps in the browser, start a server and open `/ui/ask` (or press `Shift+A` from any dataset page).

## MCP server

### Transports and tool profiles

Sparkles serves MCP over stdio for local clients and over Streamable HTTP at `/mcp` when running `sparkles serve --mcp`.

```http
POST /mcp
GET  /mcp
```

Launch a read-only stdio MCP server against a local dataset, or expose MCP on a running HTTP server with OAuth 2.1 sign-in using an auth file that defines an `[oidc]` provider:

```sh
sparkles ai mcp --store ./catalog --profile explore
sparkles serve --mount catalog=./catalog --auth-config ./auth.toml \
  --mcp --mcp-profile explore --mcp-require-auth
```

MCP profiles scope which tools an agent sees: `all` (default), `explore` (read-only schema, SPARQL, paths, impact, and recommendations), `memory` (cited facts, recall, timelines, and shape templates), or admin subsets.

HTTP MCP executes under the caller's dataset and graph grants. With `--auth-config`, `--mcp-require-auth` rejects anonymous MCP requests; without authentication configured, the flag has no effect. RFC 9728 OAuth protected-resource metadata publishes only when the auth config defines an `[oidc]` provider.

### Guarded writes and scratch branches

Writes over MCP are disabled by default and require explicit opt-in flags plus write grants. Enabled write tools refuse `LOAD`, enforce active SHACL and ShEx write guards, and support dry-run previews and `ifHead` preconditions.

- **Proposal branches:** setting `agents.<name>.sparqlUpdates` to `"review"` in `memory.json` redirects `main` updates onto a per-agent proposal branch.
- **Typed tools and metrics:** stored updates publish as typed MCP tools with optional ASK or SHACL preconditions, and approved metrics publish as versioned tools Ask can call directly without a model.
- **Scratch branches:** scratch-branch tools create, preview-merge, hand off to reviewers, and expire idle branches via TTL.

## Grounded Ask

### Query execution and citations

Ask pins one dataset snapshot and gathers bounded schema context and visible entity links. It drafts SPARQL through a configured model provider, runs the query, and repairs empty or failing queries before returning an answer with row citations.

```http
POST /api/v1/datasets/{ds}/ai/asks
GET  /api/v1/datasets/{ds}/settings/assistant
PUT  /api/v1/datasets/{ds}/settings/assistant
```

Ask a plain-language question against a running dataset over HTTP:

```sh
curl -X POST http://localhost:3030/api/v1/datasets/catalog/ai/asks \
  -H 'Content-Type: application/json' \
  -d '{"question":"Which services depend on the primary billing database?"}'
```

For quick terminal lookups against a local store, run `sparkles ai ask` directly:

```sh
sparkles ai ask --store ./catalog "Which services depend on the primary billing database?"
```

![Ask answer view showing cited rows, generated SPARQL, and follow-up controls](../images/ask-answer.png)

On the 74-question Text2SPARQL'25 `db25` benchmark over DBpedia (1.01B quads, exploration enabled, measured on a shared laptop), strict accuracy ranges from 50% on Haiku 5.5 ($0.0020 per question) to 62% on Opus 5.5 ($0.0613 per question; see [Natural-language results](../benchmarks/natural-language/RESULTS.md)).

### Grounding, repair, and UI history

Grounding follows visible redirects and alias links, supplies readable named-graph inventories, and declares familiar prefixes automatically. On an empty result or syntax error, Ask runs bounded exploration and repair turns before escalating to a stronger configured model role.

In `/ui/ask`, active pages attach their current resource or query as context chips, stream step progress with a Stop button, and keep grant-checked history threads. Ask history re-checks Query and Info grants against the pinned snapshot before revealing saved answers.

## Model providers

Ask, document extraction, and GraphRAG community summaries read ordered provider roles configured through `/api/v1/server/settings/models` or `--model-config`. The read-only `/api/v1/server/models` route lists effective providers and roles.

```http
GET /api/v1/server/models
PUT /api/v1/server/settings/models
```

`serve --disable-ai`, or `models.enabled: false` in the settings, turns off every AI feature that calls a provider and refuses requests to the providers. [Embedding models that run in the server process](../API.md#kill-switches) keep working. An allowlist of loopback addresses keeps a [local model available without external access](../USAGE.md#local-models-without-external-access).

Sparkles supports local Ollama instances alongside OpenAI-compatible and Anthropic endpoints using sealed named secrets. Per-dataset assistant settings at `/api/v1/datasets/{ds}/settings/assistant` control whether query rows may leave the server, set per-request budgets and deadlines, and govern history retention.

![Models settings screen configuring provider endpoints, roles, and API key status](../images/models-settings.png)

## Tradeoffs and limits

- **Model requirement:** Ask requires a configured model provider; [Agent memory](agent-memory-and-graphrag.md) works without any model or API key.
- **Semantic ambiguity:** verified SPARQL guarantees valid execution against the graph, though ambiguous phrasing or homonyms can still produce a misread query.
- **Restricted Ask history:** reading saved Ask answers backed by GraphRAG reports or restricted policy views requires unrestricted read access when the backing projection cannot be verified.
- **CLI cold context:** standalone `sparkles ai ask` runs rebuild schema grounding context on each invocation; persistent servers reuse cached dataset statistics.

For exact MCP tool profiles, request payloads, and model config schemas, see [HTTP and protocol API](../reference/http-api.md) and [Config, flags, and environment](../reference/configuration.md). For cited agent memory and document ingestion, see [Agent memory, GraphRAG, and ingestion](agent-memory-and-graphrag.md).
