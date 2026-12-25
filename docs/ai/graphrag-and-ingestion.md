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

In `auto` mode the draft prompt asks for global scope for themes, gaps and
relationships across communities. A count or ranking that one query can answer
stays local even when it covers the whole dataset. An exact entity link selects
local mode before the draft.

Builds honor query, spill, daily, and per-build token budgets; `refresh.mode: auto` updates changed communities only. Under `reviewPolicy`, reports read the accepted projection, attach `prov:used` links to claims/decisions/child reports, refresh on evidence or policy changes, and mark deferred reports `stale` when a daily budget stops a run over ended claims or decisions ([spec](../specs/C25-evidence-and-assessments.md#reports-on-accepted-evidence)).

![Communities tab treemap sized by members and coloured by report status](../images/communities-map.png)

Global Ask runs map-reduce over reports (falling back to local SPARQL Ask without report access); local Ask grounds in SPARQL with optional community context. Reports also surface in MCP `community_reports`, `recall` (`communities`), memory briefs, `sparkles graphrag`, and UI Communities. The UI traces each cited sentence and finding to its facts, passages and commit, and marks reports the graph has moved past ([provenance and staleness](../visualization/explore-and-query.md#ask-graphrag-and-agent-memory)).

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

Admins configure 6 graph roles (sources, proposals, decisions, supports, identities, projections) and policies via `PUT /$/settings/{ds}/evidence` or `serve --settings` ([API.md](../API.md#evidence-settings)). Enabled graphs lock in `managed.json` (`409 profile-managed-graph` on direct writes; re-protection stamps an epoch nonce; `/$/evidence/{ds}/reauthenticate` vouches for digest-verified records). Durable holds keep referenced commits across catalog datasets, release safely after recorded origin deletion, and reclaim orphans through scheduled background reconciliation ([API.md](../API.md#evidence-holds)).

- `POST /{ds}/claims/resolve` verifies records and selectors at exact commits up to a 64 MiB cap, and `POST /{ds}/claims` atomically publishes sources, passages, RDF 1.2 triple-term claims, and assessments with idempotency keys ([API.md](../API.md#evidence-proposals)).
- `claims/review`, `withdraw`, and `projections/reconcile` manage projections, `claims/identities` maintains immutable `ev:resolvesTo` maps without `owl:sameAs`, and `claims/dependents` finds affected assessments and reports ([API.md](../API.md#evidence-reviews)).

Python, Node.js, and JVM expose `.evidence` handles with typed refusal codes ([integrations](../integrations/README.md#shared-cross-binding-capabilities)). `reviewPolicy`/`matchingPolicy` in `recall`, `community_reports`, or Ask resolves via `reifiers.bin` (`[cN]` citations in local Ask). MCP checks grants for `propose_claims`, `review_claims`, `withdraw_claims`, `resolve_evidence`, `resolve_identities`, and `find_evidence_dependents`.

## Valid-time profile

Version 1 [valid-time resources](../../crates/sparkles/resources/valid-time/v1/README.md) (`sparkles::valid_time::profile(1)`) ship vocabulary, SHACL shapes, normalization rules, and half-open temporal queries without altering `at` history reads. Proposals stamp server-owned `ev:firstAvailableAt`, reject caller availability (`400 invalid-proposal`), and attach validated `validity` records ([spec](../specs/C27-valid-time-profiles.md#43-local-availability-and-backdating)). When the `temporal` settings kind is enabled, `POST /{ds}/temporal/select` streams bounded NDJSON validity projections for a pinned stored SELECT at one recorded commit ([API.md](../API.md#temporal-select)).

In Query or Explore, open History and choose **Recorded state**. Under **Valid
time**, select a stored SELECT with a `?claim` column, enter its parameters as
JSON and choose an instant or a half-open interval. Times include seconds and a
UTC offset. **Check validity** shows up to 1,000 rows within 4 MiB. The table
shows possible and unknown results explicitly. The graph, map and editor query
keep their existing meaning. **Link to this projection** includes the parameters,
dataset and branch IDs, resolved commit, profile, candidate version and digests.
Share the link only with readers who may see the parameter values.

Python exposes `ds.evidence.project_validity(request)`. Node.js uses
`ds.evidence.projectValidity(request)` and Jena uses
`ds.evidence().projectValidity(request)`. The request follows the
[HTTP example](../API.md#temporal-select) with an additional `claimGraphs`
array of one to 64 distinct graph IRIs. Include both proposal and source graphs.
The handle supplies the dataset and branch identities and checks either UUID
when provided. The optional `branch` argument selects a branch from the main
handle. The result contains the header fields and a `rows` array. The cursor
and retained rows share a 64 MiB query budget. Candidates are limited to
100,000 rows and the metadata join to one million lookups.

A maintained analysis uses the earlier of its `validForMs` lifetime and the next
`vt:expiresAt` in its declared input graphs. Deadlines must be exact
`xsd:dateTime` values with an offset. The assessment becomes stale at that
boundary even while the worker is offline. Automatic refresh evaluates the
retained evidence again and schedules the next future boundary. Expiry changes
freshness without deleting an observation or shortening its validity interval.
Earlier version 1 analysis manifests cannot prove that observation deadlines
were checked. Automatic analyses refresh once after upgrade. Manual analyses
remain stale until resubmitted.

## Shared entity representation

The [shared entity profile](../specs/A01-shared-entity-representation/README.md) (`sparkles::shared_entity::profile(1)`) includes vocabularies, SHACL shapes, matching policies, and 8 competency queries ([resources](../../crates/sparkles/resources/entity-representation/v1/README.md), [corpus](../../testsuite/entity-representation/v1/README.md)). Managed shared-entity resolution (`sparkles::evidence::representation`) resolves version 1 entities directly over protected C25 review records, C27 authenticated availability and temporal verdicts, C26 durable publication, and F22 freshness while validating through shipped SHACL shapes and charging each input byte once. An offline [replay example](../../crates/sparkles/examples/shared_entity_replay.rs) resolves local RDF deliveries without network or store writes, verifying digests and selectors under a 256 MiB default cap.

## Durable jobs

Durable jobs store accepted work in the control keyspace outside quad indexes ([spec](../specs/C26-durable-jobs-and-delivery.md)), supporting `quads`, `classify`, and maintained `analysis` job kinds alongside lease-fenced Git sync operations. A rebuildable ready-time index dispatches eligible runs under per-principal bounds, cursor-paged listings, shutdown and authority publish fences, and submitter-worker grant intersection. Workers claim runs under process-epoch leases, committing quads, checkpoints, and signed webhook outbox events atomically on interval or UTC cron schedules (`Dataset::jobs()`, `/$/jobs/{ds}`; [API.md](../API.md#durable-jobs), [USAGE.md](../USAGE.md#running-durable-jobs)). Maintained `analysis` runs record immutable input manifests, conservative read dependencies, invalidation on input or policy changes, guarded full-recompute publication, and redacted cancellation receipts for dataset administrators lacking inspection rights ([F22](../specs/F22-analysis-lifecycle.md)). Terminal run families retain idempotency keys for 30 days before bounded collection. Restores pause runs and schedules until review; clones copy definitions with an empty ledger.

## Configuration and usage

See [server ingestion](../USAGE.md#ingesting-documents-in-the-server), [community reports](../USAGE.md#community-reports-graphrag), [ingestion API](../API.md#ingestion), and [evidence settings](../API.md#evidence-settings).
