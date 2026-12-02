# Agent Memory and Reviewed Ontology Evolution (Demo 2.1)

This directory holds the deterministic pre-release fixture pack, versioned ontology and
SHACL assets, frozen competency queries, and offline contract harness for Flagship Demo 2.1
under [roadmap item 462](../../docs/ROADMAP.md) and
[C33](../../docs/specs/C33-agent-platform-controls/SPEC.md).

The pack is self-contained and verifies without compiling Rust or calling external models.
Its TriG records use the [C25 evidence profile](../../docs/specs/C25-evidence-and-assessments.md)
(`ev:`) and the [C27 valid-time profile](../../docs/specs/C27-valid-time-profiles.md)
(`vt:`). Availability receipts, protection nonces, and commit numbers in the static files
are fixed offline fixture coordinates rather than runtime-authenticated records.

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
  RFC 6901 JSON Pointer citations with escaped `/` (`~1`) and `~` (`~0`) keys.
- **Bitemporal lifecycle** pairs knowledge-cutoff timestamps (`ev:firstAvailableAt`) with
  half-open valid-time intervals (`vt:validDuring`), covering known closed intervals,
  unbounded open intervals, unknown bounds, and exclusive upper-boundary cutoffs.
- **Review, conflict, and withdrawal** exercises acceptance into a projection, superseding a
  `NeedsEvidence` decision with `Accepted`, refusing an acceptance that meets contrary
  evidence (`409 evidence-conflict`), keeping negative claims out of projections, and
  withdrawing an earlier ownership claim so its support ends and its projected triple leaves
  `g:accepted`.
- **Protected ontology evolution** stages `ontology/v2/ops-memory.ttl` and
  `ontology/v2/shapes.ttl` on branch `ontology-v2-migration`, proves that
  `migration/failing-candidate.ttl` is rejected by the v2 SHACL guard, applies
  `migration/remediation-patch.ttl`, records `migration/review-receipt.json`, and exercises
  an append-only rollback in `migration/rollback.json`.

## Fixture layout

| Path | Role |
|---|---|
| [manifest.json](manifest.json) | Frozen fixture IDs, `evidence.json` configuration, shared error table, replay contract, and SHA-256 inventory. |
| [ontology/v1/ops-memory.ttl](ontology/v1/ops-memory.ttl) | OWL 2 EL and RL domain ontology version 1.0.0. |
| [ontology/v1/shapes.ttl](ontology/v1/shapes.ttl) | SHACL validation shapes paired with ontology v1.0.0. |
| [ontology/v2/ops-memory.ttl](ontology/v2/ops-memory.ttl) | Evolved ontology version 2.0.0 adding `TierZeroService`, `PrimaryOwner`, and `escalationChannel`, and deprecating `escalationEmail`. |
| [ontology/v2/shapes.ttl](ontology/v2/shapes.ttl) | Tightened SHACL v2 shapes requiring `retentionDays >= 90` on `CriticalService` and canonical `escalationChannel` on `Team`. |
| [migration/proposal.json](migration/proposal.json) | Branch migration plan, axiom diff, required gate checks, and negative-control expectations. |
| [migration/failing-candidate.ttl](migration/failing-candidate.ttl) | Candidate data valid under v1 shapes that must fail v2 SHACL validation on two constraints. |
| [migration/remediation-patch.ttl](migration/remediation-patch.ttl) | Remediation triples bringing base entities into conformance with v2 shapes. |
| [migration/review-receipt.json](migration/review-receipt.json) | Deterministic protected-merge review receipt pinned to v2 ontology and shape digests. |
| [migration/rollback.json](migration/rollback.json) | Append-only rollback fixture restoring v1 ontology and shapes without altering evidence graphs. |
| [data/sources/](data/sources) | Five deterministic UTF-8 text and JSON source documents with exact SHA-256 digests. |
| [data/entities.ttl](data/entities.ttl) | Base operational entities conforming to v1 shapes. |
| [data/claims-dataset.trig](data/claims-dataset.trig) | Multi-graph RDF 1.2 TriG dataset covering all eight claims, links, intervals, decisions, supports, projections, and withdrawal. |
| [data/claims-invalid-overlays/](data/claims-invalid-overlays) | Negative SHACL overlays for missing timezone offsets, reversed intervals, and unscoped claims. |
| [data/replay-fixture.json](data/replay-fixture.json) | HTTP and MCP request/response contracts for idempotent replay, conflict refusal, withdrawal, and hidden-vs-missing authorization equivalence. |
| [queries/](queries) | Six frozen SPARQL competency queries (`Q01` through `Q06`). |
| [expected/](expected) | Independently authored expected binding manifests (`Q01` through `Q06`). |
| [harness/verify_fixtures.py](harness/verify_fixtures.py) | Zero-dependency Python verifier checking digests, RDF 1.2 and SPARQL syntax, SHACL controls, and reference answers for `Q01` through `Q06`. |
| [harness/walkthrough.sh](harness/walkthrough.sh) | Runnable shell walkthrough supporting `--dry-run` (offline) and `--live` (against a running server). |
| [harness/clients/python_walkthrough.py](harness/clients/python_walkthrough.py) | Python walkthrough aligned with `sparkles` embedded bindings and shared error classes. |
| [harness/clients/ts_walkthrough.mjs](harness/clients/ts_walkthrough.mjs) | JavaScript and TypeScript walkthrough aligned with `@sparkles-rdf/client` and shared error classes. |

## Running the deterministic verifier

Run the offline contract harness from the repository root with Python 3:

```sh
python3 demos/agent-memory/harness/verify_fixtures.py --check
demos/agent-memory/harness/walkthrough.sh --dry-run
```

The verifier parses every Turtle, TriG, and SPARQL file, recomputes all source, passage,
JSON Pointer, and migration SHA-256 digests, checks v1/v2 SHACL conformance and negative
controls, evaluates `Q01` through `Q06` through an independent reference model, and verifies
that `manifest.json` matches every file on disk.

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
| Missing, unretained, or caller-hidden reference | `422 evidence-unavailable` | `WriteRejectedError` | `WriteRejectedError` |
| Resolution or permission preparation hit 64 MiB limit | `422 incomplete-evidence` | `WriteRejectedError` | `WriteRejectedError` |
| Passage span or text digest mismatch | `422 span-mismatch` | `WriteRejectedError` | `WriteRejectedError` |
| SHACL write guard refusal | `422 write-rejected` | `WriteRejectedError` | `WriteRejectedError` |
| Missing read, update, or admin grant | `403` | `PermissionDeniedError` | `PermissionDeniedError` |

Repeating a request with the same `idempotencyKey` and identical payload returns `200` with
`replayed: true`, the original `operation` IRI and `commit`, and an empty `changed` summary.
Reusing the same `idempotencyKey` with a different payload returns `409 idempotency-conflict`
without committing any triples.

### Surface readiness matrix

| Step | CLI | MCP | Python | TypeScript | Status |
|---|---|---|---|---|---|
| 1. Check and load v1 ontology, SHACL shapes, and entities | `sparkles ontology check`, `sparkles load`, `sparkles validate` | `ontology_axioms`, `validate_shacl` (`--profile admin`) | `Dataset.load()`, `Validation.shacl()`, `Ontologies.check()` | `SparklesClient.update()`, `request()` | Runnable today |
| 2. Configure evidence settings and holds | HTTP `PUT /$/evidence/{ds}/settings` | Admin setup | HTTP or future typed handle | HTTP via `SparklesClient.request()` | Server route runnable today; typed binding handles in item 509 |
| 3. Propose claims with bitemporal validity and idempotent replay | HTTP `POST /{ds}/claims` | `propose_claims` (`--profile memory`) | HTTP or future typed handle | `SparklesClient.request('/{ds}/claims')` | Server and MCP runnable today; binding handles in items 509 and 462 |
| 4. Review, supersede, refuse conflicts, and withdraw claims | HTTP `POST /{ds}/claims/review` and `/withdraw` | `review_claims` (`--profile admin`), `withdraw_claims` (`--profile memory`) | HTTP or future typed handle | `SparklesClient.request()` | Server and MCP runnable today; support-aware output visibility in item 81 / 582 |
| 5. Run competency queries `Q01` to `Q05` | `sparkles query` | `sparql_query` (`--profile memory`) | `Dataset.query()` | `SparklesClient.select()` | Runnable today; C27 temporal projection helper plugs into item 341 |
| 6. Verify role-scoped visibility and hidden-vs-missing equivalence (`Q06`) | `sparkles query` and `POST /{ds}/claims/resolve` | `resolve_evidence` (`--profile memory`) | Guarded dataset views | `SparklesClient.request('/{ds}/claims/resolve')` | `/claims/resolve` equivalence runnable today; shared bounded masks in item 395 |
| 7. Stage v2 ontology migration on branch, run SHACL guard, merge, and roll back | `sparkles branch create`, `sparkles ontology check`, `sparkles validate`, `sparkles diff --format rdf-patch` | `create_branch`, `ontology_axioms`, `validate_shacl`, `merge_branch` | `Branches`, `Validation`, `Ontologies`, `History` | `SparklesClient.commits()`, branch routes | Branch dry-run and diff runnable today; required gate suites and approval queues plug into items 459 and 462 |
| 8. Framework adapters and in-process memory APIs | `sparkles memory` | `--profile memory` | LangChain / LlamaIndex / embedded memory | Vercel AI SDK / LangChain.js | Planned under item 462 |

### Live execution against a running server

To exercise the runnable-today HTTP settings and idempotent proposal replay steps against a
local Sparkles server with an initialized dataset named `ops-memory-demo`:

```sh
demos/agent-memory/harness/walkthrough.sh --live --server http://127.0.0.1:3030 --dataset ops-memory-demo
```

Pass `SPARKLES_TOKEN` in the environment when authentication is enabled on the server.
