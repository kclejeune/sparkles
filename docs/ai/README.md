---
description: Scoped MCP server profiles, grounded plain-language Ask queries, cited agent memory, sparql_update approval queues, and scratch-branch handoffs.
---

# AI and agents

Sparkles connects assistants over MCP, turns plain-language Ask questions into verified SPARQL, and stores cited [agent memory](#agent-memory) with review queues and scratch branches (no model needed for memory).

```mermaid
flowchart TD
    inputs["Documents and Agents"] --> intake["MCP, Claims & Evidence"]
    intake --> index["GraphRAG & Hybrid Retrieval"]
    index --> ask["Grounded Ask & Repair"]
    ask -->|"citations"| inputs
```

## MCP server

Sparkles serves MCP over stdio (`sparkles mcp`), Streamable HTTP (`serve --mcp` at `/$/mcp`, supporting revisions `2026-07-28`, `2025-11-25`, and `2025-06-18` with completions, subscriptions, and tasks), and a stdio bridge (`sparkles mcp --url`; see [USAGE.md](../USAGE.md#mcp-server-llm-agents)).

- `sparkles mcp` uses `--profile` and `--tools` (while `sparkles serve` uses `--mcp-profile` and `--mcp-tools`), defaulting to `all`, with `explore`, `memory`, and `admin` subsets spanning schemas, bounded SPARQL, plans, paths, `search_semantic`, `ask`, validation, graph algorithms, GraphQL, OWL 2, stored queries, views, gates, and catalog tools ([API.md](../API.md#tool-profiles)).
- Grounding tools (`check_query`, `similar_queries`, `link_entities`, and `recall`) run bounded verification with `SERVICE` disabled. HTTP runs as the authenticated caller, and OAuth 2.1 publishes RFC 9728 metadata while enforcing sign-in with `--mcp-require-auth` ([USAGE.md](../USAGE.md#connecting-with-oauth)).
- Write tools require opt-in flags and write grants, reject `LOAD`, enforce guards, and support `dryRun`, `ifHead`, and RDF Patch. Setting `sparqlUpdates: "review"` in `memory.json` redirects MCP `sparql_update` calls targeting `main` to `proposals.{agent}.updates` rather than redirecting all writes.
- Scratch-branch tools create, preview-merge, delete, and hand off branches to up to 16 reviewers via `PATCH /$/branches/{ds}/{name}`, expiring idle branches under `--mcp-scratch-branch-ttl` or `memory.scratchBranches.ttl` unless marked `keep: true`. The server also exposes schemas, prefixes, stored queries, inboxes, branches, change URIs (`graphs/`, `entities/`, `queries/`), and 8 built-in workflow prompts.

## Questions in plain language

`sparkles ask`, `POST /{ds}/ask`, MCP `ask`, and the UI [Ask thread](#the-ask-thread) convert questions into verified SPARQL ([spec](../specs/C18-natural-language-questions-and-ingest/README.md), [API.md](../API.md#natural-language-questions), [benchmarks](../benchmarks/natural-language/RESULTS.md)).

![Ask verification and repair pipeline to commit-pinned execution](../images/ask-verify-repair.svg)

### Model providers, grounding, and repair

For exact matches Ask follows up to three visible redirect or alias links, such as
`wikiPageRedirects` and `aliasOf`, and keeps the original match alongside the target.
A cycle, multiple targets or an incomplete lookup leaves the match unchanged.
With `groundAbout` enabled, Ask also uses the page IRI in `about` as an exact
match and looks up its classes and predicates in local and auto mode. Explicit
global mode keeps the page suffix. This option defaults to false.

Stored questions use one snapshot across the pipeline. History checks the reader's
current Query and Info grants against the graphs visible at that snapshot, even
after a write or a request for an earlier commit. GraphRAG rechecks reports after drafting. If those reports or a separate policy
view cannot be verified against the snapshot, the stored answer still requires
unrestricted access.

Sparkles configures Ollama, OpenAI-compatible, and Anthropic providers with named secrets and ordered role lists via `--model-config` and `/$/models` ([API.md](../API.md#model-providers)). Anthropic caches system, grounding, repair, and vocabulary prefixes by default, while OpenAI sends repairs as follow-up turns.

Ask shares the same common schema across questions and lists question matches separately. On large schemas it reserves fewer slots for common terms. It gives lower priority to unlabelled Wikidata items and DUL classes when a labelled class has the same instance count. For predicates with at least 100 triples, Ask shows the two most frequent object kinds and every other kind that accounts for at least 2% of triples. It also keeps IRI, blank node and triple kinds as evidence for joins.

Ask abbreviates familiar namespaces such as DBpedia and Wikidata even when the source files contain no prefix declarations. Dataset bindings take precedence. Ask adds missing prefix declarations to the draft before checking it, so the returned query can run without the dataset's prefix map.

Ask links entities using popularity, kind hints and sampled predicates. Four repair switches (`explore` default on, plus `shapeCheck`, `drafts`, and `typeHints`) control repair and multi-draft voting ([benchmarks](../benchmarks/natural-language/RESULTS.md#ask-repair-options)), escalating to stronger roles only on verified signals (`why_empty`, failed repairs, errors, or **Try harder**). `assistant.json` (read at `GET /$/assistant/{ds}` and configured through `/$/settings/{ds}/assistant`) governs egress, budgets, deadlines, and thread retention in `/$/asks/{ds}`. See how to [inspect cited rows](../visualization/ui-tour.md#ask-graphrag-and-agent-memory).

When the caller can read named graphs, Ask includes a bounded inventory in the shared dataset context. It shows whether the default graph holds data and lists graph names, quad counts and a sample of classes and predicates for each graph. Ask includes graph labels and comments only when the provider may receive rows. Entity and exploration evidence identifies where the sampled relations occur. If a query returns no rows after searching only the default graph, the repair prompt points out the missing `GRAPH` pattern.

### The Ask thread

The Ask thread is embedded at `/ui/ask` and `Shift+A` ([spec](../specs/C18-natural-language-questions-and-ingest/SPEC.md#61-where-it-lives)). Pages attach active resources and queries as `about` chips, and turns show cited answers, SPARQL, result views, live progress, **Stop**, follow-ups, feedback, and grant-checked **History** ([API.md](../API.md#ask-history)).

### Ask stage diagnostics

The OpenAI preset enables prompt caching. With
`RUST_LOG=warn,sparkles::models::cache=debug`, each provider response with complete
usage reports token counts and a cache hit flag without prompt text. Group by
provider, model and role to compare Ask, extraction and community summaries.
The fraction of responses with `cacheHit` measures request hits. Dividing total
`cacheReadInputTokens` by total `promptTokens` measures the share of input reused.
The paid evaluation proxy accepts `--anthropic-cache-diagnostics` to request a
comparison with the previous successful message for the same model.

`RUST_LOG=warn,sparkles::ask::profile=debug` emits bounded JSON stage timings (grounding, schema, linking, community recall, checking, execution, embeddings, vector search) without logging questions, IRIs, prompts, or errors ([ENVIRONMENT.md](../ENVIRONMENT.md#logging-and-opentelemetry)). See [provider accuracy and cost](../benchmarks/natural-language/RESULTS.md#ask-on-the-cheapest-models).

## Agent memory

Rust (`sparkles::agent_memory::AgentMemory`), Python (`ds.agent_memory`, sync and `sparkles.aio`), and Node.js (`ds.agentMemory`) run the transport-free memory tools on an open dataset without starting a server or depending on `sparkles-mcp`. The following operations share the [MCP arguments](../API.md#mcp-server)
with the dataset supplied by the handle. Embedded recall returns JSON. Use the
main handle and pass `branch` in the request to select a scratch branch.

| Python on `ds.agent_memory` | TypeScript on `ds.agentMemory` | CLI under `sparkles memory` | HTTP under `/{ds}` |
|---|---|---|---|
| `link_entities` | `linkEntities` | `link --file request.json` | `POST /memory/link` |
| `shape_template` | `shapeTemplate` | `template --file request.json` | `POST /memory/template` |
| `assert_facts` | `assertFacts` | `assert --file request.json` | `POST /facts` |
| `recall` | `recall` | `recall --seed IRI --json` | `POST /recall` |

Embedded memory calls default to 30 seconds. An explicit `timeoutSeconds`
must be positive and at most 60 seconds. An earlier Python or Node deadline
reduces both the default and the maximum to the remaining time. Finish a
manual transaction before selecting a historical revision or branch.

The `memory` profile includes `shape_template` in SHACL builds. Omit the file on
`memory template` to list the write guard's target classes. The
[replay fixture](../../testsuite/memory/demo21-core.json) includes an explicit
shapes graph and the values for a dry run. Only an assertion can publish facts.
The `explore` profile includes `impact_analysis`, `recommend` and `explain_path`
for read-only searches over visible edges and stored vectors.

Sparkles stores cited facts in per-source graphs with RDF 1.2 PROV-O reifiers, review inboxes, agent sync, and recency-weighted recall.

After running the `books` example in [README.md](../../README.md#getting-started), stop the server to release the store and run this local example to assert and recall a cited fact without a model or API key:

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

The response names the commit and links `citation` to `urn:catalog` (`"Title: A book"`), separate from the default graph. For [HTTP MCP](../USAGE.md#over-http), use the `memory` profile, `--mcp-allow-update`, and [write grants](../USAGE.md#agent-memory-grants).

- `assert_facts` and `POST /{ds}/facts` write per-source and session graphs with PROV-O reifiers, quotes, idempotency, and supersession ([API.md](../API.md#memory-writes)). `memory.json` isolates unreviewed facts from `reviewedOnly` Ask, while inbox counts appear in metrics, UI badges, briefs, and `sparkles://{ds}/memory/review`.
- `sparkles memory import`, `sync`, and `setup` synchronize Claude Code, Codex, Gemini CLI, Cursor, and Copilot files plus redacted session episodes, and `sparkles memory brief` writes cited briefs ([USAGE.md](../USAGE.md#agent-memory)). Consolidation promotes corroborated facts and flags conflicts, retention prunes reviewed graphs, `recall` decays by recency, and scratch branches expire via `memory.scratchBranches.ttl` ([API.md](../API.md#memory-maintenance)).

![Explore Memory tab showing cited facts, review status, quotes, and supersession timeline](../images/memory-facts.png)

## Ingestion, GraphRAG, and evidence

See [document ingestion](graphrag-and-ingestion.md#document-ingestion), [evidence policies](graphrag-and-ingestion.md#evidence-profile), and [GraphRAG community reports](graphrag-and-ingestion.md#community-reports-graphrag).

## Configuration and usage

See [MCP setup](../USAGE.md#mcp-server-llm-agents), [tool profiles](../API.md#tool-profiles), and [model and memory variables](../ENVIRONMENT.md#models-embeddings-and-agent-memory).
