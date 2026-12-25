# C33: Agent platform controls

> **Status:** implemented in part. Tool profiles, the `ask` MCP tool, the `sparql_update` approval queue, branch handoff between principals, MCP data-change resources, templates, composite tools, Python and Node memory handles and deterministic Demo 2.1 replay are built.
>
> **Roadmap:** [item 462](../../ROADMAP-DETAILS.md#workstreams) holds this work. Each candidate phase below gets
> its own numbered roadmap item when it is ready to start, and the items already numbered
> are named in their phase.

The design covers MCP tool profiles, shape templates, an approval queue for agent updates, data-change resources, composite tools, branch handoff, framework adapters, in-process memory APIs and A2A skills.

## Problem and goal

The MCP server exposes about 34 tools from one schema to every session, which costs
tokens and confuses small models. Only `assert_facts` has a review path, and agents poll
for changes. Agent frameworks that do not speak MCP reach the memory tools only through
the generic HTTP routes, such as `POST /{ds}/recall` and `POST /{ds}/facts`, because no
adapter fits them into those frameworks' abstractions.

The goal is a set of controls and adapters that let agents use Sparkles safely and
cheaply from the hosts and frameworks they run in.

## Scope

The controls govern which tools a session sees, which updates need review and how work
passes between principals. The adapters expose the same operations to Python and
JavaScript agent frameworks, the bindings and A2A. Tools that extend the MCP server
directly are follow-ups of [C11](../C11-mcp-server.md#outcome), memory operations are
follow-ups of [C17](../C17-agent-memory.md#outcome), and Ask operations are follow-ups of
[C18](../C18-natural-language-questions-and-ingest/README.md).

The cheap tools come first. These are the `ask` tool, item 488, tool profiles, item 489,
and a hybrid search tool that embeds query text, item 490.

## Candidate phases

**MCP tool profiles.** Add `--mcp-tools` and `--mcp-profile` subsets such as explore, memory and admin. About 34 tools from an 80 KB schema source cost tokens every session and confuse small models. Roadmap item 489 built this phase, as the [Outcome](#outcome) describes.

**Shape template tool.** Return a JSON schema and example for `assert_facts` from a class's SHACL shapes. Well-formed writes become the default instead of a refusal loop. It depends on item 21.

**Approval queue for sparql_update.** Redirect general agent updates to a review branch by policy, as `assert_facts` does under conversationFacts review. Only `assert_facts` has a human-in-the-loop path. It depends on item 435.

**MCP data-change resources.** Publish a resource per query, graph or entity with resources/updated on change. Agents poll /changes. Webhooks on matched data changes are already planned as C23 trigger actions under item 36, so only the MCP side is new. It depends on items 36, 339 and 424.

**LangChain and LlamaIndex adapters.** Ship GraphStore, PropertyGraphStore, retriever and chat-memory classes for Python frameworks. Most agent builders start in these frameworks, and MCP alone does not plug into their abstractions. It depends on item 58.

**Composite agent tools.** Add `impact_analysis`, recommend and `explain_path` tools composed from algorithm, path and vector calls. Agents compose poorly over raw SPARQL plus algorithm calls.

**Branch handoff between principals.** Share a scratch branch with another agent for review. Supervisor and worker setups pass work on branches. It depends on item 435.

**JavaScript agent adapters.** Ship Vercel AI SDK tools and LangChain.js over the HTTP API. It covers the TypeScript agent ecosystem. It depends on item 58.

**In-process memory APIs in the bindings.** Expose recall, link and assert in the Python, Node and JVM bindings. Embedded agents get memory without a server. It depends on item 58.

**Thin framework adapters for CrewAI, Haystack and DSPy.** Wrap the Python adapters for these frameworks. They are thin once the Python adapters exist. It depends on item 58.

**A2A agent card and task endpoint.** Expose Ask, ingestion and GraphRAG as A2A skills. Other agents could delegate graph tasks. It depends on item 339.

## Dependencies

* Items 81, 341, 396 and 435 supply evidence, valid time, entities and scratch-branch
  limits that the approval queue and handoff use.
* Item 339 supplies durable jobs and the outbox, which data-change resources and other
  triggers wait for.
* Item 58 supplies published packages for the framework adapters.

## Acceptance gates

* Every tool keeps the caller's grants, budgets and disclosure guards, and a profile only
  narrows the tools a session sees.
* An update redirected to review commits nothing to its target branch until a person
  accepts it.

## Non-goals

* Generative models inside the server, which F12 keeps out of scope.

## Design constraints

Agent-facing writes keep provenance, review and supersession as C17 defines
them.

## Provenance

This design derives from Sparkles' existing specs and code. Its phases also draw on the published papers, standards and public documentation of these sources: GitHub MCP toolsets, Neo4j data-modeling MCP, SHACL forms, Stardog and GraphDB governed writes, Neo4j CDC, Zep events, Neo4j, GraphDB and Stardog integrations, Multi-agent frameworks, Vercel AI SDK, Cognee, Mem0 embedded and Google A2A. No code from another project is copied.

## Outcome

### MCP tool profiles (item 489, 2026-11-15)

The first phase is built. `sparkles mcp --profile NAME` and `--tools a,b`, and
`serve --mcp-profile` and `--mcp-tools`, narrow the tools a session sees. `sparkles mcp`
also accepts the `--mcp-` spellings.

* The profiles are defined once, in `crates/sparkles-mcp/src/mcp/profiles.rs`. They are
  `all`, the default, `explore` for discovery, querying and search, `memory` for the
  agent-memory tools, and `admin` for updates, branches, validation and reviews. A unit
  test fails when a tool of the build belongs to no profile.
* Several profiles and tool names give the union of their tools. An unknown profile or
  tool stops the command with the list of valid names.
* A profile only narrows the set. The write switches, the read-only server,
  `--disable-tool`, the caller's grants and each tool's own conditions still decide what a
  caller sees, which meets the first acceptance gate. Stored-query tools follow
  `--no-stored-queries` and are not part of a profile.
* The HTTP routes of the memory tools, such as `POST /{ds}/check` and `/{ds}/recall`,
  ignore the selection, as they ignore `--mcp-disable-tool`. `sparkles mcp --url` refuses
  the flags, because the bridged server's own selection applies.
* The `initialize` and `server/discover` results carry the experimental capability
  `io.sparkles/toolSet` with the profiles and the tools the server offers.
* Tests cover the stdio command, the HTTP endpoint's flags, the capability, a tool
  outside the set and the refusals.

### `ask` MCP tool (item 488, 2026-11-26)

The `ask` tool exposes the server's checked, self-repairing question-to-SPARQL pipeline
over MCP within the `explore` profile, dynamically listed when models are configured and
a visible dataset enables asking. It enforces caller grants, graph visibility, branch
isolation, MCP deadlines and cancellation, Ask token budgets, and `serverModels`-gated
provider and model overrides. [C18 Outcome](../C18-natural-language-questions-and-ingest/OUTCOME.md#an-ask-mcp-tool-item-488)
records the implementation and offline test coverage.

### Approval queue, branch handoff, MCP data-change resources and Demo 2.1 live integration (item 462, 2026-12-02)

Three platform-control phases and live cross-surface integration for Demo 2.1 (Agent Memory & Reviewed Ontology Evolution) are built, with templates, composite tools and embedded memory covered in the next phase.

* **Approval queue for `sparql_update`.** `memory.json` adds per-agent `sparqlUpdates` (`"immediate"` or `"review"`, stamped lazily as `memory.json` format 5 only when an agent enables `"review"`). Under `"review"`, MCP `sparql_update` writes (SPARQL Update or RDF Patch) on `main` validate arguments, cancellation, SPARQL/RDF Patch syntax, and queue-branch grants before redirecting to a `Scratch.reviewQueue`-bound review branch (`proposals.{agent}.updates` for user-matched policies, or `proposals.{role}.{principal}-{hash}.updates` with a stable full-principal-ID hash suffix for role-matched policies). Verified queue UUIDs are carried into branch resolution and `before_publish` hooks across both `sparql_update` and `assert_facts`, failed first submissions clean up newly created empty branches atomically under the queue writer lock (`delete_empty_branch_with_id`), first dry runs preview against `main`'s snapshot under the eventual review branch's access view without creating a branch or touching the inbox, occupied non-queue branches are refused, unreadable policy files fail closed, and publication to `main` across MCP `merge_branch` and HTTP merge or cherry-pick routes propagates source lookup failures, binds the live source UUID and name, and rechecks reviewer eligibility right before publication and dry-run previews.
* **Branch handoff between principals.** `Scratch` gains `sharedWith` (at most 16 canonical `Principal::id` strings, trimmed, deduplicated, sorted, and bounded to 200 UTF-8 bytes with no C0/C1 control characters or leading/trailing whitespace in `<identity>`) and `reviewQueue`, stamped lazily as `branches.json` format 7 when either field is present, and cleared when a branch is retired under reparenting deletion. The `handoff_branch` MCP tool (in the `admin` profile) and `PATCH /$/branches/{ds}/{name}` authorize creator or branch-admin callers against the live branch UUID under the scratch-marks lock, update recipients, note, or `keep` without combining `sharedWith` with `scratch: false`, and reject replacement races. Recipients with read access to any branch of the dataset list, read, and watch `sparkles://{ds}/branches` (`handedOff: true`) even without `create_branch` access. Merges enforce both source-branch read visibility (`MergeOptions::source_graphs`, preflighted across the full replay range before mutation, with excluded inference counts suppressed for restricted callers) and target write grants over every transferred change, bind the authorized source UUID and live name, and serialize `before_publish` and commit publication against concurrent handoff revocations, renames, and deletions via `BranchSet::metadata_publish_gate` on both commits and dry-run previews.
* **MCP data-change resources.** Resource URI templates `sparkles://{dataset}/graphs/{graph}`, `sparkles://{dataset}/entities/{iri}`, and `sparkles://{dataset}/queries/{query}/results` support `resources/read`, aligned URI template completion (with `"default"` and percent-encoded named graph IRIs for `{graph}`, free-text percent-encoded IRIs for `{iri}`, and deterministic parameterless read-only queries excluding volatile functions, `SERVICE`, `REDUCED`, `GROUP_CONCAT`, `FOLD`, and `LIMIT`/`OFFSET` slices for `{query}/results`), and bounded, deduplicated `subscriptions/listen` (`MAX_WATCH_URIS = 64`, `MAX_WATCH_URI_LEN = 2048`) initialized and polled under MCP concurrency slots with propagated deadlines and cancellation across head reads, branch/tool/resource discovery, controlled diffs, and streaming scans. Graph and entity reads apply the caller's graph view across default and visible named graphs, omit the unfiltered `commit` sequence for restricted callers, and return `exists: false` for hidden-only entities identically to absent IRIs. Stored-query result resources bind their checked read-only definition directly, apply dataset query defaults and configured reasoning (including materialized inference overlays and demand derivation), enforce out-of-band JSON format control and pre-render omission of `commit`, `atCommit`, and `elapsedMs` so restricted responses are byte-identical across hidden-only commits (even when a stored query defines an optional `format` parameter), and compute untruncated streaming fingerprints pinned to the cursor's exact commit on history loss while preserving the last good state across transient comparison or evaluation failures.
* **Demo 2.1 live cross-surface integration.** End-to-end server tests in `crates/sparkles-mcp/src/router_tests/mcp/demo21.rs` exercise the checked-in `testsuite/memory/agent-memory/` pack across live HTTP, MCP, and Basic Auth. The fixture harness scripts (`walkthrough.sh`, `python_walkthrough.py`, and `ts_walkthrough.mjs`) support `--live` execution against a disposable dataset provisioned via `--create-dataset` or explicitly confirmed with `--allow-mutate` (refusing without either flag immediately with exit code 2), and `walkthrough.sh --live` verifies the target dataset is empty (`head == 0`) before writing evidence settings.
* **Concurrent branch-creation fix.** `Store::create_branch_checked` holds `BranchSet::opening` across table registration, branch-directory creation, and `branches.json` publication, and holds `BranchSet::table` across `write_table` so concurrent metadata writes (such as handoffs or revocations) cannot be overwritten on disk by a stale creation snapshot.

The other phases are not built, and [item 462](../../ROADMAP-DETAILS.md#workstreams) tracks them. A
pre-release deterministic fixture pack and offline contract harness for Agent Memory and
Reviewed Ontology Evolution lives under
[testsuite/memory/agent-memory](../../../testsuite/memory/agent-memory/README.md) to fix shared IDs, error
codes, replay semantics, competency queries and ontology-migration expectations ahead of
cross-surface integration.

### MCP transport, setup diagnostics and bounded previews

MCP stdio and Streamable HTTP transports bound frame intake and in-flight calls, drain
pending replies within a deadline on EOF, account for pending writes when error intake
stops, and report unknown outcomes by request ID (`49661ce53`, `e5476ac79`, `6c93172da`).
Local memory setup diagnoses absent, unreadable and invalid settings distinctly, checks
named and project-scoped MCP database owners, and exposes caller-specific limits
(`0d1d9a0bd`, `8fe5629ea`, `e21e1ffb8`, `7dbc9a7f3`). `SELECT` previews default to
bounded pages with cursors pinned to ordered snapshot reads (`29b1875fc`, `8fe5629ea`).

### Agent platform core (item 462, 2026-12-20)

The SHACL build offers `shape_template` in the memory profile. The catalog
reads a visible shapes graph or the dataset guard. The class form returns a
JSON Schema and an example. The application form checks supplied RDF terms
against direct property constraints and prepares a dry run for `assert_facts`.
The normal assertion path retains responsibility for write permission,
provenance, full guard validation and approval. Catalog discovery skips
property expansion. The selected class's paths and constraints are read
under the caller's cancellation, deadline and memory allowance. Optional
properties without a valid ground example are omitted.

The transfer checks apply both to a queue's recorded owner on any target
and to a reviewed principal publishing an intermediate branch to `main`.
HTTP and MCP repeat the checks immediately before publication.

The explore profile adds `impact_analysis`, `recommend` and `explain_path`.
The component reads share a snapshot, grant, cancellation flag, deadline and
result budget. Query authorization precedes history resolution, in these composites
and in the standalone read tools (item 1759), so a caller without the `query` endpoint
gets `forbidden` whether or not the state it names exists. A path
visit limit marks just that component and preserves completed results with
`status` set to `partial`. Recommendations use stored vectors and retain
full identifiers when searching for connections. The
[agent memory guide](../../ai/README.md#agent-memory) maps the CLI, Python,
Node and HTTP operations. Python and Node use the existing dataset handle,
including its transaction and close checks.

The [shared request fixture](../../../testsuite/memory/demo21-core.json)
replays entity resolution, a template, preview, retry and cited recall.
Authenticated tests also exercise hidden data, queue handoff and approval,
discarded scratch changes and historical reads. The release replay covers 200
episodes across 12 releases, 30 property additions, 20 corrections and a
withdrawal. It uses no model provider. Framework adapters and A2A skills belong
to item 468. The JVM binding is outside this core phase.

### Stored updates in the approval queue (item 1331, 2026-12-25)

The `sparqlUpdates` policy now covers stored updates that MCP offers as tools. Both paths
resolve the queue through `Tools::open_queue`, so a stored update shares the branch
checks, the first preview against `main`, the publication hook and the cleanup of an
empty branch with `sparql_update`.
