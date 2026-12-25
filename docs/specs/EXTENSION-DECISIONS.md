# Extension decision records

This document records the engineering evaluation of the seven extension proposals evaluated ahead of Wave D (archived in [CHANGELOG.md](../../CHANGELOG.md#workbench-museum-guides-and-extension-decisions) and sequenced under [Wave G](../ROADMAP-DETAILS.md#wave-g-evidence-gated-breadth-and-distributed-operation)). Each proposal is evaluated against a concrete user task, the simplest existing way to perform that task in Sparkles today, a recommendation to pursue or defer, and the specific evidence required to reopen any deferred proposal or narrow an adopted one.

## Decision summary

| Proposal | Recommendation | Sequence and prerequisites | Related specs and items |
|---|---|---|---|
| [Portable read receipts](#portable-read-receipts) | Pursue | First extension in Wave G; verify inference/view overrides, freshness, schema, and displayed-result identity first. | [F22](F22-analysis-lifecycle.md), [U04](U04-live-query-profiling.md), [F06](F06-snapshots-and-point-in-time.md), [CI](CI-commit-identity.md); items 340, 27, 52 |
| [Executable answer contracts for merges](#executable-answer-contracts-for-merges) | Pursue | After portable read receipts and C31 merge requests (item 1139); builds directly on `sparkles::gate`. | [C31](C31-checks-and-protected-merges/README.md), [F24](F24-owl-classification/README.md), [U12](U12-ontology-workbench/README.md), [C33](C33-agent-platform-controls/README.md); items 459, 1139, 1730, 462 |
| [Lossless Arrow result batches](#lossless-arrow-result-batches) | Pursue | After shared cursor buffer credit consolidation under item 1306; qualify DuckDB and Polars round-trips first. | [F19](F19-mappings-and-virtual-graphs/README.md), [X14](X14-unified-executor/README.md), [P01](P01-python-bindings.md), [P04](P04-jvm-bindings/README.md), [P05](P05-node-bindings.md); items 465, 1306, 33 |
| [First changed answer across revisions](#first-changed-answer-across-revisions) | Defer | Reopen only after portable read receipts ship and multi-merge traces show external `--at` scripts fail. | [F06](F06-snapshots-and-point-in-time.md), [F13](F13-incremental-views-and-provenance.md), [F18](F18-explanations-and-entailment-diffs.md); items 52, 429, 285 |
| [Scoped retrieval explanations](#scoped-retrieval-explanations) | Defer | Reopen only after bounded text/vector ranking and items 1030 and 1031 qualify exact visible top-k. | [F04](F04-vector-search.md), [F08](F08-embeddings-on-write.md), [C17](C17-agent-memory.md), [F18](F18-explanations-and-entailment-diffs.md); items 464, 1030, 1031, 286 |
| [Federated read consistency records](#federated-read-consistency-records) | Defer | Reopen only after items 1125, 1340, and 1341 land and multi-Sparkles federation workloads need snapshot pins. | [G10](G10-service-enhancer.md), [X14](X14-unified-executor/README.md); items 1340, 1341, 1125 |
| [Offline answer reproductions](#offline-answer-reproductions) | Defer | Reopen only after portable read receipts and an F20 WebAssembly worker baseline exist. | [F20](F20-local-first-engine.md), [F06](F06-snapshots-and-point-in-time.md); items 44, 52 |

## Portable read receipts

### Real task

An analyst, curator, or automated agent saves a SPARQL `SELECT` or `ASK` result from the Workbench, CLI, or SDK and passes it to another reviewer or downstream pipeline. The recipient needs to confirm that the exact result came from a specific dataset, branch, commit, graph scope, reasoning configuration, and index or model generation, and to distinguish a complete deterministic result from a partial, expired, access-revoked, or volatile run.

### Simplest existing way today

A caller queries `sparkles log --format json` or inspects HTTP headers for `datasetId`, `branch`, and `commit`, pins a named snapshot with `sparkles snapshot create`, saves the query text and explicit flags beside the exported CSV or JSON result, and re-runs the query with `--at snapshot:<name>`. This manual assembly works for single-client scripts, but it omits effective server-side defaults (such as resolved reasoning profiles, freshness, view overrides, and index or model generations), does not standardize multiset comparison across Workbench, CLI, and SDKs, and conflates truncated, access-revoked, or volatile queries with ordinary answers.

### Recommendation

**Pursue first.** Portable read receipts form the shared contract that subsequent reproducibility features (*Executable answer contracts for merges*, *First changed answer across revisions*, and *Offline answer reproductions*) rely on. Starting here prevents each client and workflow from inventing incompatible metadata envelopes. [C35](C35-read-receipts/README.md) defines the envelope that these receipts extend.

### Adoption gate and narrowing criteria

Before prototyping, verify inference and view overrides, freshness reporting, output schema, and displayed-result identity. Adopt the prototype only if Workbench, CLI, and SDKs agree on result multisets and report observed order, revoked access, history expiry, query volatility (`NOW()`, `RAND()`, `UUID()`, `SERVICE`), and partial runs separately. If canonicalization or generation metadata adds measurable latency to ordinary reads, keep receipt generation opt-in via an explicit request header or CLI flag.

## First changed answer across revisions

### Real task

When a recurring query answer changes across a long branch history that includes merges, reverts, policy edits, or query revisions, a curator or operator needs to locate the exact first commit that altered the answer and obtain a reproducible witness of the transition.

### Simplest existing way today

An operator lists commits with `sparkles log --format json`, inspects quad deltas with `sparkles diff FROM TO`, and runs a short script calling `sparkles query --at commit:N` (or `sparkles reason diff`) across candidate revisions. Because Sparkles already supports `--at` reads and named snapshots across CLI and HTTP, linear-history investigations complete with a few lines of shell without new server endpoints.

### Recommendation

**Defer.** Native server-side replay across merge lineages, oscillating or reverted answers, access-policy changes, and compacted history gaps adds substantial execution-control and API surface before portable read receipts exist. External scripts over `--at` cover routine single-branch bisecting today.

### Evidence needed to reopen

Reopen this proposal only when all three conditions hold:

1. Portable read receipts have shipped and are verified across CLI, SDK, and Workbench.
2. Recorded traces from real multi-merge, revert, or access-policy evolution histories demonstrate that external `--at` scripting fails to isolate the first transition accurately or misses operational latency budgets.
3. A bounded prototype running under C29 memory and deadline budgets proves exact first-transition witnesses on change, revert, merge, and history-gap fixtures without unbounded replay cost.

## Executable answer contracts for merges

### Real task

Before merging a branch that edits ontology axioms, identity links, or cited claims, a team needs role-scoped assertions verifying that critical application queries preserve expected row multiplicities, unbound values, citations, freshness, and explicitly allowed diffs. Structural SHACL or ShEx validation alone cannot catch a shape-valid edit—such as an `owl:sameAs` alias linking two services—that silently pulls an unexpected dependency into a downstream policy query.

### Simplest existing way today

Protected branches already run `sparkles::gate` suites with pinned SHACL shapes, ShEx schemas, and standalone SPARQL checks ([C31](C31-checks-and-protected-merges/README.md)), and teams can run external CI scripts comparing `sparkles query --branch <review>` against `snapshot:<baseline>`. Existing gate checks do not evaluate role-scoped expectations without privilege escalation, do not express structured multiplicity, citation, or allowed-change contracts, and lack a pre-merge request object (item 1139).

### Recommendation

**Pursue after portable read receipts.** Executable answer contracts close a direct correctness gap between shape validity and semantic query stability on governed branches, and they extend the existing `sparkles::gate` and `C31` architecture rather than introducing an unrelated subsystem.

### Adoption gate and narrowing criteria

Validate portable read receipts first, then test access changes, moved branch heads, history expiry, and incomplete evaluations. Adopt only if a shape-valid answer break fails the gate, role-dependent expectations execute under the target role without privilege escalation, moved heads invalidate prior runs and trigger fresh checks, and partial evaluations cannot pass. Hold implementation behind C31 merge requests (item 1139) so gate results attach to one durable proposal record.

## Scoped retrieval explanations

### Real task

When hybrid text and vector retrieval (`recall` or `search_semantic`) omits an expected entity or ranks a weak candidate ahead of an asserted one, an AI engineer needs a breakdown of text and vector score contributions, inferred-graph eligibility, withdrawn citations, and top-k cutoff behavior without exposing protected candidates the caller cannot read.

### Simplest existing way today

An engineer runs `text:query` and `spk:vectorSearch` in separate SPARQL queries to inspect raw scores, passes `--include-superseded` to `sparkles memory recall` to view replaced or withdrawn citations, and uses `sparkles infer --why` or `--why-not` to inspect derived triples. Core retrieval still carries open foundational items: item 1031 (excluding the inferred graph *before* taking top-50 hits), item 1030 (propagating query deadlines to embedding requests), and Step 4 bounded text and graph-scoped vector ranking.

### Recommendation

**Defer.** Building an explanation surface over a ranking pipeline whose pre-limit filtering and bounded top-k execution are still changing would encode transient scoring artifacts and create high risk of information leaks across triple and graph access boundaries.

### Evidence needed to reopen

Reopen this proposal only when all three conditions hold:

1. Step 4 bounded text ranking across segments, graph-scoped vector and hybrid ranking, item 1030, and item 1031 are implemented and verified against exact visible top-k.
2. Concrete failure reports from the Wave E agent memory reference workflow show that separate text/vector queries and `recall --include-superseded` cannot diagnose real ranking or cutoff defects.
3. A security test specification proves that miss-versus-filter attribution and exact rescoring disclose zero existence, count, or score information about candidates hidden by caller grants.

## Federated read consistency records

### Real task

When a SPARQL query joins local graphs with remote `SERVICE` endpoints, an application needs a structured per-source record reporting snapshot identity, retry attempts, cache age, and uncertainty so callers can tell whether `SERVICE SILENT` produced an empty match or masked an unavailable endpoint.

### Simplest existing way today

Callers omit `SILENT` when remote failures must abort the query and inspect server access logs. Planned `G10` `SERVICE` cache and per-host metrics (item 1340) are not yet shipped. External SPARQL endpoints outside Sparkles rarely advertise snapshot or commit identifiers, limiting strict snapshot pinning to Sparkles-to-Sparkles federation or custom proxies.

### Recommendation

**Defer.** Core federation reliability and observability items—out-of-order SPARQL JSON response streaming (item 1125), `SERVICE` cache and per-host metrics (item 1340), and cancellation of in-flight `SERVICE` requests (item 1341)—deliver immediate value with much lower protocol complexity and must land before consistency metadata negotiation.

### Evidence needed to reopen

Reopen this proposal only when all three conditions hold:

1. Items 1125, 1340, and 1341 are complete and verified under in-flight cancellation and `SERVICE SILENT` failure cases.
2. At least one production or benchmark workload spanning multiple Sparkles instances (or snapshot-aware endpoints) demonstrates a concrete requirement to distinguish empty from unavailable under `SERVICE SILENT` or to reject unpinned remote reads that cannot be satisfied by strict non-`SILENT` queries and host metrics.
3. Prototype measurements confirm that snapshot-identity negotiation and retry metadata fit within the workload's round-trip latency budget.

## Offline answer reproductions

### Real task

An author exports a reviewed dataset slice and a pinned query from the CLI so a recipient can replay the query and verify the exact answer inside an offline browser WebAssembly worker without installing Sparkles or issuing any network requests.

### Simplest existing way today

An author exports the slice at a named snapshot (`sparkles dump --at snapshot:<name>` or `sparkles git write-tree`), packages the query and expected result, and lets the recipient verify locally using the single-binary `sparkles` CLI (or the offline A01 replay example in `crates/sparkles/examples/shared_entity_replay.rs` for evidence bundles). The WebAssembly engine ([F20](F20-local-first-engine.md), item 44) is currently specified but unbuilt.

### Recommendation

**Defer.** Browser-based offline reproduction depends on shipping a memory-bounded, cancellable WebAssembly build of the Sparkles query engine (item 44, XL effort) plus portable read receipts. Exporting snapshots and verifying with the native CLI or offline Rust replay already meets deterministic offline verification needs without duplicating execution infrastructure in WebAssembly.

### Evidence needed to reopen

Reopen this proposal only when all three conditions hold:

1. Portable read receipts are implemented and verified across CLI and SDKs.
2. An [F20](F20-local-first-engine.md) WebAssembly worker prototype compiles and executes a documented SPARQL and RDF subset within browser memory limits with prompt cancellation.
3. Concrete recipient environments where running the native CLI binary or inspecting a static report is prohibited justify the maintenance cost, and a prototype parity suite proves desktop answer equality, explicit missing-dependency reporting, and zero network requests during replay.

## Lossless Arrow result batches

### Real task

Analytics and data-science workflows in Python (`polars`, `duckdb`, `pyarrow`) and columnar pipelines consume large SPARQL `SELECT` result sets from Sparkles without paying per-cell foreign-function allocation overhead or losing RDF term fidelity (distinguishing IRIs, plain literals, language-tagged strings, typed scalars, and blank nodes).

### Simplest existing way today

Applications iterate row-by-row over the Python, Node.js, or JVM bindings and copy values into DataFrames, or export CSV/TSV/Parquet through the mapping and export paths ([F19](F19-mappings-and-virtual-graphs/README.md)). Row-wise FFI conversion adds per-cell overhead on large results (item 33), while plain CSV collapses RDF term kinds and datatypes (TSV preserves RDF term syntax but still requires text parsing).

### Recommendation

**Pursue after cursor buffer credit consolidation (item 1306).** Lossless Arrow C Data Interface streams and IPC directly unlock high-throughput DuckDB and Polars interoperability without introducing a second query language, provided cursor buffer lifetimes and memory limits are governed by the unified X14 credit contract first.

The Python package has a typed export with checked scalar conversions, dictionaries scoped to a batch and budgeted buffers that outlive the cursor ([P01](P01-python-bindings.md#typed-arrow-export)). The measurements below, IPC and the other bindings remain open.

### Adoption gate and narrowing criteria

Establish explicit byte limits and buffer lifetimes across language bindings under item 1306 before implementing Arrow batches. Adopt only if DuckDB and Polars round-trip nullable RDF term references, scoped recursive dictionaries, and checked scalar conversions losslessly, exported batches safely outlive closed cursors within configured byte caps, and measured copy and cancellation costs beat existing batched native iterators on large query results. If copy or dictionary-encoding overhead fails to improve over batched native iterators on 100k–1M row queries, narrow the scope to Arrow IPC file export alongside Parquet rather than live C-stream cursors.

## Provenance

These decision records synthesize Sparkles' existing design specifications ([CI](CI-commit-identity.md), [C17](C17-agent-memory.md), [C29](C29-bounded-view-preparation/README.md), [C31](C31-checks-and-protected-merges/README.md), [C33](C33-agent-platform-controls/README.md), [F04](F04-vector-search.md), [F06](F06-snapshots-and-point-in-time.md), [F08](F08-embeddings-on-write.md), [F13](F13-incremental-views-and-provenance.md), [F18](F18-explanations-and-entailment-diffs.md), [F19](F19-mappings-and-virtual-graphs/README.md), [F20](F20-local-first-engine.md), [F22](F22-analysis-lifecycle.md), [F24](F24-owl-classification/README.md), [G10](G10-service-enhancer.md), [P01](P01-python-bindings.md), [P04](P04-jvm-bindings/README.md), [P05](P05-node-bindings.md), [U04](U04-live-query-profiling.md), [U12](U12-ontology-workbench/README.md), and [X14](X14-unified-executor/README.md)) and record each proposal's adoption gates and reopen criteria in the sections above, with the archived decision summary recorded in [CHANGELOG.md](../../CHANGELOG.md#workbench-museum-guides-and-extension-decisions). No external third-party source code was adopted for this document.
