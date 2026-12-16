---
description: Without a model, review, recall, correct, and withdraw a museum claim while checking citations, recorded revision, valid time, last support, grants, privacy, costs, and evaluation.
---

# Museum memory and evidence tutorial

This walkthrough exercises Sparkles' cited memory and evidence lifecycle on the museum collection without an LLM, embedding model, or external API key. It separates deterministic review, query checks, and source assessment from optional model-backed retrieval and generation.

## Deterministic evidence core vs optional model layer

Sparkles does not require a language model to record, review, query, correct, or withdraw evidence-backed claims. Models enter only when an operator enables optional document extraction, embeddings, community summaries, or natural-language Ask.

```mermaid
flowchart TB
    subgraph core["Deterministic core (no model required)"]
        source["Museum sources and passages"] --> assess["Source assessment and digest check"]
        assess --> review["Claim review and policy decision"]
        review --> support["Live support and valid-time check"]
        support --> projection["Accepted projection and memory recall"]
        projection --> queries["Pinned SPARQL and audit checks"]
        withdraw["Claim withdrawal"] -->|"ends support"| support
    end
    subgraph optional["Optional model layer"]
        retrieval["Embeddings and hybrid retrieval"]
        generation["Grounded Ask and community reports"]
    end
    source -.->|"opt-in extraction"| retrieval
    projection -.->|"grant-checked read"| retrieval
    retrieval -.-> generation
    generation -.->|"proposes for review"| assess
```

Every write into the accepted projection passes through source assessment, policy review, and live-support accounting regardless of whether a curator or an automated agent authored the proposal.

## Review and recall a claim locally without a model

Start from a fresh temporary store using the fixtures in `docs/examples/museum`. No server or model configuration is required for local memory commands.

```sh
cd docs/examples/museum
scratch=$(mktemp -d)
db="$scratch/museum"
sparkles load --create --loc "$db" collection.ttl
sparkles memory assert --loc "$db" --file register.json --json
sparkles snapshot create --loc "$db" original
```

Record the durable dataset ID and head commit, then recall the engraving claim for *Salt Marsh* (`m:p3`).

```sh
sparkles log --loc "$db" --format json --limit 1 | jq '{datasetId, commit}'
sparkles memory recall --loc "$db" \
  --at snapshot:original \
  --graph https://museum.example/plates \
  --seed https://museum.example/p3 \
  --hops 0 --include-superseded --json
```

Verify four fields in the response before relying on the attribution:

- Locate `m:engraver` under `entities[].facts`, match its `citation` ID against `citations[].id`, and confirm the source is `https://museum.example/register-1`, the graph is `https://museum.example/plates`, and the quote is `"P3. Salt Marsh. Engraved by M. Vale."`.
- Check that `truncated` is `false` so no supporting citations were omitted by a budget cap.
- Pair `datasetId`, branch `main`, and the returned `commit` from the recall payload to identify when the store recorded the claim (commit 2 in a fresh run), independently of the historical plate year.
- Compare valid time against recorded time: `collection.ttl` records `m:p3 m:plateYear 1952` and `m:vale m:died 1948`, so the historical date conflicts with Mira Vale's lifetime even though commit 2 faithfully recorded what `register-1` stated.

When reviewing agent-submitted facts on a dataset with a review inbox, inspect pending entries with `sparkles memory inbox` and promote, reject, or skip items interactively with `sparkles memory review` ([agent memory workflow](../../ai/README.md#agent-memory)).

## Correct a claim with supersession

Supersede the erroneous engraving credit for `m:p3` with [the revised register entry](correction.json), which sets `"mode": "replace"` and cites `https://museum.example/register-2`.

```sh
sparkles memory assert --loc "$db" --file correction.json --json
sparkles snapshot create --loc "$db" corrected
```

Inspect the write receipt and recall `m:p3` at `snapshot:corrected`:

```sh
sparkles memory recall --loc "$db" \
  --at snapshot:corrected \
  --graph https://museum.example/plates \
  --seed https://museum.example/p3 \
  --hops 0 --include-superseded --json
```

Confirm these changes:

- The receipt reports `committed: true` and lists `m:p3 m:engraver m:mv` under `superseded`.
- The active fact in `entities[].facts` credits `m:reed` with citation source `m:register-2` (`"P3. Salt Marsh. Engraved by Theo Reed after a sketch by Mira Vale."`).
- `superseded[].reifier` in the `corrected` recall matches `citations[].reifier` in the `original` recall, preserving an auditable chain from the replaced claim to the current one.
- Both `original` and `corrected` remain readable by named snapshot across compaction; a commit number alone does not prevent history expiry.

## Evidence policies, valid time, and withdrawal

For multi-reviewer governance, independent support tracking, valid-time intervals, and explicit claim withdrawal, run Sparkles with the [evidence profile](../../ai/graphrag-and-ingestion.md#evidence-profile) (`sparkles::evidence::profile(1)`) and [valid-time profile](../../ai/graphrag-and-ingestion.md#valid-time-profile) (`sparkles::valid_time::profile(1)`). Start a local server against a dataset and configure the six managed evidence graphs (`sources`, `proposals`, `decisions`, `supports`, `identities`, and `projections`) via `PUT /$/evidence/museum/settings`. Once enabled, Sparkles locks those graphs in `managed.json` and rejects direct writes with `409 profile-managed-graph`.

### Propose and review with valid time and server availability

Submit a museum claim occurrence with `POST /museum/claims`. Include the source revision, the N-Triples proposition string, idempotency key, and historical `validity` bounds. Sparkles stamps server-owned `ev:firstAvailableAt` automatically on the source revision and rejects caller-supplied availability timestamps with `400 invalid-proposal`, preventing backdating of when a claim entered the system ([valid-time profile](../../specs/C27-valid-time-profiles.md#43-local-availability-and-backdating)).

```sh
curl -fsS -X POST http://127.0.0.1:3030/museum/claims \
  -H 'Content-Type: application/json' \
  -d '{
    "idempotencyKey": "p3-register-1",
    "revisions": [{
      "key": "rev",
      "source": "https://museum.example/register-1",
      "sourceKey": "register-1",
      "content": { "text": "P3. Salt Marsh. Engraved by M. Vale." }
    }],
    "claims": [{
      "key": "claim",
      "occurrenceKey": "p3-engraver-1",
      "revision": { "key": "rev" },
      "proposition": "<https://museum.example/p3> <https://museum.example/engraver> <https://museum.example/mv>",
      "kind": "reported",
      "polarity": "positive",
      "author": "https://museum.example/registrar",
      "validity": {
        "start": {
          "kind": "known",
          "earliest": "1952-01-01T00:00:00Z",
          "latest": "1952-12-31T23:59:59Z",
          "precision": "urn:x-sparkles:valid-time:Year",
          "sourceValue": "1952"
        },
        "end": { "kind": "unbounded" },
        "normalization": {
          "status": "normalized",
          "method": "https://museum.example/methods/dates",
          "methodVersion": "1",
          "calendar": "urn:x-sparkles:valid-time:Gregorian"
        }
      }
    }]
  }'
```

Accept the claim under a configured review policy (`POST /museum/claims/review`), pinning `policyVersion`, `ifHead`, and the `targetDigest` returned by the proposal.

```sh
curl -fsS -X POST http://127.0.0.1:3030/museum/claims/review \
  -H 'Content-Type: application/json' \
  -d '{
    "policy": "catalog-credits",
    "policyVersion": 1,
    "ifHead": 2,
    "idempotencyKey": "review-p3-1",
    "decisions": [{
      "key": "d1",
      "target": "<claim-iri>",
      "targetDigest": "<claim-record-digest>",
      "disposition": "accepted"
    }]
  }'
```

Acceptance records an `ev:AcceptanceSupport` in the supports graph and projects `m:p3 m:engraver m:mv` into the policy's output graph. Point-in-time queries with `?at=` inspect the recorded revision at any commit, while valid-time queries filter half-open `[validFrom, validUntil)` intervals without altering `?at=` snapshot semantics.

### Withdraw a claim and verify last support

When archival review disproves the `register-1` entry without asserting a contrary claim in the same step, withdraw the claim occurrence via `POST /museum/claims/withdraw` using the claim IRI and its `recordDigest` ([evidence reviews](../../API.md#evidence-reviews)).

```sh
curl -fsS -X POST http://127.0.0.1:3030/museum/claims/withdraw \
  -H 'Content-Type: application/json' \
  -d '{
    "idempotencyKey": "withdraw-p3-1",
    "withdrawals": [{
      "key": "w1",
      "target": "<claim-iri>",
      "targetDigest": "<claim-record-digest>"
    }]
  }'
```

Sparkles records an `ev:Withdrawal` carrying `prov:invalidatedAtTime` (the commit timestamp) in the claim's graph and ends its live supports. Check how last-support accounting behaves in `changed`:

- When two accepted occurrences from independent registers support the same proposition, each owns a separate `ev:AcceptanceSupport`; withdrawing one ends only its support in `changed.supportsEnded` and leaves the projected triple intact in the output graph.
- When the final live support for `m:p3 m:engraver m:mv` ends, `changed.removed` lists the triple leaving the policy's output graph.
- A withdrawn claim cannot be accepted again (`409 target-withdrawn`); a new occurrence must be proposed instead, and `POST /museum/claims/dependents` locates assessments and community reports that depended on the withdrawn claim so downstream summaries refresh cleanly.

## Grants, privacy, costs, and evaluation

Operating memory and evidence workflows safely across teams and agents depends on four operational controls.

### Grants and access boundaries

| Operation | Required grants and safeguards |
|---|---|
| **Memory reads (`recall`, SPARQL)** | Evaluated through the caller's graph and triple grants; `reviewedOnly` isolates unreviewed inbox facts from readers. |
| **MCP writes (`assert_facts`, `sparql_update`)** | Require explicit opt-in (`--mcp-allow-update` and write grants on the target graph); setting `sparqlUpdates: "review"` in `memory.json` redirects `main` updates to `proposals.{agent}.updates`. |
| **Evidence review (`claims/review`)** | Needs read and update grants on the policy's decisions, supports, and output graphs, plus read access to the target, every linked evidence reference, and every negative claim in the policy boundary. Unreadable evidence returns `422 evidence-unavailable` so hidden records are not disclosed. |
| **Evidence withdrawal (`claims/withdraw`)** | Needs update grants on each claim's graph and on the output graph, plus read grants on the decisions, supports, and output graphs of every review policy so older supports end cleanly. |

Because acceptance projects a proposition into the policy's output graph, administrators must grant output-graph readers read access to the policy's evidence boundary. A review decision does not declassify restricted evidence.

### Privacy and redaction

- Running memory and evidence workflows without a model keeps all passages, quotes, and provenance strictly local to the Sparkles store with zero outbound requests.
- When ingestion or agent sync is enabled, `memory.redaction` applies regexes, optional PII and entropy detectors, allow lists, and exact secret filters under `redaction.serverIngest` (`redact` by default, or `refuse`) before text reaches storage or any model provider ([server-side extraction and redaction](../../ai/graphrag-and-ingestion.md#server-side-extraction-and-redaction)).
- Stage profiling (`RUST_LOG=warn,sparkles::ask::profile=debug`) logs bounded stage timings without recording questions, IRIs, prompts, or error payloads.

### Costs and budgets

- The deterministic core incurs zero model spend and zero token usage across `memory assert`, `memory recall`, `memory review`, `claims`, `claims/review`, `claims/withdraw`, `claims/resolve`, and SPARQL verification.
- Enabling the optional model layer (extraction, GraphRAG community reports, or Ask) charges configured model providers under `assistant.json` and GraphRAG daily and per-build token limits, query memory caps, and deadlines, while claim-proposal ingestion returns `already-proposed` on duplicate inputs without calling a model again.

### Evaluation checks

Validate evidence workflows with deterministic checks before enabling any model-assisted surface:

1. Run pinned SPARQL assertions against `snapshot:original` and `snapshot:corrected` (as in [testing the catalog query](README.md#test-the-catalog-query)) to verify both row values and row counts.
2. Call `POST /museum/claims/resolve` to verify that every cited passage, record digest, and selector resolves at its exact commit (up to the 64 MiB verification cap) and that durable holds protect referenced commits from compaction.
3. Assert `truncated: false`, non-empty quotes, matching `superseded[].reifier` chains, and expected removal of triples after their last live support ends.
4. When optional Ask is enabled over the museum dataset, compare generated SPARQL and `[cN]` citations against pinned ground-truth queries and review the [natural-language benchmark results](../../benchmarks/natural-language/RESULTS.md).

## Related tutorials and guides

- Follow the [museum catalog tutorial](README.md) for loading the fixtures and running the core branch, guard, and snapshot walkthrough.
- Follow the [museum ontology and validation tutorial](ontology-and-validation.md) for graph tracing, OWL reasoning previews, coverage and fallback, and SHACL validation baselines.
- Read [AI and agents](../../ai/README.md) and [Document ingestion, GraphRAG, and evidence](../../ai/graphrag-and-ingestion.md) for MCP setup, evidence settings, and GraphRAG configuration.
