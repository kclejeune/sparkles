---
description: Consolidated hard caps, unsupported modes, and architectural tradeoffs across Sparkles storage, versioning, querying, reasoning, search, AI, libraries, web UI, and deployment.
---

# Limits and tradeoffs

This reference collects subsystem boundaries, hard caps, and known limitations for the
current source build so feature guides stay focused on everyday workflows. For standards
conformance numbers, see [Standards and compatibility](../CAPABILITIES.md).

## Storage and durability

### Scale, formats, and encryption

- **Published scale:** the published English DBpedia comparison indexes 1.24 billion input lines (1,014,683,275 distinct triples, 25.8 GiB index on disk, 14 GiB memory scope).
- **Format cutoff:** pre-cutoff index generations 2 through 4 and dataset format 1 are refused (current index formats are 5, 6, and 7). Check compatibility with `sparkles dataset migrate --check`, and export with a compatible older build before reloading.
- **Format selection:** persistent datasets default to Format 6 (`partitioned`) after an empty flat first generation, raising the reader floor to version 15 (18 with BP128, 19 with virtual default GSPO, and 20 with Unix-only Format 7 `lsm`; other enabled features can raise the floor further). `SPARKLES_INDEX_FORMAT=flat` keeps Format 5; existing datasets do not convert on open, though forced writer switches can convert the next build.
- **Opt-in layouts:** BP128 column compression and Format 7 (`lsm`) require explicit opt-in, and the `lsm` writer switch applies process-wide.
- **On-disk encryption:** live index, vocabulary, and WAL files stay unencrypted on disk. Encryption at rest applies only to encrypted backup repositories and `--spill encrypted` spill files.

### Compaction, tiering, and codecs

- **Compaction and bulk loads:** populated-store bulk rebuilds serialize writers (staging can run before acquiring the lock), and partial compaction exceeding its allowance falls back to a full rebuild. Below 128 MiB build memory, the format chooser selects the streaming flat path unless a process-wide virtual-GSPO or `lsm` writer switch is set or the existing base uses `lsm`.
- **Small first-load threshold:** empty-head non-stream loads with a positive bulk threshold and an estimated count up to `min(bulk_threshold, 8192)` quads (at 80 bytes per quad) use the first-load delta path. Pure streams probe up to 8 MiB, and graph restrictions force a transaction.
- **Segment tiering:** datasets with ranges offloaded to the S3 segment tier require a configured segment backend (wired via `serve --segment-tier-config` or its environment equivalent). Offline CLI commands lack that backend, and unreferenced bucket objects are not reclaimed automatically.
- **Vocabulary codecs and prewarm:** front coding is the default and FSST is opt-in because measured string-heavy warm queries ran 4% to 10% slower with FSST (and 12% slower on two DBpedia queries). `--prewarm` caps its recorded page list at 4 GiB instead of bounding total process memory, and cold page faults can slow initial queries.
- **RDF/XML parsing:** parallel RDF/XML loading drops to one thread for documents with potential `rdf:ID`, lenient mode, or sequential transaction sinks; automatic mode probes up to 8 MiB so larger compressed streams drop off the mapped-file path without rejecting input. Entity expansion caps at 1,024 entities, 16 KiB per entity, depth 8, and 1 MiB combined allowance, charging expansion beyond 256 bytes and 4x written length.

## Versioning and branches

- **Historical reads and snapshots:** point-in-time queries require a retained state or unbroken reverse delta chain to a later retained state, and historical full-text queries require a retained text index (rebuildable after pinning). Native history backups preserve settings and rebuild snapshot text indexes on restore; ordinary captures omit the pin catalog, `clone` builds only the current text index and omits `git-sync.json`, and named pins do not auto-rebase.
- **Change-log volume:** detailed change-log capture uses a configurable default threshold of 1,000,000 quads (evaluated across empty initial states, combined old and new sizes, or bounded change candidates including duplicates) and a 128 MiB build allowance. Larger changes record counts and metadata only.
- **Bulk crash recovery:** if a crash follows `CURRENT` publication before the change-log append, reopening a store whose log covers the preceding commit recovers the entry as full changes (when both states fit comparison limits) or a `Bulk` summary, preserving counts and message. Authors live only in the change log and are omitted on recovery; a first bulk load with no prior log record can leave a gap.
- **Embedded Rust branch dispatch:** branch publication and deletion coordinate shared locks and tails across threads, while `check_transaction_caller` guards against same-thread self-wait. A caller holding an open write transaction must avoid blocking on a worker thread that needs the same writer.
- **RDF Patch:** one patch applies in a single write transaction (committing all accepted `TX ... TC` blocks together), and blank-node labels address only existing nodes in their dataset. Text and Thrift patches cap triple-term nesting at 64 levels and individual terms at 64 MiB; rotated patch export and bidirectional live reconciliation are omitted.
- **Git sync and change requests:** incremental Git imports apply net changes across affected blank-node partitions while initial verification checks all graphs. Clones and restores require local remote configuration, webhook admission caps at 30 distinct deliveries per remote per rolling minute per server process, and change requests cover governed vocabularies only.

## Querying and execution

### Caps, execution, and federation

- **Nesting caps:** query plans nest up to 4,000 levels (HTTP returns `400` above cap), bracket expressions up to 256 levels, the parser text-derived depth bound up to 1,024 levels, the parsed algebra guard up to 2,112 levels, and stored triple terms up to 256 levels.
- **Exact arithmetic:** integer and decimal arithmetic caps at 4,096 significant digits and scale 4,096. Repeating division truncates toward zero targeting at least 18 fractional digits (or 18 significant digits for very small quotients) subject to those caps, repeating `AVG` rounds to 24 fractional digits, and terminating quotients stay exact within bounds.
- **Execution and spill:** a guarded execution-time hash-to-merge switch handles fully materialized, sorted single-key inner joins, and factorized aggregation is supported; general mid-query join reordering and arbitrary factorized intermediates remain unimplemented. Unprofiled joins fall back to distinct-count estimates, order-sensitive `DISTINCT` queries cannot spill to disk, and legacy caller-owned transaction snapshot helpers bypass memory budgets (use `WriteTxn::prepare_read_view`).
- **Jena ARQ omissions:** Sparkles omits `js:` JavaScript functions, ambient `afn:context`, selected `lfn:` functions, and the ARQ `JSON` query form. `afn:print` and `afn:execTime` return true without side effects, and `afn:collation` uses Unicode code-point order.
- **Federated `SERVICE`:** streaming cursors accept JSON responses whose `results` precede `head`, whereas eager calls and `loop:` batches collect answers per call or batch. `SERVICE SILENT` without `loop:` withholds partial solutions until completion (spilling if needed) so endpoint failure yields one empty solution, while local cancellation and resource errors still propagate.
- **Read receipts:** opt-in read receipts cover SPARQL queries, stored-query runs, and Graph Store reads. Streamed answers with an unsettled row cap or `SERVICE SILENT` omit early completeness headers and carry settled metadata only in `application/x-sparkles+json`; meaning digest, selected valid time, invalidation token, and signature fields remain unpopulated on the read path.

### Views, paths, and mappings

- **Incremental view maintenance:** `maintenance: commit` on a `graph` view returns `unsupported-option`. Commit-maintained table views require a fully incremental plan over stored data and run serially under writer coordination without grouped commits; graph views require explicit `mode: graph` (committing separately), and cross-view cycles are not detected automatically.
- **View guards and scheduling:** views skip disclosure-guarded graphs, reject unstable protection patterns, and restore suspended until reactivated. One maintenance round owns the shared worker pool while other datasets can still run cells locally subject to admission.
- **Live queries:** ordered windows under `GRAPH ?g` or with `EXISTS` in an order key recompute, and unordered `LIMIT` omits `position`. Python, Node.js, JVM, and MCP omit the ordered resume token (Rust, SSE, and WebSocket supply it), and live subscription queues reset past 1,000,000 rows.
- **Property paths and mappings:** reachability paths deduplicate endpoint pairs (explicit path search supports multiple paths), and two-unbound-end scans iterate edge sources or chunked start nodes. Function maps support SPARQL 1.1 scalar calls plus `STRLANGDIR`, `LANGDIR`, `hasLANG`, and `hasLANGDIR`; graph-dependent `EXISTS`/`NOT EXISTS` and other SPARQL 1.2 functions require a `CONSTRUCT` template. SQL mapping sources support feature-gated SQLite only, stored mappings retain only their latest `last_run` slot, and Node.js and JVM bindings omit the table loader.

### Alternative query surfaces and tooling

- **JSON-LD 1.1:** compaction, flattening, and framing hold the document in bounded memory, refuse RDF 1.2 triple terms, and require registered contexts for remote references in the CLI and server (inline contexts work everywhere and Rust accepts custom loaders). JSON-LD 1.0 mode, HTML script extraction, and non-Rust or MCP document wrappers are omitted.
- **GraphQL:** omits subscriptions and automatic persisted-query registration, and mutations target one configured graph over HTTP `POST`.
- **openCypher and Bolt:** read-only openCypher omits selected list functions (including `head`, `last`, and `tail`, though `size()` accepts lists), indexing, comprehensions, shortest-path lowering, temporal constructors, writes, MCP tools, and UI pages; replicas capture Cypher settings only at initial snapshot. The read-only Bolt listener advertises its own address for routing, omits plan hit counters, does not parse PROXY protocol, and has no checked-in driver coverage for `.NET`, `cypher-shell`, or Neo4j Browser.
- **Stored updates and linting:** stored update preconditions refuse callers restricted to graph subsets, and parameters bind only in `ASK` checks (excluding embedded SHACL shapes). `sparkles tools lint` reads bounded whole files (default 256 MiB via `--max-bytes`), skips embedded SHACL in N-Triples or N-Quads and ambiguous literal owners, and caps JSON-LD checks at 8 MiB per document with a 4x work allowance (clamped to 1 to 64 MiB) plus deadline checks.
- **Satisfiability and governed metrics:** query satisfiability checks named class disjointness, domains, ranges, hierarchies, inverses, and literal/resource clashes while skipping restrictions, disjoint properties, import closures, `FILTER` constants, `MINUS`, `NOT EXISTS`, and `SERVICE`. Governed metrics require stable single-commit queries, repeat facts in a weighting subquery for allocation unless backed by a view, round allocated shares independently, and lack Python, Node.js, JVM, and web console execution; Ask matches unambiguous parameterless metrics by normalized name, alias, or example question.

## Reasoning and validation

### Forward, demand, and query-time reasoning

- **Materialization and Datalog:** forward materialization writes to `urn:x-sparkles:inferred` by default (restricted chase default, opt-in semi-oblivious chase) and omits standalone `?-` queries and mixing custom relation programs with the built-in OWL include. Forward explanation omits non-RDF generalized facts (demand explanations cover them), and generation changes without usable closure or intervening history require a full rebuild.
- **Query-time and OWL 2 QL:** explicit `owl-ql` checks edited terminology after commit publication and logs a warning without vetoing the commit. Rewriting defaults to `budget.maxUnion` of 1,024 per BGP (with factoring) and falls back to demand reasoning when unsuitable; auto reasoning chooses by materialized coverage, freshness, and readability. Demand tables key on view and commit with cross-commit anchors for eligible maintained inputs, excluding masked views.
- **Visibility, proofs, and checkpoints:** a partially hidden SWRL program disables flattened witnesses and SWRL traversal in compact proofs (independently visible non-SWRL support still applies), and `reviewedOnly` reads require sufficient untruncated support. The `why_empty` why-not subcheck requires one ground pattern with three constants, while other `why_empty` checks still run. Grounded witness checkpoints restore maintenance state when dataset, branch, generation, commit, rules, graph set, and cap match, though checkpoints can truncate, cannot authorize visibility without fresh proofs, and rebuild on generation changes, internal relations, or unresolved local terms.

### OWL 2 classification, tooling, and shapes

- **OWL 2 classification caps:** rooted and counting DL runs can fall back to conservative Horn bounds outside certified modules (inspect `complete` and use strict mode). Internal tableau caps are $2^{26}$ steps per call, 65,536 completion-tree nodes, 64 property-disjointness members for pair expansion, 64 readings, lower-cardinality threshold 32, nominal nesting 32, and 32,768 role-automaton states.
- **Incremental classification and justifications:** incremental reuse depends on retained dependencies, fragment, identity, and changed axioms, falling back to a fresh run on invalidating changes; diff scans cap at `min(previous_axioms + 4096, 10_000_000)` and ontology browser `about` reads cap at 20,000 quads. Unsupported datatype IRIs, ill-typed values, and unsupported regex facets can defeat a bound under budget, kept justifications cover bounded named clauses from retained evidence, and forward-mode DL-safe SWRL requires supported heads and bound data arguments.
- **Ontology tooling and imports:** explicit `imports=fetch` requires a writable server and dataset, Update admin authorization, and shared import-map administration, and never runs on `HEAD`, historical, or `sourceId`-pinned reads. ROBOT commands reject `--prevent-invalid-references true`, locality extraction flags only definitive lexical mismatches on known datatypes, conservativity merge gates omit property hierarchies, property assertions, and anonymous expressions, textual OML syntax is omitted, and Jena `@prefix` directives require angle brackets around IRIs.
- **SHACL and ShEx:** validation endpoints require whole-dataset visibility (restricted callers can still write under guards). `shacl-af` replays from lower orders for nonlocal groups and omits query-time execution, proofs, and witnesses; disconnected SHACL-SPARQL dependencies can invalidate all targets of the affected shape. SHACL 1.2 omits reifier constraints, `sh:uniqueValuesFor`, `sh:subsetOf`, `sh:someValue`, `sh:rootClass`, `sh:singleLine`, and custom functions.
- **ShEx caches and OWL-compiled guards:** clean-close ShEx typing caches (256 MiB per guard) restore only for standalone copied schemas with matching head, baseline, and fingerprints; ShEx remaps stored blank-node labels and omits `RESTRICTS` and `EXACTLY` reference syntax. Closed-world guards compiled from OWL axioms omit keys, irreflexivity, `owl:hasSelf`, defined datatypes, and subproperty entailments, do not auto-update on ontology edits, and lack binding or MCP wrappers.

## Search, spatial, and graph algorithms

- **Full-text and entity search:** live ontology typeahead shares warmed branch indexes (including live inference decoration), whereas `at`, pinned, and `no_cache` reads build isolated indexes. Normalization folds case and diacritics, splits on non-alphanumerics, adds camel-case and digit tokens on local names, and uses ICU for Thai segmentation; graph- or triple-restricted BM25F views build private charged indexes.
- **Vector search:** non-cosine `f16` eligibility samples up to 512 rows and falls back to `f32` when the max-absolute-value to span ratio exceeds 64 to protect recall.
- **Paths and graph algorithms:** multiple or unbound target searches and cycle-closing Yen spurs run one-sided, and high edge-weight ratios (above $2^{28}$, or `maxLength * ratio > 2^51` on bounded searches) switch to a single-source fallback. Weighted betweenness requires finite strictly positive weights, background write-back follows arrival-order admission without an update deadline unless configured, and the checked-in Graphalytics harness covers 18 pinned native reference cases across all six algorithms (larger scales are not reported).
- **GeoSPARQL:** `geo-epsg` covers a subset of EPSG, and operator-supplied NTv2 or NADCON datum grids (`--geo-grids` or library registration) are needed only for transforms using those grids. GeoSPARQL omits GML solids, true 3D constructions, exact curved geometry (arcs linearize), and intersection-splitting line unions; the 7 Oxigraph suite exceptions reflect EPSG:4326 latitude-first axis order and rejection of unclosed rings.

## AI, agents, and ingestion

- **Grounded Ask:** ambiguous labels trigger candidate or clarification handling, and `groundAbout` seeds entity linking outside Global mode. Verifiable pinned answers remain readable under restricted grants while unverifiable policy or report history withholds details. Fresh CLI runs rebuild in-process schema context, configured providers require their own credentials, and default provider timeouts are 60 s request and 10 s connect.
- **Agent memory:** `sparkles ai memory import` reads exported Cursor transcripts and Copilot CLI records instead of Cursor workspace SQLite stores or editor Copilot Chat, and external framework adapters and A2A server skills are omitted. `memory_brief` builds each brief per call without compiled caches, `ingest_episode` resolves explicit-offset RFC 3339 instants and unbounded endpoints while keeping uncertain forms textual (`occurredAt` is stricter), and `entity_timeline` returns 100 entries by default (1 to 500 newest, 64 MiB working allowance), reading historical recorded claims only when an evidence configuration is bound to the selected state.
- **Document ingestion:** standalone image and audio ingestion is omitted, scanned PDFs require the `pdf-ocr` build and an external OCR runtime, and Office conversion runs in a bounded worker process or thread outside query memory accounting. Spreadsheet IRI linking separates exact lexical auto-links from ambiguous candidate suggestions (vectors off), capped at 5 columns, 500 values per column, and 50 calls; workbook ingestion independently drafts up to 20 visible populated sheets with a default extraction confirmation threshold of 200,000 tokens.
- **GraphRAG, analyses, and durable jobs:** daily token admission can defer GraphRAG refreshes and mark reports with ended evidence `stale`. Up to 64 named report configurations are supported, while automatic refresh follows the default and Ask, memory tools, the web UI, and native backups lack full multi-configuration parity. Maintained analyses recompute one generation per definition per pass without incremental execution or separate refresh quotas; offline shared-entity comparison carries no publication authority (live authenticated calls replay idempotently). Durable jobs expose per-run claim and publication without client-visible batch jobs, and built-in job kinds are server-owned while bindings support worker leases for eligible custom quads jobs.

## Libraries, server, and deployment

- **Platforms and runtimes:** release archive and smoke matrices cover GNU and musl Linux (x86-64 and Arm64), Apple Silicon macOS, and x64 MSVC Windows; bundled Mozilla root CAs act as fallback only on non-Apple, non-Android Unix when no explicit certificate path or native roots exist. Supported distributions omit JVM musl, PyPy, free-threaded CPython, and WebAssembly database builds (the browser formatter is separate). Linux hybrid core placement favors performance cores up to one in-flight request per core while the query pool uses both core types.
- **Language bindings:** in `sparkles-client`, GraphRAG, durable jobs, history retention, change or merge request administration, ontology search, and SSE change feeds use `call_json` or raw streaming HTTP; default retries cover up to 3 attempts including eligible `429` responses (250 ms initial backoff, 30 s cap, 60 s max `Retry-After`), with separate pacing and `429` budgets opt-in. Embedded bindings reuse parameterized plans per snapshot (not across snapshots), JVM batched algorithm write-backs have batch-sized atomicity, and `libsparkles_ffi` exposes merge gates and control calls without a query or update API.
- **Fuseki compatibility and access control:** uploaded Fuseki assemblers create one service and one dataset with a required write endpoint, reject Java classes, access rules, timeouts, and custom names, ignore TDB2 locations, and check union-default agreement. Direct Graph Store naming is startup configuration without a runtime route. Change feeds refuse data-dependent triple protections, visible triples can still mention hidden IRIs, and resource catalog access defaults to admins (omitting automatic remote mirroring and Croissant export).
- **Backups and replication:** repository-key management lacks native KMS or Vault providers (S3 storage separately supports SSE-KMS). Recovery identities open repositories read-only without authenticating writers, and public recipients cannot verify private recovery key availability. Replication follows one dataset's `main` branch asynchronously per subscription with manual promotion, omitting branch families, encrypted capture files, continuous WAL archiving, synchronous quorum, and automatic failover; primaries refuse to replicate datasets containing undeclassified view graphs until resolved.

## Web workbench

### Query and results

- **Read receipt preview truncation:** read receipts display on the Query page outside Explain. Browser preview truncation at 16 MiB or the row cap (1,000, 10,000 default, 100,000, or 1,000,000 rows) can drop trailing receipt metadata, which the preview notice explains.
- **Pattern pane lockouts:** subqueries, `BIND`, `SERVICE`, positive `FILTER EXISTS`, nested `UNION`, and multi-variable `VALUES` stay locked as text without server-side fallback.
- **Live plan attribution:** live plans attribute CPU time on the pulling thread, and nested eager fallback children do not run independent cursor pulls.

### Explore, maps, and embeddings

- **ForceAtlas2 layout scope:** large-graph ForceAtlas2 runs inside a browser worker without server-side layout caching, binary layout transfer, or named-graph grouping in the overview.
- **WebGL edge rendering:** labelled query views preserve parallel predicates and self-loops, whereas unlabelled views collapse directed pairs and skip loops.
- **Count badges:** up to 1,500 count badges render, abbreviating counts above 99, with no badge-specific interaction.
- **Explore date binning:** base date bins use years and refine eligible scopes to months over 1 to 24 months (limit 25).
- **Embedding projections:** projections read branch head, restrict limited readers to PCA, and reuse saved projections only while the head commit matches.

### Ontology, thesaurus, and forms

- **Ontology frames and DL Query:** ontology frames cap at 1,000 rows per part. The general DL Query fallback copies ontology data in memory (kept results avoid copying), and **Why?** can omit justifications for classified parents when evidence is not retained.
- **Locality module extraction:** locality module extraction is exposed in HTTP clients only and is omitted from Ask, GraphRAG, MCP, and embedded language facades.
- **Read-only ontology and SKOS edits:** derived frames, `skosxl:labelRelation`, and cross-graph SKOS edits stay read-only, and co-editing presence scopes to a single entity.
- **Shape-driven forms:** forms cap at 500 additional affected targets, 200 values per field, 1,000 term edits per change, and a 10 s validation timeout. Well-formed non-inverse lists edit up to 200 IRI or literal members, while blank-node members and ambiguous multi-triple paths stay read-only.

### Quality and schema diagrams

- **Validation overlays and visibility:** validation overlays revalidate up to 1,500 drawn nodes in batches of 500. Both validation overlays and data quality history require whole-dataset visibility by design.
- **Quality history retention:** history starts fresh in clones, omits follower staging, and switches from individual results to counts past 50,000 results or 32 MiB. Timeline compaction targets 10,000 commits.
- **Schema overlays and shape diagrams:** schema overlays inspect direct class instances and SHACL guard reports, counting blank and untyped nodes as unclassified. Shape diagrams currently parse ShExC only.
- **Reasoning and citation preferences:** Query, Ask, and Explore share reasoning preferences, and citation tracing selects materialized inference mode without excluding asserted evidence.
