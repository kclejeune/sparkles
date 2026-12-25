---
description: Check which Sparkles operations the source build supports and which limits affect a workflow.
---

# Capability matrix

This transitional status index is being retired as capability ratings and limits move into
each feature's guide. Start with the [feature index](FEATURES.md) to locate the guide for a
workflow, the [engine comparison](COMPARISON.md) for peer tradeoffs and the
[feature](guides-limitations.md) and [storage](architecture-limitations.md) limitation pages
for operational bounds. Existing routes and headings remain here while that transition
completes.

## Capability status

This matrix describes [features](FEATURES.md#status-compatibility-and-gaps) in the
experimental source build. Ratings carry no release, upgrade or performance
guarantee. Check the [compatibility boundaries](#compatibility-boundaries) and
[known gaps](#known-gaps) for limits that affect a particular application.

| Scope | What the rating means |
|---|---|
| Complete | The documented operation is available. This rating excludes optional extensions. |
| Core complete | The main workflow is available. Some secondary operations or edge cases have limited support or test coverage. |
| Partial | A usable subset is available, but a major part of the workflow is missing. |
| Early | Individual operations work in isolation. The full workflow is unavailable. |
| Planned | The source build does not offer this operation. |

### Querying and storage

| Capability | Scope | What to expect |
|---|---|---|
| [SPARQL Query and Update](querying/README.md#standards-conformance) | Complete | The listed SPARQL suites pass. [Graph Store requests](API.md#per-dataset-sparql-protocol-fuseki-compatible) have a separate HTTP contract. |
| [Formatting, linting and command-line tools](querying/formats-and-tooling.md#formatter-and-editor-support) | Complete | The CLI and language server check SPARQL. [Embedded queries](guides-limitations.md#querying) have narrower editor support. |
| [Join estimation and algorithms](internals/OPTIMIZATIONS.md#further-scan-and-filter-optimizations) | Core complete | The planner uses memory-mapped binary statistics, characteristic pairs, bounded key probes, degree caps, Leapfrog Triejoin and factorized join costing. Adaptive replanning and general factorized results remain open. |
| [Streaming and disk spill](querying/README.md#planning-and-execution) | Partial | Automatic mode streams queries, including those with initial bindings, when operators support streaming. Only eligible operators can [spill](querying/README.md#disk-spill). |
| [Incremental views and live queries](querying/incremental-views.md) | Core complete | Asynchronous table views run across branches and inferred data with WebSocket live queries, parallel passes, provenance, MCP, bindings and the web UI. Graph views and commit-time views remain open. |
| [Durable commits and dataset identity](storage/README.md#transactions-and-durability) | Complete | Persistent stores synchronize the write-ahead log before acknowledgement and support ordered small-write feeds with explicit backpressure. Previews consume no commit number. |
| [Storage, loading and compaction](storage/README.md#storage-and-indexes) | Core complete | Loads write Format 5 by default, with opt-in Format 6 partitioned vocabularies, virtual GSPO (`default-gspo-v1`), BP128 columns, Unix-only Format 7 LSM runs (`delta-runs-v1`) and library-level tiered segments. Server tier configuration remains open. |
| [Cold reads](internals/OPTIMIZATIONS.md#cold-reads) | Core complete | Vocabulary lookups use a sparse index when it fits in memory. Large [cold exports](specs/X07-cold-sparse-reads.md#dense-reads-at-101b) can still be costly. |
| [History, snapshots and branches](storage/README.md#versioning-and-history) | Core complete | Read, compare and merge retained revisions. A commit can remain in the catalog after the data needed to read it expires. |
| [Git export and import](storage/versioning.md#git-serialization-and-export) | Partial | Export a branch or import a Git ref into a separate branch. Sparkles cannot synchronize directly between servers. |

For a large [query](querying/README.md#sparql-queries-and-updates), inspect
the [executed plan](querying/README.md#explaining-queries). Connected groups of
up to 16 inputs and 128 join variables run dense bitmask dynamic programming.
Larger groups collapse eligible subject stars of at least three degree-1
constant-predicate spokes (excluding a single pure star), run dense DP when
collapsed to at most 16 inputs or DPccp up to 48 inputs and 128 join variables,
and fall back to greedy ordering beyond those limits.
A consumer that needs the whole answer defaults to eager execution. Inside
a write transaction, explicit automatic and streaming requests fail.

### Search and graph analysis

| Capability | Scope | What to expect |
|---|---|---|
| [Full-text search](search/README.md#full-text-search) | Core complete | Full-text search indexes quads and multi-field BM25F entity documents with CJK, Thai and Fuseki analyzers under caller-visible scoring. Facets, synonyms and suggestions remain separate extensions. |
| [Entity search](search/README.md#entity-search) | Core complete | Typeahead tolerates spelling errors, warms persistent branches in the background, reads retained commits via `at` and includes readable materialized facts when `inferences=true`. |
| [Vector search](search/README.md#vector-search-and-embeddings) | Core complete | Exact and approximate HNSW search support CLI `--quantization`, generation-scoped result caching, bounded catch-up and query deadlines. Rescoring cannot recover a candidate the graph search missed. |
| [Hybrid ranking](API.md#hybrid-text-and-vector-search) | Core complete | Reciprocal rank fusion combines authorized text and vector ranks, and memory searches exclude inferred hits before the limit when reasoning is disabled. Typeahead, spatial matches and graph paths do not feed this ranking. |
| [Paths and graph algorithms](search/README.md#path-search) | Core complete | Find [weighted or shortest paths](API.md#path-search) and run [graph algorithms](search/README.md#graph-algorithms). Background jobs report stage progress, the query editor completes `algo:` terms, and all six Graphalytics algorithms match the reference examples. |
| [GeoSPARQL](search/README.md#geosparql) | Complete | Spatial indexes support joins, nearest neighbours and operator-supplied datum shift grids via `--geo-grids`. Exact curve arithmetic, GML solids and 3D constructions are not adopted. |

The [vector index API](API.md#vector-indexes) and CLI (`--quantization`) accept
a `quantization` setting for HNSW traversal. Options include `sq8` (the
default), `f32`, `f16`, binary `bq` and product `pq`.

If a quantization table cannot fit in memory or the data are unsuitable,
traversal can use full precision and still be approximate. Sparkles caches
eligible search results per index generation and updates the graph in batches.
The [recall study](benchmarks/vector/RESULTS.md#vector-search) compares HNSW
with exact search on clustered cosine data. Check recall on the application’s
own vectors and distance metric before choosing a mode.

### Reasoning and validation

| Capability | Scope | What to expect |
|---|---|---|
| [Reasoning](reasoning/README.md#reasoning) | Core complete | Sparkles derives facts with RDFS, OWL 2 RL, Jena and Datalog rules, opt-in derived-layer storage, canonical `owl:sameAs` representatives, F13-maintained demand tables and QL rewriting. |
| [SHACL rules](reasoning/validation.md#shacl-rules) | Core complete | Maintained SHACL-AF and SPIN rules compile and update incrementally over F23, falling back to recomputation when rule bodies read outside maintained strata. |
| [Explanations](reasoning/README.md#explanations-entailment-diffs-and-justifications) | Partial | Inspect derivations and demand-table provenance, or ask why a bound fact is missing. Ask and the Rust evidence read contract support `reviewedOnly` filtering. |
| [Validation and forms](reasoning/validation.md#write-time-validation) | Core complete | SHACL and ShEx guards validate proposed writes, including incremental recursive SHACL and non-local SHACL-SPARQL constraints. [Nested forms](visualization/ontology-workbench.md#nested-forms-lists-and-alternatives) cannot edit every nested path or alternative. |
| [Schema discovery](reasoning/validation.md#schema-discovery-and-drafted-shapes) | Complete | Compare profiles and draft SHACL or ShEx shapes from observed data. Review the [drafting limits](#compatibility-boundaries) before enforcing a shape. |
| [OWL 2 ontology API](reasoning/owl-classification.md#owl-2-ontologies) | Core complete | Inspect, edit and compare axioms with narrower head fallbacks and `imports=fetch` across summary, check, entity, axiom, hierarchy and kept reads through the outbound policy. |
| [OWL 2 classification](reasoning/owl-classification.md#owl-2-classification) | Partial | EL, Horn-SHIQ and bounded DL runs may omit axioms. Check whole-input completeness even when the result covers all accepted axioms. |
| [Durable and automatic classification](API.md#automatic-classification) | Core complete | Run classification as a durable job with dedicated `--classify-memory-mb` budgets, off-writer snapshot preparation and submitter rechecks. Check the result’s commit before using it for a newer edit. |
| [Kept classification reads](API.md#reading-a-kept-classification) | Core complete | Reuse kept class hierarchies, property hierarchies and direct individual types across restarts with arbitrary-axiom frame justification links, including Python and Node.js kept-classification selectors. |
| [Ontology browser](visualization/ontology-workbench.md#ontology-browser) | Core complete | Browse hierarchies and edit axioms with write permission. Some property and individual views still rely on materialized facts. |
| [Ontology editor](visualization/ontology-workbench.md#ontology-editor) | Core complete | Edit Manchester syntax, review changes and collaborate on branches. Schema diagrams are read-only. |
| [Thesaurus editor](visualization/ontology-workbench.md#thesaurus-editor) | Core complete | Preview changes to SKOS concepts, hierarchies and mappings in scoped graphs. Large concept trees and inverse cross-dataset mappings remain limited. |
| [Visual SHACL shape editor](visualization/ontology-workbench.md#visual-shacl-shape-editor) | Complete | Author SHACL Core shapes and validate samples. The editor preserves unrecognized RDF alongside the fields it understands. |

The [OWL 2 RL test roster](DEVELOPMENT.md#conformance-suites) expects 97 of
102 verdicts to pass in each rule mode. Four conclusions have no checkable
axiom and one reflexive property inference differs. The [classification report](reasoning/owl-classification.md#completeness-partial-results-and-benchmarks)
describes the separate coverage and fallback rules for a class hierarchy.
Eligible edits can [reuse prior results](benchmarks/owl-dl.md#incremental-native-dl-and-horn-profiles).

### Server and security

| Capability | Scope | What to expect |
|---|---|---|
| [Server and Fuseki integration](server/README.md#server-and-protocols) | Core complete | Reuse standard SPARQL requests and translate supported configuration. GraphQL is read-only and the native server cannot load Java plugins. |
| [Reviewed updates and uploads](API.md#reviewed-updates-and-uploads) | Core complete | Conditional Apply, tagged uploads and SPARQL Update `If-Match` preconditions check the serving branch and head. Remaining UI previews beyond CSV and merges and remote CLI bulk previews stay on the [roadmap](ROADMAP.md). |
| [Protected merges and gate checks](API.md#required-gate-suites) | Core complete | Protected branches enforce gate suites, general merge requests, preview verdicts, SPARQL and SHACL lint checks, managed runs-graph registration and configurable bounds across HTTP, MCP, bindings and the web UI. CLI and C gate controls remain open. |
| [Access control and authentication](server/README.md#access-control-and-security) | Core complete | Restrict reads and writes by dataset, graph, branch, endpoint or triple, with partial-grant text scoring and MCP `sparkles:admin` scope challenges. Change feeds refuse data-dependent triple protections. |
| [Settings and declared prefixes](operations/README.md#settings-and-notifications) | Complete | Operators can lock settings. Declared prefixes supply completion in the CLI, language server and web UI. |
| [Resource catalog](server/README.md#resource-catalog) | Core complete | Register sources with resumable authenticated downloads, persistent manifests past commit pruning, search and OLS4 licence gates and vocabulary lock-bump proposals. Automatic remote mirroring remains deferred. |
| [Linked-data publishing](server/README.md#linked-data-publishing) | Complete | Serve HTML and bounded RDF descriptions under the caller’s permissions. The [publishing contract](specs/C32-linked-data-publishing/SPEC.md#outcome) covers server-local resources. |
| [Backups and operations](operations/README.md#operations) | Partial | Backup encryption is optional. An asynchronous replica follows one dataset’s `main` branch and requires manual promotion. |

### Agents and interfaces

| Capability | Scope | What to expect |
|---|---|---|
| [Ask, ingestion and agent memory](ai/README.md) | Core complete | Ask requires a configured model provider, grounds via redirects, aliases and `about` context with pinned disclosure footprints and prompt-cache billing, and can still misread questions despite valid SPARQL. C33 shape templates, composite tools and memory bindings are available. |
| [GraphRAG reports](ai/graphrag-and-ingestion.md#community-reports-graphrag) | Core complete | Generate, route and refresh community summaries for whole-graph questions. A dataset cannot keep separate report configurations for different audiences. |
| [Web graph, map and editing tools](visualization/explore-and-query.md) | Partial | Explore graphs, maps and query plans. The server does not stream live profiles or cache graph layouts. |
| [App shell and design system](visualization/ui-tour.md#app-shell-and-command-palette) | Complete | Open the command palette with `Ctrl+K` or `Cmd+K`. The web UI provides light and dark themes. |
| [Rust, Python, JVM and Node.js APIs](integrations/README.md#libraries-and-bindings) | Core complete | Build embedded libraries and typed HTTP clients from source. Transaction boundaries, administrative coverage and [Jena fallback](USAGE.md#jena-queries-and-updates) vary by binding. |

### Evidence and planned extensions

| Capability | Scope | What to expect |
|---|---|---|
| [Shared evidence and review records](ai/graphrag-and-ingestion.md#evidence-profile) | Complete | Record proposals, resolve shared entities, maintain Phase 1 and core Phase 2 analyses, reconcile foreign holds on schedule and after origin deletion, and withdraw claim support. |
| [Shared entity representation](ai/graphrag-and-ingestion.md#shared-entity-representation) | Complete | Resolve A01 entities over live C25 protected records, C27 availability, C26 publication and F22 freshness while validating through shipped SHACL shapes. |
| [Durable jobs and delivery](ai/graphrag-and-ingestion.md#durable-jobs) | Partial | Ready-time dispatch, submitter grant intersection, 30-day retention, maintained `analysis` publication and lease-fenced Git sync run on the control ledger with web UI and binding read, submit and cancel controls. Binding worker leases and CLI analysis commands remain open. |
| [Valid-time queries and event history](ai/graphrag-and-ingestion.md#valid-time-profile) | Complete | Record claim validity, stream bounded projections via `POST /{ds}/temporal/select` and bindings, browse event-time controls in the web UI and expire assessments under fenced jobs. |
| [Maintained analysis results](specs/F22-analysis-lifecycle.md) | Partial | Immutable run manifests, read dependencies, invalidation, expiry fencing and guarded full-recompute publication run over C26 `analysis` jobs. Worker operations, CLI analysis commands and incremental F13 maintenance remain open. |
| [Reports for distinct audiences](specs/C22b-report-configurations.md) | Planned | GraphRAG cannot share a budget across multiple report configurations for one dataset. |
| [ChatGPT-plan model access](specs/C28-chatgpt-model-access.md) | Planned | OpenAI-compatible providers use API keys. Sparkles cannot sign in with a personal ChatGPT plan. |
| [Batched updates and triggers](specs/C23-batched-updates-and-triggers.md) | Planned | The API does not offer user-defined commit triggers or batch execution through a shared writer. |
| [Additional query languages](specs/C24-json-query-languages.md) | Planned | Sparkles does not accept JSON node patterns, standalone Datalog queries or openCypher procedures. |
| [Query by example and notebooks](#known-gaps) | Planned | The visual query builder edits SPARQL. It lacks example-driven queries and notebooks. |
| [Local-first engine](#known-gaps) | Planned | The web UI needs a server. It cannot run a local RDF store in the browser through WebAssembly. |

## Compatibility boundaries

### Before changing builds

Check format compatibility offline with `sparkles migrate --check`. The
[upgrade guide](USAGE.md#upgrading-databases) explains which versions this build
can open. The proposed first release excludes pre-release stores and backups from
its migration window. Keep the writer build and original sources. For an unsupported
store, dump RDF with that build and load a fresh store.

### Before relying on a result

* The [CLI compatibility checks](DEVELOPMENT.md#implemented-compatibility-checks)
  cover selected output, channels and exit statuses for query, update, check and map.
* Predicate patterns count distinct subjects. `COUNT(*)` per predicate uses the
  ordinary indexes. Sparkles does not use [encoded IRIs or alternative block codecs](specs/X11-index-compression-and-predicate-patterns.md#phases-not-built).
* A query may fit in memory and exceed its response budget. At 10M triples,
  [SP²Bench q4](benchmarks/sp2bench/RESULTS.md#complete-answers-and-remaining-limits)
  returned 1.96 GB of TSV. The run raised `--max-result-mb` from 1 GiB to 4 GiB.

### Before enforcing shapes

* Sparkles omits `RESTRICTS` and `EXACTLY` reference syntax in
  [ShEx 2.2](specs/G02-shex/OUTCOME.md#roadmap-follow-ups-2026-10-12). Its [SHACL 1.2 implementation](specs/G03-shaclc.md#roadmap-follow-ups-2026-10-12)
  excludes reifier constraints, `sh:uniqueValuesFor`, `sh:subsetOf`, `sh:someValue`,
  `sh:rootClass`, `sh:singleLine` and custom functions.
* [Shape drafts](specs/C02-schema-discovery.md#roadmap-follow-ups-2026-10-12)
  link another class shape only at support 1. Patterns require all-string properties.
  Ranges use only inline numbers and dates. Drafts follow sequence paths one level
  deep. ShEx drafts leave sequence paths and date ranges as comments.

## Known gaps

These guides describe the limits that affect adoption. The [engine comparison](COMPARISON.md)
covers migration. The [benchmark summary](BENCHMARKS.md#known-tradeoffs)
covers measured costs, including [reader latency during group commit](benchmarks/writes/RESULTS.md#reader-tail-of-group-commit).
The [roadmap scope decisions](ROADMAP-DETAILS.md#scope-decisions-for-partially-complete-capabilities)
and [Wave G post-release scope](ROADMAP-DETAILS.md#wave-g-evidence-gated-breadth-and-distributed-operation)
record which capabilities remain intentionally bounded for the initial release,
including bounded OWL 2 DL classification with strict refusal, asynchronous
incremental views without commit-time triggers, full-recompute maintained
analyses and deferred replication, virtual graphs and additional query
languages.

| Decision | What to check |
|---|---|
| [Storage and execution](architecture-limitations.md#storage-and-durability) | Check compaction controls, resource limits and measurements at the intended scale. |
| [Versioning and history](architecture-limitations.md#versioning-and-branches) | Check retention, historical index support and branch administration before relying on replay. |
| [SPARQL and formats](guides-limitations.md#querying) | Check unsupported extensions, formats and editor operations. For wide joins, check how skew, limited sampling and limited adaptive replanning affect the plan. |
| [Search and graph algorithms](guides-limitations.md#search-and-ai) | Check update costs and recall as the index grows. Full-text facets, synonyms and suggestions, sparse retrieval and additional ranking methods remain separate extensions. |
| [GeoSPARQL](guides-limitations.md#search-and-ai) | Check supported coordinate systems and geometry types before importing spatial data. |
| [Reasoning and validation](guides-limitations.md#reasoning-and-validation) | Check equality handling, recomputation after edits, inference selection, DL coverage and shape constraints. |
| [Server and access control](guides-limitations.md#libraries-server-and-operations) | Check Fuseki extensions and the visibility of inferred facts under restricted access. |
| [AI and agents](guides-limitations.md#search-and-ai) | Check model accuracy, contextual entity linking, ingestion formats and report visibility. |
| [Web UI](guides-limitations.md#web-workbench) | Check which query patterns the visual builder can edit and the size of graphs it renders. |
| [Bindings and packaging](guides-limitations.md#libraries-server-and-operations) | Check target platforms, callback support and administrative APIs before selecting a binding. |
