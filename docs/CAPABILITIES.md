---
description: Full capability status matrix, delivery coverage, and known gaps across Sparkles.
---

# Capability matrix

This page grades each Sparkles capability area on a five-tier maturity scale and lists
documented compatibility boundaries and known gaps. Read [Features](FEATURES.md) for a
narrative overview of each category, the [roadmap](ROADMAP.md) for remaining phases and
priorities, and the [design specs](specs/README.md) for contracts and decisions.

* [Capability status](#capability-status)
* [Compatibility boundaries](#compatibility-boundaries)
* [Known gaps](#known-gaps)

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
| [SPARQL Query, Update and Graph Store protocols](querying/README.md#standards-conformance) | Complete | W3C SPARQL 1.0, 1.1 Query, 1.1 Update and 1.2 suites pass against a reference evaluator, including strict XSD 1.1 numerics, directional strings and automatic federated bound-join pushdown. Unsupported Jena extensions and Java plugins remain outside scope. |
| [Durable commits and dataset identity](storage/README.md#storage-and-indexes) | Complete | Transactions produce durable receipts, gap-free commit sequences, change digests, ETags and synchronized acknowledgements. Writers that find an idle group start from the published snapshot. |
| [Storage, loading and compaction](storage/README.md#storage-and-indexes) | Core complete | Compressed permutations, unified bulk loading, [durable WAL fences](benchmarks/writes/RESULTS.md#serial-latency-of-the-unified-wal-path), online compaction, dataset-local codec and predicate-pattern settings and startup prewarm ship. Adaptive compaction, remaining X16 consolidation and larger-scale measurements remain. |
| [Cold reads](internals/OPTIMIZATIONS.md#cold-reads) | Core complete | Vocabulary lookups use the sparse index in memory when the reader can hold it, and scans use a 4 MiB read-ahead target. Item 513 tracks retiring the I/O hint switch after the dense export measurements in item 573. |
| [History, snapshots and branches](storage/README.md#versioning-and-history) | Core complete | Retained commits support point-in-time reads, named snapshots, diffs and change feeds. Branches support conflict-checked merges, gate suites required on protected branches and change requests for governed vocabularies. |
| [Git serialization, export and ref import](storage/versioning.md#git-serialization-and-export) | Partial (Phases 1–3) | Canonical Git trees, branch export with SHA mappings and ref import onto `git/<remote>/<ref>` branches with F09 merges and signed webhooks ship. Server-to-server remotes remain under item 460, and items 1600 to 1604 track sync limits. |
| [Join estimation and algorithms](internals/OPTIMIZATIONS.md#further-scan-and-filter-optimizations) | Partial | Characteristic sets, key probes, worst-case-optimal Leapfrog Triejoin, range and band inequality joins and factorized aggregation ship. Characteristic pairs, large-input sampling, scalable join enumeration, adaptive re-optimization and reachability indexes remain under item 454. |
| [Streaming execution and disk spill](querying/README.md#sparql-queries-and-updates) | Partial | All built-in plan forms stream through native spilling cursors with shared kernels and in-place HTTP draining. Executor unification, timing confirmation, late-head `SERVICE` and layout checks remain under items 453, 534, 1125 and 1680. |
| [Incremental views and live queries](querying/README.md#sparql-queries-and-updates) | Partial (Phase 1) | Maintained table views with paths, aggregates, `HAVING`, correlated `EXISTS`, windows and SSE live queries run under shared memory and grant checks. Graph views, commit-time maintenance, branch views and per-fact provenance remain planned. |

### Search and graph analysis

| Capability | Status | Current scope and remaining work |
|---|---|---|
| [Full-text and vector search](search/README.md#search) | Core complete | BM25 full-text search ships 29 Lucene-compatible analyzers, CJK dictionary segmentation and transactional or historical reads. Vector search ships quantized (`sq8`, `f16`, `bq`, `pq`) and filtered HNSW indexes, result caching, hybrid ranking and embeddings on write. |
| [Paths and graph algorithms](search/README.md#search) | Core complete | Shortest, k-shortest, length-bounded weighted and bounded all-paths search run beside community detection, centrality, similarity and graph embeddings. Background progress, control-cost follow-up and Graphalytics acceptance remain under items 8 and 276. |
| [GeoSPARQL](search/README.md#geosparql) | Core complete | OGC GeoSPARQL 1.1 functions, versioned v4 spatial indexes with precomputed metrics and slot certificates, polygon approximations, k-NN joins, `spatialSearch:`, datum shifts, densified GML arcs and map views ship. Server CLI `--geo-grids` remains under item 24. |

### Reasoning and validation

| Capability | Status | Current scope and remaining work |
|---|---|---|
| [Reasoning](reasoning/README.md#reasoning) | Partial | Incremental RDFS, OWL 2 RL (W3C conformance suite verified in both closure and explicit-rule modes), Jena and Datalog materialization with `owl:sameAs` compression, query-time RDFS, OWL 2 QL rewriting, cached demand derivation and inconsistency diagnostics that compare literals by data value ship. A persistent canonical derived layer, derivation records, stratified `noValue` and per-pattern `auto` selection remain planned. |
| [SHACL rules](reasoning/validation.md#shacl-rules) | Core complete | SHACL-AF triple and SPARQL rules plus SPIN rules in `sp:text`, SPIN RDF syntax and SPIN template calls materialize under the `shacl-af` profile. Rules that read only their focus node's edges update incrementally, and other rules recompute in full under item 958. |
| [Explanations](reasoning/README.md#reasoning-validation-and-schema) | Partial (Phases 1–2) | Derivation trees, bounded why-not hypotheses, entailment diffs, minimal supports and optional bounded witnesses are available. Provenance-based inferred visibility, witness-aware review guards and unbound why-not abduction remain planned. |
| [Validation and forms](reasoning/README.md#reasoning-validation-and-schema) | Core complete | `settings validation` manages combined local SHACL and ShEx write guards, and nested shape-driven forms commit edits in one previewed transaction. Some node-level alternatives, complex nested paths and target producers remain. |
| [Schema discovery](reasoning/README.md#reasoning-validation-and-schema) | Complete | Class and predicate profiles, VoID exports, schema diffs and constrained SHACL and ShEx shape drafts are available. Drafts retain the limits in the [compatibility boundaries](#compatibility-boundaries). |
| [OWL 2 ontology API](reasoning/owl-classification.md#owl-2-ontologies) | Core complete | Axiom reads and edits, entity listings and reports, materialized inferred reads, syntax mappings, profile checks and commit axiom diffs span libraries, HTTP, CLI and MCP. The summary and check reads fetch imports on request. Read budgets and fetching on other reads remain in items 539 and 559. |
| [OWL 2 classification](reasoning/owl-classification.md#owl-2-classification) | Partial (EL complete; native DL partial) | Classification reads assertions by default across native EL, Horn-SHIQ and bounded counting DL tiers, reusing state on eligible edits ([Atlas comparison](benchmarks/el-classification/RESULTS.md#atlas-confirmation)). EL-only mode matches ELK ([ELK incremental gate](benchmarks/el-classification/RESULTS.md#incremental-classification-against-elk-item-793)); broader native DL coverage remains under items 603 and 1220. |
| [Durable and automatic classification](API.md#automatic-classification) | Core complete | Long classifications run as durable `classify` jobs, `/$/ontology/{ds}/auto` reclassifies after commits, and kept results survive restarts in all four slots. Operational hardening remains under items 1496 to 1498. |
| [Ontology editor](visualization/ontology-workbench.md#ontology-editor) | Core complete | Paged entity trees, DL Query, Manchester editing across surfaces, history revert, discussions, watches, bulk edits, import resolution, co-editing and session branches ship. Editable schema diagrams and general classifier-backed inferred frames remain in the visualization guide. |
| [Thesaurus editor](visualization/ontology-workbench.md#thesaurus-editor) | Core complete | The Thesaurus editor manages SKOS schemes, concepts, collections, SKOS-XL labels, hierarchies and mappings as previewed commits with integrity checks. Larger trees, foreign mapping labels, label relations and graph-scoped forms remain in items 638 to 642. |
| [Visual SHACL shape editor](visualization/ontology-workbench.md#visual-shacl-shape-editor) | Complete | Trees and forms author SHACL Core shapes, nested paths and severities as previewed graph commits with sample validation. Unrecognized RDF is preserved beside the Turtle and SHACLC text validator. |
| [Kept classification reads](API.md#reading-a-kept-classification) | Partial | Dedicated readers select one of four pinned named-class slots, and persistent datasets can reload retained results. The [reasoning guide](reasoning/owl-classification.md#owl-2-classification) describes typed selector and inferred-frame limits. |
| [Ontology browser](visualization/ontology-workbench.md#ontology-browser) | Core complete | Browse links Manchester axioms, hierarchies and [entity search](search/README.md#entity-search), with inline editing and materialized property and individual views. Kept results page property hierarchies and individual types, and items 1380 and 1381 track their frames and explanation links. |

### Server and security

| Capability | Status | Current scope and remaining work |
|---|---|---|
| [Server and Fuseki integration](server/README.md#server-and-protocols) | Core complete | Fuseki protocols, config conversion, write previews, stored queries and updates with list parameters and private visibility, read-only GraphQL and OpenAPI 3.1 ship. GraphQL Phase 2 and Fuseki or ARQ extensions remain under items 37, 51, 76, 1340, 1341, 1349, 1355 and 1609. |
| [Reviewed updates and uploads](API.md#reviewed-updates-and-uploads) | Core complete | Conditional Apply and tagged uploads check the serving branch and head. General conditional Update support remains under item 49. |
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
| [Backups and operations](operations/README.md#operations) | Partial | Incremental encrypted backups, F10 Phase 2a single-dataset asynchronous read replicas on `main`, format migration, degraded startup and notifications ship. Branch replication, continuous archiving, synchronous quorum, automated failover and release artifacts remain open. |

### Evidence and planned extensions

| Capability | Status | Current scope and remaining work |
|---|---|---|
| [Shared evidence and review records](ai/graphrag-and-ingestion.md#evidence-profile) | Partial | Bounded evidence resolution, proposals, reviews, withdrawals, support-aware visibility, identity maps, proposition-term claim indexing and locked settings span Rust, HTTP, MCP, Ask, ingestion, reports and bindings. Maintained analyses and remaining reconciliation controls sit under items 340, 395, 1315 and 1316. |
| [Shared entity representation](ai/graphrag-and-ingestion.md#shared-entity-representation) | Early | Versioned profile resources, acceptance fixtures and a bounded offline resolver are available. Managed integration with the evidence, temporal and analysis runtimes remains under item 396. |
| [Durable jobs and delivery](ai/graphrag-and-ingestion.md#durable-jobs) | Partial | Rust and HTTP provide fenced jobs including `classify` and Git-sync import consumers, atomic quad publication with a signed webhook outbox, recurring schedules and restore recovery. Additional maintenance kinds, bindings and UI controls remain under items 899 to 901. |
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

These are implementation limits, missing controls and features that other RDF stores
have and Sparkles does not. [COMPARISON.md](COMPARISON.md) covers each engine, and
[BENCHMARKS.md](BENCHMARKS.md#known-tradeoffs) covers performance. The summaries below link to the full limits in each category guide. Those guides name
the [roadmap](ROADMAP.md) items that address each gap, and the roadmap orders the work
and links each item to its design spec.

| Area | Remaining scope |
|---|---|
| [Storage and execution](storage/README.md#storage-and-execution) | Compaction controls, larger-scale measurements and storage configuration remain. |
| [Versioning and history](storage/versioning.md#known-gaps) | Historical search and further branch administration remain. |
| [SPARQL and formats](querying/README.md#sparql-and-formats) | Additional query surfaces, execution coverage, formats and editor support remain. |
| [Search and graph algorithms](search/README.md#search-and-graph-algorithms) | Multi-field store wiring, CLI quantization flags, sparse retrieval and further algorithm surfaces remain. |
| [GeoSPARQL](search/README.md#geosparql-1) | Server CLI exposure for operator-supplied datum shift grids (`--geo-grids`) remains under item 24. |
| [Reasoning and validation](reasoning/README.md#known-gaps) | A persistent canonical derived layer, demand equality without `eq-rep-*`, per-pattern `auto` selection, broader native OWL 2 DL classification and remaining validation and form work remain. |
| [Server, access control and operations](server/README.md#server-access-control-and-operations) | Further Fuseki integration, derived visibility and operational controls remain. |
| [AI and agents](ai/README.md#known-gaps) | Ask accuracy, contextual linking, ingestion formats and configurable reports remain. |
| [Web UI](visualization/README.md#web-ui-1) | Live profiling, additional query-builder blocks and larger graph rendering remain. |
| [Bindings and packaging](integrations/README.md#bindings-and-packaging) | Callback completion, administration parity and additional release platforms remain. |
