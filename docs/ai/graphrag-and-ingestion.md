---
description: Document ingestion for Markdown, HTML, PDF and Office files, Leiden GraphRAG community reports with global and local Ask, evidence and valid-time profiles, shared entity representation, and durable jobs.
---

# Document ingestion, GraphRAG, and evidence

Sparkles extracts span-verified claims from documents, governs them under evidence policies, and summarizes Leiden communities for [Ask](README.md#questions-in-plain-language).

## Document ingestion

Agents register text (`register_source`), read passages (`read_chunks`), and assert span-verified facts (`assert_facts`, `retractStale` on revisions; [USAGE.md](../USAGE.md#ingesting-documents-and-reviewing-memory)). `GET /$/memory/{ds}/inbox` lists unreviewed facts and branches for `promote`, `reject`, `relink`, and `edit` ([API.md](../API.md#review-inbox)).

### Server-side extraction and redaction

`POST /$/ingest/{ds}` and `sparkles ingest` convert Markdown, HTML, text, PDF (default `pdf`/`pdf-ocr`; scanned pages need operator OCR models/libs), Word, PowerPoint, and OpenDocument (default `office`) to Markdown in an address-space-limited Linux child process.

Samples pass `memory.redaction` (regexes, optional entropy/PII detectors, `allow` lists, exact secrets) under `redaction.serverIngest` (`redact` default, `refuse`, `off`) before storage or model calls. The `extract` role verifies quotes, links entities, and writes a review branch in `preview` or `auto` mode ([USAGE.md](../USAGE.md#ingesting-documents-in-the-server), [API.md](../API.md#ingestion)). Spreadsheets (CSV, TSV, Excel, OpenDocument) produce per-sheet CSVW drafts for `sparkles csv`.

### Claim-proposal ingestion

With evidence enabled, `mode: "claims"` ([spec](../specs/C25-evidence-and-assessments.md#ingestion-into-claim-proposals)) commits sources, chunks, and authenticated proposals atomically. Requires `keepText`, caps at 1,000 claims, returns `already-proposed` on repeats without calling a model, and links revisions via `prov:wasRevisionOf`.

## Community reports (GraphRAG)

Sparkles clusters a projection with Leiden and runs the `community` role to generate cited hierarchical summaries ([spec](../specs/C22-graph-rag-community-summaries.md), [USAGE.md](../USAGE.md#community-reports-graphrag), [API.md](../API.md#graphrag)). Reading reports requires grants covering the build footprint; policy-scoped reports require unrestricted read access.

Builds honor query, spill, daily, and per-build token budgets; `refresh.mode: auto` updates changed communities only. Under `reviewPolicy`, reports read the accepted projection, attach `prov:used` links to claims/decisions/child reports, and refresh on evidence or policy changes ([spec](../specs/C25-evidence-and-assessments.md#reports-on-accepted-evidence)).

![Communities tab treemap sized by members and coloured by report status](../images/communities-map.png)

Global Ask runs map-reduce over reports (falling back to local SPARQL Ask without report access); local Ask grounds in SPARQL with optional community context. Reports also surface in MCP `community_reports`, `recall` (`communities`), memory briefs, `sparkles graphrag`, and UI Communities.

![Explore overview showing seven GraphRAG communities with the selected report](../images/explore-communities.png)

## Evidence profile

Version 1 [evidence resources](../../crates/sparkles/resources/evidence/v1/README.md) (`sparkles::evidence::profile(1)`) bundle the vocabulary, SHACL shapes, competency queries, and read-only views for policy-governed projection.

```mermaid
flowchart TB
    source["Source revision and passages"] --> propose["Authenticated proposal"]
    propose --> review["Policy decision"]
    review -->|"accepted"| support["Live support"]
    review -->|"rejected / needs evidence"| state["Recorded state"]
    support --> projected["Projected triple"]
    withdraw["Withdrawal"] -->|"ends"| support
    support -->|"no support left"| removed["Removed"]
```

### Managed graphs, holds, and operations

Admins configure 6 graph roles (sources, proposals, decisions, supports, identities, projections) and policies via `PUT /$/evidence/{ds}/settings` or `serve --settings` ([API.md](../API.md#evidence-settings)). Enabled graphs lock in `managed.json` (`409 profile-managed-graph` on direct writes; re-protection stamps an epoch nonce; `/$/evidence/{ds}/reauthenticate` vouches for digest-verified records). Durable holds keep referenced commits across catalog datasets ([API.md](../API.md#evidence-holds)).

- `POST /{ds}/claims/resolve` verifies records and selectors at exact commits up to a 64 MiB cap, and `POST /{ds}/claims` atomically publishes sources, passages, RDF 1.2 triple-term claims, and assessments with idempotency keys ([API.md](../API.md#evidence-proposals)).
- `claims/review`, `withdraw`, and `projections/reconcile` manage projections, `claims/identities` maintains immutable `ev:resolvesTo` maps without `owl:sameAs`, and `claims/dependents` finds affected assessments and reports ([API.md](../API.md#evidence-reviews)).

Python, Node.js, and JVM expose `.evidence` handles with typed refusal codes ([integrations](../integrations/README.md#shared-cross-binding-capabilities)). `reviewPolicy`/`matchingPolicy` in `recall`, `community_reports`, or Ask resolves via `reifiers.bin` (`[cN]` citations in local Ask). MCP checks grants for `propose_claims`, `review_claims`, `withdraw_claims`, `resolve_evidence`, `resolve_identities`, and `find_evidence_dependents`.

## Valid-time profile

Version 1 [valid-time resources](../../crates/sparkles/resources/valid-time/v1/README.md) (`sparkles::valid_time::profile(1)`) ship vocabulary, SHACL shapes, normalization rules, and half-open temporal queries without altering `at` history reads. Proposals stamp server-owned `ev:firstAvailableAt`, reject caller availability (`400 invalid-proposal`), and attach validated `validity` records ([spec](../specs/C27-valid-time-profiles.md#43-local-availability-and-backdating)).

## Shared entity representation

The [shared entity profile](../specs/A01-shared-entity-representation/README.md) (`sparkles::shared_entity::profile(1)`) includes vocabularies, SHACL shapes, matching policies, and 8 competency queries ([resources](../../crates/sparkles/resources/entity-representation/v1/README.md), [corpus](../../testsuite/entity-representation/v1/README.md)). An offline [replay example](../../crates/sparkles/examples/shared_entity_replay.rs) resolves local RDF deliveries without network/store writes, verifying digests and selectors (256 MiB default cap).

## Durable jobs

Durable jobs store accepted work in the control keyspace outside quad indexes ([spec](../specs/C26-durable-jobs-and-delivery.md)). Workers claim runs under process-epoch leases, committing quads, checkpoints, and signed webhook outbox events atomically on interval or UTC cron schedules (`Dataset::jobs()`, `/$/jobs/{ds}`; [API.md](../API.md#durable-jobs), [USAGE.md](../USAGE.md#running-durable-jobs)). Restores pause runs/schedules until review; clones copy definitions with an empty ledger.

## Configuration and usage

See [server ingestion](../USAGE.md#ingesting-documents-in-the-server), [community reports](../USAGE.md#community-reports-graphrag), [ingestion API](../API.md#ingestion), and [evidence settings](../API.md#evidence-settings).

## Known gaps

- Ingestion does not process images or audio, scanned PDFs require external OCR, and office conversion runs outside the query pool. Spreadsheet IRI suggestions require exact or folded labels, and `confirmTokens` skips extra sheets.
- Cross-dataset evidence holds can outlive deleted origins, and projection reconciliation runs on proposals only ([read preparation limits](../server/README.md#read-view-preparation-limits)). Offline shared-entity replay does not publish results, and the valid-time profile lacks automatic projections and a dedicated UI.
- Daily token caps can delay GraphRAG refreshes, reports may cite withdrawn evidence without marking `stale`, per-audience configuration is absent, and auto-routing can send global questions to local Ask ([study](../benchmarks/natural-language/RESULTS.md#global-answering)). Operators register `quads` and `classify` durable jobs only (Git sync submits imports), bindings, MCP, and UI lack job handles, later runs skip rechecking submitter grants, claims scan 4,096 runs per state, and completed records can fill `maxControlBytes`.

## Roadmap

The [roadmap](../ROADMAP.md) tracks [report configuration](../specs/C22b-report-configurations.md) and [analysis refresh](../specs/F22-analysis-lifecycle.md).
