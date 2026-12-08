---
description: The MCP server, grounded plain-language questions, cited agent memory, document ingestion, GraphRAG community reports and evidence profiles.
---

# AI and agents

AI and agent workflows connect to Sparkles datasets through a grant-checked MCP server (`explore`, `memory`, and `admin` profiles), cited agent memory with provenance and time travel, and schema-checked plain-language Ask queries backed by verified SPARQL. Built-in document ingestion, Leiden GraphRAG community reports, hybrid BM25 and HNSW retrieval, scratch-branch handoffs, `sparql_update` approval queues, SHACL write guards, and versioned evidence, valid-time, and durable-job primitives keep agent reads and writes auditable without a separate orchestration store. The [capability matrix](../FEATURES.md#capability-status) records delivery status for each area.

```mermaid
flowchart LR
    inputs["Documents and Agents"] --> intake["MCP Tools, Claim Proposals, and Evidence"]
    intake --> index["GraphRAG Community Index and Hybrid Retrieval"]
    index --> ask["Grounded Ask and Repair"]
    ask -->|"citations and feedback"| inputs
```

| Section | Topics |
|---|---|
| [MCP server](#mcp-server) | Stdio and Streamable HTTP transports, tool profiles, OAuth 2.1, scratch branches, and prompts. |
| [Questions in plain language](#questions-in-plain-language) | Grounded Ask pipeline, provider caching, repair options, [Ask thread](#the-ask-thread), and [stage diagnostics](#ask-stage-diagnostics). |
| [Agent memory](#agent-memory) | Cited fact writes, coding-agent memory sync, briefs, consolidation, and scratch-branch expiry. |
| [Document ingestion](#document-ingestion) | Source registration, review inbox, PDF, Office, and spreadsheet extraction, and claim proposals. |
| [Evidence profile](#evidence-profile) | Protected evidence graphs, holds, authenticated proposals, reviews, identity maps, and MCP tools. |
| [Shared entity representation](#shared-entity-representation) | Versioned A01 vocabulary, fixtures, and bounded offline replay tool. |
| [Community reports (GraphRAG)](#community-reports-graphrag) | Leiden community summaries, review-policy integration, and global map-reduce answering. |
| [Valid-time profile](#valid-time-profile) | Half-open validity intervals, stored temporal queries, and server-owned local availability. |
| [Durable jobs](#durable-jobs) | Control-keyspace job ledger, fenced worker leases, atomic quad publication, and restore recovery. |

## AI and agents

### MCP server

`sparkles mcp` serves the Model Context Protocol over stdio, and `serve --mcp` serves Streamable HTTP at `/$/mcp` under the default `mcp` cargo feature ([USAGE.md](../USAGE.md#mcp-server-llm-agents)). The server implements MCP revisions `2026-07-28`, `2025-11-25`, and `2025-06-18`, including completions, `subscriptions/listen`, and the tasks extension. `sparkles mcp --url` bridges stdio to a remote server using saved login credentials.

| Area | Capabilities |
|---|---|
| Core tools and profiles | Covers datasets, schemas, bounded SPARQL, plans, paths, commits, hybrid search, `ask`, SHACL and ShEx validation, linting, graph algorithms, GraphQL, OWL 2, and stored queries ([API.md](../API.md#tool-profiles)). |
| Grounding and verification | `check_query` validates class and predicate pairs via budgeted ASK lookups without execution. `similar_queries`, `link_entities`, and `recall` add bounded linking, citations, and point-in-time reads with `SERVICE` disabled. |
| Resource catalog | The admin profile includes [resource catalog tools](../API.md#tool-profiles) for source discovery, recipe planning, harvest previews, import locks, manifests, loads, reloads, vocabulary bundles, and IRI reservations. |
| Caller grants and OAuth | HTTP requests run as the authenticated caller under server rate limits. OAuth 2.1 publishes RFC 9728 metadata, requests `sparkles:update` on demand, and enforces sign-in with `--mcp-require-auth` ([USAGE.md](../USAGE.md#connecting-with-oauth)). |
| Writes and ontologies | Write tools require opt-in flags and write grants, reject `LOAD`, enforce guards, and support `dryRun`, `ifHead`, and RDF Patch. Ontology tools cover axioms, classification, DL queries, and Manchester parsing ([OWL 2 ontologies](../reasoning/README.md#owl-2-ontologies)). |
| Scratch branches and handoff | Branch tools create, preview-merge, delete, and hand off workspaces to up to 16 reviewer principals via `PATCH /$/branches/{ds}/{name}`. Idle scratch branches expire after `--mcp-scratch-branch-ttl` unless marked `keep: true`. |
| Resources and prompts | Exposes schemas, prefixes, stored queries, review inboxes, scratch branches, and caller-scoped data-change URIs with update notifications that hide private graphs. Eight built-in prompts guide common workflows. |

`--profile`/`--mcp-profile` (`explore`, `memory`, `admin`) and `--tools`/`--mcp-tools` select tool subsets. Setting `sparqlUpdates: "review"` in `memory.json` redirects `main` updates to `proposals.{agent}.updates`, and `memory.scratchBranches.ttl` configures per-dataset expiry. `search_semantic` embeds a question through the dataset's local or remote vector index provider, fuses vector and full-text rankings, and returns `no-embedder` when no index embeds text. `ask` appears in `tools/list` whenever models are configured and a visible dataset enables asking. Data-change resources cover `sparkles://{dataset}/graphs/{graph}`, `entities/{iri}`, and `queries/{query}/results`, and the eight built-in prompts are `explore_dataset`, `answer_question`, `run_stored_query`, `ask_graph`, `explain_term`, `agent_memory`, `ingest_document`, and `consolidate_memory`.

### Questions in plain language

`sparkles ask`, `POST /{ds}/ask`, the MCP `ask` tool, and the web UI [Ask thread](#the-ask-thread) translate natural-language questions into schema-checked SPARQL queries ([C18](../specs/C18-natural-language-questions-and-ingest/README.md), [USAGE.md](../USAGE.md#asking-questions-with-a-model), [API.md](../API.md#natural-language-questions)). On DBpedia's billion-quad graph, an Ask finishes in roughly two seconds using under 512 MiB of anonymous memory.

Each question is grounded in the dataset's schema and entities before a model drafts a query. Sparkles checks the draft, executes it, and repairs an empty or failed draft before escalating to a stronger model role.

```mermaid
flowchart TB
    question["Question and page context"] --> ground["Ground schema, predicates, and entities"]
    ground --> draft["Model drafts SPARQL"]
    draft --> check["check_query (schema and prefixes)"]
    check -->|"accepted"| run["Run the query"]
    check -->|"rejected"| repair["Repair (why_empty and explore)"]
    run -->|"rows"| answer["Answer citing result rows"]
    run -->|"empty or failed"| repair
    repair -->|"re-draft"| draft
    repair -->|"verified signal"| escalate["Stronger model role"]
    escalate --> draft
```

#### Model providers and prompt caching

The server supports Ollama, OpenAI-compatible, and Anthropic providers configured with named secrets and ordered role lists via `--model-config`, `GET /$/models`, and `POST /$/models/{name}/test`, falling back from structured output to JSON mode and plain text. Anthropic providers enable prompt caching by default on system text, dataset grounding, repair prefixes, and ingestion vocabularies via `promptCaching`, accounting for cache writes and reads separately. OpenAI providers with `promptCaching.enabled: true` send Ask repairs as follow-up user messages so the cached question prefix hits automatically ([API.md](../API.md#model-providers)).

The web UI Server Models page manages provider allowlists, role assignments, and per-model token, timeout, and pricing options through typed forms ([changing models at runtime](../USAGE.md#changing-models-and-keys-at-runtime)).

![Server Models configuration form showing a reorderable allowlist of three models and typed per-model token, temperature, timeout, structured-output and pricing cards](../images/models-settings.png)

#### Schema, predicate, and entity grounding

Ask allocates half its schema budget to common vocabulary and half to question-matched classes and predicates. Mention linking applies popularity ordering and bounded type and label evidence, falling back to plain linking past the byte cap, while sampling predicates used by linked entities and 200 instances of the two best-matching classes (adding ~8% to the first prompt and 2–3 bounded queries per entity).

Recognized kind hints (`film`, `movie`, `book`, `novel`, `song`, `album`, `city`, `town`, `country`, `river`, `person`) guide disambiguation across DBpedia, schema.org, and FOAF while preserving clarification prompts for ambiguous mentions. Before checking a draft, Ask supplies standard declarations for undeclared common prefixes (`dbo`, `dbr`, `dbp`, `dbc`, `yago`, `dct`, `geo`, `wd`, `wdt`, `wikibase`) without overriding dataset bindings, flags empty class/predicate pairs, and suggests sampled predicates.

#### Repairs, escalation, and governance

Four repair switches live under `repairs` in `assistant.json`, request flags (`explore`, `shapeCheck`, `drafts`, `typeHints`), and `sparkles ask` CLI flags (`--explore`, `--shape-check`, `--drafts N`, `--type-hints`, each with a `--no-` form). `explore` defaults to on and re-drafts once with extra candidates and predicates after empty or failed drafts, while `shapeCheck`, `drafts` (multi-draft voting), and `typeHints` default to off ([repair measurements](../benchmarks/natural-language/RESULTS.md#ask-repair-options)).

Draft rules request only answer columns to avoid spurious projections, and role escalation triggers only on verified signals such as failed repairs, a `why_empty` query verdict, provider errors, high complexity, or user **Try harder**. `why_empty` and `POST /{ds}/sparql/diagnose` isolate the first empty pattern, join, or filter with a verdict of `query`, `data`, or `unknown`. `POST /{ds}/check` and `POST /{ds}/recall` expose checking and recall over HTTP, and `share_query` hands an agent-authored query to the web UI without executing it.

`assistant.json` (`/$/assistant/{ds}`) governs enablement, per-provider egress limits, token budgets, deadlines, and `historyDays` retention in `/$/asks/{ds}`, storing threads and answers without result rows. Usage and costs report through `GET /$/models/usage` and `/$/metrics`, and `scripts/eval-ask` evaluates models on `testsuite/ask/demo.json`.

![The Ask page showing a grounded answer alongside its checked SPARQL query, result rows, first cited row and quoted memory sources](../images/ask-answer.png)

### The Ask thread

The web UI embeds one Ask thread component available as a standalone page at `/ui/ask` and as a docked drawer beside any page ([C18 §6.1](../specs/C18-natural-language-questions-and-ingest/SPEC.md#61-where-it-lives)).

The drawer opens via `Shift+A`, the command palette, or the Ask rail item when a dataset has an assistant, and **Open as page** moves it to `/ui/ask`. Browse, Ontology, Thesaurus, and Explore attach the active resource (and Query attaches the active query) as a removable context chip sent via `about` so history preserves exact question phrasing.

Each turn shows the cited answer alongside expandable SPARQL, a result table or mini-graph, sources (cited rows, memory facts with quotes, and GraphRAG reports), step diagnostics, **Open in Query**, **Open in Explore**, **Save as query**, and feedback actions (**Right**, **Edited**, **Wrong**). Running turns display live step progress and **Stop**. Follow-ups continue the thread, and **History** reopens stored threads by day; **Show rows** reruns the stored query read-only at its commit without invoking a model, withholding answers when caller grants no longer cover every read graph ([API.md](../API.md#ask-history)).

![The Ask drawer docked beside the Query page while it works, showing Summarizing after the query results have arrived, with Stop beside the field](../images/ask-steps.png)

### Ask stage diagnostics

Setting `RUST_LOG=warn,sparkles::ask::profile=debug` emits bounded JSON stage timings for grounding, schema retrieval, examples, entity linking, optional community recall, query checking, execution, embedding preparation, and vector search. Each completion records inclusive nanoseconds, finite outcome and error categories, commit sequence, pipeline id, and context-window size without logging questions, labels, IRIs, prompts, or error text. Ambiguous initial asks log only the linker (and schema stages when type hints are enabled) because clarification short-circuits further grounding. Parent stage timings include child stages and leave API `elapsedMs` and `modelMs` unchanged.

### Agent memory

| Workflow | Mechanism | Reference |
|---|---|---|
| Cited fact writes | `assert_facts` (MCP) and `POST /{ds}/facts` write into one named graph per source or session with RDF 1.2 reifiers for PROV-O provenance, timestamp, caller, confidence, and quote, supporting idempotency keys, supersession, and duplicate checks. | [API.md](../API.md#memory-writes) |
| Review separation | `memory.json` designates memory graphs so `recall` flags unpromoted facts as unreviewed and `reviewedOnly` excludes them from Ask. `sparkles auth grant --template agent` builds scoped agent grants. | [USAGE.md](../USAGE.md#agent-memory) |
| Coding-agent sync | `sparkles memory import` and `sync` ingest Claude Code, Codex, Gemini CLI, Cursor, and Copilot files with secret redaction, line-span citations, quote re-anchoring, and optional server extraction. `sparkles memory setup` installs session hooks. | [USAGE.md](../USAGE.md#agent-memory), [API.md](../API.md#importing-agent-memory) |
| Session episodes and briefs | Opt-in episode sync indexes transcripts from Claude Code, Codex, Gemini CLI, Cursor, Copilot CLI, Aider, and generic files. `sparkles memory brief` (`POST /{ds}/memory/brief`) outputs ranked, cited briefs. | [USAGE.md](../USAGE.md#agent-memory) |
| Consolidation and retention | Consolidation promotes multi-agent corroborated facts and flags conflicts; retention prunes reviewed session graphs. `recall` supports a `recency` half-life and resolves passage citations without loading source chunks. | [USAGE.md](../USAGE.md#maintaining-agent-memory), [API.md](../API.md#memory-maintenance) |
| Scratch-branch governance | Idle scratch branches expire under `memory.scratchBranches.ttl` unless marked `keep: true` or promoted via `PATCH /$/branches/{ds}/{name}`, bounded by `maxPerPrincipal` with `notifyBefore` warnings. | [API.md](../API.md#memory-maintenance) |

![The Memory page showing fact, agent, source and branch counts over a search with fact cards displaying review status, confidence, provenance, quotes and a conflict indicator](../images/memory.png)

Review-inbox counts appear in metrics, UI badges, briefs, and `sparkles://{ds}/memory/review`. Recall resolves passage citations to visible document sources by checking links in the fact's graph first, then elsewhere in the caller's view in lexical IRI order. Two deterministic test packs verify memory workflows: the [project handover corpus](../../testsuite/memory/acceptance/README.md) covers HTTP and MCP memory flows, while the [agent-memory and ontology evolution fixture pack](../../testsuite/memory/agent-memory/README.md) provides versioned OWL 2 and SHACL assets, rollback scenarios, multi-graph C25 and C27 fixtures, six frozen competency queries, and CLI, Python, and TypeScript harnesses with `--dry-run` and `--live` modes (item 462 tracks shape templates, composite tools, adapters, in-process APIs, and A2A skills).

![The resource explorer's Memory tab for Ana Lima, with a card for each predicate showing the values agents recorded with their review status, confidence, agent, source and quote, and under them a timeline whose entry pairs the superseded team res:platform, struck through, with the res:payments that replaced it](../images/memory-facts.png)

### Document ingestion

Agents register source text via `register_source`, read passages via `read_chunks`, and assert span-verified facts via `assert_facts`, with `retractStale` handling revised renditions ([USAGE.md](../USAGE.md#ingesting-documents-and-reviewing-memory), [API.md](../API.md#review-inbox)). `GET /$/memory/{ds}/inbox` lists unreviewed facts with span, link, guard, and corroboration signals alongside review branches, supporting `promote`, `reject`, `relink`, and `edit`.

#### Server-side extraction and redaction

`POST /$/ingest/{ds}` and `sparkles ingest` convert Markdown, HTML, plain text, PDF (`pdf` and `pdf-ocr` default features; scanned pages need operator-supplied OCR models and native libraries), Word, PowerPoint, and OpenDocument (`office` default feature) to Markdown, running Linux conversions in an address-space-limited child process.

Converted text and table samples pass `memory.redaction` (`patterns`, optional high-entropy detection, opt-in personal-data detectors, regex `allow` lists, and exact known-value secret matching for server administrators and local operators) under `redaction.serverIngest` (`redact` default, `refuse`, or `off`) before chunking, storage, or model calls. A stored rendition requiring redaction must be replaced before extraction. The `extract` model role extracts facts, verifies quote spans, links entities, and writes to a review branch in `preview` or `auto` mode ([USAGE.md](../USAGE.md#ingesting-documents-in-the-server), [API.md](../API.md#ingestion)).

The web UI Ingest panel displays server-ingestion status, confirms before storing uploads without extraction when off, and lets dataset administrators toggle extraction within declared settings locks. Spreadsheets (CSV, TSV, Excel, OpenDocument) generate per-sheet CSVW mapping drafts for `sparkles csv` with entity lookup and dry-run triples. `scripts/eval-ingest` (`testsuite/ingest/sample.json`) and `scripts/eval-text2kg` measure ingestion quality.

#### Claim-proposal ingestion

Setting `mode: "claims"` registers the source and chunks and publishes extracted facts as authenticated claim proposals in the same commit under enabled evidence settings. It requires `keepText`, caps batches at 1,000 claims, returns `already-proposed` without calling a model on identical repeats, and links changed sources' new `ev:SourceRevision` records to their prior revision with `prov:wasRevisionOf` ([C25](../specs/C25-evidence-and-assessments.md#ingestion-into-claim-proposals)).

### Evidence profile

Version 1 [evidence resources](../../crates/sparkles/resources/evidence/v1/README.md) (`sparkles::evidence::profile(1)`) ship the RDF vocabulary, SHACL shapes, competency queries, and read-only views over memory records.

A claim moves from an authenticated source revision through a proposal and a review decision under a named policy. An accepted claim projects into the policy's output graph only while at least one live acceptance support holds, and a withdrawal ends that support.

```mermaid
flowchart TB
    source["Source revision and passages"] --> propose["Claim proposal (authenticated)"]
    propose --> review["Review decision under a policy"]
    review -->|"accepted"| support["Live acceptance support"]
    review -->|"rejected or needs evidence"| state["Claim state recorded"]
    support --> projected["Projected triple in output graph"]
    withdraw["Withdrawal"] -->|"ends"| support
    support -->|"no live support left"| removed["Projection removed"]
```

#### Managed graphs, holds, and declared settings

Administrators configure six protected graph roles (sources, proposals, review decisions, acceptance supports, identity records, and projections) plus review and matching policies via `PUT /$/evidence/{ds}/settings` or `sparkles::evidence::configure` ([API.md](../API.md#evidence-settings)). Enabled graphs become profile-managed in `managed.json` (dataset reader 6, preserved across backups and clones), rejecting direct SPARQL updates, Graph Store writes, `LOAD`, RDF Patch, and merges with `409 profile-managed-graph` until detached via `/$/evidence/{ds}/detach` (`Store::detach_managed`). Each protection epoch stamps a nonce so detached writes never authenticate, and `POST /$/evidence/{ds}/reauthenticate` (`sparkles::evidence::reauthenticate`) lets administrators vouch for earlier digest-verified records after re-protection.

Operators can declare evidence roles and policies in `serve --settings` with field locks and inspect drift at `GET /$/settings/{ds}/evidence`; typed evidence operations return `409 evidence-settings-drift` until reconciled while keeping recorded protections active. Durable holds keep commits referenced by claim proposals readable across catalog datasets via `/$/evidence/{ds}/holds` or Rust helpers (`acquire_hold`, `holds`, `release_hold`, `reconcile_holds`, and `reconcile_operation_holds_in` for foreign datasets), retaining holds whenever a bounded cleanup check is uncertain or incomplete ([evidence holds API](../API.md#evidence-holds)).

#### Resolution, proposals, reviews, and identity maps

| Operation | Endpoints and behaviour | Reference |
|---|---|---|
| Evidence resolution | `POST /{ds}/claims/resolve` and `Resolution` verify records, passage selectors, and stored facts at exact retained commits under a 64 MiB allowance, returning `evidence-unavailable` identically for missing, unretained, and hidden targets. | [API.md](../API.md#evidence-resolution) |
| Authenticated proposals | `POST /{ds}/claims` and `propose` atomically publish sources, renditions, passages, `json-lexical-utf8:1` references, unasserted RDF 1.2 triple-term claims, links, and assessments with receipts, digests, and idempotency keys. | [API.md](../API.md#evidence-proposals) |
| Reviews and withdrawals | `POST /{ds}/claims/review` and `withdraw` record immutable policy decisions and project accepted triples while live support holds. `POST /$/evidence/{ds}/projections/reconcile` rebuilds invalidated projections. | [API.md](../API.md#evidence-reviews) |
| Identity resolution | Policy reviews update immutable map revisions, project `<member> ev:resolvesTo <representative>` without asserting `owl:sameAs`, refuse separation conflicts, and support reversible splits via `claims/identities` and `identities/rebuild`. | [API.md](../API.md#evidence-identities) |
| Dependent lookups | `POST /{ds}/claims/dependents` (`find_dependents`, `find_dependents_at`) finds caller-visible assessments and proven guarded community reports whose `ev:target` or `prov:used` inputs changed, optionally transitively. | [API.md](../API.md#evidence-dependents) |

Resolution charges 4 KiB per live or cached delta handle alongside size-based charges for historical deltas, private replays, and permission work. Restricted callers read projected triples only when they can read a live support and its evidence chain, and Rust importers can pre-check local digests and selectors with `sparkles_core::evidence::prepare_input`. Python (`Dataset.evidence`), Node.js (`Dataset.evidence`), and JVM (`DatasetGraphSparkles.evidence()`) expose settings, holds, resolution, proposals, reviews, withdrawals, policy claim-state reads, entity resolution, and dependent lookups with typed refusal codes and transaction-owner guards ([integrations guide](../integrations/README.md#shared-cross-binding-capabilities)).

#### Policy-aware recall, Ask, and MCP evidence tools

Passing `reviewPolicy` or `matchingPolicy` to `recall`, `POST /{ds}/recall`, `community_reports`, `POST /{ds}/ask`, or `sparkles ask` (`--review-policy`, `--matching-policy`) requires activated configuration history and read grants on policy graphs. Indexed generations resolve entity claims via the reifier proposition-term index (`reifiers.bin` on compacted generations plus an incremental delta index) without scanning boundary proposal graphs; legacy or unreadable pre-index generations fall back to a 1,000,000-quad bounded scan returning `incomplete-evidence` past that cap until compaction builds the index.

Claim lookups cite live acceptance supports, report claim states (`accepted`, `rejected`, `needs-evidence`, `unreviewed`, `withdrawn`) labelled as source data (`origin=instructions` when typed `mem:Instructions`), and expand seed clusters under the matching map. In local Ask, only the summary step sees claims with `[cN]` citations, which are re-verified before publishing; global Ask and `community_reports` filter by review policy and resolve entities under the matching policy.

MCP exposes six caller-scoped evidence tools. Write tools require `--mcp-allow-update` or `--allow-update`, advertise `idempotentHint: false`, support `dryRun`, `ifHead`, and `idempotencyKey`, and report operation refusals through `isError` and `_meta["io.github.kclejeune.sparkles/error"]`.

| Tool | Operation |
|---|---|
| `propose_claims` | Publish source revisions, renditions, passages, references, claims, links, assessments, and identity proposals in one batch. |
| `review_claims` | Review exact targets under a claim or matching policy, with accepted projections, supersession, and identity map revisions. |
| `withdraw_claims` | Withdraw claim occurrences and end their acceptance supports. |
| `resolve_evidence` | Verify authenticated records and facts at their exact retained origins. |
| `resolve_identities` | Read a matching policy's current representatives, clusters, and decisions. |
| `find_evidence_dependents` | Find assessments and proven guarded community reports that depend on changed records, optionally transitively. |

### Shared entity representation

[A01](../specs/A01-shared-entity-representation/README.md) (`sparkles::shared_entity::profile(1)`) supplies versioned RDF vocabularies, SHACL shapes, matching policies, digest manifests, and eight competency queries separating source revisions, world changes, identity decisions, and mapping migrations while reusing C25 claims and C27 temporal records. Verified fixtures span software, organizations, places, events, and aggregate observations in the [resource package](../../crates/sparkles/resources/entity-representation/v1/README.md) and [fixed corpus](../../testsuite/entity-representation/v1/README.md).

A private [offline replay example](../../crates/sparkles/examples/shared_entity_replay.rs) (tested in [shared_entity_replay.rs](../../crates/sparkles/tests/integration/shared_entity_replay.rs)) resolves entities from local Turtle, N-Triples, TriG, or N-Quads deliveries without network access or database writes, verifying digests and mandatory selectors (`--reference` adds an explicit selector check). Default caps bound runs to 10,000 entities, 20,000 descriptions, 50,000 claims, 20,000 decisions, 50,000 relations, 64 MiB decoded data, 16 MiB per source, and 256 MiB operation memory (capping raw deliveries near 36 MiB under ~7× accounting, overridable with `--limit-entities`, `--limit-descriptions`, `--limit-claims`, `--limit-decisions`, `--limit-relations`, `--limit-decoded`, `--limit-source`, and `--limit-memory`).

```sh
mbx run --locked -p sparkles --example shared_entity_replay -- \
  --view urn:example:a01:A12:pair --scope urn:example:a01:A12 \
  --rdf ttl=testsuite/entity-representation/v1/valid/common.ttl \
  --rdf ttl=testsuite/entity-representation/v1/valid/resolution.ttl \
  --rdf ttl=crates/sparkles/resources/entity-representation/v1/policies/default.ttl \
  --source urn:example:a01:r1=testsuite/entity-representation/v1/raw/r1.json \
  --deadline-ms 10000
```

Review, availability, and scope declarations in this offline tool are simulated, including its `Cargo.lock` v4 adapter (corpus review is roadmap [item 407](../ROADMAP.md)). Managed runtime integration with C25, C27, C26, and F22 remains planned under roadmap [item 396](../ROADMAP.md).

### Community reports (GraphRAG)

GraphRAG partitions a projection into Leiden communities and invokes the `community` model role to generate cited hierarchical summaries ([C22](../specs/C22-graph-rag-community-summaries.md), [USAGE.md](../USAGE.md#community-reports-graphrag), [API.md](../API.md#graphrag)). Reading the reports graph requires grants covering the full build footprint, and reports built under a review policy or support-gated projection require unrestricted read access.

Builds run inside server query and spill budgets, estimate upper-bound token costs for confirmation, enforce per-build and daily budgets, and refresh only changed communities (`refresh.mode: auto`) through an internal F13 accumulator circuit that tracks per-community change counts incrementally with checkpoint recovery. Under `reviewPolicy`, reports read the accepted projection, attach `prov:used` links to claims, decisions, and child reports, and refresh when reviewed evidence or access policies change ([C25](../specs/C25-evidence-and-assessments.md#reports-on-accepted-evidence)).

![The dataset Communities tab drawing a GraphRAG hierarchy as a treemap sized by members and tinted by report status beside the selected community report](../images/communities-map.png)

Global Ask runs map-reduce over reports and falls back to SPARQL for callers without report access. Reports are also exposed through MCP `community_reports`, `recall` with `communities`, memory briefs, `sparkles graphrag`, and the web UI Communities tab.

![The Explore overview drawing seven GraphRAG communities of a freight network as circles sized by their members and coloured by report status, with the head office selected and its report, findings, sub-communities and members beside the picture](../images/explore-communities.png)

### Valid-time profile

Version 1 [valid-time resources](../../crates/sparkles/resources/valid-time/v1/README.md) (`sparkles::valid_time::profile(1)`) provide an RDF vocabulary, SHACL shapes, import normalization rules, and active/overlapping-claim stored-query templates. Intervals are half-open and represent uncertain, unknown, and unbounded endpoints without asserting claims or altering `at` recorded-history reads.

Local availability is server-owned. Authenticated claim proposals stamp each new source revision's `ev:firstAvailableAt` with its non-decreasing branch commit timestamp (clones never precede their source commit), reject caller-supplied availability with `400 invalid-proposal`, and guard evidence graphs against direct writes with `409 profile-managed-graph` ([C27 §4.3](../specs/C27-valid-time-profiles.md#43-local-availability-and-backdating)). Proposals can attach validated `validity` records covered by the claim digest for direct evaluation by stored temporal queries. Runtime projection helpers, event-time UI, and expiry integration remain planned under roadmap [item 341](../ROADMAP.md).

### Durable jobs

Durable jobs store accepted work in the dataset's control keyspace outside the quad indexes ([C26](../specs/C26-durable-jobs-and-delivery.md)). Workers claim runs under a lease tied to the current process epoch, and publication atomically commits quad changes, a source checkpoint, and application events while returning recorded results on retries.

Application events retain their UUID across signed webhook attempts, while the outbox tracks retries, pauses, and dead letters. Recurring jobs trigger registered definitions on intervals or UTC cron schedules, recording each cursor and run together. Rust callers use `Dataset::jobs()` and HTTP callers use `/$/jobs/{ds}` ([API reference](../API.md#durable-jobs)). Backups capture the ledger at the backup commit, restores pause runs, deliveries, and schedules until reviewed by a dataset administrator, and clones copy registered definitions with an empty ledger ([Operations guide](../USAGE.md#running-durable-jobs)).

## Configuration and usage

| Topic | Reference |
|---|---|
| MCP server setup and OAuth 2.1 | [MCP server](../USAGE.md#mcp-server-llm-agents), [Connecting with OAuth](../USAGE.md#connecting-with-oauth), [Tool profiles](../API.md#tool-profiles) |
| Natural-language Ask and history | [Asking with a model](../USAGE.md#asking-questions-with-a-model), [Natural-language questions](../API.md#natural-language-questions), [Asking in the server](../API.md#asking-in-the-server), [Ask history](../API.md#ask-history) |
| Agent memory and maintenance | [Agent memory](../USAGE.md#agent-memory), [Maintaining memory](../USAGE.md#maintaining-agent-memory), [Memory writes](../API.md#memory-writes) |
| Document ingestion and review inbox | [Ingesting and reviewing](../USAGE.md#ingesting-documents-and-reviewing-memory), [Server ingestion](../USAGE.md#ingesting-documents-in-the-server), [Ingestion API](../API.md#ingestion) |
| Evidence profile, GraphRAG, and durable jobs | [Evidence settings](../API.md#evidence-settings), [Evidence resources](../../crates/sparkles/resources/evidence/v1/README.md), [GraphRAG](../USAGE.md#community-reports-graphrag), [Durable jobs](../API.md#durable-jobs) |

## Known gaps

Each limit below cites the [central roadmap](../ROADMAP.md) item tracking it.

### AI and agents

| Area | Current limitation | Roadmap |
|---|---|---|
| Ask evaluation and latency | Contextual namesake resolution, LC-QuAD 2.0, local models, Anthropic cache-hit rates, ~0.5 s cold schema builds, and ChatGPT-subscription model access remain open. | [Items 6, 263, 344, 503, 914](../ROADMAP.md) |
| Ask UI and context chips | Context chips pass `(about <IRI>)` without seeding linking or predicate sampling. Stored Ask answers on pinned or updated states require unrestricted access on reopen. | [Items 717, 718](../ROADMAP.md) |
| Search deadlines and MCP OAuth | Embedded-text searches use provider timeouts rather than caller deadlines, and `reasoning: false` filters after top-50 retrieval. MCP admin refusals return tool errors instead of OAuth scope challenges. | [Items 270, 1030, 1031](../ROADMAP.md) |
| Memory and document ingestion | Memory import skips Cursor SQLite and Copilot Chat stores. Images and audio are unsupported, scanned PDFs need external OCR, Office runs outside the query pool, spreadsheet IRI drafting matches exact or folded labels only, and C33 platform extensions remain open. | [Items 15, 462](../ROADMAP.md) |
| Evidence, A01, and GraphRAG | Guarded Dataset controlled preparation, foreign-hold release and reconciliation, claims-ingestion refusal coverage, managed A01 integration, valid-time projections and UI, maintained analyses, per-audience GraphRAG configs, budget-delayed `stale` marks, and broader global-question benchmarks remain open. | [Items 100, 260–262, 340, 341, 395, 396, 781, 809, 1315, 1316](../ROADMAP.md) |
| Durable jobs | Operators register `quads` and built-in `classify` jobs while Git sync submits durable imports. Analysis and batch publication, binding, MCP, and UI job handles, queue controls, current-grant checks, terminal retention, and re-keyed clones remain open ([C26 outcome](../specs/C26-durable-jobs-and-delivery.md#outcome)). | [Items 899–903, 934, 936](../ROADMAP.md) |

On 150 held-out QALD-9-plus questions under projected-column scoring, Opus 5.5 answers 114 ($0.060/question), GPT-6.1 Terra 111, GPT-6.1 Sol 109, Haiku 5.5 102, and GPT-6 Luna 101 ($0.0019/question), while Sonnet 5.5 answered 106 ($0.029/question) on the earlier build ([cheapest models](../benchmarks/natural-language/RESULTS.md#ask-on-the-cheapest-models), [providers](../benchmarks/natural-language/RESULTS.md#ask-across-providers)). The `openai` Ask preset defaults to GPT-6 Luna and `anthropic` defaults to Sonnet, while GPT-6.1 Terra favors accuracy over cost; roughly half of remaining errors stem from missing gold resources in prompts and most others from query shape. Workbook `confirmTokens` estimates also omit extra sheets.

## Roadmap

Core design specifications for this area are [A01](../specs/A01-shared-entity-representation/README.md), [C17](../specs/C17-agent-memory.md), [C18](../specs/C18-natural-language-questions-and-ingest/README.md), [C22](../specs/C22-graph-rag-community-summaries.md), [C22b](../specs/C22b-report-configurations.md), [C25](../specs/C25-evidence-and-assessments.md), [C26](../specs/C26-durable-jobs-and-delivery.md), [C27](../specs/C27-valid-time-profiles.md), [C28](../specs/C28-chatgpt-model-access.md), and [F22](../specs/F22-analysis-lifecycle.md). Ask benchmarks live in [docs/benchmarks/natural-language/RESULTS.md](../benchmarks/natural-language/RESULTS.md).

The central [roadmap](../ROADMAP.md) owns priorities and dependencies, and its [completion paths](../ROADMAP.md#completion-paths-for-partially-complete-specs) cover items 6, 15, 81, 100, 260–263, 270, 340, 341, 344, 395, 396, 407, 462, 503, 717, 718, 781, 809, 899–903, 914, 934, 936, 1030, 1031, 1315, and 1316.
