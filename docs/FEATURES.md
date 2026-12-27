---
description: Capability index for SPARQL querying, OWL 2 reasoning, SHACL and ShEx validation, search, versioned branches, AI agents and the web workbench.
---

# Features

Sparkles is an RDF database that keeps querying, reasoning, validation, search and
version history in one engine. This page summarizes each area and links to the guide
that covers it. Each guide records its own status and limits, and [getting started](GETTING-STARTED.md) walks through a first dataset.

| Task | Section |
|---|---|
| Run SPARQL, maintain views or stream live results | [Querying](#querying) |
| Load data, branch it, compare revisions or read an earlier state | [Storage and history](#storage-and-history) |
| Find entities, text, similar items, paths or places | [Search and graph analysis](#search-and-graph-analysis) |
| Derive facts, classify an ontology or enforce shapes | [Reasoning, validation and schema](#reasoning-validation-and-schema) |
| Serve several users, control access or publish linked data | [Server and security](#server-and-security) |
| Give an agent cited memory or ask questions in plain language | [AI and agents](#ai-and-agents) |
| Explore, model and review in the browser | [Visualization and editing](#visualization-and-editing) |
| Embed the engine or connect a client | [Libraries and integrations](#libraries-and-integrations) |
| Deploy, back up and monitor | [Deployment and operations](#deployment-and-operations) |

## Design principles

The CLI, the [Fuseki-compatible HTTP server](COMPARISON.md#fuseki-migration-checklist), the
MCP server and the [Jena, rdflib and RDF/JS bindings](integrations/README.md#libraries-and-bindings)
share one [Rust core](ARCHITECTURE.md). A script, an embedded application and a server
therefore use the same storage, reasoning and validation code.

Queries and ontology checks should be fast enough to run while a model is being edited.
Compressed columnar storage, streaming execution and native classification serve that
goal. The [benchmarks](BENCHMARKS.md) show the results, including the workloads where
other engines are faster.

Data and schema are versioned together because an edit to a class axiom or a shape can
change query answers when the data stays the same. [Branches, commits and diffs](storage/versioning.md)
cover both, so the effect of an edit can be inspected before it is merged.

The formatter, linter, [language server](editors.md) and [browser workbench](visualization/ui-tour.md)
ship with the database, so ontology authors and application developers work against the
same live graph.

## Status, compatibility and gaps

Sparkles is an experimental source build. Before migrating a workload, check the
[feature limitations](guides-limitations.md), the
[storage limitations](architecture-limitations.md) and the status section of the
relevant guide.

The [build report](USAGE.md#inspect-a-build) lists the enabled features and readable file
versions of an installed binary. The [compatibility checks](DEVELOPMENT.md#implemented-compatibility-checks)
cover HTTP, command lines, Rust exports and mapped binding signatures. Planned work is in
the [roadmap](ROADMAP.md) and the [design specifications](specs/README.md).

## Querying

[SPARQL queries and updates](querying/README.md#sparql-queries-and-updates) run locally, over
HTTP or through an embedded library. The [conformance page](querying/README.md#standards-conformance)
lists the test suites that pass. [Aggregate errors](querying/README.md#aggregate-errors)
follow Jena by default, which matters when porting a query from another engine.

| Task | What Sparkles provides |
|---|---|
| Preview a change | [Dry runs](USAGE.md#previewing-a-write) report what an update, load, patch or inference run would do, and the web console [commits a previewed write](USAGE.md#preview-an-update-or-an-upload). A [reviewed update](API.md#reviewed-updates-and-uploads) can require that the branch head has not moved. |
| Measure the effect of an edit | [Query comparison](API.md#comparing-a-query-between-two-states) runs one query at two revisions and lists the rows added and removed. |
| Keep a result current | [Incremental views](querying/incremental-views.md) maintain query results as tables or as [named graphs](querying/incremental-views.md#graph-views), after each commit or, for tables, [inside it](API.md#views-maintained-at-commit). Live queries stream changes over SSE or WebSocket and resume from the last complete answer. |
| Run Jena ARQ queries | [ARQ extensions](querying/README.md#jena-arq-extensions) include `LATERAL`, `EXISTS` group elements, path ranges, `shortest(…)` paths and composite datatypes. [`DESCRIBE`](API.md#describe) has three modes and accepts stored queries or library callbacks. |
| Query another endpoint | `SERVICE` calls remote endpoints through a configurable [cache](API.md#service-cache). Response size and total transfer are [capped by default](USAGE.md#outbound-requests-service-and-load). |
| Check a query before running it | The [command-line tools](querying/formats-and-tooling.md#command-line) and [editor support](querying/formats-and-tooling.md#formatter-and-editor-support) format, lint and explain SPARQL. The linter can check patterns [against an ontology](USAGE.md#linting). |
| Consume results in a UI | The [native JSON format](API.md#applicationx-sparklesjson-ui-result-format) returns tables, triples or quads in collected and streamed answers. |
| Shape JSON-LD for an application | [JSON-LD forms](querying/formats-and-tooling.md#json-ld-forms) expand, compact, flatten or frame graph answers over HTTP, in the CLI and in Rust. Remote contexts are never fetched, and each document is built in memory. |

The [planner](querying/README.md#planning-and-execution) orders joins from stored statistics
and streams results when the operators allow it. Each query has a memory budget. Large
sorts and other eligible operators [spill to disk](querying/README.md#disk-spill) when they reach it.

## Storage and history

Each commit has a number, and an earlier commit stays readable while its data is
retained or the [change log](storage/versioning.md#time-travel-and-snapshots) records
every commit after it. Pin a [named snapshot](storage/versioning.md#time-travel-and-snapshots) when an
earlier answer must survive compaction. Include the text index in the snapshot if the
query uses full-text search.

| Task | What Sparkles provides |
|---|---|
| Isolate and review changes | [Branches](storage/versioning.md#branches-and-merges) hold proposed changes to data and schema. Compare the graphs, then merge. |
| Check crash recovery | [Bounded models and store tests](storage/README.md#transactions-and-durability) check that acknowledged writes survive overlapping fence failures and that recovery excludes torn WAL records. |
| Copy a dataset | A [clone](API.md#clone) is an independent sandbox that keeps the source's write-time validation and stored queries, and its [job records](API.md#job-records-in-a-clone) on request. An [archive transfer](API.md#archive-transfer) copies a branch or commit to another server, and either side can cancel it. |
| Follow changes | The [change feed and history queries](storage/versioning.md#diffs-change-feeds-and-history-queries) report what each commit added and removed, for a dataset or one graph, and the periods that each quad held. |
| Work with Git | [Git sync](storage/versioning.md#git-serialization-and-export) exports a branch or imports a ref. Each dataset can use its own repository root, and signed webhooks can trigger a sync. |
| Load and compact | The [storage guide](storage/README.md#storage-and-indexes) covers bulk loading and indexes. Loads, compactions, index builds, clones, dumps and backups report their [phase and, for counted work, the predicted remaining time](API.md#task-progress). [Compaction](USAGE.md#automatic-compaction) runs in the background on a server and is opt-in for embedded stores. |
| Convert JSON or tables | [Stored mappings](API.md#stored-mappings) convert source records to RDF, keep the spelling of JSON numbers and run as cancellable tasks. Function maps cover the SPARQL 1.1 functions. The [Mappings page](visualization/ontology-workbench.md#stored-mappings) edits, previews and runs them. |
| Limit disk use | [Storage quotas](storage/README.md#dataset-storage-quotas) apply to a dataset and all its branches together. |
| Extract an ontology module | A [locality module](reasoning/owl-classification.md#dl-query-and-robot-commands) holds the axioms that preserve every OWL 2 DL entailment over chosen terms, for reuse or for reasoning over a small part. |
| Run ROBOT-style pipelines | [Command chains](reasoning/owl-classification.md#dl-query-and-robot-commands) read files, local stores or server datasets and can publish the result as one conditional edit. |

New datasets store their indexes with
[partitioned vocabularies](storage/README.md#storage-and-indexes), the `partitioned`
format, and `SPARKLES_INDEX_FORMAT=flat` selects the flat layout. A new dataset without
named graphs reads GSPO from its SPO files instead of storing that order. BP128 columns and
the log-structured delta runs of the Unix-only `lsm` format are opt-in.
A server can keep the [cold ranges](storage/README.md#segment-tier) of `partitioned` datasets
in a versioned S3 bucket behind a bounded local cache.

## Search and graph analysis

Entity search finds a resource by name, and full-text search finds passages of text. Vector search ranks resources by embedding similarity.

| Task | What Sparkles provides |
|---|---|
| Find a resource from a partial or misspelled name | [Entity search](search/README.md#entity-search) completes ontology terms and SKOS concepts as they are typed. It can also search a retained commit. |
| Search text | [Full-text search](search/README.md#full-text-search) ranks with BM25 or multi-field BM25F and has analyzers for Chinese, Japanese, Korean and Thai. |
| Find similar items | [Vector search](search/README.md#vector-search-and-embeddings) offers exact and approximate search with configurable quantization. The guide includes a hybrid text and vector example that needs no model. |
| Explain how two resources connect | [Path search](search/README.md#path-search) returns the edges between them. |
| Rank nodes or find communities | [Graph algorithms](search/README.md#graph-algorithms) run on projections of the graph. The [Graphalytics tests](../testsuite/graphalytics/README.md) check six of them. A [projection export](USAGE.md#projection-export) hands the graph to DuckDB and other Arrow tools. |
| Query places | [GeoSPARQL](search/README.md#geosparql) answers spatial joins and nearest-neighbour queries, with optional datum shift grids. |

## Reasoning, validation and schema

When `Portrait` is a subclass of `Painting`, [RDFS inference](reasoning/README.md#reasoning)
includes portraits in a query for paintings. Inference can run ahead of time and store
the derived facts, or run while a query is answered.

| Task | What Sparkles provides |
|---|---|
| Derive facts | [Rule profiles](reasoning/README.md#reasoning) cover RDFS, OWL 2 RL and [DL-safe SWRL rules](reasoning/README.md#dl-safe-swrl-rules). OWL 2 QL works by query rewriting. |
| Infer without storing | [RDFS on read](API.md#rdfs-on-read) and demand reasoning apply at query time. A server can [lock the default](API.md#automatic-choice) and still let a query ask for asserted data only. |
| Explain a derived fact | [Explanations](reasoning/README.md#explanations-entailment-diffs-and-justifications) trace it to the assertions and rules that support it. |
| Classify an ontology | [OWL 2 classification](reasoning/owl-classification.md#owl-2-ontologies) finds class, property and individual relationships within configurable size and memory limits. |
| Resolve imports | [Import policies](API.md#input-graphs-and-imports) map ontology locations, skip imports and limit traversal. The ontology reader also accepts [OML models](reasoning/owl-classification.md#oml-and-opencaesar-models). |
| Enforce constraints | [SHACL](reasoning/validation.md#shacl) and [ShEx](reasoning/validation.md#shex) guards check a write before it commits. |
| Turn axioms into constraints | [Guards from OWL axioms](reasoning/validation.md#guards-from-owl-axioms) compile domains, cardinalities, functional properties and disjointness into closed-world SHACL shapes for a write guard. |
| Start from existing data | [Schema discovery](reasoning/validation.md#schema-discovery-and-drafted-shapes) drafts shapes from observed data. Review the [limits](reasoning/validation.md#status-and-limits) before enforcing them. |
| Maintain rules | [SHACL rules](reasoning/validation.md#shacl-rules) and SPIN rules derive triples and update them as data changes. |

OWL 2 DL support is partial. The [classification report](reasoning/owl-classification.md#completeness-partial-results-and-benchmarks)
says which axioms were handled and whether the result is complete for the whole input.
Strict mode rejects an incomplete result. The [optimization guide](reasoning/optimizations.md#horn-bounds-and-module-fallback-for-dl)
explains how classification stays within its memory budget.

A write guard keeps a [data quality history](reasoning/validation.md#write-time-validation) that names the commit that introduced each result.

## Server and security

Existing SPARQL and Graph Store clients can use the [HTTP server](server/README.md#server-and-protocols)
after a check against the [Fuseki migration checklist](COMPARISON.md#fuseki-migration-checklist).
Configure [access grants](server/README.md#access-control-and-security) before exposing a
dataset beyond loopback.

| Task | What Sparkles provides |
|---|---|
| Restrict access | [Grants](server/README.md#access-control-and-security) apply per dataset, graph, branch, endpoint or triple. |
| Sign in with a smart card | The client uses [PKCS#11](USAGE.md#connecting-with-a-client-certificate) for keys on CAC, PIV and YubiKey devices. The server checks [client certificates](API.md#client-certificates) for key usage, policy and revocation. |
| Protect traffic | [TLS profiles](USAGE.md#tls-profiles) default to TLS 1.3 with hybrid post-quantum key exchange and include a CNSA 2.0 profile. |
| Offer fixed operations | [Stored queries and updates](USAGE.md#stored-queries) take typed parameters, and updates can require [preconditions and review](API.md#guarded-stored-updates). [GraphQL](USAGE.md#graphql) adds mutations, [nested connections](API.md#nested-connections), [stored documents](API.md#stored-graphql-queries) and a [web playground and schema editor](visualization/explore-and-query.md#graphql-page). |
| Query as a property graph | [Read-only openCypher](USAGE.md#cypher) runs over RDF without a mapping or a copy, over HTTP and in the CLI. |
| Connect Neo4j drivers | A read-only [Bolt listener](USAGE.md#neo4j-drivers-over-bolt) answers Cypher from the official drivers, with TLS, the server's logins and streamed results. |
| Publish agreed numbers | [Governed metrics](API.md#governed-metrics) fix a measure, unit, grain and dimensions, and require approval. HTTP, MCP and Ask return the approved version and commit with each value. |
| Protect a branch | [Gate suites](API.md#required-gate-suites) must pass before a merge. A suite can combine SHACL shapes with SPARQL, lint and OWL [conservativity](reasoning/validation.md#gate-suite-validation) checks. HTTP, MCP, the [CLI](USAGE.md#merge-gates), the bindings and [C](USAGE.md#merge-gates-from-c) manage it. |
| Track source vocabularies | The [resource catalog](server/README.md#resource-catalog) tracks versions and licences, proposes updates and shares verified sources across datasets in a chunked store. Grants hide it or make it read-only or read-write per caller. The web UI manages checks, loads and protected mirror graphs. |
| Publish IRIs | [Linked-data publishing](server/README.md#linked-data-publishing) serves HTML to browsers and RDF to other clients at the same address. |

## AI and agents

Agents can store facts with their sources and cite the commit an answer came from. The
[memory example](ai/README.md#agent-memory) records a fact with a citation and recalls it
without calling a model.

| Task | What Sparkles provides |
|---|---|
| Connect an agent | The [MCP server](ai/README.md#mcp-server) groups tools into profiles. Writes need a separate opt-in and permission. |
| Ask in plain language | [Ask](ai/README.md#questions-in-plain-language) uses a configured model to propose SPARQL. The [reasoning choice](visualization/explore-and-query.md#reasoning-selector) is shared with queries and facets. Review the query and sources, as in the [payments team example](visualization/ui-tour.md#ask-graphrag-and-agent-memory). |
| Follow an entity over time | An [entity timeline](API.md#entity-timelines) lists recorded facts and claims with the time each was recorded and the time its source says it held. [Episodes](API.md#episodes) record a message and its facts for review. |
| Trace an answer | The console leads from a [cited sentence](visualization/explore-and-query.md#ask-graphrag-and-agent-memory) to its facts, passages and commit, and marks answers and reports the graph has moved past. |
| Diagnose a slow or wrong answer | [Stage diagnostics](ai/README.md#ask-stage-diagnostics) separate model calls from query execution. |
| Review claims | [Evidence records](ai/graphrag-and-ingestion.md#evidence-profile) tie each claim to a source at a fixed commit and track review decisions. |
| Record when a claim held | [Validity dates](ai/graphrag-and-ingestion.md#valid-time-profile) are separate from commit time. A [temporal query](API.md#temporal-select) selects the claims valid in a period. |
| Ingest documents | [Document ingestion](ai/graphrag-and-ingestion.md#document-ingestion) extracts text for search and for fact extraction. |
| Summarize a large graph | [GraphRAG reports](ai/graphrag-and-ingestion.md#community-reports-graphrag) describe communities and are marked stale when their evidence changes. [Named report configurations](ai/graphrag-and-ingestion.md#report-configurations) keep the reports of audiences with different access apart. |
| Run work that survives a restart | [Durable jobs](ai/graphrag-and-ingestion.md#durable-jobs) run under the permissions of the user who submitted them. Workers use HTTP or an [embedded library](USAGE.md#running-durable-jobs). |
| Keep a count current | A [maintained analysis](USAGE.md#maintained-analyses) stores a count with the commit it read and reports when its inputs have changed. |

## Visualization and editing

The [web workbench](visualization/ui-tour.md) has separate views for exploring, modeling and
reviewing. Its [command palette](visualization/ui-tour.md#app-shell-and-command-palette)
opens any of them.

| Task | What Sparkles provides |
|---|---|
| Explore relationships and places | [Explore](visualization/explore-and-query.md#explore) draws graphs and facets, and [maps](visualization/explore-and-query.md#maps) draw locations. The [embedding map](visualization/explore-and-query.md#embedding-map) draws a vector index. **Why?** explains a derived triple. |
| Find the slow part of a query | The [plan profiler](USAGE.md#from-an-operator-to-its-patterns) marks the patterns behind an operator in the query and shows its estimates beside its measurements. A [running query](USAGE.md#the-plan-of-a-running-query) shows its rows and times so far. |
| Read and edit an ontology | The [ontology browser](visualization/ontology-workbench.md#ontology-browser) shows hierarchies, and the [ontology editor](visualization/ontology-workbench.md#ontology-editor) changes class axioms. |
| Follow changes to an entity | A [watch](API.md#watches) lists the commits that change an entity, its asserted subtree or its inferred subtree. The owner can also receive them by email. |
| Curate a thesaurus | The [SKOS editor](visualization/ontology-workbench.md#thesaurus-editor) edits labels, hierarchies and mappings. |
| Review a proposal | A [change request](API.md#change-requests) collects a branch's changes and gate results. The [Review tab](visualization/ontology-workbench.md#ontology-review) compares classified revisions. |
| Preview a release | The [release board](visualization/ui-tour.md#release-board) shows which stored answers a merge changes or a gate blocks, and compares vocabulary locks. |
| Define constraints | The [shape editor](visualization/ontology-workbench.md#visual-shacl-shape-editor) writes SHACL, draws the shapes as a diagram and validates samples. The schema diagram [marks constraints](visualization/ontology-workbench.md#ontology-review) that the data breaks. |
| Edit records | [Nested forms](visualization/ontology-workbench.md#nested-forms-lists-and-alternatives) are generated from shapes and reach values at the end of a property path. A save fails if another commit changed the same field. |

The query page's [Pattern pane](USAGE.md#the-pattern-pane) draws a query as a graph and
writes edits back to its text. It edits triple patterns, filters, `OPTIONAL`, `UNION`,
`GRAPH`, `VALUES`, `MINUS` and `FILTER NOT EXISTS`, and keeps the rest of the query as
locked text. **Build a query** opens it from a class of the
[Explore overview](USAGE.md#the-explore-overview).

The dataset page manages views, running queries, durable jobs and validation guards.
Running queries show their phase, rows, and time and memory against their limits, here, in
[`sparkles running`](reference/cli.md#running-queries-and-tasks) and in the
[HTTP API](API.md#running-queries). `sparkles tasks` follows and cancels background tasks.
Large restricted views count against [read-view preparation limits](server/README.md#read-view-preparation-limits).

## Libraries and integrations

One process at a time can own a persistent dataset. That decides between an
[embedded library and an HTTP client](integrations/README.md#libraries-and-bindings).

| Application | Access |
|---|---|
| One process owns the files | Embed Sparkles in [Rust](USAGE.md#embedding-the-library), [Python](USAGE.md#python), [Node.js](USAGE.md#javascript-and-typescript) or the [JVM](USAGE.md#jvm-apache-jena). Some Jena queries fall back to ARQ. |
| Several processes need the same data | Let the server own the files. Connect over SPARQL HTTP or the typed [Rust](USAGE.md#rust-client), [Python](USAGE.md#python), [Java](USAGE.md#jvm-apache-jena) and [TypeScript](USAGE.md#javascript-and-typescript) HTTP clients. |

Rust and Java applications can [register scalar functions and
aggregates](USAGE.md#registered-scalar-functions) for their queries, and the engine calls
them with batches of rows.

Node.js dumps and query byte streams take
[cancellation, deadlines and size limits](../js/engine/README.md#loading-and-exporting-rdf).
Python also has an [async API](USAGE.md#async-datasets-and-cursors). Python also exports SELECT results as [typed Arrow streams](USAGE.md#arrow-export) for pyarrow, Polars and DuckDB, with native columns where they are exact and N-Triples terms otherwise. The
[CLI](USAGE.md#load-and-query-rdf) and [Rust client](USAGE.md#graph-store-uploads-and-the-admin-api)
stream remote loads and patches and return a receipt for each write. SPARQL queries and
Graph Store reads return a [read receipt](API.md#read-receipts) on request, which names
the commit, evidence, reasoning and completeness of an answer. The CLI, the Rust client
and the web UI's query page read it, and item
[1771](ROADMAP-DETAILS.md#tier-5-backlog) covers the other routes. The Rust client has
typed calls for change feeds, clones, merges, search, reasoning, validation and settings,
and can [wait out rate limits](USAGE.md#rate-limits) when asked to. The
[release workflows](DEVELOPMENT.md#releases) build packages for x64 and arm64 on Linux, macOS
and Windows. Installation from the public registries has not been verified.

## Deployment and operations

[Deployment options](operations/README.md#deployment) include NixOS, Docker and Helm.
[Server candidates](DEVELOPMENT.md#server-artifact-candidates) cover Linux with glibc or
static musl, macOS and Windows.

| Task | What Sparkles provides |
|---|---|
| Set limits | A [deployment file](USAGE.md#deployment-limits) sets and locks server limits. [Resource limits](operations/README.md#memory-and-resource-limits) cover query memory, caches and disk, and the [memory report](API.md#query-memory-pool) shows current use. |
| Route traffic | [Readiness checks](operations/README.md#startup-and-shutdown) report startup progress and name unavailable indexes. A dataset with a failed search index still serves RDF. |
| Back up and restore | [Incremental backups](operations/README.md#backups) go to local disk or S3 and can be encrypted, with [post-quantum recovery keys](USAGE.md#recovery-identities-and-key-policies). A server can [write backups it cannot read](USAGE.md#write-only-repositories). The guide covers restore drills and [S3 Object Lock recovery](USAGE.md#recover-protected-s3-versions). |
| Keep a read replica | An [asynchronous replica](operations/README.md#replication) follows one dataset's `main` branch and can lag. Failover requires an operator to promote it. |
| Monitor | [Observability](operations/README.md#observability) covers Prometheus metrics, OpenTelemetry and access logs. |

A whole-server backup [omits branches other than `main`](specs/F09-branches-and-merges.md#branch-aware-backups).
Back those up [separately](operations/README.md#test-a-restore). Live data files are not
encrypted by Sparkles and need host storage encryption.
[Notifications](operations/README.md#settings-and-notifications) report failed and
overdue backups, and each dataset can set after how many failed reads its backup
repository is reported.

The [engine comparison](COMPARISON.md) covers migration choices, and the
[benchmark reports](BENCHMARKS.md) cover measured tradeoffs.
