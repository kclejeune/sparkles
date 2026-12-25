---
description: Document ingestion for Markdown, HTML, PDF and Office files, Leiden GraphRAG community reports with global and local Ask, evidence and valid-time profiles, shared entity representation, and durable jobs.
---

# Document ingestion, GraphRAG, and evidence

Raw documents cannot feed graph queries or auditable AI answers until claims stay tied to passages, review decisions, and validity windows. Sparkles converts and redacts files, proposes span-verified claims under evidence policies, and summarizes Leiden communities for [Ask](README.md#questions-in-plain-language).

```mermaid
flowchart TD
    doc["Source file (PDF, HTML, Office, MD)"] --> conv["Child-process convert"]
    conv --> redact["Server redact"]
    redact --> claims["Span-verified claims and valid time"]
    claims --> proj["Accepted projection (reviewPolicy)"]
    proj --> comm["Leiden communities and reports (prov:used)"]
    comm --> ask["Global map-reduce or local Ask"]
    proj --> ask
```

To inspect audience-scoped graphs, span-cited claims, and passage search without CLI setup, start `sparkles serve` and open [http://localhost:3030/ui/datasets?demo=docqa-demo](http://localhost:3030/ui/datasets?demo=docqa-demo) (source builds need the optional UI build). Extraction, Ask, and Leiden reports require configured model and GraphRAG settings.

## Document ingestion

Agents register text, read chunks, and assert span-verified facts with stale-retraction on revisions ([ingestion guide](../USAGE.md#ingesting-documents-and-reviewing-memory)). The review inbox lists unreviewed facts and branches for promote, reject, relink, and edit actions ([review inbox API](../API.md#review-inbox)).

- **Conversion and redaction:** HTTP and CLI ingestion convert Markdown, HTML, text, PDF (scanned pages need operator OCR), Word, PowerPoint, and OpenDocument in an address-space-limited Linux child process. Redaction runs regex, entropy/PII, allowlist, and secret rules before storage or model calls (`redact` default, `refuse`, or `off`). The `extract` role verifies quotes, links entities, and writes a review branch ([ingestion API](../API.md#ingestion)); spreadsheets produce CSVW drafts.
- **Claim-proposal mode:** with evidence enabled, `mode: "claims"` ([spec](../specs/C25-evidence-and-assessments.md#ingestion-into-claim-proposals)) commits sources, chunks, and proposals atomically. It requires `keepText`, caps at 1,000 claims, returns `already-proposed` on repeats without a model call, and links revisions via `prov:wasRevisionOf`.

## Community reports (GraphRAG)

Sparkles clusters a projection with Leiden and runs the `community` role to generate cited hierarchical summaries ([spec](../specs/C22-graph-rag-community-summaries.md), [guide](../USAGE.md#community-reports-graphrag), [API](../API.md#graphrag)). Reading reports requires grants covering the build footprint; policy-scoped reports require unrestricted read access.

In `auto` mode, themes, gaps, and cross-community questions route globally; single-query counts, rankings, and exact entity links stay local. Builds enforce query, spill, daily, and per-build token budgets, updating changed communities incrementally when auto-refresh is enabled. Under `reviewPolicy`, reports read the accepted projection, attach `prov:used` links, and mark deferred reports `stale` when a daily token cap stops a run over ended claims or decisions ([spec](../specs/C25-evidence-and-assessments.md#reports-on-accepted-evidence)).

![Communities tab treemap sized by members and coloured by report status](../images/communities-map.png)

Global Ask runs map-reduce over reports (falling back to local SPARQL without report access); local Ask grounds in SPARQL with optional community context. Reports surface in MCP, recall, briefs, CLI, and UI Communities, tracing each cited sentence to facts, passages, and commit ([provenance and staleness](../visualization/explore-and-query.md#ask-graphrag-and-agent-memory)).

### Report configurations

A dataset can hold several named report configurations for audiences with different access. Each one has its own principal, projection, reports graph, language, build state and review history. All of them charge one daily token budget. `defaultConfiguration` names the one that a request without a selection reads, and a caller who may not read it gets no other one in its place. A configuration that is hidden from a caller answers as one that does not exist. A reports graph stays with the configuration that wrote it, so a settings change cannot show one configuration's reports and reviews as another one's.

The `/$/graphrag/{ds}` routes take `?config=NAME` and `sparkles graphrag` takes `--config` ([USAGE.md](../USAGE.md#report-configurations), [spec](../specs/C22b-report-configurations.md)). Ask, the MCP tools, memory briefs, the review inbox, the UI and automatic refresh use the default configuration. Backups do not contain report configurations.

![Explore overview showing seven GraphRAG communities with the selected report](../images/explore-communities.png)

## Evidence profile

Version 1 [evidence resources](../../crates/sparkles/resources/evidence/v1/README.md) (`sparkles::evidence::profile(1)`) bundle vocabulary, SHACL shapes, competency queries, and read-only views for policy-governed projection.

```mermaid
flowchart TD
    source["Source revision and passages"] --> propose["Authenticated proposal"]
    propose --> review["Policy decision"]
    review -->|"accepted"| support["Live support"]
    review -->|"rejected or needs evidence"| state["Recorded state"]
    support --> projected["Projected triple"]
    withdraw["Withdrawal"] -->|"ends"| support
    support -->|"no support left"| removed["Removed"]
```

Admins configure six graph roles (sources, proposals, decisions, supports, identities, projections) and policies via dataset settings ([evidence settings](../API.md#evidence-settings)). Enabled graphs lock in `managed.json` (direct writes return `409 profile-managed-graph`; re-protection stamps an epoch nonce; reauthentication vouches for digest-verified records). Durable holds pin referenced commits across catalog datasets, release after origin deletion, and reclaim orphans on schedule ([evidence holds](../API.md#evidence-holds)).

- **Proposals and resolution:** `POST /{ds}/claims/resolve` verifies records and selectors at exact commits (64 MiB cap), and `POST /{ds}/claims` atomically publishes sources, passages, RDF 1.2 claims, and assessments with idempotency keys ([proposals API](../API.md#evidence-proposals)).
- **Reviews and identities:** review, withdrawal, and reconcile routes manage projections; identity maps record immutable `ev:resolvesTo` links without `owl:sameAs`; dependent lookup finds affected assessments and reports ([reviews API](../API.md#evidence-reviews)).
- **Bindings and MCP:** Python, Node.js, and JVM expose `.evidence` handles with typed refusal codes ([integrations](../integrations/README.md#shared-cross-binding-capabilities)). Review and matching policies resolve via `reifiers.bin` (`[cN]` citations in local Ask). MCP enforces grants on all evidence tools.

## Valid-time profile

Version 1 [valid-time resources](../../crates/sparkles/resources/valid-time/v1/README.md) (`sparkles::valid_time::profile(1)`) add vocabulary, shapes, normalization, and half-open temporal queries without altering `at` history reads. Proposals stamp server-owned `ev:firstAvailableAt`, reject caller availability with HTTP 400, and attach validated validity records ([spec](../specs/C27-valid-time-profiles.md#43-local-availability-and-backdating)). With temporal settings enabled, `POST /{ds}/temporal/select` streams bounded NDJSON projections for a pinned stored SELECT ([temporal API](../API.md#temporal-select)).

- **UI controls:** under History, **Recorded state**, and **Valid time**, pick a stored SELECT with `?claim`, pass JSON parameters, and choose an instant or half-open interval (seconds and UTC offset required). Results cap at 1,000 rows within 4 MiB, showing possible and unknown states explicitly; shareable links embed parameters, IDs, commit, and digests. Share the link only with readers allowed to see the embedded parameter values.
- **Bindings:** Python, Node.js, and Jena expose `project_validity` (camelCase in Node.js and Jena) matching the HTTP request plus `claimGraphs` (1 to 64 distinct graph IRIs) and an optional branch. Cursor and rows share a 64 MiB budget (100,000 candidates, 1 million lookups).
- **Expiry fencing:** maintained analyses become stale at the earlier of `validForMs` and the next `vt:expiresAt` (offset `xsd:dateTime`) even while offline, without deleting observations; automatic analyses refresh once a worker runs. After upgrade from v1 manifests, automatic analyses refresh once; manual ones stay stale until resubmitted.

## Shared entity representation

The [shared entity profile](../specs/A01-shared-entity-representation/README.md) bundles vocabularies, SHACL shapes, matching policies, and 8 competency queries ([resources](../../crates/sparkles/resources/entity-representation/v1/README.md), [corpus](../../testsuite/entity-representation/v1/README.md)). Managed resolution runs over protected C25 review records, C27 availability and temporal verdicts, C26 publication, and F22 freshness, validating via shipped shapes and charging each input byte once. An offline [replay example](../../crates/sparkles/examples/shared_entity_replay.rs) checks local deliveries under a 256 MiB cap without store writes.

## Durable jobs

Durable jobs store accepted work in the control keyspace outside quad indexes ([spec](../specs/C26-durable-jobs-and-delivery.md)), running `quads`, `classify`, and maintained `analysis` jobs alongside lease-fenced Git sync. A rebuildable ready-time index dispatches under per-principal bounds, publish fences, and submitter-worker grant intersection. Workers hold epoch leases and commit quads, checkpoints, and signed webhook outbox events atomically on interval or UTC cron schedules ([jobs API](../API.md#durable-jobs), [guide](../USAGE.md#running-durable-jobs)).

Maintained `analysis` runs record immutable input manifests, conservative read dependencies, invalidation on input or policy edits, guarded full-recompute publication, and redacted cancellation receipts ([F22](../specs/F22-analysis-lifecycle.md)). [`sparkles analysis`](../USAGE.md#maintained-analyses) defines, runs and reconciles them on a local database or a server. Terminal families retain idempotency keys for 30 days. Restores pause runs and schedules until review. Clones copy definitions with an empty ledger, or the [job records](../API.md#job-records-in-a-clone) paused under new identities on request.

## Status and limits

| Area | Status | Current boundaries |
|---|---|---|
| Evidence, valid-time, and entity profiles | Complete | Protected graphs, temporal projections, expiry fencing, and managed resolution; offline replay does not publish. |
| GraphRAG reports | Core complete | Leiden summaries, refresh budgets and named report configurations per audience over HTTP and the CLI. Other surfaces read the default configuration. |
| Durable jobs and analyses | Partial | Quads, classify, analysis, and Git sync; batch jobs and the MCP and web UI analysis workflows remain open. |

- **Ingestion limits:** omits images and audio; scanned PDFs need external OCR; office conversion runs outside the query pool; spreadsheet IRI suggestions need exact or folded labels.
- **GraphRAG limits:** daily token caps can delay refreshes and mark deferred reports with ended evidence `stale`; auto-routing can send global questions to local Ask ([study](../benchmarks/natural-language/RESULTS.md#global-answering)).
- **Maintenance limits:** maintained analyses run full recomputation; incremental F13 maintenance, configurable auto-refresh quotas, and redacted orphaned-UUID listings remain open.
