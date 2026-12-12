---
description: Document ingestion for Markdown, HTML, PDF and Office files, Leiden GraphRAG community reports with global and local Ask, evidence and valid-time profiles, shared entity representation, and durable jobs.
---

# Document ingestion, GraphRAG, and evidence

Sparkles converts documents into span-verified RDF facts and claim proposals, builds hierarchical Leiden GraphRAG community reports for global and local Ask, and provides versioned evidence, valid-time, entity-representation, and durable-job primitives. See the [AI and agents guide](README.md) for MCP, Ask, and agent memory, and the [capability matrix](../CAPABILITIES.md#capability-status) for delivery status.

## Document ingestion

Agents register source text via `register_source`, read passages via `read_chunks`, and assert span-verified facts via `assert_facts`, with `retractStale` handling revisions ([USAGE.md](../USAGE.md#ingesting-documents-and-reviewing-memory)). `GET /$/memory/{ds}/inbox` lists unreviewed facts and review branches for `promote`, `reject`, `relink`, and `edit` ([API.md](../API.md#review-inbox)).

### Server-side extraction and redaction

`POST /$/ingest/{ds}` and `sparkles ingest` convert Markdown, HTML, plain text, PDF (`pdf` and `pdf-ocr` default features; scanned pages require operator-supplied OCR models and native libraries), Word, PowerPoint, and OpenDocument (`office` default feature) to Markdown, running Linux conversions in an address-space-limited child process.

Converted text and table samples pass `memory.redaction` (regex patterns, optional high-entropy and personal-data detectors, `allow` lists, and exact secret matching) under `redaction.serverIngest` (`redact` default, `refuse`, or `off`) before chunking, storage, or model calls. The `extract` model role extracts facts, verifies quote spans, links entities, and writes to a review branch in `preview` or `auto` mode ([USAGE.md](../USAGE.md#ingesting-documents-in-the-server), [API.md](../API.md#ingestion)). Spreadsheets (CSV, TSV, Excel, OpenDocument) generate per-sheet CSVW mapping drafts for `sparkles csv`. `scripts/eval-ingest` and `scripts/eval-text2kg` measure ingestion quality.

### Claim-proposal ingestion

Setting `mode: "claims"` registers the source and chunks and publishes extracted facts as authenticated claim proposals in one commit under enabled evidence settings. It requires `keepText`, caps batches at 1,000 claims, returns `already-proposed` on identical repeats without calling a model, and links changed sources to prior `ev:SourceRevision` records with `prov:wasRevisionOf` ([C25](../specs/C25-evidence-and-assessments.md#ingestion-into-claim-proposals)).

## Community reports (GraphRAG)

GraphRAG partitions a projection into Leiden communities and invokes the `community` model role to generate cited hierarchical summaries ([C22](../specs/C22-graph-rag-community-summaries.md), [USAGE.md](../USAGE.md#community-reports-graphrag), [API.md](../API.md#graphrag)). Reading the reports graph requires grants covering the full build footprint, and policy-scoped reports require unrestricted read access.

Builds run within query, spill, and per-build/daily token budgets and refresh only changed communities (`refresh.mode: auto`) through an internal F13 accumulator circuit. Under `reviewPolicy`, reports read the accepted projection, attach `prov:used` links to claims, decisions, and child reports, and refresh when reviewed evidence or access policies change ([C25](../specs/C25-evidence-and-assessments.md#reports-on-accepted-evidence)).

![The dataset Communities tab drawing a GraphRAG hierarchy as a treemap sized by members and tinted by report status beside the selected community report](../images/communities-map.png)

Global Ask runs map-reduce over community reports for corpus-wide questions and falls back to local SPARQL Ask when callers lack report access. Local Ask grounds entity questions in SPARQL and optionally adds community context. Reports also surface through MCP `community_reports`, `recall` with `communities`, memory briefs, `sparkles graphrag`, and the UI Communities tab.

![The Explore overview drawing seven GraphRAG communities of a freight network as circles sized by their members and coloured by report status, with the head office selected and its report, findings, sub-communities and members beside the picture](../images/explore-communities.png)

## Evidence profile

Version 1 [evidence resources](../../crates/sparkles/resources/evidence/v1/README.md) (`sparkles::evidence::profile(1)`) ship the RDF vocabulary, SHACL shapes, competency queries, and read-only views over memory records.

A claim moves from an authenticated source revision through a proposal and a policy review decision. An accepted claim projects into the policy's output graph only while at least one live acceptance support holds, and withdrawal ends that support.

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

### Managed graphs, holds, and operations

Administrators configure six protected graph roles (sources, proposals, decisions, supports, identities, projections) and policies via `PUT /$/evidence/{ds}/settings` or `serve --settings` locks ([API.md](../API.md#evidence-settings)). Enabled graphs become profile-managed in `managed.json`, rejecting direct writes with `409 profile-managed-graph` until detached (re-protection stamps an epoch nonce; `/$/evidence/{ds}/reauthenticate` vouches for prior digest-verified records). Durable holds keep referenced commits readable across catalog datasets ([API.md](../API.md#evidence-holds)).

| Operation | Endpoints and behaviour | Reference |
|---|---|---|
| Resolution and proposals | `POST /{ds}/claims/resolve` verifies records and selectors at exact commits under a 64 MiB allowance; `POST /{ds}/claims` atomically publishes sources, passages, unasserted RDF 1.2 triple-term claims, and assessments with idempotency keys. | [API.md](../API.md#evidence-proposals) |
| Reviews, identities, and dependents | `claims/review`, `withdraw`, and `projections/reconcile` manage policy projections; `claims/identities` maintains immutable `ev:resolvesTo` maps without `owl:sameAs`; `claims/dependents` finds affected assessments and guarded community reports. | [API.md](../API.md#evidence-reviews) |

Python, Node.js, and JVM expose `.evidence` handles with typed refusal codes ([integrations guide](../integrations/README.md#shared-cross-binding-capabilities)). Passing `reviewPolicy` or `matchingPolicy` to `recall`, `community_reports`, or Ask resolves claims via `reifiers.bin` (with verified `[cN]` citations in local Ask). MCP exposes six caller-scoped evidence tools: `propose_claims`, `review_claims`, `withdraw_claims`, `resolve_evidence`, `resolve_identities`, and `find_evidence_dependents`.

## Valid-time profile

Version 1 [valid-time resources](../../crates/sparkles/resources/valid-time/v1/README.md) (`sparkles::valid_time::profile(1)`) provide an RDF vocabulary, SHACL shapes, normalization rules, and active/overlapping-claim temporal query templates over half-open intervals without altering `at` recorded-history reads. Claim proposals stamp server-owned `ev:firstAvailableAt` from the non-decreasing branch commit timestamp, reject caller-supplied availability (`400 invalid-proposal`), and attach validated `validity` records ([C27 §4.3](../specs/C27-valid-time-profiles.md#43-local-availability-and-backdating)).

## Shared entity representation

[A01](../specs/A01-shared-entity-representation/README.md) (`sparkles::shared_entity::profile(1)`) provides versioned RDF vocabularies, SHACL shapes, matching policies, and eight competency queries across the [resource package](../../crates/sparkles/resources/entity-representation/v1/README.md) and [fixed corpus](../../testsuite/entity-representation/v1/README.md). An offline [replay example](../../crates/sparkles/examples/shared_entity_replay.rs) resolves entities from local RDF deliveries without network or database writes, verifying digests and selectors under configurable caps (256 MiB default memory) with simulated review and availability declarations.

## Durable jobs

Durable jobs store accepted work in the dataset's control keyspace outside the quad indexes ([C26](../specs/C26-durable-jobs-and-delivery.md)). Workers claim runs under process-epoch leases, publishing quad changes, source checkpoints, and signed webhook outbox events atomically, with recurring interval or UTC cron schedules via `Dataset::jobs()` and `/$/jobs/{ds}` ([API.md](../API.md#durable-jobs), [USAGE.md](../USAGE.md#running-durable-jobs)). Restores pause runs, deliveries, and schedules until administrator review, and clones copy definitions with an empty ledger.

## Configuration and usage

Ingestion and GraphRAG guides live in [USAGE.md](../USAGE.md#ingesting-documents-in-the-server) and [USAGE.md](../USAGE.md#community-reports-graphrag). HTTP endpoints for ingestion, review inboxes, GraphRAG, evidence, and durable jobs live in [API.md](../API.md#ingestion) and [API.md](../API.md#evidence-settings).

## Known gaps

| Area | Current limitation | Roadmap |
|---|---|---|
| Document ingestion | Images and audio are unsupported, scanned PDFs need external OCR, Office runs outside the query pool, spreadsheet IRI drafting matches exact/folded labels only, and workbook `confirmTokens` omits extra sheets. | [Item 15](../ROADMAP-DETAILS.md#tier-2-high-impact-features-and-the-scale-foundation) |
| Evidence, A01, and valid time | Guarded `Dataset` controlled preparation, foreign-hold release/reconciliation, claims-ingestion refusal coverage, managed A01 integration, corpus review, and valid-time projections/UI remain open. | [Items 340, 341, 395, 396, 407, 1315, 1316](../ROADMAP-DETAILS.md#contents) |
| GraphRAG | Maintained analyses, per-audience report configurations, budget-delayed `stale` marks, and broader global-question benchmarks remain open. | [Items 100, 260–262, 781, 809](../ROADMAP-DETAILS.md#contents) |
| Durable jobs | Operators register `quads` and `classify` jobs while Git sync submits imports; analysis/batch publication, binding/MCP/UI handles, queue controls, current-grant checks, terminal retention, and re-keyed clones remain open. | [Items 899–903, 934, 936](../ROADMAP-DETAILS.md#tier-1-now) |

## Roadmap

Core design specs are [A01](../specs/A01-shared-entity-representation/README.md), [C18](../specs/C18-natural-language-questions-and-ingest/README.md), [C22](../specs/C22-graph-rag-community-summaries.md), [C22b](../specs/C22b-report-configurations.md), [C25](../specs/C25-evidence-and-assessments.md), [C26](../specs/C26-durable-jobs-and-delivery.md), [C27](../specs/C27-valid-time-profiles.md), and [F22](../specs/F22-analysis-lifecycle.md), prioritized in the [central roadmap](../ROADMAP.md#completion-paths-for-partially-complete-specs).
