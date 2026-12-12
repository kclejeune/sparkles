---
description: Check which Sparkles operations are available in source, which contracts remain partial and what to verify before adopting a workflow.
---

# Capability matrix

## Capability status

This is the status table for [Features](FEATURES.md#status-compatibility-and-gaps).
It describes the experimental source build. Even a complete row carries no
release, upgrade or performance guarantee. Check the [compatibility boundaries](#compatibility-boundaries)
and [known gaps](#known-gaps) for limits that affect a particular application.

| Scope in this checkout | What the rating means |
|---|---|
| Complete | The documented operation meets its adopted scope. This rating excludes optional extensions. |
| Core complete | The main workflow is available. Some secondary operations, edge cases or required checks remain open. |
| Partial | A usable subset exists. A major part of the workflow remains unavailable. |
| Early | Individual building blocks work. The end-to-end workflow still needs integration. |
| Planned | The design describes a proposed operation that the source build does not offer. |

The [roadmap](ROADMAP.md#how-the-roadmap-is-organized) tracks work separately.
Its **Partially complete** category covers **Core complete**, **Partial** and
**Early** here. **In progress** describes work outside the main branch.
The [completion criteria](ROADMAP.md#completion-paths-for-partially-complete-specs)
and [specs](specs/README.md) define what remains for each contract.

### Querying and storage

| Capability | Scope | What to expect |
|---|---|---|
| [SPARQL Query and Update](querying/README.md#standards-conformance) | Complete | The listed SPARQL suites pass. [Graph Store requests](API.md#per-dataset-sparql-protocol-fuseki-compatible) have a separate HTTP contract. |
| [Formatting, linting and command-line tools](querying/formats-and-tooling.md#formatter-and-editor-support) | Complete | The CLI and language server check SPARQL. [Embedded queries](querying/README.md#sparql-and-formats) have narrower editor support. |
| [Join estimation and algorithms](internals/OPTIMIZATIONS.md#further-scan-and-filter-optimizations) | Partial | The planner considers Leapfrog Triejoin for eligible cycles. It can factor some aggregates but cannot keep arbitrary join results in factorized form. |
| [Streaming and disk spill](querying/README.md#planning-and-execution) | Partial | Automatic mode normally streams but runs eagerly with initial bindings. Only eligible operators can [spill](querying/README.md#disk-spill). |
| [Incremental views and live queries](querying/incremental-views.md) | Partial | Clients can follow changes to supported table queries. Graph views, branch views and per-fact provenance remain open. |
| [Durable commits and dataset identity](storage/README.md#transactions-and-durability) | Complete | A persistent store synchronizes its [write-ahead log](benchmarks/writes/RESULTS.md#serial-latency-of-the-unified-wal-path) before acknowledgement. A preview consumes no commit number. |
| [Storage, loading and compaction](storage/README.md#storage-and-indexes) | Core complete | Loads build compressed indexes. Online compaction still needs a brief writer lock to publish the new generation. |
| [Cold reads](internals/OPTIMIZATIONS.md#cold-reads) | Core complete | Vocabulary lookups use a sparse index when it fits in memory. Dense export costs remain under evaluation. |
| [History, snapshots and branches](storage/README.md#versioning-and-history) | Core complete | Read, compare and merge retained revisions. A commit can remain in the catalog after the data needed to read it expires. |
| [Git export and import](storage/versioning.md#git-serialization-and-export) | Partial | Export a branch or import a Git ref into a separate branch. Direct server-to-server synchronization remains open. |

For a large [query](querying/README.md#sparql-queries-and-updates), inspect
the [executed plan](querying/README.md#explaining-queries). The planner can
consider more than 16 inputs by grouping patterns with a common subject and
using DPccp to compare connected subplans. It falls back to greedy ordering
when enumeration exceeds its limits.
A consumer that needs the whole answer defaults to eager execution. Inside
a write transaction, explicit automatic and streaming requests fail.

### Search and graph analysis

| Capability | Scope | What to expect |
|---|---|---|
| [Full-text search](search/README.md#full-text-search) | Core complete | BM25 indexes each quad separately. The store cannot rank a subject’s title and description together as one multi-field BM25F document. |
| [Entity search](search/README.md#entity-search) | Core complete | Typeahead tolerates spelling errors and searches the current branch head. It cannot select a past commit or inferred terms. |
| [Vector search](search/README.md#vector-search-and-embeddings) | Core complete | Choose exact search or approximate HNSW with exact rescoring. Rescoring cannot recover a candidate the graph search missed. |
| [Hybrid ranking](API.md#hybrid-text-and-vector-search) | Core complete | Reciprocal rank fusion combines text and vector ranks. Typeahead, spatial matches and graph paths do not feed this ranking. |
| [Paths and graph algorithms](search/README.md#search) | Core complete | Find shortest or weighted paths and run community detection. Background progress, broader Graphalytics checks and [path cost verification](ROADMAP.md#performance-follow-ups) remain open. |
| [GeoSPARQL](search/README.md#geosparql) | Core complete | Spatial indexes support joins and nearest neighbours. The server CLI lacks a flag to load operator-supplied datum grids. |

The [vector index API](API.md#vector-indexes) accepts a `quantization` field
for HNSW traversal. Options include `sq8` (the default), `f32`, `f16`, binary
`bq` and product `pq`. The CLI has no `--quantization` flag.

If a quantization table cannot fit in memory or the data are unsuitable,
traversal can use full precision and still be approximate. Sparkles caches
eligible search results per index generation and updates the graph in batches.
The [recall study](benchmarks/vector/RESULTS.md#vector-search) compares HNSW
with exact search on clustered cosine data. Check recall on the application’s
own vectors and distance metric before choosing a mode.

### Reasoning and validation

| Capability | Scope | What to expect |
|---|---|---|
| [Reasoning](reasoning/README.md#reasoning) | Partial | Sparkles derives facts with RDFS, OWL 2 RL, Jena and Datalog rules and rewrites QL queries. Some edits require full recomputation. |
| [SHACL rules](reasoning/validation.md#shacl-rules) | Core complete | SHACL-AF and SPIN rules derive triples. Updates can run incrementally when rules read only the focus node’s edges. |
| [Explanations](reasoning/README.md#reasoning-validation-and-schema) | Partial | Inspect derivations or ask why a specific fact is missing. The latter requires a bound target and explores a bounded set of hypotheses. |
| [Validation and forms](reasoning/README.md#reasoning-validation-and-schema) | Core complete | SHACL and ShEx guards can check the same proposed write. Forms cannot edit every nested path or alternative. |
| [Schema discovery](reasoning/validation.md#schema-discovery-and-drafted-shapes) | Complete | Compare profiles and draft SHACL or ShEx shapes from observed data. Review the [drafting limits](#compatibility-boundaries) before enforcing a shape. |
| [OWL 2 ontology API](reasoning/owl-classification.md#owl-2-ontologies) | Core complete | Inspect, edit and compare axioms. Only summary and check reads offer to fetch missing imports. |
| [OWL 2 classification](reasoning/owl-classification.md#owl-2-classification) | Partial | EL, Horn-SHIQ and bounded DL runs may omit axioms. Check whole-input completeness even when the result covers all accepted axioms. |
| [Durable and automatic classification](API.md#automatic-classification) | Core complete | Run classification as a durable job or schedule it after commits. Check the result’s commit before using it for a newer edit. |
| [Kept classification reads](API.md#reading-a-kept-classification) | Partial | Reuse a result for a matching commit. Restart reload restores the class taxonomy alone, excluding property hierarchies and individual types. |
| [Ontology browser](visualization/ontology-workbench.md#ontology-browser) | Core complete | Browse hierarchies and edit axioms with write permission. Some property and individual views still rely on materialized facts. |
| [Ontology editor](visualization/ontology-workbench.md#ontology-editor) | Core complete | Edit Manchester syntax, review changes and collaborate on branches. Editable schema diagrams remain open. |
| [Thesaurus editor](visualization/ontology-workbench.md#thesaurus-editor) | Core complete | Preview changes to SKOS concepts, hierarchies and mappings. Forms scoped to a particular graph remain open. |
| [Visual SHACL shape editor](visualization/ontology-workbench.md#visual-shacl-shape-editor) | Complete | Author SHACL Core shapes and validate samples. The editor preserves unrecognized RDF alongside the fields it understands. |

The [OWL 2 RL test roster](DEVELOPMENT.md#conformance-suites) expects 97 of
102 verdicts to pass in each rule mode. Four conclusions have no checkable
axiom and one reflexive property inference differs. The [classification report](reasoning/owl-classification.md#completeness-partial-results-and-benchmarks)
describes the separate coverage and fallback rules for a class hierarchy.
Eligible edits can [reuse prior results](benchmarks/el-classification/RESULTS.md#atlas-confirmation).

### Server and security

| Capability | Scope | What to expect |
|---|---|---|
| [Server and Fuseki integration](server/README.md#server-and-protocols) | Core complete | Reuse standard SPARQL requests and translate supported configuration. GraphQL is read-only and the native server cannot load Java plugins. |
| [Access control and authentication](server/README.md#access-control-and-security) | Core complete | Restrict reads and writes by dataset, graph, branch, endpoint or triple. Change feeds refuse callers with data-dependent triple protections. |
| [Settings and declared prefixes](server/README.md#server-and-protocols) | Complete | Operators can lock settings. Declared prefixes supply completion in the CLI, language server and web UI. |
| [Resource catalog](server/README.md#resource-catalog) | Partial | Register sources and reload their data. Automatic source mirroring remains open. |
| [Linked-data publishing](server/README.md#linked-data-publishing) | Complete | Serve HTML and bounded RDF descriptions under the caller’s permissions. The [publishing contract](specs/C32-linked-data-publishing/SPEC.md#outcome) covers server-local resources. |
| [Backups and operations](operations/README.md#operations) | Partial | Backup encryption is optional. An asynchronous replica follows one dataset’s `main` branch and requires manual promotion. |

### Agents and interfaces

| Capability | Scope | What to expect |
|---|---|---|
| [Ask, ingestion and agent memory](ai/README.md#ai-and-agents) | Partial | Recall cited facts without a model. Ask needs a provider, and a valid query can still misinterpret the question. |
| [GraphRAG reports](ai/graphrag-and-ingestion.md#community-reports-graphrag) | Core complete | Generate and refresh community summaries. Separate report configurations for different audiences remain open. |
| [Web graph, map and editing tools](visualization/README.md#web-ui) | Partial | Explore graphs, maps and query plans. Live profiling and server-cached layouts remain open. |
| [App shell and design system](visualization/README.md#app-shell) | Complete | Open the command palette with `Ctrl+K` or `Cmd+K`. The web UI provides light and dark themes. |
| [Rust, Python, JVM and Node.js APIs](integrations/README.md#libraries-and-bindings) | Core complete | Build embedded libraries from source. Transaction boundaries, administrative operations and [Jena fallback](USAGE.md#jena-queries-and-updates) vary by binding. |

### Evidence and planned extensions

| Capability | Scope | What to expect |
|---|---|---|
| [Shared evidence and review records](ai/graphrag-and-ingestion.md#evidence-profile) | Partial | Record proposals and withdraw support for a claim. Automatic reconciliation and integration with maintained analyses remain incomplete. |
| [Shared entity representation](ai/graphrag-and-ingestion.md#shared-entity-representation) | Early | An offline resolver works on bounded inputs. Managed integration with evidence and temporal records remains open. |
| [Durable jobs and delivery](ai/graphrag-and-ingestion.md#durable-jobs) | Partial | Run classification and Git imports as durable jobs. Language bindings and the web UI lack some job controls. |
| [Valid-time queries and event history](ai/graphrag-and-ingestion.md#valid-time-profile) | Early | Record claim validity and query intervals with templates. Automated projections and event-time controls remain open. |
| [Maintained analysis results](specs/F22-analysis-lifecycle.md) | Planned | The design covers reproducible runs, freshness checks and guarded publication. |
| [Reports for distinct audiences](specs/C22b-report-configurations.md) | Planned | The design covers multiple GraphRAG configurations with a shared budget. |
| [ChatGPT-plan model access](specs/C28-chatgpt-model-access.md) | Planned | Personal sign-in is proposed. Existing OpenAI-compatible providers use API keys. |
| [Batched updates and triggers](specs/C23-batched-updates-and-triggers.md) | Planned | The proposal covers authoring commit triggers and running batches through a shared writer. |
| [Additional query languages](specs/C24-json-query-languages.md) | Planned | JSON node patterns, standalone Datalog queries and openCypher procedures remain proposals. |
| [Query by example and notebooks](#known-gaps) | Planned | The available visual query builder edits SPARQL. Example-driven queries and notebooks remain proposals. |
| [Local-first engine](#known-gaps) | Planned | The proposed browser engine would store data locally through WebAssembly. The current web UI needs a server. |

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
  ordinary indexes. Encoded IRIs and alternative block codecs fell short of the
  [storage criteria](specs/X11-index-compression-and-predicate-patterns.md#phases-not-built).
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

A [query timing study](benchmarks/synthetic/RESULTS.md#query-layout-after-the-classification-batch)
shows why an unchanged plan and instruction count alone cannot establish latency.
The roadmap keeps separate records for [query costs](ROADMAP.md#query-costs-and-observations-in-item-1680)
and [classification costs](ROADMAP.md#classification-costs-in-item-1028).

| Decision | What to check |
|---|---|
| [Storage and execution](storage/README.md#storage-and-execution) | Check compaction controls, resource limits and measurements at the intended scale. |
| [Versioning and history](storage/versioning.md#known-gaps) | Check retention, historical index support and branch administration before relying on replay. |
| [SPARQL and formats](querying/README.md#sparql-and-formats) | Check unsupported extensions, formats and editor operations. Wider join planning still needs better skew estimates, sampling and adaptive replanning. |
| [Search and graph algorithms](search/README.md#search-and-graph-algorithms) | Check update costs and recall as the index grows. Full-text facets, synonyms and suggestions, sparse retrieval and additional ranking methods remain separate extensions. |
| [GeoSPARQL](search/README.md#geosparql-1) | Check supported coordinate systems and geometry types before importing spatial data. |
| [Reasoning and validation](reasoning/README.md#known-gaps) | Check equality handling, recomputation after edits, inference selection, DL coverage and shape constraints. |
| [Server and access control](server/README.md#server-access-control-and-operations) | Check Fuseki extensions and the visibility of inferred facts under restricted access. |
| [AI and agents](ai/README.md#known-gaps) | Check model accuracy, contextual entity linking, ingestion formats and report visibility. |
| [Web UI](visualization/README.md#web-ui-1) | Check which query patterns the visual builder can edit and the size of graphs it renders. |
| [Bindings and packaging](integrations/README.md#bindings-and-packaging) | Check target platforms, callback support and administrative APIs before selecting a binding. |
