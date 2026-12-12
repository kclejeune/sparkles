---
description: Scoped MCP server profiles, grounded plain-language Ask queries, cited agent memory, sparql_update approval queues, and scratch-branch handoffs.
---

# AI and agents

Connect an assistant through the Model Context Protocol (MCP) or use Ask to
query a dataset in plain language. [Recording a cited fact](#agent-memory) needs no model.
Use tool profiles and grants to control access. Writes can go to a review
queue or a scratch branch.

```mermaid
flowchart TD
    inputs["Documents and Agents"] --> intake["MCP Tools, Claim Proposals, and Evidence"]
    intake --> index["GraphRAG Community Index and Hybrid Retrieval"]
    index --> ask["Grounded Ask and Repair"]
    ask -->|"citations and feedback"| inputs
```

## MCP server

`sparkles mcp` serves MCP over stdio, `serve --mcp` serves Streamable HTTP at `/$/mcp` (revisions `2026-07-28`, `2025-11-25`, `2025-06-18`, completions, subscriptions, tasks), and `sparkles mcp --url` bridges stdio to a remote server ([USAGE.md](../USAGE.md#mcp-server-llm-agents)).

| Area | Capabilities |
|---|---|
| Scoped tool profiles | `--profile` / `--mcp-profile` defaults to `all`. Choose `explore`, `memory` or `admin` to limit tools across schemas, bounded SPARQL, plans, paths, hybrid/semantic search (`search_semantic`), `ask`, validation, graph algorithms, GraphQL, OWL 2, stored queries, and catalog tools ([API.md](../API.md#tool-profiles)). |
| Grounding and OAuth | `check_query`, `similar_queries`, `link_entities`, and `recall` run bounded verification with `SERVICE` disabled. HTTP runs as the authenticated caller; OAuth 2.1 publishes RFC 9728 metadata and enforces sign-in with `--mcp-require-auth` ([USAGE.md](../USAGE.md#connecting-with-oauth)). |
| Writes and approval queues | Write tools require opt-in flags and write grants, reject `LOAD`, enforce guards, and support `dryRun`, `ifHead`, and RDF Patch. Setting `sparqlUpdates: "review"` in `memory.json` routes `main` updates to `proposals.{agent}.updates` approval queues. |
| Scratch branches and handoff | Branch tools create, preview-merge, delete, and hand off workspaces to up to 16 reviewer principals via `PATCH /$/branches/{ds}/{name}`. Idle scratch branches expire under `--mcp-scratch-branch-ttl` or `memory.scratchBranches.ttl` unless marked `keep: true`. |
| Resources and prompts | Exposes schemas, prefixes, stored queries, review inboxes, scratch branches, caller-scoped data-change URIs (`graphs/`, `entities/`, `queries/`), and eight built-in workflow prompts. |

## Questions in plain language

`sparkles ask`, `POST /{ds}/ask`, MCP `ask`, and the web UI [Ask thread](#the-ask-thread) turn natural-language questions into schema-checked SPARQL queries ([Ask and ingestion](../specs/C18-natural-language-questions-and-ingest/README.md), [API.md](../API.md#natural-language-questions)). [End-to-end measurements](../benchmarks/natural-language/RESULTS.md) include provider latency, which varies with the model and request.

![Ask verification and repair flow: LLM Draft turns a question and grounded schema into candidate SPARQL, crosses the verification gate running check_query, why_empty diagnostics, and grant and budget checks with a repair loop on failure, and executes on a commit-pinned read-only snapshot to return cited answers](../images/ask-verify-repair.svg)

### Model providers, grounding, and repair

The server supports Ollama, OpenAI-compatible, and Anthropic providers configured with named secrets and ordered role lists via `--model-config` and `/$/models` ([API.md](../API.md#model-providers)). Anthropic enables prompt caching by default on system text, grounding, repair prefixes, and vocabularies with separate cache accounting; OpenAI prompt caching sends repairs as follow-up turns.

![Server Models configuration form showing a reorderable allowlist of three models and typed per-model token, temperature, timeout, structured-output and pricing cards](../images/models-settings.png)

Ask balances common and question-matched schema budget, links mentions using popularity, kind hints, and sampled predicates, supplies undeclared standard prefixes, and checks drafts before running. Four repair switches (`explore` default on, plus `shapeCheck`, `drafts`, and `typeHints`) control repair and multi-draft voting ([repair results](../benchmarks/natural-language/RESULTS.md#ask-repair-options)), escalating to stronger roles only on verified signals (`why_empty`, failed repairs, errors, or **Try harder**). `assistant.json` (`/$/assistant/{ds}`) governs egress, budgets, deadlines, and thread retention in `/$/asks/{ds}`.

![The Ask page showing a grounded answer alongside its checked SPARQL query, result rows, first cited row and quoted memory sources](../images/ask-answer.png)

### The Ask thread

The web UI embeds one Ask thread at `/ui/ask` and as a `Shift+A` drawer beside any page ([Ask layout](../specs/C18-natural-language-questions-and-ingest/SPEC.md#61-where-it-lives)). Pages attach active resources or queries as `about` chips, and turns show cited answers, expandable SPARQL, result views, live step progress, **Stop**, follow-ups, feedback, and grant-checked **History** ([API.md](../API.md#ask-history)).

![The Ask drawer docked beside the Query page while it works, showing Summarizing after the query results have arrived, with Stop beside the field](../images/ask-steps.png)

### Ask stage diagnostics

Setting `RUST_LOG=warn,sparkles::ask::profile=debug` emits bounded JSON stage timings (grounding, schema, linking, community recall, checking, execution, embeddings, vector search) with inclusive nanoseconds and outcome categories, never logging questions, IRIs, prompts, or error text ([ENVIRONMENT.md](../ENVIRONMENT.md#logging-and-opentelemetry)).

Compare [answer accuracy and cost by provider](../benchmarks/natural-language/RESULTS.md#ask-on-the-cheapest-models)
on held-out DBpedia questions.

## Agent memory

After the [books quickstart](../GETTING-STARTED.md#quickstart), stop the server
to release the store. This local example records a title in a separate source
graph and recalls its citation without a model or API key.

```sh
cat > fact.json <<'EOF'
{
  "source": {"iri": "urn:catalog"},
  "facts": [{
    "s": "<https://example.org/book>",
    "p": "<https://example.org/title>",
    "o": "\"A book\"",
    "quote": "Title: A book"
  }]
}
EOF
sparkles memory assert --loc ./books --file fact.json
sparkles memory recall --loc ./books --seed https://example.org/book --json
```

Follow the fact's `citation` to its entry in `citations`. The new entry names
`urn:catalog` as its source and includes the quote “Title: A book”. The original
default-graph triple has a separate citation. The response identifies the commit.
For [HTTP MCP](../USAGE.md#over-http), select the `memory` profile, enable
`--mcp-allow-update` and give the caller [write grants](../USAGE.md#agent-memory-grants).

| Workflow | Mechanism | Reference |
|---|---|---|
| Cited fact writes and review | `assert_facts` and `POST /{ds}/facts` store one named graph per source/session with RDF 1.2 PROV-O reifiers, quotes, idempotency, and supersession. `memory.json` separates unreviewed facts from `reviewedOnly` Ask. | [API.md](../API.md#memory-writes) |
| Coding-agent sync and briefs | The `import`, `sync` and `setup` subcommands of `sparkles memory` support Claude Code, Codex, Gemini CLI, Cursor, and Copilot files and optional session episodes with redaction and line-span quotes. `sparkles memory brief` outputs ranked, cited briefs. | [USAGE.md](../USAGE.md#agent-memory) |
| Consolidation and scratch TTL | Consolidation promotes corroborated facts and flags conflicts; retention prunes reviewed graphs, `recall` applies recency decay, and idle scratch branches expire under `memory.scratchBranches.ttl`. | [API.md](../API.md#memory-maintenance) |

![The Memory page showing fact, agent, source and branch counts over a search with fact cards displaying review status, confidence, provenance, quotes and a conflict indicator](../images/memory.png)

Review-inbox counts appear in metrics, UI badges, briefs and `sparkles://{ds}/memory/review`.

![The resource explorer's Memory tab for Ana Lima, with a card for each predicate showing the values agents recorded with their review status, confidence, agent, source and quote, and under them a timeline whose entry pairs the superseded team res:platform, struck through, with the res:payments that replaced it](../images/memory-facts.png)

## Ingestion, GraphRAG, and evidence

[Ingest a document](graphrag-and-ingestion.md#document-ingestion) to extract
claims for review. [Evidence policies](graphrag-and-ingestion.md#evidence-profile)
determine which claims appear in [community reports](graphrag-and-ingestion.md#community-reports-graphrag).

## Configuration and usage

See [MCP setup](../USAGE.md#mcp-server-llm-agents), [tool profiles](../API.md#tool-profiles)
and [model and memory variables](../ENVIRONMENT.md#models-embeddings-and-agent-memory)
to configure access and model providers.

## Known gaps

See also [limits on ingestion, GraphRAG, evidence and durable jobs](graphrag-and-ingestion.md#known-gaps).

### AI and agents

| Area | Current limitation |
|---|---|
| Ask grounding | Ask can confuse entities with the same name. Context chips do not seed entity linking. Saved answers on pinned states require unrestricted access. |
| Providers and latency | A fresh CLI process rebuilds schema context. Embedded-text searches use provider timeouts. ChatGPT plan access cannot replace provider credentials. |
| Measurements | The [provider comparison](../benchmarks/natural-language/RESULTS.md#ask-across-providers) does not establish local-model accuracy, LC-QuAD 2.0 results or Anthropic cache hit rates. |
| MCP | Denied administration calls return tool errors without an OAuth scope challenge. |
| Memory import | File import skips Cursor SQLite and Copilot Chat stores. There are no in-process memory APIs, shape templates, composite tools, framework adapters or A2A skills. |

## Roadmap

The [roadmap](../ROADMAP.md) covers [MCP](../specs/C11-mcp-server.md),
[agent memory](../specs/C17-agent-memory.md) and
[proposed ChatGPT plan access](../specs/C28-chatgpt-model-access.md).
