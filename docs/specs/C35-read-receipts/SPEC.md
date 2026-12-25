# C35: Read receipts

[Status and phase summary](README.md)

## 1. Goals

An answer that leaves the page or program that asked for it loses its context. Sparkles
reports parts of that context in different places. `Sparkles-Commit` names the commit,
`Sparkles-Inferences` and `Sparkles-Reasoning` describe the inferences, the
`application/x-sparkles+json` metadata says whether a stream completed, and individual
routes have their own `truncated`, `partial` and `complete` members. Each client joins
them in its own way.

The read receipt is one object that carries this context for every kind of read.

* The engine, the HTTP API and the web UI use the same names and values.
* A receipt is small enough to store beside a result.
* Releases after `0.1.0` can add to it without a breaking change.

A receipt does not carry the query, its result or proof of either. The
[portable read receipt](../EXTENSION-DECISIONS.md#portable-read-receipts) proposal builds
those on this envelope. The receipt of a write is the commit receipt of
[CI](../CI-commit-identity.md).

## 2. The envelope

```json
{
  "version": 1,
  "dataset": "uni",
  "datasetId": "3f1c9a2e-7b4d-4c1e-9a55-0c2b8e61d7aa",
  "branch": "main",
  "commit": 42,
  "evidenceSource": "materialized",
  "effectiveReasoning": { "profile": "owl-rl", "freshness": "stale", "commitsSince": 3 },
  "completionStatus": "truncated",
  "caps": { "rows": 1000, "timeMs": 30000 }
}
```

| Member | Required | Meaning |
|---|---|---|
| `version` | yes | The number 1. |
| `dataset` | yes | The dataset's name at the time of the read, without a branch. |
| `datasetId` | no | The dataset's durable ID, which a rename keeps. |
| `branch` | yes | The branch's name, `main` included. |
| `branchId` | no | The branch's durable ID. On `main` it is the dataset's ID. |
| `commit` | yes | The sequence number of the commit the read resolved to. A selector such as `head` or a snapshot's name never appears. |
| `evidenceSource` | yes | The facts the answer was computed from, as described in section 2.1. |
| `effectiveReasoning` | yes | The resolved profile and its freshness, as described in section 2.2. |
| `completionStatus` | yes | Whether the answer is whole, as described in section 2.3. |
| `caps` | yes | The limits that applied, as described in section 2.4. |

Every integer lies between 0 and 9007199254740991, the largest that every JSON reader holds
exactly, and is written without a fraction or an exponent. The times in `validTime` also
go down to -9007199254740991. Dataset and branch IDs are UUIDs in their canonical form,
lowercase with hyphens, so that equal IDs are equal strings. Readers refuse other values,
and the Rust type does not write them.

The IDs are optional because a producer that knows only a name can still write a useful
receipt. A server includes both, since names can be reused and commit numbers are
meaningful only within one branch.

### 2.1 Evidence source

| Value | The answer was computed from |
|---|---|
| `asserted` | stored statements only, without the inferred graph |
| `materialized` | stored statements and the materialized inferences |
| `derived` | stored statements and facts derived while the query ran, which includes RDFS on read and OWL 2 QL rewriting |
| `mixed` | stored statements, materialized inferences and facts derived while the query ran |
| `classification` | a kept ontology classification |
| `external` | data outside the dataset too, such as a `SERVICE` endpoint |

The commit does not pin external data, so `external` takes precedence over the other
values. The set is open. The schema describes a string with examples rather than an
enumeration, and a client shows a value it does not know as given.

### 2.2 Effective reasoning

`profile` is the profile after the server has resolved its defaults and `auto`, or `none`
when the answer used no inferences. `freshness` describes the inferences at `commit`.

| Value | Meaning |
|---|---|
| `fresh` | The inferences are current. Facts derived while the query ran are always fresh. |
| `stale` | A commit since the materialization changed an input. `commitsSince` counts the commits when that is possible. |
| `unknown` | The store cannot tell. |
| `notApplicable` | The answer used no inferences. |

### 2.3 Completion status

| Value | Meaning |
|---|---|
| `complete` | The answer holds everything the request asked for. |
| `truncated` | The answer was cut at a row or byte limit. |
| `partial` | An input was left out, such as a source that did not answer. |
| `timedOut` | The read stopped at its time limit and returned what it had. |

When several apply, the producer reports the first of `timedOut`, `partial` and
`truncated`. A read that fails has an error response and no receipt. The set is closed,
because a client that met an unknown value could not tell whether the answer was whole.
The same reason closes the set of `freshness`.

### 2.4 Caps

`caps` has the optional members `rows`, `bytes` and `timeMs`. Each is the smallest limit
that applied, whether it came from the server, the caller's quota or the request. An
absent member means that no limit applied, and zero is a limit of zero. This differs from
the server's `limits`, where zero means unlimited. A `LIMIT` in the query text is part of
the question and is not a cap.

### 2.5 Reserved members

Version 1 names these optional members and fixes their JSON types, so that a later release
can give them values without changing the contract. Producers leave them out until Phase 3.

| Member | Type | Purpose |
|---|---|---|
| `meaningDigest` | string | The digest of the meaning reference the read was evaluated under, as `<algorithm>:<lowercase hex>`. The reference covers such inputs as the rule program and the resolved import closure. |
| `validTime` | object | The valid time the read selected, in the shape that [temporal select](../../API.md#temporal-select) returns. An interval's `start_ms` is less than its `end_ms`. The member is absent when the read selected none. |
| `invalidationToken` | string | An opaque digest of the read's footprint. Clients compare tokens for equality only. |
| `signature` | object | `algorithm`, `keyId` and `value`. The algorithm's name also fixes the canonical form of the signed bytes, which Phase 3 defines. |

## 3. Evolution

* A later release adds optional members only. A reader ignores members it does not know.
* A change to the meaning or type of a member, or a new required member, needs a new
  `version`. A reader refuses a version it does not know.
* The rule for unknown members covers the nested objects, `validTime` and `signature`
  included. The header of temporal select keeps its closed `validTime`.
* Producers write absent optional members by leaving them out. Readers refuse `null`, an
  array in place of an object and an object in place of an enumerated string.
* A program that stores or verifies a receipt keeps the bytes it received, because reading
  a receipt into a typed value drops the members that the program does not know.

## 4. Read states in the web UI

Every page names the state of a settled read with one of six values. An answered read
carries its receipt, and the other states carry a reason.

| State | Condition |
|---|---|
| `ready` | The answer is whole and current for its scope. |
| `stale` | The answer is whole, but its inferences are `stale` or `unknown`, or the scope follows the head and a newer commit is known. |
| `incomplete` | The completion status is not `complete`. This takes precedence over `stale`. |
| `unavailable` | There is no answer, or the answer belongs to another dataset, branch or commit than the page asked for. A page that knows the durable IDs compares them too. |
| `unauthorized` | The server answered `401` or `403`. |
| `unsupported` | The server answered `405`, `406` or `501`, or sent a receipt of an unknown version. |

A cancelled read has no state, because nothing on the page depends on it any more.

## 5. Access control

A receipt must not tell a caller more than the answer does. A producer leaves out
`commitsSince`, `meaningDigest` and `invalidationToken` when they would reveal changes to
graphs or triples that the caller's grants hide. A receipt is a description and grants no
access, so replaying one uses the permissions of the caller at that time.

## 6. Acceptance criteria

1. The Rust type, the OpenAPI schema and the web UI's reader accept and refuse the same
   fixtures in `testsuite/read-receipt/v1.json`.
2. A round trip through the Rust type preserves every member that version 1 describes.
3. The HTTP compatibility check passes without a new entry in `docs/api-breaks.toml`.
4. For Phase 2, each read route's receipt agrees with its response headers and result
   metadata, under restricted grants as well as full access.
5. For Phase 2, generating receipts adds no measurable latency to ordinary reads.
   Otherwise a request opts in to them.

## Provenance

The design draws on the Sparkles codebase and its existing API: commit identity
([CI](../CI-commit-identity.md)), inference freshness ([C08](../C08-inference-freshness.md)),
query-time reasoning ([F17](../F17-query-time-reasoning.md)) and valid-time selection
([C27](../C27-valid-time-profiles.md)). It uses no third-party source code.

## Outcome

Phase 1 is built.

* `crates/sparkles-core/src/read_receipt.rs` defines `ReadReceiptV1`, which `sparkles`
  exports as `sparkles::read_receipt`. Its structs can gain members without breaking Rust
  callers.
* The OpenAPI description has the schemas `ReadReceiptV1`, `EffectiveReasoning` and
  `ReadCaps`, and the TypeScript client has their generated types.
* `ui/src/lib/read-receipt.ts` holds the web UI's receipt reader, read scope and read
  states.
* JSON Schema cannot compare two members, so the schema names the ends of an interval in
  `x-sparkles-increasing`, which the contract tests' validator enforces.
* The shared fixtures run against the Rust type, the schema and the web UI's reader.

Phase 2 is built for SPARQL queries, stored-query runs and Graph Store reads.

* A request opts in with `receipt=true`, which acceptance criterion 5 allows, so other
  reads do no receipt work. The cost of a requested receipt has not been measured.
* The Sparkles JSON format carries the receipt in the metadata after its rows. Other
  formats carry the `Sparkles-Read-Receipt` header. HTTP trailers were not used, because
  browsers do not expose them. A streamed answer whose end could still change the
  completion status has no header, so a receipt never claims more than the server knows.
* `crates/sparkles-core/src/sparql/evidence.rs` finds the evidence of a query from its
  algebra and its dataset, before it runs. The evidence therefore describes what the
  query could read and not which facts a row depends on.
* The engine records a failure that `SERVICE SILENT` hid, which makes the answer
  `partial`. `timedOut` is not produced, because a query that runs out of time fails.
* Callers with restricted grants get no `commitsSince`, and callers who cannot read the
  inferred graph get no statement about inferences. The search for inferred quads reads
  the snapshot that the query ran on, which leaves out the quads that the caller's
  protections hide. The plan's reasons under `reasoning=auto` follow the same rules.
* The receipt and the `Sparkles-Inferences` header state one decision, which the server
  makes once the query has opened.
* The profile and freshness of a past state's inferences are `unknown`, because the
  dataset keeps only the record of its last materialization. The freshness is `stale`
  when `reasoning=auto` allowed a stale read and that record is not later than the commit
  read.
* A DESCRIBE derives facts while its answer is written. The engine marks such a query when
  it opens, so its receipt names the derivation before the answer has ended.
* `sparkles query --receipt` prints the receipt of a remote query on standard error, and
  the Rust client reads it into `ResponseMeta::read_receipt`.
* The web UI's query page shows the read state as a badge that opens the receipt, which
  can be copied and downloaded.

The specification names no verification endpoint, and a receipt without a signature has
nothing to verify. [Item 1771](../../ROADMAP-DETAILS.md#tier-5-backlog) covers the other
read routes and pages, the cost measurement and the values of the reserved members.
