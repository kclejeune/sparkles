# Agent Memory and Reviewed Ontology Evolution (Demo 2.1)

This directory holds the deterministic pre-release fixture pack, versioned ontology and
SHACL assets, frozen competency queries, and contract harness for Flagship Demo 2.1 under
[roadmap item 462](../../../docs/ROADMAP-DETAILS.md#workstreams) and
[C33](../../../docs/specs/C33-agent-platform-controls/SPEC.md).

The pack verifies without compiling Rust or calling external models. Its TriG records use
the [C25 evidence profile](../../../docs/specs/C25-evidence-and-assessments.md) (`ev:`) and
the [C27 valid-time profile](../../../docs/specs/C27-valid-time-profiles.md) (`vt:`).
Availability receipts, protection nonces, and commit numbers in the static files are fixed
offline fixture coordinates rather than runtime-authenticated records.

## Scenario

The fixtures model Northwind Platform Operations, an engineering memory store tracking
services, owning teams, runbooks, incidents, and operational escalations across two
visibility boundaries.

- **Public operational memory** lives in `g:sources-public` and `g:proposals-public` and is
  reviewed under policy `ops-memory` (version 1, `conflicts: "refuse"`) into `g:decisions`,
  `g:supports`, and `g:accepted`.
- **Restricted security memory** lives in `g:sources-restricted` and
  `g:proposals-restricted` and is reviewed under policy `security-ir` (version 1) into
  `g:decisions-restricted`, `g:supports-restricted`, and `g:accepted-restricted`.
- **Source provenance and citations** cover plain-text passages with Unicode code-point
  selectors (`Zürich` shifts code-point offset 32 away from UTF-8 byte offset 33), a
  declared mirror linked through `ev:upstreamSource` and `ev:sourceFamily`, and structured
  RFC 6901 JSON Pointer citations exercising both escaped `/` (`/services/ledger~1core/runbook`)
  and escaped `~` (`/services/ledger~1core/retention~0days`).
- **Bitemporal lifecycle** pairs an offline `ev:firstAvailableAt` cutoff model with
  half-open valid-time intervals (`vt:validDuring`), covering known closed intervals,
  unbounded open intervals, unknown bounds, and exclusive upper-boundary cutoffs. In live
  C27 execution, as-known reads select a retained commit (`at=commit:N` or `at=time:...`)
  and authenticate availability there, because a source revision's `ev:firstAvailableAt`
  alone cannot exclude a claim proposed later over an already-available revision.
- **Review, conflict, and withdrawal** exercises acceptance into a projection, superseding a
  `NeedsEvidence` decision with `Accepted`, refusing an acceptance that meets contrary
  evidence (`409 evidence-conflict`, with the current decision passed in `supersedes`),
  keeping negative claims out of projections, and withdrawing an earlier ownership claim so
  its support ends and its projected triple leaves `g:accepted`.
- **Protected ontology evolution** stages `ontology/v2/ops-memory.ttl` and
  `ontology/v2/shapes.ttl` on branch `ontology-v2-migration`, proves that both v1 and v2
  conform to OWL 2 EL and OWL 2 RL, proves that `migration/failing-candidate.ttl` is rejected
  by the v2 SHACL guard, applies `migration/remediation-patch.ttl`, records
  `migration/review-receipt.json`, and exercises an append-only rollback in
  `migration/rollback.json` that leaves all ten managed C25 evidence graphs untouched.

## Fixture layout

| Path | Role |
|---|---|
| [manifest.json](manifest.json) | This manifest fixes the shared identifiers, C25 evidence settings, error mapping, replay contract, and SHA-256 checksums for every file in the pack. |
| [ontology/v1/ops-memory.ttl](ontology/v1/ops-memory.ttl) | This file defines the domain ontology version 1.0.0 and conforms to both OWL 2 EL and OWL 2 RL. |
| [ontology/v1/shapes.ttl](ontology/v1/shapes.ttl) | This file defines the SHACL Core validation shapes paired with ontology version 1.0.0. |
| [ontology/v2/ops-memory.ttl](ontology/v2/ops-memory.ttl) | This file defines ontology version 2.0.0, adding `TierZeroService`, `PrimaryOwner`, and `escalationChannel` while marking `escalationEmail` deprecated with OWL 2 EL and RL conformance. |
| [ontology/v2/shapes.ttl](ontology/v2/shapes.ttl) | This file tightens SHACL validation for version 2.0.0, requiring `retentionDays >= 90` on `CriticalService` and a canonical `escalationChannel` on `Team`. |
| [migration/proposal.json](migration/proposal.json) | This document specifies the branch migration plan, axiom additions, required OWL and SHACL gates, and negative-control expectations. |
| [migration/failing-candidate.ttl](migration/failing-candidate.ttl) | This negative control conforms to version 1 shapes and triggers two expected SHACL violations under version 2 shapes. |
| [migration/remediation-patch.ttl](migration/remediation-patch.ttl) | This overlay updates base entities so the entities graph conforms to version 2 shapes before merge. |
| [migration/review-receipt.json](migration/review-receipt.json) | This receipt records the approved migration pinned to the exact SHA-256 digests of the version 2 ontology, shapes, and remediation patch. |
| [migration/rollback.json](migration/rollback.json) | This fixture specifies an append-only rollback to commit 12 that restores version 1 ontology and shapes while keeping all ten managed evidence graphs intact. |
| [data/sources/](data/sources) | This directory stores five deterministic UTF-8 text and JSON source documents whose byte digests match the TriG revisions. |
| [data/entities.ttl](data/entities.ttl) | This file holds the base operational entities that conform to version 1 shapes. |
| [data/claims-dataset.trig](data/claims-dataset.trig) | This multi-graph RDF 1.2 TriG dataset contains 560 quads across ten managed graphs covering eight claims, nine public evidence links, temporal intervals, decisions, supports, projections, and one withdrawal. |
| [data/claims-invalid-overlays/](data/claims-invalid-overlays) | These three Turtle overlays trigger SHACL refusals for a missing timezone offset, a reversed valid-time interval, and an unscoped claim. |
| [data/replay-fixture.json](data/replay-fixture.json) | This contract file defines HTTP and MCP payloads and expected outcomes for proposal replay, conflict refusal, withdrawal, live authenticated resolve equivalence, and direct-write refusal. |
| [queries/](queries) | This directory holds six frozen SPARQL competency queries (`Q01` through `Q06`). |
| [expected/](expected) | This directory holds independently authored expected binding manifests for `Q01` through `Q06`. |
| [harness/verify_fixtures.py](harness/verify_fixtures.py) | This stdlib-only verifier checks digests, syntax, replay and rollback invariants, an independent reference model, and real execution through a prebuilt `sparkles` CLI when present on `PATH`. |
| [harness/walkthrough.sh](harness/walkthrough.sh) | This shell script runs the verifier and offline contract checks in `--dry-run` mode, or exercises live HTTP settings, proposal replay, review acceptance, withdrawal, stateless MCP template discovery, and authenticated resolve checks against a disposable dataset in `--live` mode. |
| [harness/clients/python_walkthrough.py](harness/clients/python_walkthrough.py) | This Python script verifies shared metadata and error mappings offline with `--dry-run`, runs embedded `sparkles` binding checks with `--embedded`, and runs live HTTP settings, replay, and `Q01` checks against a disposable dataset with `--live`. |
| [harness/clients/ts_walkthrough.mjs](harness/clients/ts_walkthrough.mjs) | This Node script verifies shared metadata and `@sparkles-rdf/client` error mappings offline with `--dry-run`, and runs live HTTP settings, replay, and `Q01` checks against a disposable dataset with `--live`. |

## Running the deterministic verifier

Run the contract harness from the repository root with Python 3:

```sh
python3 -B testsuite/memory/agent-memory/harness/verify_fixtures.py --check
testsuite/memory/agent-memory/harness/walkthrough.sh --dry-run
```

Pass `--require-cli` to `verify_fixtures.py` to fail if no prebuilt `sparkles` binary is
present on `PATH`. When `sparkles` is available, the verifier executes `sparkles ontology
check --profile el,rl`, verifies the complete v1-to-v2 `sparkles ontology axioms` diff
against `migration/proposal.json`, runs `sparkles shacl --format json` across all positive
and negative fixtures (including C25 and C27 profile shapes), runs `sparkles query --results
json` on `Q01` through `Q06`, smoke-tests the printed Step 1 and Step 4 branch migration
sequence, and executes a forward v2 migration plus atomic inverse RDF Patch rollback in a
scratch database confirming all ten managed evidence graphs remain unchanged, v2 history is
retained at the pre-rollback commit, v1 entities conform, and `Q01` through `Q06` pass.

### Portable invocation for `Q02`, `Q03`, and `Q06`

`Q02` and `Q03` take their offline cutoff and window parameters via an outer `VALUES` clause
inside `WHERE`, so the `?asOf` filter sits in the outer group where `VALUES` bindings are
visible:

```sparql
VALUES (?asOf ?validAt ?policy) {
  ("2026-01-20T00:00:00Z"^^xsd:dateTime "2026-01-20T00:00:00Z"^^xsd:dateTime "all")
}
```

`Q06` models offline role-scoped graph visibility by injecting `FROM NAMED <graph>` for each
graph in a role's `authorizedGraphs` list. Live hidden-vs-missing equivalence for
`POST /{ds}/claims/resolve` requires creating the restricted claim through `POST /{ds}/claims`
so the server mints an authenticated `ev:Operation` receipt and `ev:graphProtection` nonce,
confirming `200` for `role:security-reviewer`, and comparing the `422` response bodies for
`role:public-agent` on the minted restricted IRI and a missing IRI after stripping the
per-request `requestId` field.

## Cross-surface walkthrough

All four surfaces share the same dataset name (`ops-memory-demo`), fixed UUIDs, graph IRIs,
review policies (`ops-memory` and `security-ir`), error codes, and `idempotencyKey` replay
semantics defined in [manifest.json](manifest.json).

### Shared error and replay contract

| Condition | HTTP status and code | Python exception | TypeScript error class |
|---|---|---|---|
| Direct write to protected evidence graph | `409 profile-managed-graph` | `ConflictError` | `ConflictError` |
| Stale branch head on review or merge | `409 head-changed` | `ConflictError` | `ConflictError` |
| Divergent payload with reused `idempotencyKey` | `409 idempotency-conflict` | `ConflictError` | `ConflictError` |
| Acceptance against contrary evidence (`conflicts: refuse`) | `409 evidence-conflict` | `ConflictError` | `ConflictError` |
| Acceptance of a withdrawn claim | `409 target-withdrawn` | `ConflictError` | `ConflictError` |
| Missing, unretained, or caller-hidden reference | `422 evidence-unavailable` (`evidence reference `<key>` is unavailable`) | `WriteRejectedError` | `WriteRejectedError` |
| Resolution or permission preparation hit 64 MiB limit | `422 incomplete-evidence` | `WriteRejectedError` | `WriteRejectedError` |
| Passage span or text digest mismatch | `422 span-mismatch` | `WriteRejectedError` | `WriteRejectedError` |
| SHACL write guard refusal | `422 write-rejected` | `WriteRejectedError` | `WriteRejectedError` |
| Missing read, update, or admin grant | `403` | `PermissionDeniedError` | `PermissionDeniedError` |

Operation-specific replay rules apply:

- **Proposals (`POST /{ds}/claims`):** Repeating an `idempotencyKey` with an identical
  payload returns `200` with `committed: false`, `replayed: true`, and the original
  `operation`, `commit`, `branchId`, `firstAvailableAt`, `hold`, and `records` fields.
  Proposal responses do not include a `changed` field.
- **Reviews and withdrawals (`POST /{ds}/claims/review` and `/withdraw`):** Repeating an
  `idempotencyKey` with an identical payload returns `200` with `committed: false`,
  `replayed: true`, the original `operation` and `commit`, and an empty `changed` summary.
- **Divergent payload:** Reusing an `idempotencyKey` with a different payload returns
  `409 idempotency-conflict` without advancing the branch head.

### Surface readiness matrix

Live MCP write tools (`propose_claims`, `review_claims`, `withdraw_claims`, `sparql_update`,
`ontology_axioms` edits, and branch mutations) require server update enablement
(`--allow-update` or `--mcp-allow-update`) and caller write grants.

| Step | CLI | MCP | Python | TypeScript | Status |
|---|---|---|---|---|---|
| 1. Check and load v1 ontology, SHACL shapes, and entities | `sparkles ontology check --profile el,rl`, `sparkles load`, `sparkles shacl --graph ...` | `ontology_axioms`, `validate_shacl` (`--profile admin`) | `Dataset.load(..., to_graph=...)`, `ds.validation.shacl(..., data_graph=...)`, `ds.ontology.check(..., profiles=['el', 'rl'])` | `SparklesClient.update()`, `request()` | Runnable today |
| 2. Configure evidence settings and holds | HTTP `PUT /$/evidence/{ds}/settings` | Admin setup | HTTP or planned typed handle | HTTP via `SparklesClient.request()` | Server route runnable today; typed binding handles in item 509 |
| 3. Propose claims with bitemporal validity and idempotent replay | HTTP `POST /{ds}/claims` | `propose_claims` (`--profile memory`) | HTTP or planned typed handle | `SparklesClient.request('/{ds}/claims')` | Server and MCP runnable today; binding handles in items 509 and 462 (Wave B) |
| 4. Review, supersede, refuse conflicts, and withdraw claims | HTTP `POST /{ds}/claims/review` and `/withdraw` | `review_claims` (`--profile admin`), `withdraw_claims` (`--profile memory`) | HTTP or planned typed handle | `SparklesClient.request()` | Server and MCP runnable today; support-aware output visibility in items 81 and 582 (Wave B) |
| 5. Run competency queries `Q01` to `Q05` | `sparkles query` | `sparql_query` (`--profile memory`) | `Dataset.query()` | `SparklesClient.select()` | Runnable today; C27 temporal projection helper plugs into item 341 (Wave B) |
| 6. Verify role-scoped visibility and hidden-vs-missing equivalence (`Q06`) | `sparkles query` and `POST /{ds}/claims/resolve` | `resolve_evidence` (`--profile memory`) | Guarded dataset views | `SparklesClient.request('/{ds}/claims/resolve')` | `/claims/resolve` equivalence runnable today; shared bounded masks in item 395 (Wave B) |
| 7. Stage v2 ontology migration on branch, run SHACL guard, merge, and roll back | `sparkles branch create`, `sparkles ontology check`, `sparkles update` (`CLEAR`), `sparkles load`, `sparkles dump`, `sparkles shacl`, `sparkles diff --branch ontology-v2-migration commit:3 head --format patch` | `create_branch`, `ontology_axioms`, `validate_shacl`, `merge_branch` | `ds.branches`, `ds.validation`, `ds.ontology`, `ds.history` | `SparklesClient.commits()`, branch routes | Branch dry-run and patch diff runnable today; required gate suites and approval queues plug into items 459 (Wave C) and 462 (Wave B) |
| 8. Framework adapters and in-process memory APIs | `sparkles memory` | `--profile memory` | LangChain, LlamaIndex, and embedded memory | Vercel AI SDK and LangChain.js | Planned under item 462 (Wave B) |

### Live execution against a running server

Live mode mutates the target dataset: all three harnesses overwrite
`PUT /$/evidence/{dataset}/settings` and submit fixture proposals via `POST /{dataset}/claims`,
and `walkthrough.sh --live` also accepts and withdraws a fixture claim and probes stateless MCP
`resources/templates/list` (`MCP-Protocol-Version: 2026-07-28`) when `/$/mcp` is enabled. To
prevent accidental modification of an existing dataset, every harness refuses `--live` with
exit code `2` unless either `--create-dataset` (which provisions a fresh disposable in-memory
dataset via `POST /$/datasets` and fails if the name already exists) or `--allow-mutate`
(explicitly targeting an existing disposable dataset) is passed. Because `walkthrough.sh --live`
exercises the full propose, review, withdraw, and re-acceptance refusal lifecycle with head
preconditions, it requires a fresh empty disposable dataset (`head == 0`) and refuses an
already-populated target before writing evidence settings. The Python and TypeScript live
harnesses run settings, proposal/replay, direct-write refusal, and `Q01` checks and replay
proposal idempotency keys when rerun against a dataset they already populated.

```sh
testsuite/memory/agent-memory/harness/walkthrough.sh --live --server http://127.0.0.1:3030 --dataset ops-memory-demo --create-dataset
python3 -B testsuite/memory/agent-memory/harness/clients/python_walkthrough.py --live --server http://127.0.0.1:3030 --dataset ops-memory-demo-py --create-dataset
node testsuite/memory/agent-memory/harness/clients/ts_walkthrough.mjs --live --server http://127.0.0.1:3030 --dataset ops-memory-demo-ts --create-dataset
```

Pass `SPARKLES_TOKEN` when authentication is enabled. To also run the authenticated
hidden-vs-missing resolve check in `walkthrough.sh` (minting the restricted claim via
`POST /{ds}/claims`, verifying the `200` positive control, and comparing normalized `422`
bodies), also set `SPARKLES_SECURITY_TOKEN` (`role:security-reviewer`) and
`SPARKLES_PUBLIC_TOKEN` (`role:public-agent`).
