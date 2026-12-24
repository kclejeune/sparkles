---
description: Core design principles and capability index covering SPARQL querying, OWL 2 reasoning, SHACL and ShEx validation, search, versioned branches, AI agents, and the web workbench.
---

# Features

## Design principles

Sparkles is built to feel cohesive end to end, pairing semantic web standards with modern database engineering. Four core design principles guide the engine and tooling:

- **Shared core across CLI, server, and bindings.** Semantic web stacks often split across separate stores, external reasoners, and divergent client libraries, causing subtle drift between local scripts, embedded apps, and production services. Running storage, querying, reasoning, validation, search, and versioning in one [Jena-inspired Rust core](ARCHITECTURE.md) gives the CLI, [Fuseki-compatible HTTP server](COMPARISON.md#fuseki-migration-checklist), MCP server, and [Apache Jena, rdflib, and RDF/JS bindings](integrations/README.md#libraries-and-bindings) identical semantics.
- **Performance as a foundation.** Slow queries, multi-minute ontology classifications, and heavy memory footprints force interactive work into batch jobs. Compressed columnar storage, streaming execution with disk spill, and native Rust classification keep reasoning, diffs, and search fast enough to run live while authoring ([benchmarks](BENCHMARKS.md)).
- **Data and schemas versioned together.** In an RDF graph, editing a class axiom or validation shape can change query answers even when the data stays the same. [Naming branches, pinning commits, and diffing graphs](storage/versioning.md) treat schema and data changes as one unit so teams can inspect inferred effects and test application queries before merging.
- **First-class developer and curator tooling.** Ontology authors and application engineers rarely share one workflow, leaving schemas disconnected from the services that query them. Shipping the formatter, linter, [language server](editors.md), and [browser workbench](visualization/ui-tour.md) in the same binary as the database keeps both roles working against the same live graph ([getting started](GETTING-STARTED.md)).

## Status, compatibility and gaps

The [Sparkles build report](USAGE.md#inspect-a-build) lists enabled features and
readable file versions. The [compatibility checks](DEVELOPMENT.md#implemented-compatibility-checks)
cover HTTP, command lines, Rust exports and mapped binding signatures.

Review the [capability matrix](CAPABILITIES.md#capability-status), [compatibility boundaries](CAPABILITIES.md#compatibility-boundaries), and [known gaps](CAPABILITIES.md#known-gaps) before migrating a workload. Planned work is tracked in the [roadmap](ROADMAP.md) and [design specifications](specs/README.md).

## Querying

Run SPARQL locally, over HTTP or through an embedded library. To see how an
edit affects an application, [compare the same query across two revisions](API.md#comparing-a-query-between-two-states).
The comparison shows which rows were added or removed, even when the total
count stayed the same.

[Preview an update, load, patch or inference run](USAGE.md#previewing-a-write) before applying it.
[Reviewed updates and uploads](API.md#reviewed-updates-and-uploads) can require
the branch and its latest commit to match the version that was reviewed.

A [SPARQL query](querying/README.md#sparql-queries-and-updates) can read from
another endpoint through `SERVICE`. Administrators can [configure the cache](API.md#service-cache)
and inspect request counts and time by endpoint host. An [incremental view](querying/incremental-views.md)
tracks changes to table queries across branches and inferred data with
`view:witness` and `view:why` provenance, multi-threaded maintenance passes, and
exact IRI-pattern grant containment and explicit `view:{name}` grants. The server streams live
queries over SSE and WebSocket under global live-query caps and streams Rust
library reads in bounded chunks. A live query resumes from its last complete
answer even when a replacement spans several pages. Python, Node.js and JVM
clients can manage views and follow live changes. MCP sessions can watch
queries and read the resulting resources.
Check [standards coverage](querying/README.md#standards-conformance)
and [aggregate errors](querying/README.md#aggregate-errors) when porting a query.
The [command-line tools](querying/formats-and-tooling.md#command-line) and
[editor support](querying/formats-and-tooling.md#formatter-and-editor-support)
help check syntax before execution. The [native JSON format](API.md#applicationx-sparklesjson-ui-result-format)
returns a graph in `triples` or a dataset in `quads` for both collected and streamed answers.

For joins on several variables, [query execution](querying/README.md#planning-and-execution)
reads memory-mapped binary planner statistics (`stats.bin`), characteristic
pairs, bounded key probes and single-pattern degree caps, counts matching
tuples without storing every pair of rows, balances wide basic graph
patterns and costs factorized joins. Collection and streaming share a pull
executor, and automatic mode streams queries including those with initial
bindings when operators support streaming. Query operators, grouping, sort-key
decoding, spill files, MCP compact pages and language-binding result buffers
charge allocations to the originating query credit, and large sorts and deep
offsets [spill sorted runs](querying/README.md#disk-spill) within the query’s
memory budget. Outbound `SERVICE` and `LOAD` defaults cap responses at `32 MiB`
and per-query transfer at `128 MiB`.

## Storage and history

A commit number identifies a revision, and reading it requires retained data.
Pin a [named snapshot](storage/versioning.md#time-travel-and-snapshots)
before compaction when an earlier answer must stay readable across rewrites.
Include the text index when the query uses full-text search.

[Branches](storage/versioning.md#branches-and-merges) isolate proposed changes and
enforce logical transaction ownership across bindings, while `sparkles check` retries
live integrity checks across compaction switches and history retirement.
Compare the graphs before merging, follow the [change feed](storage/versioning.md#diffs-change-feeds-and-history-queries)
or [sync with Git](storage/versioning.md#git-serialization-and-export).
Each dataset can use its own repository root. Signed webhooks queue the newest
push for each ref, subject to a per-remote delivery limit.

[ROBOT-compatible chains](reasoning/owl-classification.md#dl-query-and-robot-commands)
read files, local stores or server datasets. A chain can publish its final
axiom changes as one conditional server edit.
Account for retained data when setting [storage quotas](storage/README.md#dataset-storage-quotas).
The [storage guide](storage/README.md#storage-and-indexes) covers loading,
[adaptive and embedded compaction](USAGE.md#automatic-compaction), ordered IRI tail extension, sparse vocabulary digest
checks and Node.js compaction progress hooks. Opt-in
[Format 6 partitioned vocabularies](specs/X16-storage-consolidation/README.md),
[virtual GSPO for default graphs, BP128 column compression and Unix-only Format 7 LSM runs with single-copy deltas](storage/README.md#storage-and-indexes),
and library-level [tiered hot and cold segments](specs/X17-tiered-segments/README.md)
with lazy dataset opening and idle unloading extend the storage layer, while
ordered small-write feeds with explicit backpressure are enabled via the
`Sparkles-Write-Source` request header.

## Search and graph analysis

Sparkles separates entity lookup from document and semantic retrieval. Use
[entity search](search/README.md#entity-search) for incomplete or mistyped names
at the branch head, and [full-text search](search/README.md#full-text-search)
for BM25 and multi-field BM25F entity scoring with CJK, Thai and Fuseki
analyzers under caller-visible partial-grant scoring. A
[vector search](search/README.md#vector-search-and-embeddings) ranks up to `k`
hits per query with configurable quantization, generation-scoped result caching,
bounded live catch-up and query deadline propagation. Duplicate input rows can
produce more than `k` solutions. The [hybrid example](search/README.md#vector-search-and-embeddings)
combines text and vector ranks using supplied vectors without a model call, and
memory searches exclude the inferred graph before applying the top-k limit when
reasoning is disabled.

[Path search](search/README.md#path-search) returns the edges connecting two
resources. [Graph algorithms](search/README.md#graph-algorithms) find communities
and rank nodes. The [Graphalytics tests](../testsuite/graphalytics/README.md)
compare six algorithms on the directed and undirected examples. [GeoSPARQL](search/README.md#geosparql) answers spatial joins
and nearest-neighbour queries with operator-supplied datum shift grids loaded
through `--geo-grids`.

[Stored mappings](API.md#stored-mappings) preserve JSON number spellings.
Long writes return a cancellable task when the caller can read the whole branch.

## Reasoning, validation and schema

When `Portrait` is a subclass of `Painting`, [RDFS inference](reasoning/README.md#reasoning)
includes portraits in a query for paintings without duplicating asserted triples.
[RDFS on read](API.md#rdfs-on-read) covers repeated paths, DESCRIBE and Graph Store
reads. [Import policies](API.md#input-graphs-and-imports) map ontology locations,
skip individual imports and bound traversal.
Materialization supports an opt-in separate derived-fact layer alongside default
graph storage, canonical `owl:sameAs` representatives across materialization and
demand, and incremental equality maintenance. An explanation traces a derived
fact to the assertions and rules that support it, backed by compact columnar
derivation records, `inferences = "supported"` triple protections,
`reviewedOnly` filtering in Ask and the Rust evidence read contract,
F13-maintained query-time reasoning tables with `why` provenance and stratified maintenance over negative rule dependencies.
The OWL RL profile runs [DL-safe SWRL rules](reasoning/README.md#dl-safe-swrl-rules)
during materialization and on demand, and `DESCRIBE` derives facts under demand reasoning.
Rules share equality and property chains with the rest of the profile. OWL 2 QL rewrites
queries at evaluation time with charged fallback schema closure.
The server can [lock a dataset's query defaults](API.md#automatic-choice) while
allowing individual queries to request asserted data alone.

[Classify an ontology](reasoning/owl-classification.md#owl-2-ontologies) to find
class, property and individual relationships under pre-allocation memory
admission, configurable terminology triple budgets (`--max-ontology-triples`)
and dedicated durable classification budgets (`--classify-memory-mb`) with
off-writer publication, persisted kept property hierarchies and direct
individual types across restarts, arbitrary-axiom justification links and
submitter rechecks. The [report](reasoning/owl-classification.md#completeness-partial-results-and-benchmarks)
distinguishes coverage of accepted axioms from coverage of the whole input.
Strict mode rejects incomplete results, and merge gates run `chk:UnsatisfiableClassesCheck`
over the fail-closed terminology reader. [Core Horn bounds and definition projection](reasoning/optimizations.md#horn-bounds-and-module-fallback-for-dl)
bound classification memory while parallelizing projection reconstruction, index
posting builds and teardown. Ontology reads support `imports=fetch`
across summary, check, entity, axiom, hierarchy and kept routes, and also read
the OWL form of [OML models](reasoning/owl-classification.md#oml-and-opencaesar-models).

Use [SHACL](reasoning/validation.md#shacl) or [ShEx](reasoning/validation.md#shex)
to check a proposed write against constraints, including incremental validation
for recursive SHACL shapes and non-local SHACL-SPARQL constraints.
[Draft shapes](reasoning/validation.md#schema-discovery-and-drafted-shapes)
from existing data and review the [limits](CAPABILITIES.md#compatibility-boundaries)
before enforcing them. Maintained [SHACL rules](reasoning/validation.md#shacl-rules)
and SPIN rules derive and update additional triples.

## Server and security

Existing SPARQL and Graph Store clients can reuse the HTTP endpoint after checking
the [Fuseki migration checklist](COMPARISON.md#fuseki-migration-checklist). The
[server](server/README.md#server-and-protocols) also offers
[stored queries and updates](USAGE.md#stored-queries) and
read-only GraphQL. Configure [access grants](server/README.md#access-control-and-security)
before exposing a dataset beyond loopback.

Register sources in the [resource catalog](server/README.md#resource-catalog)
with resumable authenticated downloads, persistent source manifests retained
past commit pruning, redistribution licence gates on search and OLS4 discovery,
and vocabulary lock-bump proposals. Protected branches enforce
[required gate suites](API.md#required-gate-suites), general merge requests,
merge preview verdicts, SPARQL and SHACL lint checks, managed runs-graph
registration and configurable gate budgets before merging changes.
[Linked-data publishing](server/README.md#linked-data-publishing)
lets browsers and RDF clients request different representations of a resource.

## AI and agents

Answers can carry source citations tied to specific commits. The
[memory example](ai/README.md#agent-memory) records a fact with a citation and
recalls it without a model, backed by transport-free `AgentMemory` in the
`sparkles` crate, C33 shape templates, composite agent tools and CLI, MCP,
Python (`sparkles` and `sparkles.aio`) and TypeScript memory parity. [Evidence and reviews](ai/graphrag-and-ingestion.md#evidence-profile)
manage commit-pinned claims, shared entity resolution over live protected records,
deleted-origin foreign holds and scheduled hold reconciliation.
[Validity dates](ai/graphrag-and-ingestion.md#valid-time-profile)
record when a claim held, and [`POST /{ds}/temporal/select`](API.md#temporal-select)
streams bounded validity projections at a pinned commit. Query, Explore,
Python, Node.js and JVM expose the same selection. Observation deadlines
invalidate maintained assessments without deleting historical evidence.

[MCP](ai/README.md#mcp-server) exposes tools by profile and emits
`sparkles:admin` scope challenges when an operation requires administrative
rights. Writes require separate opt-in and permission. [Ask](ai/README.md#questions-in-plain-language)
uses a configured model to propose SPARQL, grounds entities through dataset
redirects, aliases and structured page `about` context, pins stored disclosure
footprints and reports prompt-cache billing and diagnostics. Review the query
and sources in the [payments team example](visualization/ui-tour.md#ask-graphrag-and-agent-memory).
[Stage diagnostics](ai/README.md#ask-stage-diagnostics) separate model calls from execution.

[Document ingestion](ai/graphrag-and-ingestion.md#document-ingestion) extracts
text for search. [GraphRAG reports](ai/graphrag-and-ingestion.md#community-reports-graphrag)
summarize communities and mark deferred reports stale when budgets pause a refresh
over changed evidence. The [jobs guide](ai/graphrag-and-ingestion.md#durable-jobs)
covers ready-time dispatch, submitter grant intersection, 30-day terminal retention,
durable `analysis` recomputation with privacy-preserving cancellation and work that must
survive a restart.

## Visualization and editing

The workbench provides dedicated views for reading, modeling and reviewing edits.
Inspect an entity in the [ontology browser](visualization/ontology-workbench.md#ontology-browser),
edit class axioms in the [ontology editor](visualization/ontology-workbench.md#ontology-editor),
or curate labels and mappings in the [SKOS editor](visualization/ontology-workbench.md#thesaurus-editor).
Review a proposed merge through a [change request](API.md#change-requests).
The [Review tab](visualization/ontology-workbench.md#ontology-review) converts
Manchester documents, previews refactorings and compares classified revisions
across branches. It displays observed counts on a read-only schema diagram and offers external
DL classification and checked native explanations.
Frames display checked supports within the server's byte and time budgets.
Editors use branch grants
and reserve catalog IRIs on main. Browse searches retained revisions and
reports the freshness of materialized inferences.

The [shape editor](visualization/ontology-workbench.md#visual-shacl-shape-editor)
defines constraints. [Nested forms](visualization/ontology-workbench.md#nested-forms-lists-and-alternatives)
use them to edit records in a selected graph. Forms and guarded Rust queries
share [read-view preparation limits](server/README.md#read-view-preparation-limits)
across permission checks and physical reads. Reviewed fixes check the branch identity
and commit before writing. The [web UI](visualization/ui-tour.md)
has a [command palette](visualization/ui-tour.md#app-shell-and-command-palette). Inspect relationships
in [Explore](visualization/explore-and-query.md#explore) and locations on
[maps](visualization/explore-and-query.md#maps).

The dataset page manages views, streams live results, lists running queries and
cancels individual executions. Administrators inspect durable jobs and deliveries,
retry failures and configure SHACL and ShEx guards together. Branch pages list
required suites and gate runs. Merge previews distinguish failed checks from
write validation and bind an override to the reviewed branch heads.

Explore applies the selected branch to maps and facets. Short date ranges show
monthly counts. Query helpers use the selected reasoning mode and profile, and
**Why?** opens an explanation for a derived triple bound by a result row.

## Libraries and integrations

A persistent dataset stays locked while its owning process holds it open, so the
choice between an [embedded library and an HTTP client](integrations/README.md#libraries-and-bindings)
depends on how many processes share the store.

| Application | Access |
|---|---|
| One process owns the files | Embed Sparkles in [Rust](USAGE.md#embedding-the-library), [Python](USAGE.md#python), [Node.js](USAGE.md#javascript-and-typescript) or the [JVM](USAGE.md#jvm-apache-jena). Some Jena queries fall back to ARQ. |
| Several processes need the same data | Let the server own the files. Connect over SPARQL HTTP or the typed [Rust](USAGE.md#rust-client), [Python](USAGE.md#python), [Java](USAGE.md#jvm-apache-jena) and [TypeScript](USAGE.md#javascript-and-typescript) HTTP clients. |

Python, Node.js and JVM transactions compute graph statistics on their private
snapshot and map engine errors through canonical `ErrorCategory` codes.
[Async Python (`sparkles.aio`)](USAGE.md#async-datasets-and-cursors) exposes
all 26 `Dataset` handles alongside bulk loads, patches, mappings, clones and
backups. The [package workflows](DEVELOPMENT.md#releases)
cover x64 and arm64 on Linux, macOS and Windows. Public registry verification is pending.

The [CLI](USAGE.md#load-and-query-rdf) and [Rust client](USAGE.md#graph-store-uploads-and-the-admin-api)
stream remote RDF loads and patches with checked write receipts. Replaying
a one-shot input requires explicit staging.

## Deployment and operations

[Versioned deployments](USAGE.md#deployment-limits) set and lock server limits.
Automatic caches and the query pool share a startup estimate of Linux cgroup
headroom. The [memory report](API.md#query-memory-pool) also shows the current estimate.

[Readiness](operations/README.md#startup-and-shutdown) reports log replay progress
and identifies unavailable full-text, vector and spatial indexes. Affected datasets
continue serving ordinary RDF reads and writes.

An [asynchronous replica](operations/README.md#replication) follows one
dataset’s `main` branch and can lag behind the primary. An operator must
promote the replica during failover. [Incremental backups](operations/README.md#backups)
cover individual datasets, multi-dataset runs, whole-server state, dataset index policy
and failed view preservation, optional retained history, verified repository copies,
create-only object-store conformance probes, [S3 Object Lock recovery](USAGE.md#recover-protected-s3-versions) through Rust, the CLI and HTTP
and optional encryption, while live data files require host storage encryption.

Whole-server backups retain named pins with history enabled and
[omit non-main branches](specs/F09-branches-and-merges.md#branch-aware-backups).
[Standalone branch backups](operations/README.md#test-a-restore) exclude main's
job settings and pending deliveries.

[Deployment options](operations/README.md#deployment) include NixOS, Docker
and Helm. [Server candidates](DEVELOPMENT.md#server-artifact-candidates) cover
Linux with glibc or static musl, macOS and Windows. Local embeddings, OCR and
backup encryption require runtime configuration.
[Shared resource limits](operations/README.md#memory-and-resource-limits)
cover query work, retained caches and disk reservations on each filesystem.
Check
[observability](operations/README.md#observability) before sizing a
deployment. The [engine comparison](COMPARISON.md) and [benchmark reports](BENCHMARKS.md)
describe migration choices and measured tradeoffs.
