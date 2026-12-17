---
description: Consolidated known limitations across Sparkles querying, reasoning, search, AI, bindings, server, operations, and web workbench guides.
---

# Known limitations

This page consolidates the current technical and operational boundaries across all Sparkles guides.

## Querying

- Sparkles omits `js:`, `afn:context`, `lfn:`, `JSON` queries, `EXISTS { … }` group elements, multi-argument `AGG`, and `shortest(…)` syntax.
- `afn:print` and `afn:execTime` are no-ops, and `afn:collation` uses Unicode code-point order.
- The `SERVICE` cache lacks a dataset HTTP route and Prometheus metrics, and in-flight calls end on response or timeout only.
- Exact integer and decimal arithmetic caps at 4,096 digits, non-terminating division keeps 18 digits, and `AVG` rounds repeating quotients to 24 fractional digits.
- Unprofiled joins use distinct-value estimates.
- Sparkles maintains `table` views on `main` post-commit only, named views lack `view:witness` and `view:why`, and `onFailure: reject` and `declassify: true` return `unsupported-option`.
- Live queries are SSE-only, without WebSocket, MCP, Node.js, JVM, or UI views.
- Large window offsets shift sorted vectors, window witnesses are unknown, and historical window reads are unordered.
- Unordered `LIMIT`, unlimited `ORDER BY`, and `DISTINCT` on unprojected keys recompute, omit `position`, ignore `coalesceMs`, and resume with `reset`.
- Property paths return one witness, unbound endpoints scan all step subjects, and restricted union-graph readers can briefly see stale zero-length `*` rows.
- Named views check `memoryBytes` post-pass, shared circuits inherit creator budgets, and view maintenance is single-threaded per dataset.
- Backups and persistent clones restore views suspended, while in-memory clones drop them.
- Views skip disclosure-guarded graphs and refuse multi-wildcard or clock-reading protection patterns.
- The linter reads whole files, refuses inputs above `--max-bytes`, skips embedded SHACL in N-Triples, N-Quads, or ambiguous blank nodes, and skips JSON-LD `@index` queries, files over 8 MiB, or expansions above 4×.
- Mappings run as imports only rather than virtual SQL, PostgreSQL, DuckDB, or Parquet queries, expose 20 SPARQL function maps, and run stored mappings synchronously without a UI page.
- CSVW checks are strict, template lookups mint fresh blank nodes, and fractional or exponent JSON numbers lose their original spelling.
- Sparkles omits openCypher, [JSON query languages](specs/C24-json-query-languages.md), and standalone Datalog `?-` queries, and the CLI manages stored queries locally only.

## Reasoning and validation

- Datalog and materialization omit existential heads, standalone `?-` queries, generalized-fact proofs, and custom relations beside included OWL rules.
- Derived facts write to `urn:x-sparkles:inferred`, history-less compaction forces a rebuild, and fallback `peakBytes` may omit an aborted peak.
- The next query rechecks edited OWL 2 QL ontologies, and rewrites past `budget.maxUnion` fall back to demand.
- [Auto reasoning](API.md#query-time-reasoning) skips cost comparison, while demand reasoning rejects `DESCRIBE`, lacks views, and invalidates its cache per commit under universal rules.
- Inferred visibility ignores provenance, Query table cells lack **Why?**, `why_empty` omits unbound targets, and witnesses rebuild on reload and may truncate.
- Only summary and check ontology reads fetch missing `owl:imports`, and reads lack a separate size budget and may delay cancellation on cold caches.
- ROBOT commands omit `--server` and `--prevent-invalid-references true`, and ill-typed literal support is incomplete.
- Rooted and counting runs can fall back to Horn, and Horn bounds cannot certify modules outside SROIQ(D) tableau limits.
- Rooted edits and changes to keys, data properties, datatypes, anonymous individuals, or role ranges force full classification rebuilds.
- Editor frames omit retained property and individual entailments and explanation links, and Python and Node.js lack typed kept-result selectors.
- DL classification reads DL-safe SWRL from `.ofn`, RDF/XML, Turtle, OWL/XML and JSON. The [OWL RL forward program](reasoning/README.md#dl-safe-swrl-rules) reads RDF rules and requires concrete data bindings and assertion heads.
- Lenient reads skip `owl:AllDisjointClasses` with undeclared members, and large lists can exceed row limits.
- Sparkles lacks textual OML syntax and closed-world cardinality checks, and Jena `@prefix` IRIs must be enclosed in angle brackets.
- Datatype bounds fail when axioms distinguish undefined datatypes, valueless literals, or regex patterns; failed checks still charge budget, patterns lack automata, and datatype edits force full reclassification.
- `shacl-af` updates recompute each focus node in full and lack query-time reasoning, explanations, and witnesses.
- Recursive SHACL shapes and unanchored SHACL-SPARQL constraints force full checks per write, and only standalone ShEx guards with copied schemas restore cached typing after clean shutdown.
- Validation endpoints refuse callers with graph or triple restrictions.

## Search and AI

- Entity search builds lazily in memory per branch without `at` or `inferences` support, splitting on spaces, punctuation, camel case, and digits.
- Full-text search omits `ThaiAnalyzer`, recognizes a subset of Fuseki language tags, uses jieba for `zh-dict`, scores quads with BM25 rather than BM25F, and commits config builds per write.
- The CLI lacks `--quantization`, HNSW catch-up can rescan rows, and `f16` recall is unmeasured for Euclidean or offset dot-product metrics.
- Unbounded multi-target paths and cycle-closing Yen spurs run one-sided, and weight ratios above 2²⁸ can hide ties.
- Weighted betweenness requires finite positive weights, write-back lacks deadline and queue ordering, the UI lacks algorithm completion, Sparkles omits openCypher, and Graphalytics covers small BFS, WCC, and PageRank only.
- `geo-epsg` covers part of EPSG, and the server CLI lacks `--geo-grids DIR`.
- GeoSPARQL does not support GML solids, 3D constructions, exact curves, intersection-splitting line unions, or [Jena-compatible geometry mode](COMPARISON.md#geosparql).
- Homonymous entities can collide in Ask, context chips do not seed entity linking, and pinned saved answers require unrestricted access.
- Fresh CLI runs rebuild schema context, embedded searches use provider timeouts, and ChatGPT plans cannot replace provider keys.
- [Provider benchmarks](benchmarks/natural-language/RESULTS.md#ask-across-providers) omit local models, LC-QuAD 2.0, and Anthropic cache hit rates.
- Denied admin MCP calls return tool errors without OAuth scope challenges.
- Memory import skips Cursor SQLite and Copilot Chat, and Sparkles does not ship in-process memory APIs, shape templates, composite tools, framework adapters, or A2A skills.
- Ingestion does not process images or audio, scanned PDFs require external OCR, and office conversion runs outside the query pool.
- Spreadsheet IRI suggestions require exact or folded labels, and `confirmTokens` skips extra sheets.
- Cross-dataset evidence holds can outlive deleted origins, and projection reconciliation runs on proposals only ([read preparation limits](server/README.md#read-view-preparation-limits)).
- Offline shared-entity replay does not publish results, and the valid-time profile lacks automatic projections and a dedicated UI.
- Daily token caps can delay GraphRAG refreshes, reports may cite withdrawn evidence without marking `stale`, per-audience configuration is absent, and auto-routing can send global questions to local Ask ([study](benchmarks/natural-language/RESULTS.md#global-answering)).
- Operators register `quads` and `classify` durable jobs only (Git sync submits imports), bindings, MCP, and UI lack job handles, later runs skip rechecking submitter grants, claims scan 4,096 runs per state, and completed records can fill `maxControlBytes`.

## Libraries, server and operations

- In the Rust HTTP client, untyped admin routes covering change feeds, clones, merges, search, reasoning, validation, and settings use `call_json`, and callers pace rate limits themselves.
- Source builds target Linux x86-64/ARM64 and macOS Apple silicon (the CLI requires host CA certificates), with no JVM musl, PyPy, free-threaded CPython, or WebAssembly database builds.
- Python mappings lack cancellation and timeouts, and `sparkles.aio` omits admin and bulk calls.
- The JVM binding runs Java functions in ARQ, failed algorithm write-backs can leave partial batches, and stored queries omit list parameters.
- Node.js and JVM lack views and live queries, Python and JVM lack stored updates, Python and Node.js lack kept-classification selectors, and all three omit durable jobs, query-time reasoning settings, and parameterized plan reuse.
- [Direct Rust branch mutations](architecture-limitations.md#versioning-and-branches) detect conflicts on the calling thread only and may miss worker conflicts.
- Fuseki assemblers cover single datasets, direct Graph Store naming is startup-only, and Sparkles omits JVM metrics alongside the unsupported query extensions listed in [COMPARISON.md](COMPARISON.md).
- Change feeds refuse data-dependent triple protections, and visible triples can still reference hidden IRIs.
- GraphQL lacks mutations, subscriptions, persisted queries, and a UI page.
- The resource catalog requires admin access and lacks mirrors, Croissant export, and resumable downloads, while search and OLS4 skip licence enforcement ([Git sync limits](architecture-limitations.md#versioning-and-branches)).
- P-core placement targets Linux hybrid Intel CPUs.
- Backups cover single datasets, live RDF files stay unencrypted, and repository keys lack KMS, Vault, and age support.
- [Replication](operations/README.md#replication) follows one dataset's `main` branch asynchronously and does not provide branch families, encrypted captures, continuous archiving, synchronous quorum, or automatic failover.

## Web workbench

- Forms support up to 500 targets with no separate SHACL heap cap, and exclude ShEx, graph-reading target filters, blank graph names, blank-node lists, complex nested paths, and node-level `sh:or`/`sh:xone` subforms.
- The ontology editor keeps IRI policy browser-local, renames skip triple terms, inferred frames cap at 1,000 rows per part and omit property or individual entailments, and **Why?** may return no proof for classified parents.
- Non-EL DL Queries copy the ontology in memory.
- Thesaurus trees cap at 2,000 narrower concepts, 5,000 roots, and 100 search hits; cross-dataset mappings show local IRIs, `skosxl:labelRelation` and multi-graph notes or members are read-only, and installing the SKOS guard replaces any existing guard.
- Derived frames are read-only, and Browse skips SKOS-XL, collections, property assertions, keys, and chains.
- Writes check dataset access, entity history omits blank-node-only commits, and co-editing does not broadcast across the store.
- In the Pattern pane, `UNION`, `GRAPH`, inline `VALUES`, `MINUS`, and `FILTER NOT EXISTS` stay text-locked without server formatting fallback, and **Plan on pattern** shows completed or explained plans only.
- Graph layout runs client-side without server caching or binary transfer, the overview does not group by named graph, and WebGL omits interactive badges, parallel predicates, and self-loops.
- Explore maps and facets read `main` only, date facets group by year, and the Pattern pane locks `VALUES` from **Use in query**.
- The embedding map lacks saved Leiden colouring, `Shift+M`, and restricted-caller support.
- The validation overlay revalidates up to 1,500 drawn nodes, requires unrestricted access, and omits quality timelines and schema diagrams.
- Ask checks, empty-result diagnostics, and facets read materialized inferences rather than demand reasoning.

## Roadmap

Planned work across these areas is tracked in [ROADMAP.md](ROADMAP.md).
