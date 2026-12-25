---
description: Consolidated known limitations across Sparkles querying, reasoning, search, AI, bindings, server, operations, and web workbench guides.
---

# Known limitations

This page consolidates the current technical and operational boundaries across all Sparkles guides.

## Querying

- Sparkles omits `js:`, `afn:context`, `lfn:`, `JSON` queries, and multi-argument `AGG`.
- `afn:print` and `afn:execTime` are no-ops, and `afn:collation` uses Unicode code-point order.
- `SERVICE` cache administration, host-scoped Prometheus metrics, and direct dispatch budget reservation are available. A JSON response with its results before its head streams in cursors, while eager runs and each `loop:` request read it whole first.
- `SERVICE SILENT` without `loop:` returns no row before the endpoint ends its answer, because SPARQL 1.1 replaces a failed call with one empty solution.
- Exact integer and decimal arithmetic caps at 4,096 digits, non-terminating division keeps 18 digits, and `AVG` rounds repeating quotients to 24 fractional digits.
- Unprofiled joins use distinct-value estimates.
- [Read receipts](API.md#read-receipts) cover SPARQL queries, stored-query runs and Graph Store reads. A streamed answer with a row limit or a `SERVICE SILENT` call has a receipt only in Sparkles JSON, and the meaning digest, valid time, invalidation token and signature have no values.
- Adaptive replanning and general factorized results remain unavailable.
- Sparkles maintains `table` and `graph` views across branches and inferred data with `view:witness` and `view:why` provenance, while `maintenance: commit` on a graph view returns `unsupported-option`.
- Views maintained at commit need a fully incremental plan and stored data, disable group commit for their dataset, and run their passes one after another.
- A graph view needs `mode: graph`, since a CONSTRUCT view without a mode stays a table view. Graph views that read each other's output can keep writing commits, because Sparkles does not detect such cycles ([1785](ROADMAP-DETAILS.md)).
- Replicas do not receive the marks of undeclassified view graphs, so a primary refuses to replicate a dataset that has one until an administrator declassifies it.
- Live queries support SSE and WebSocket (`/{ds}/live/ws`), with view and live-query controls across MCP, Python, Node.js, JVM, and the web UI.
- Ordered windows under `GRAPH ?g` or with `EXISTS` in an order key recompute, and unordered `LIMIT` omits `position`.
- Ordered live queries resume with positions over SSE, WebSocket and Rust, while the Python, Node.js, JVM and MCP surfaces resume them with a `reset`.
- Property paths return one witness, and unbound endpoints scan all step subjects.
- View maintenance gives the shared worker pool to one dataset's round at a time. Other datasets run their passes one after another on their own threads meanwhile, as many datasets at once as the pool has threads.
- Backups and persistent or in-memory clones restore views suspended.
- Views skip disclosure-guarded graphs and refuse non-stable (such as clock-reading) protection patterns.
- [Query satisfiability checks](USAGE.md#linting) read class disjointness, domains, ranges and property hierarchies. They ignore restrictions, property disjointness, imports and `FILTER` constants, and `check_query` reads only `owl:disjointWith`.
- The linter reads whole files, refuses inputs above `--max-bytes`, skips embedded SHACL in N-Triples, N-Quads, or ambiguous blank nodes, and skips JSON-LD `@index` queries, files over 8 MiB, or expansions above 4×.
- Function maps support every SPARQL 1.1 function except `EXISTS`, and SPARQL 1.2 functions need a CONSTRUCT template. Virtual graphs, PostgreSQL and DuckDB remain open.
- The server keeps only the last run of a stored mapping. The run history on the Mappings page comes from the commit messages of the selected branch, so it omits runs that changed nothing or that set their own message.
- CSVW checks support strict failure and warning modes (`--csvw-errors warn`, `csvwErrors`). Template lookups keep stored blank nodes in every loader that has them, and the Node.js and JVM bindings have no table loader.
- [JSON-LD forms](querying/formats-and-tooling.md#json-ld-forms) build the whole document in memory, refuse RDF 1.2 triple terms, and read only registered remote contexts. The JSON-LD 1.0 processing mode and JSON-LD in HTML scripts are unsupported, and the language bindings and MCP tools do not expose the forms (item 1782).
- [openCypher](API.md#supported-cypher) is read-only and lacks list functions and comprehensions, procedures other than the three that list names, shortest paths, temporal constructors, an MCP tool and a UI page. Replicas start with its settings and do not follow later changes.
- The [Bolt listener](API.md#bolt) is read-only. Its routing table names only the server itself, it sends no database hits in plans, and it does not read the PROXY protocol. It is tested with the Python, JavaScript, Go and Java drivers, and not with the .NET driver, `cypher-shell` or Neo4j Browser (item 1791).
- Sparkles omits [JSON query languages](specs/C24-json-query-languages.md), and standalone Datalog `?-` queries, while `sparkles queries` manages stored queries locally and remotely via `--server`.
- Preconditions of stored updates refuse callers limited to some graphs, and parameters do not bind in their SHACL shapes. The web console neither shows nor edits preconditions and review, and saving a query there under the name of a stored update replaces the update.
- [Governed metrics](API.md#governed-metrics) evaluate their facts twice, or three times with allocation, unless an incremental view holds them. Allocated parts are rounded as decimals, so their sum can differ from the total in the last digits. Their queries must be stable on one commit, which excludes clocks, random values, extension functions and subquery aggregates other than `COUNT`. The Python, Node.js and JVM bindings and the web console cannot run a metric.
- Independent review of a metric treats accounts of different sign-in methods as different administrators, and tokens of the configuration file cannot take part.
- Ask routes a question to a metric by its exact name, alias or example question. A metric with parameters, or one that MCP does not offer, is not matched, and the question goes to the model.

## Reasoning and validation

- Datalog and materialization omit existential heads, standalone `?-` queries, generalized-fact proofs, and custom relations beside included OWL rules.
- Derived facts write to `urn:x-sparkles:inferred`, and history-less compaction forces a rebuild.
- Explicit `owl-ql` checks edited terminology at commit, and rewrites past `budget.maxUnion` fall back to demand.
- [Auto reasoning](API.md#query-time-reasoning) skips cost comparison, while demand reasoning invalidates cached tables per commit for rules outside the maintained positive, stable-seed path.
- Provenance-aware visibility conservatively hides SWRL-derived facts and skips flattened witnesses whenever any SWRL rule triple is hidden from the caller, and C25 `reviewedOnly` reads hide inferences with missing or truncated proofs. Query table **Why?** explains bound derived triples, while `why_empty` omits unbound targets and witnesses rebuild on reload and may truncate.
- The gate's [conservativity check](API.md#required-gate-suites) compares named classes and the types of individuals. It does not compare property hierarchies, property assertions or anonymous class expressions (item 1786).
- Live [ontology reads](API.md#ontology) can fetch missing `owl:imports` with write access. Historical and pinned reads cannot fetch.
- ROBOT commands support local stores, files, and `--server`, omitting `--prevent-invalid-references true`, and ill-typed literal support is incomplete.
- Rooted and counting runs can fall back to Horn, and Horn bounds cannot certify modules outside SROIQ(D) tableau limits.
- Rooted edits and changes to keys, data properties, datatypes, anonymous individuals, or role ranges force full classification rebuilds.
- Inferred frames can explain named clauses on a pinned classification within the [justification limits](API.md#reading-a-kept-classification). General OWL expressions remain outside this view.
- DL classification reads DL-safe SWRL from `.ofn`, RDF/XML, Turtle, OWL/XML and JSON. The [OWL RL forward program](reasoning/README.md#dl-safe-swrl-rules) reads RDF rules and requires concrete data bindings and assertion heads.
- Large RDF lists can exceed ontology read row limits.
- [Guards compiled from OWL axioms](reasoning/validation.md#guards-from-owl-axioms) do not cover keys, irreflexive properties, `owl:hasSelf` or defined datatypes, do not follow subproperties, and do not update when the ontology changes. The bindings and MCP cannot compile them.
- Sparkles lacks textual OML syntax, and Jena `@prefix` IRIs must be enclosed in angle brackets.
- Datatype bounds fail when axioms distinguish undefined datatypes, valueless literals, or regex patterns; failed checks still charge budget, patterns lack automata, and datatype edits force full reclassification.
- `shacl-af` replays whole orders for nonlocal rules and lacks query-time reasoning, explanations, and witnesses.
- A matching disconnected SHACL-SPARQL read can require a full shape check. Only standalone ShEx guards with copied schemas restore cached typing after clean shutdown.
- Validation endpoints refuse callers with graph or triple restrictions.

## Search and AI

- Entity search warms persistent branches in memory, builds a private index on demand for historical `at`, pinned, and `no_cache` reads while live `inferences=true` searches reuse the shared branch index, and splits tokens on spaces, punctuation, camel case, and digits.
- Thai segmentation uses ICU and can differ from Java's dictionary. Restricted BM25F searches build a private in-memory index.
- Large common offsets can erase differences in half precision. Affected builds may retain full precision and use more memory.
- Unbounded multi-target paths and cycle-closing Yen spurs run one-sided, and weight ratios above 2²⁸ can hide ties.
- Weighted betweenness requires finite positive weights, background write-back enforces deadlines, cancellation and arrival-order pool admission. The Graphalytics reference harness validates all six algorithms on the two example graphs and has no runs on the benchmark's larger datasets.
- `geo-epsg` covers part of EPSG. Datum shift grids must be supplied by the operator.
- GeoSPARQL does not support GML solids, 3D constructions, exact curves, intersection-splitting line unions, or [Jena-compatible geometry mode](COMPARISON.md#geosparql).
- Homonymous entities can collide in Ask; context chips seed entity linking when `groundAbout` is enabled, and pinned saved answers require unrestricted access when their backing reports or policy view cannot be verified.
- Fresh CLI runs rebuild schema context, background embeddings use provider timeouts, and ChatGPT plans cannot replace provider keys.
- [Provider benchmarks](benchmarks/natural-language/RESULTS.md#ask-across-providers) omit local models, LC-QuAD 2.0, and Anthropic cache hit rates.
- Memory import skips Cursor SQLite and Copilot Chat, and Sparkles does not ship framework adapters or A2A skills.
- `memory_brief` builds every brief per request, and compiled entity and topic briefs remain open ([1332](ROADMAP-DETAILS.md)). `ingest_episode` resolves only valid times given as instants with an offset and keeps other expressions as written. `entity_timeline` returns at most the newest 500 entries, and it reads claims of past states only when configuration history is activated.
- Ingestion does not process images or audio, scanned PDFs require external OCR, and office conversion runs outside the query pool.
- Spreadsheet IRI suggestions require exact or folded labels, and `confirmTokens` skips extra sheets.
- Maintained analyses run full recomputation over C26 `analysis` jobs with C27 expiry fencing, while Phase 3 incremental maintenance over F13, configurable auto-refresh quotas, and redacted orphaned-UUID listings remain open ([read preparation limits](server/README.md#read-view-preparation-limits)).
- Managed shared-entity resolution runs over live C25, C27, C26, and F22 records, while offline replay does not publish results. The [valid-time controls](ai/graphrag-and-ingestion.md#valid-time-profile) project stored SELECT candidates. Expiry leaves historical observations intact.
- Daily token caps can delay GraphRAG refreshes and mark deferred reports with ended evidence `stale`. Ask, the memory tools, the web UI and automatic refresh read only the default [report configuration](ai/graphrag-and-ingestion.md#report-configurations), and backups omit report configurations. Auto-routing can send global questions to local Ask ([study](benchmarks/natural-language/RESULTS.md#global-answering)).
- Operators register `quads`, `classify`, and `analysis` durable jobs alongside Git sync imports, and the web UI and Python, Node.js, and JVM bindings expose read, submit, and cancel job controls; batch jobs, binding worker leases, and CLI analysis commands remain open.

## Libraries, server and operations

- In the Rust HTTP client, GraphRAG, durable jobs, history retention, change and merge requests, ontology typeahead and streamed change feeds have no typed method and use `call_json` or plain HTTP. Rate-limit retries and pacing are [opt-in](USAGE.md#rate-limits).
- Server releases include four Linux archives covering glibc and static musl on x86_64 and arm64, one archive for Apple silicon macOS and one for Windows x64. The server falls back to bundled Mozilla root certificates. JVM musl, PyPy, free-threaded CPython and WebAssembly database builds remain unavailable.
- Python mappings support cancellation and timeouts, and `sparkles.aio` covers all 26 `Dataset` handles plus bulk loads, patches, clones, and backups.
- The JVM binding runs Java functions in ARQ, failed algorithm write-backs can leave partial batches, and stored queries omit list parameters.
- Python, Node.js, and JVM bindings expose views, live queries, stored updates, kept-classification selectors, durable job read/submit/cancel controls, and query-time reasoning settings; binding worker lease operations and parameterized plan reuse remain open.
- [Direct Rust branch mutations](architecture-limitations.md#versioning-and-branches) detect conflicts on the calling thread only and may miss worker conflicts.
- A Fuseki service description sent to a running server creates one dataset, and must have a write endpoint. Access rules, timeouts, custom endpoint names and Java classes in it are refused, as [Assembler bodies](API.md#assembler-bodies) describes. Direct Graph Store naming is set per dataset on the command line and has no runtime route. [COMPARISON.md](COMPARISON.md) lists the unsupported query extensions.
- The [C interface](reference/bindings.md#c-libsparkles_ffi) covers merge gates of an existing database only. It runs no queries or updates.
- Change feeds refuse data-dependent triple protections, and visible triples can still reference hidden IRIs.
- GraphQL lacks subscriptions and automatic persisted queries. Mutations change one graph and run over HTTP only.
- The resource catalog requires admin access and lacks automatic remote mirroring and Croissant export ([Git sync limits](architecture-limitations.md#versioning-and-branches)).
- P-core placement targets Linux hybrid Intel CPUs.
- RDF/XML loads use one thread for documents with `rdf:ID`, lenient loads, transactional writes, and [compressed documents or streams](API.md#compression) of 8 MiB or more in automatic mode.
- RDF/XML entities expand within [fixed limits](API.md#nesting-limits), so a document that repeats an entity longer than about 256 bytes many times can be refused.
- Live RDF files stay unencrypted on disk, and repository keys lack KMS and Vault support. A [recovery identity](USAGE.md#recovery-identities-and-key-policies) opens a repository read-only and cannot authenticate who wrote it. A [write-only repository](USAGE.md#write-only-repositories) cannot detect that an identity was lost.
- [Replication](operations/README.md#replication) follows one dataset's `main` branch asynchronously and does not provide branch families, encrypted captures, continuous archiving, synchronous quorum, or automatic failover.

## Web workbench

- Forms support up to 500 targets with no separate SHACL heap cap, handle node-level `sh:or`/`sh:xone` subforms and blank graph names, and pair with combined SHACL and ShEx guard editing, while blank-node lists and values that no single triple of a complex path holds stay read-only.
- The ontology editor supports server IRI reservations on `main`, inferred frames beyond 256 axioms within server budgets, and up to 1,000 rows per frame part; renames skip triple terms and **Why?** may return no proof for classified parents.
- Locality modules are available over HTTP, in the CLI and in Rust. Ask and GraphRAG do not ground on them, and the bindings and MCP have no module operation (item 1731).
- Only the query page's results table reads read receipts, and a result that the browser cuts at its own limit shows none. Other pages report the commit and staleness in their own ways.
- Non-EL DL Queries copy the ontology in memory.
- Thesaurus trees page large hierarchies and display cross-dataset mapping labels, while `skosxl:labelRelation` and multi-graph notes or members stay read-only.
- Derived frames are read-only, while Browse renders structured OWL and collection fields alongside SKOS-XL summaries.
- Writes enforce branch grants and entity history includes blank-node commits, while co-editing does not broadcast across the store.
- The Pattern pane keeps subqueries, `BIND`, `SERVICE`, `FILTER EXISTS`, unions inside unions and multi-variable `VALUES` as locked text without server formatting fallback.
- The [live plan](API.md#live-query-progress) counts processor time on an operator's own thread only, and an operator that materializes reports the operators inside it once it has finished. Its overhead has not been measured ([item 27](ROADMAP-DETAILS.md)).
- Graph layout runs client-side without server caching or binary transfer, the overview does not group by named graph, and WebGL omits interactive badges, parallel predicates, and self-loops.
- Explore maps and facets apply the selected branch and bucket short date ranges by month.
- The embedding map shows only the head and gives a caller limited to some graphs or triples the PCA layout only. A projection on disk is used after a restart only while the head is the commit it was computed at.
- The validation overlay covers up to 1,500 drawn nodes and requires unrestricted access.
- The [data quality history](API.md#data-quality-history) requires unrestricted access, starts anew in clones, is not recorded on replication followers, and follows up to 50,000 results one by one.
- The schema diagram compares counts and datatypes with the direct instances of a class, and leaves other constraints uncompared. Its validation results need a SHACL guard, and results on blank nodes are counted without a class. The ShEx schema diagram reads ShExC and not ShExJ.
- Queries, Ask and Explore's facets share one reasoning mode and profile, while tracing a citation's sources follows materialized inferences only.
- The validation overlay revalidates up to 1,500 drawn nodes, requires unrestricted access, and omits quality timelines.
- The schema diagram compares counts and datatypes with the direct instances of a class, and leaves other constraints uncompared. Its validation results need a SHACL guard, and results on blank nodes are counted without a class. The ShEx schema diagram reads ShExC and not ShExJ.
- Queries, Ask and Explore's facets share one reasoning mode and profile, while tracing a citation's sources follows materialized inferences only.

## Roadmap

Planned work across these areas is tracked in [ROADMAP.md](ROADMAP.md).
