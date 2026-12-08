---
description: The Sparkles capability matrix, compatibility boundaries and known gaps, with links to the guide for each feature category.
---

# Features

Sparkles provides an RDF store, query engine, server and embedded libraries. The
category guides below describe current capabilities, configuration, usage and limits.
The standard server includes local embeddings, OCR support and encrypted repositories.
Models, OCR libraries and encrypted repository keys require runtime configuration.
The [capability matrix](#capability-status) grades each area on a five-tier maturity
scale from planned through complete. The [roadmap](ROADMAP.md) gives the path to
completing the remaining phases, and the [design specs](specs/README.md) explain their
contracts and decisions.

* [Querying](#querying)
* [Storage and history](#storage-and-history)
* [Search and graph analysis](#search-and-graph-analysis)
* [Reasoning and validation](#reasoning-validation-and-schema)
* [Server and security](#server-and-security)
* [AI and agents](#ai-and-agents)
* [Visualization and editing](#visualization-and-editing)
* [Libraries and integrations](#libraries-and-integrations)
* [Deployment and operations](#deployment-and-operations)
* [Capability status](#capability-status)
* [Compatibility boundaries](#compatibility-boundaries)
* [Known gaps](#known-gaps)

## Feature categories

### Querying

Sparkles evaluates [SPARQL Query and Update](querying/README.md#sparql-queries-and-updates)
with supported ARQ extensions, federation, query plans and incremental views.
[Standards conformance](querying/README.md#standards-conformance) covers the reference
evaluator and differential checks, and the querying guide also documents the
[command line](querying/formats-and-tooling.md#command-line) and
[formatting and editor support](querying/formats-and-tooling.md#formatter-and-editor-support).
The CLI can [preview SPARQL updates](USAGE.md#previewing-a-write) against local
databases and branches.
Error handling for MIN, MAX, AVG and GROUP_CONCAT defaults to Jena's behaviour under the
[aggregate errors](querying/README.md#aggregate-errors) setting, and AVG over integer and
decimal inputs matches ARQ's division precision in queries and maintained views.
Eager and streaming operators apply memory limits to vocabulary decoding and preserve
the original error when a decode is refused.

### Storage and history

Sparkles loads RDF into [compressed indexes](storage/README.md#storage-and-indexes) with durable
transactions, compaction, clones and integrity checks.
[Dataset storage quotas](storage/README.md#dataset-storage-quotas) cover all branches
and exclude unused space in their write-ahead logs, delta vocabularies, annotations
and open change-log segments.
[History and branches](storage/README.md#versioning-and-history) provide retained
commits, time travel, diffs, change feeds, RDF Patch and merge review, including nested
triple terms in HTTP history and diff filters. Snapshots share persistent maps and vectors
with the writer. A write copies the nodes on the path to each entry it changes, and a
removal can also copy a neighbouring node at each level, as
[X16](specs/X16-storage-consolidation/SPEC.md#item-1152-outcome) describes. Rust branch
administration refuses with a conflict when the calling thread already holds a needed
write transaction, leaving that transaction usable.

### Search and graph analysis

Sparkles combines [full-text, vector and hybrid search](search/README.md#search) with SPARQL
patterns, path search and graph algorithms. [GeoSPARQL](search/README.md#geosparql)
adds geometry functions, spatial indexes, joins and nearest-neighbour ordering within
the documented geometry and query limits.

### Reasoning, validation and schema

Sparkles derives facts with [RDFS, OWL 2 RL, OWL 2 QL, Jena rules and Datalog clauses](reasoning/README.md#reasoning)
or [SHACL and SPIN rules](reasoning/validation.md#shacl-rules), produces explanations, and
reads, checks, edits and classifies [OWL 2 ontologies](reasoning/owl-classification.md#owl-2-ontologies)
(including the OWL form of [OML models](reasoning/owl-classification.md#oml-and-opencaesar-models)).
Classification reads assertions by default and selects rooted and counting attempts
from the input. Explicit EL-only mode preserves ELK taxonomy compatibility.
`sparkles infer run` materializes rule inferences and can check for inconsistencies afterward.
Validation covers [SHACL](reasoning/validation.md#shacl),
[ShEx](reasoning/validation.md#shex) and write guards alongside
[schema discovery and drafted shapes](reasoning/validation.md#schema-discovery-and-drafted-shapes)
from existing data. ShEx write guards verify copied schemas before installation or reuse,
and legacy configurations without a copy digest validate the head in full at install.
`sparkles shacl validate` checks a database or data files against a shapes file.

### Server and security

The server implements [SPARQL and Graph Store protocols](server/README.md#server-and-protocols),
GraphQL and stored queries, with supported Fuseki administration and configuration.
[Access controls](server/README.md#access-control-and-security) cover datasets,
graphs and triples, with OIDC and API-token authentication.

### AI and agents

Sparkles connects agents through [MCP](ai/README.md#mcp-server) with scoped tool profiles
(`explore`, `memory`, `admin`), the `ask` tool, semantic search (`search_semantic`),
bounded entity linking, policy-driven `sparql_update` approval queues, scratch-branch
handoff between principals and caller-scoped data-change resource subscriptions. It turns
[plain-language questions into checked queries](ai/README.md#questions-in-plain-language)
grounded in entity predicate usage, keeps [cited agent memory](ai/README.md#agent-memory),
ingests Markdown, HTML, PDF and Office documents through
[document ingestion](ai/graphrag-and-ingestion.md#document-ingestion) and builds
[GraphRAG community reports](ai/graphrag-and-ingestion.md#community-reports-graphrag).

Anthropic providers cache stable prompt prefixes by default with separate cache pricing,
and [Ask stage diagnostics](ai/README.md#ask-stage-diagnostics) break down grounding,
tool and execution timings while surfacing ambiguous mentions early. The web UI runs
questions in an [Ask thread](ai/README.md#the-ask-thread) at `/ui/ask`
([screenshot](images/ask-answer.png)) or as a `Shift+A` drawer beside any page
([screenshot](images/ask-drawer.png)), with folded queries, rows, sources, follow-ups
and saved thread history.

### Visualization and editing

The embedded [web UI](visualization/README.md#web-ui) edits queries, inspects result tables,
graphs and plans, and navigates connected data through [Explore](visualization/explore-and-query.md#explore),
[maps](visualization/explore-and-query.md#maps), history views and validation overlays. Every page
shares one [app shell](visualization/README.md#app-shell) with WCAG AA light and dark
tokens, a responsive navigation rail and a `Ctrl+K` / `Cmd+K` command palette
(`>`, `@`, `#`, `?` filter commands, entities, datasets and saved queries).

For schema and vocabulary authoring, the [ontology editor](visualization/ontology-workbench.md#ontology-editor)
edits OWL classes, properties, individuals and annotations as previewed commits beside
asserted and inferred views, with DL Query, per-entity commit history, Web Annotation
discussion threads, entity and subtree watches (with optional email notifications),
[vocabulary change requests](API.md#change-requests) with editor, reviewer and approver
roles, bulk
edits up to 1,000 changes per commit and an Imports closure manager with OASIS XML
catalog support. The [ontology browser](visualization/ontology-workbench.md#ontology-browser) gives
each entity a dedicated page with linked Manchester prose and inline edit mode, the
[thesaurus editor](visualization/ontology-workbench.md#thesaurus-editor) manages SKOS and SKOS-XL
hierarchies against SKOS integrity rules, the
[visual SHACL shape editor](visualization/ontology-workbench.md#visual-shacl-shape-editor) authors
shapes in trees and forms, and [SHACL-driven forms](visualization/ontology-workbench.md#nested-forms-lists-and-alternatives)
edit nested blank nodes, ordered lists and value alternatives in one previewed commit.
See the [visualization guide](visualization/README.md#web-ui) for screenshots and
walkthroughs of each view.

### Libraries and integrations

Applications embed the same engine through [Rust, Python, JVM and Node.js APIs](integrations/README.md#libraries-and-bindings),
or connect over HTTP through the Rust client. Python branch updates clear notes on explicit
`note=None` while preserving them when `note` is omitted, and the guide describes Jena
integration and the administration, callback and platform coverage that differs between
bindings.

### Deployment and operations

Sparkles deploys through [NixOS, Docker or the server binary](operations/README.md#deployment),
with layered settings, resource limits and outbound notifications. The [metrics parity contract](specs/C01-observability-and-budgets.md#metrics-parity) covers JSON, Prometheus and OTLP, alongside
[backups](operations/README.md#backups), integrity checks and format migration.
The server listens before its datasets open, reports each dataset as
opening, open or failed in its readiness check, and serves the others when one fails to
open.

## Capability status

Status grades each capability's named scope on a five-tier maturity scale. Writing a spec
or running validation does not make a planned capability available, and benchmark coverage
is tracked separately from implementation status.

* **Complete.** The documented scope is shipped.
* **Core complete.** Primary workflows and capabilities are shipped, while secondary
  extensions or edge cases remain.
* **Partial.** A usable core is shipped while major planned phases remain.
* **Early.** Foundational primitives or an initial phase are shipped, while primary
  end-to-end workflows remain ahead.
* **Planned.** The design is specified without an implementation.

The [spec index](specs/README.md) records the phase boundaries, and the
[roadmap](ROADMAP.md) describes the remaining work. Benchmark results qualify the recorded
host and executable. A pinned
[instruction-count diagnostic](benchmarks/synthetic/RESULTS.md#query-layout-after-the-classification-batch)
records query timing differences between executables with unchanged plans, answers and
instruction counts, and the limits of attributing them to layout.

### Querying and storage

| Capability | Status | Current scope and remaining work |
|---|---|---|
| [SPARQL Query, Update and Graph Store protocols](querying/README.md#standards-conformance) | Complete | W3C SPARQL 1.0, 1.1 Query, 1.1 Update, and 1.2 conformance suites pass, checked against a reference algebra evaluator, with strict XSD 1.1 float and double lexical forms, XPath string casts and regular expressions, and bounded arbitrary-precision `xsd:integer` and `xsd:decimal` evaluation. String functions enforce SPARQL 1.2 language-tag and base-direction compatibility and preserve directional string results across scalar evaluation and key filters. Unsupported Jena extensions and Java plugins remain outside scope. |
| [Durable commits and dataset identity](storage/README.md#storage-and-indexes) | Complete | Transactions produce durable receipts, gap-free commit sequences, change digests, ETags and synchronized acknowledgements. Writers that find an idle group start from the published snapshot. |
| [Storage, loading and compaction](storage/README.md#storage-and-indexes) | Core complete | Compressed permutations, unified bulk loading (including large single-operation SPARQL `LOAD`), [durable WAL fences](benchmarks/writes/RESULTS.md#serial-latency-of-the-unified-wal-path) for individual and grouped commits, online compaction, dataset-local settings for front coding or optional FSST and for predicate patterns, and startup prewarm are available. Column frame, builder run and pattern readers reject overflowing tenth-byte varints as corruption. Adaptive compaction, remaining X16 consolidation and larger-scale measurements remain. |
| [Cold reads](internals/OPTIMIZATIONS.md#cold-reads) | Core complete | Vocabulary lookups use the sparse index in memory when the reader can hold it, and scans use a 4 MiB read-ahead target. Item 513 tracks retiring the I/O hint switch after the dense export measurements in item 573. |
| [History, snapshots and branches](storage/README.md#versioning-and-history) | Core complete | Retained commits support point-in-time reads, named snapshots, diffs and change feeds. Branches support conflict-checked merges, gate suites required on protected branches and change requests for governed vocabularies. |
| [Git serialization, export and ref import](storage/versioning.md#git-serialization-and-export) | Partial (Phases 1–3) | Canonical Git trees, branch export with SHA mappings, and ref import onto `git/<remote>/<ref>` branches with F09 merges and signed webhooks are available. Server-to-server remotes remain under item 460. Items 1600–1604 track sync limits in the storage guide. |
| [Join estimation](internals/OPTIMIZATIONS.md#further-scan-and-filter-optimizations) | Partial (Phase 1) | Characteristic sets and key probes estimate star, object, chain and multi-key joins. Estimated plans use the request's initial bindings. Characteristic pairs, large-input sampling and the remaining X15 join-algorithm phases stay under item 454. |
| [Streaming execution and disk spill](querying/README.md#sparql-queries-and-updates) | Partial | All built-in plan forms stream through native spilling cursors with shared kernels and in-place HTTP draining. Executor unification, timing confirmation, late-head `SERVICE` and layout checks remain under items 453, 534, 1125 and 1680. |
| [Incremental views and live queries](querying/README.md#sparql-queries-and-updates) | Partial (Phase 1) | Maintained table views with paths, aggregates, `HAVING`, correlated `EXISTS` and windows support streamed reads, bounded deadlines and cancellation across mode changes, and SSE live queries. Circuit state shares the query pool, and reads follow grant containment and `view:{name}` grants. Graph views, commit-time maintenance, branch views and per-fact provenance remain planned. |

### Search and graph analysis

| Capability | Status | Current scope and remaining work |
|---|---|---|
| [Full-text and vector search](search/README.md#search) | Core complete | BM25 full-text search supports 29 Lucene-compatible analyzers, CJK dictionary segmentation with modes and user dictionaries, online configuration, transactional reads and supported historical reads. Vector search supports HNSW indexes, hybrid ranking and embeddings on write. |
| [Paths and graph algorithms](search/README.md#search) | Core complete | Shortest, k-shortest, length-bounded weighted and bounded all-paths search run beside community detection, centrality, similarity and graph embeddings. Background progress, control-cost follow-up and Graphalytics acceptance remain under items 8 and 276. |
| [GeoSPARQL](search/README.md#geosparql) | Core complete | OGC GeoSPARQL 1.1 functions, spatial indexes, polygon approximations, per-row k-NN joins, `spatialSearch:`, metric-property rewrites, datum shifts, densified GML arcs and map views are available. Exposing `--geo-grids` in the server CLI remains under item 24. |

### Reasoning and validation

| Capability | Status | Current scope and remaining work |
|---|---|---|
| [Reasoning](reasoning/README.md#reasoning) | Partial | Materialized RDFS, OWL 2 RL, Jena rules and Datalog programs update incrementally through the shared maintenance core with operator-maintained closures, per-list tracking for ordinary explicit RDF list edits and cost-estimated deletion bounds. Query-time RDFS on read, demand derivation, `reasoning=auto` and OWL 2 QL rewriting are available, and reasoning shares the query pool when configured. Demand reasoning uses a calibrated process-wide cache that accounts for shared tables, shared chunks and caller-held evictions. A separate derived layer, derivation records, stratified `noValue` maintenance, canonical equality, restricted chase and per-pattern `auto` selection remain planned. |
| [SHACL rules](reasoning/validation.md#shacl-rules) | Core complete | SHACL-AF triple and SPARQL rules plus SPIN rules in `sp:text`, SPIN RDF syntax and SPIN template calls materialize under the `shacl-af` profile. Incremental updates remain in item 958. |
| [Explanations](reasoning/README.md#reasoning-validation-and-schema) | Partial (Phases 1–2) | Derivation trees, bounded why-not hypotheses, entailment diffs, minimal supports and optional bounded witnesses are available. Provenance-based inferred visibility, witness-aware review guards and unbound why-not abduction remain planned. |
| [Validation and forms](reasoning/README.md#reasoning-validation-and-schema) | Core complete | `settings validation` manages local SHACL and ShEx write guards, which can run together. ShEx schemas can combine named graphs with a file, and nested shape-driven forms commit edits in one previewed transaction. Some node-level alternatives, complex nested paths and target producers remain. |
| [Schema discovery](reasoning/README.md#reasoning-validation-and-schema) | Complete | Class and predicate profiles, VoID exports, schema diffs and constrained SHACL and ShEx shape drafts are available. Drafts retain the limits in the compatibility boundaries. |
| [OWL 2 ontology API](reasoning/owl-classification.md#owl-2-ontologies) | Core complete | Axiom reads and edits, entity listings, entity reports and materialized inferred reads span libraries, HTTP, MCP and CLI. Syntax mappings and profile checks span libraries, HTTP and CLI, and commit axiom diffs span libraries, bindings and HTTP. Fetched imports, read budgets and XML literal semantics remain in items 539, 559 and 663. |
| [OWL 2 classification](reasoning/owl-classification.md#owl-2-classification) | EL complete, native DL partial | Classification includes assertions by default and selects bounded native tiers that take supported datatype definitions in rooted data attempts and generate clauses directly for supported single-property components. EL-only mode matches ELK on exported taxonomies and consistency across fresh and kept classifications on the pinned 300-case edit roster ([ELK incremental gate](benchmarks/el-classification/RESULTS.md#incremental-classification-against-elk-item-793)). Eligible Horn and counting DL edits reuse state, as the [Atlas comparison](benchmarks/el-classification/RESULTS.md#atlas-confirmation) measures. |
| [Durable and automatic classification](API.md#automatic-classification) | Complete | Long classifications run as durable `classify` jobs on the server's worker, and `/$/ontology/{ds}/auto` reclassifies after commits. Kept results survive restarts in all four classification slots. |
| [Ontology editor](visualization/ontology-workbench.md#ontology-editor) | Core complete | Ontology editing includes paged entity trees, DL Query and Manchester parsing across the library, HTTP, CLI, bindings and MCP, history revert, discussions, watches, bulk edits, pattern-based axiom generation, import resolution, real-time co-editing with presence and concurrent axiom merge, and session branches. Editable schema diagrams and general classifier-backed inferred frames remain in the visualization guide. |
| [Thesaurus editor](visualization/ontology-workbench.md#thesaurus-editor) | Complete | The Thesaurus editor manages SKOS schemes, concepts, collections, SKOS-XL labels, hierarchies and mappings as previewed commits with integrity checks. Larger trees, foreign mapping labels, label relations and graph-scoped forms remain in items 638 to 642. |
| [Visual SHACL shape editor](visualization/ontology-workbench.md#visual-shacl-shape-editor) | Complete | Trees and forms author SHACL Core shapes, nested paths and severities as previewed graph commits with sample validation. Unrecognized RDF is preserved beside the Turtle and SHACLC text validator. |
| [Kept classification reads](API.md#reading-a-kept-classification) | Partial | Dedicated readers select one of four pinned named-class slots, and persistent datasets can reload retained results. The [reasoning guide](reasoning/owl-classification.md#owl-2-classification) describes typed selector and inferred-frame limits. |
| [Ontology browser](visualization/ontology-workbench.md#ontology-browser) | Core complete | Browse links Manchester axioms, hierarchies and [entity search](search/README.md#entity-search), with inline editing and materialized property and individual views. Items 1380 and 1381 track kept entailments and explanation links. |

### Server and security

| Capability | Status | Current scope and remaining work |
|---|---|---|
| [Server and Fuseki integration](server/README.md#server-and-protocols) | Core complete | Fuseki protocols, config conversion, write previews, stored queries and updates with list parameters and private visibility, read-only GraphQL and OpenAPI 3.1 are available. GraphQL Phase 2 and Fuseki or ARQ extensions remain under items 37, 51, 76, 1340, 1341 and 1349. |
| [Access control and authentication](server/README.md#access-control-and-security) | Core complete | Dataset, graph, branch, endpoint and triple guards pair with Basic, OIDC, API-token, trusted-proxy and TLS authentication. Provenance-based derived visibility, guarded view preparation and triple-restricted change feeds or validation remain planned. |
| [Settings and declared prefixes](server/README.md#server-and-protocols) | Complete | Layered server and dataset settings, operator locks, runtime administration and declared prefix completion span HTTP, the CLI, LSP and the web UI. |
| [Resource catalog](server/README.md#resource-catalog) | Partial | Administrators register versioned sources, reload recipes, install vocabularies, mint IRIs and gate exports and linked-data documents. Remaining catalog scope sits in items 458, 526, 1390, 1391, 1470 and 1471. |
| [Linked-data publishing](server/README.md#linked-data-publishing) | Complete | Server-local [publishing](specs/C32-linked-data-publishing/SPEC.md#outcome) negotiates HTML and bounded RDF with slash redirects and pinned version lookup. Ontology documentation and static export, faceted catalog term search and an OLS4 REST subset use the caller's query permissions. |

### Agents and interfaces

| Capability | Status | Current scope and remaining work |
|---|---|---|
| [Ask, ingestion and agent memory](ai/README.md#ai-and-agents) | Partial | Scoped MCP profiles, `ask`, `sparql_update` approval queues, branch handoff, data-change resources, ingestion review and cited memory are available. Contextual entity linking, multimodal ingestion, framework adapters, shape templates, composite tools, in-process memory APIs, A2A skills and broader evaluations remain open. |
| [GraphRAG reports](ai/README.md#ai-and-agents) | Core complete | Hierarchical Leiden community reports, policy-filtered global Ask with matching-policy identity resolution, memory retrieval and budgeted automatic refresh backed by an internal F13 accumulator circuit are available. Broader corpus evaluation and per-audience report configurations remain planned. |
| [Web graph, map and editing tools](visualization/README.md#web-ui) | Partial | Explore, WebGL graph rendering, the time slider, path finder, maps, derivation trees and visual query builder are available. Live profiling, data-quality timelines, server-cached layouts and rendering items 737 to 739 remain. |
| [App shell and design system](visualization/README.md#app-shell) | Complete | Every page shares a top bar with a `Ctrl+K` / `Cmd+K` command palette, a responsive navigation rail and shared components. Light and dark WCAG AA tokens cover desktop through phone layouts. |
| [Rust, Python, JVM and Node.js APIs](integrations/README.md#libraries-and-bindings) | Core complete | In-process Rust, Python, Node.js and Jena-compatible JVM bindings ship beside native Rust and TypeScript HTTP clients. Foreign query callbacks, reusable plans, admin parity, wider platforms and package publication remain. |
| [Formatting, linting and command-line tools](querying/formats-and-tooling.md#formatter-and-editor-support) | Complete | Formatting, linting, language-server completion, shell completions and Jena-compatible CLI utilities are available. CLI help groups commands by task and server options by purpose. The [querying guide](querying/README.md#sparql-and-formats) lists embedded-query limits and remaining linter follow-ups. |
| [Backups and operations](operations/README.md#operations) | Partial | Incremental encrypted backups, single-dataset asynchronous read replicas on `main`, format migration, degraded startup and notifications ship. Branch replication, continuous archiving, synchronous quorum, automated failover and release artifacts remain open. |

### Evidence and planned extensions

| Capability | Status | Current scope and remaining work |
|---|---|---|
| [Shared evidence and review records](ai/graphrag-and-ingestion.md#evidence-profile) | Partial | Bounded evidence resolution, proposals with source-revision predecessor links, reviews, withdrawals, support-aware visibility and administered reconciliation of accepted projections, identity maps with administered boundary rebuilds, proposition-term claim indexing, dependent lookups for assessments and guarded community reports, and administered re-authentication after a detach span Rust and HTTP, with core operations in MCP and integration with HTTP Ask, `sparkles ask`, ingestion and reports. Proposals hold referenced commits across catalog datasets and verify selections against retained content of existing records. Deployments can declare and lock evidence settings. Clones and new-identity restores preserve activated configuration history with destination provenance. Live snapshots and persistent history-cache hits charge a 4 KiB delta handle under the 64 MiB allowance, with size-based charges for in-memory historical deltas, private replays and non-live generations. Python, Node.js and JVM expose embedded evidence operations. Maintained analyses remain under item 340. |
| [Shared entity representation](ai/graphrag-and-ingestion.md#shared-entity-representation) | Early | Versioned profile resources, acceptance fixtures and a bounded offline resolver are available. Managed integration with the evidence, temporal and analysis runtimes remains under item 396. |
| [Durable jobs and delivery](ai/graphrag-and-ingestion.md#durable-jobs) | Partial | Rust and HTTP provide fenced jobs, atomic quad publication with a signed webhook outbox, recurring schedules and restore recovery. Registered maintenance kinds, additional bindings and UI controls remain under items 899 to 901. |
| [Maintained analysis results](specs/F22-analysis-lifecycle.md) | Planned | Item 340 specifies reproducible runs, dependency checks, freshness and guarded publication. |
| [Valid-time queries and event history](ai/graphrag-and-ingestion.md#valid-time-profile) | Early (Phase 1) | Versioned RDF resources, SHACL shapes, temporal query templates and non-backdated claim validity records are available. The temporal projection helper, event-time UI and expiry integration remain under item 341. |
| [Reports for distinct audiences](specs/C22b-report-configurations.md) | Planned | Item 100 specifies multiple guarded GraphRAG configurations and shared budget enforcement. |
| [ChatGPT-plan model access](specs/C28-chatgpt-model-access.md) | Planned | Item 344 specifies personal sign-in, protected connections and Responses streaming. Existing OpenAI-compatible providers use API keys. |
| [Batched updates and triggers](specs/C23-batched-updates-and-triggers.md) | Planned | Item 36 specifies batched work, commit-trigger authoring and the writer that graph algorithms use. |
| [Additional query languages](specs/C24-json-query-languages.md) | Planned | JSON node-pattern and Datalog query surfaces remain item 72, and openCypher with graph algorithm procedures remains item 20. |
| [Query by example and notebooks](#known-gaps) | Planned | Items 28 and 30 specify these interfaces beside the existing visual query builder. |
| [Local-first engine](#known-gaps) | Planned | Item 44 specifies the WebAssembly engine over browser OPFS and edge runtimes. |

## Compatibility boundaries

These are documented scope and compatibility choices. They do not mark a completed
roadmap item as unfinished or promise another implementation.

* The CLI compatibility suite covers selected machine output, output channels and
  exit statuses for query, update, check and map. The
  [development guide](DEVELOPMENT.md#implemented-compatibility-checks) lists the scenarios.
* Predicate patterns answer counts of distinct subjects, rather than `COUNT(*)` per
  predicate. Queries that count triples use the ordinary permutations. Encoded IRIs and
  alternative block codecs are not available because their measured savings did not
  meet the adoption gates in [X11](specs/X11-index-compression-and-predicate-patterns.md#phases-not-built).
* Databases and backups written before the first release are refused with a message
  that names `sparkles dump` from the release that wrote them and `sparkles load`, as
  [X16](specs/X16-storage-consolidation/SPEC.md#phase-1-first-release-format-cutoff-item-479)
  describes. There is no upgrade step for them.
* ShEx 2.2 does not support `RESTRICTS` or `EXACTLY` reference syntax. SHACL 1.2 reifier
  constraints, `sh:uniqueValuesFor`, `sh:subsetOf`, `sh:someValue`, `sh:rootClass`,
  `sh:singleLine` and SHACL 1.2 custom functions are outside the supported scope. The
  [G02](specs/G02-shex/OUTCOME.md#roadmap-follow-ups-2026-10-12) and
  [G03](specs/G03-shaclc.md#roadmap-follow-ups-2026-10-12) Outcomes give the details.
* Drafted shapes link another class shape only at support 1, derive patterns only from
  all-string properties and ranges only from inline numbers and dates, and follow
  sequence paths one level deep. ShEx drafts leave sequence paths and date ranges as
  comments. [C02](specs/C02-schema-discovery.md#roadmap-follow-ups-2026-10-12) defines
  this drafting scope.
* SP²Bench `q4` at 10M produces 1.96 GB of TSV, exceeding the default 1 GiB response
  budget. It requires a larger `--max-result-mb`. This is a configurable result limit.

## Known gaps

These are implementation limits, missing controls, and features that other RDF stores
have and Sparkles does not. [COMPARISON.md](COMPARISON.md) covers each engine, and
[BENCHMARKS.md](BENCHMARKS.md#known-tradeoffs) covers performance. The summaries below link to the full limits in each category guide. Those guides name
the [roadmap](ROADMAP.md) items that address each gap, and the roadmap orders the work
and links each item to its design spec.

| Area | Remaining scope |
|---|---|
| [Storage and execution](storage/README.md#storage-and-execution) | Compaction controls, larger-scale measurements and storage configuration remain. |
| [Versioning and history](storage/versioning.md#known-gaps) | Historical search and further branch administration remain. |
| [SPARQL and formats](querying/README.md#sparql-and-formats) | Additional query surfaces, execution coverage, formats and editor support remain. |
| [Search and graph algorithms](search/README.md#search-and-graph-algorithms) | Multi-field search, quantization and further algorithm surfaces remain. |
| [GeoSPARQL](search/README.md#geosparql-1) | Server CLI exposure for operator-supplied datum shift grids (`--geo-grids`) remains under item 24. |
| [Reasoning and validation](reasoning/README.md#known-gaps) | A separate derived layer, canonical equality, per-pattern `auto` selection, complete OWL 2 DL classification, and remaining validation and form work remain. |
| [Server, access control and operations](server/README.md#server-access-control-and-operations) | Further Fuseki integration, derived visibility and operational controls remain. |
| [AI and agents](ai/README.md#known-gaps) | Ask accuracy, contextual linking, ingestion formats and configurable reports remain. |
| [Web UI](visualization/README.md#web-ui-1) | Live profiling, additional query-builder blocks and larger graph rendering remain. |
| [Bindings and packaging](integrations/README.md#bindings-and-packaging) | Callback completion, administration parity and additional release platforms remain. |
