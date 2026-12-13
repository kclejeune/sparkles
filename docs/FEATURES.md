---
description: Overview of Sparkles capabilities across querying, storage, search, reasoning, server security, AI agents, the web workbench, bindings and operations.
---

# Features

Sparkles provides an RDF store, query engine, HTTP server, embedded web workbench and
in-process language bindings. Each section below summarizes one capability area and links
to its detailed guide. For five-tier delivery maturity across every subsystem, read the
[Capability matrix and status](CAPABILITIES.md) and [Known gaps](CAPABILITIES.md#known-gaps).

The standard server includes local embeddings, OCR support and encrypted backup
repositories, each enabled through runtime configuration. The [roadmap](ROADMAP.md) orders
remaining phases, and the [design specs](specs/README.md) record contracts and decisions.

![Capabilities map showing how the nine capability areas compose across delivery surfaces, execution and indexing engines, and the shared store and runtime foundation](images/capabilities-map.svg)

* [Querying](#querying)
* [Storage and history](#storage-and-history)
* [Search and graph analysis](#search-and-graph-analysis)
* [Reasoning, validation and schema](#reasoning-validation-and-schema)
* [Server and security](#server-and-security)
* [AI and agents](#ai-and-agents)
* [Visualization and editing](#visualization-and-editing)
* [Libraries and integrations](#libraries-and-integrations)
* [Deployment and operations](#deployment-and-operations)

## Feature categories

### Querying

Sparkles evaluates [SPARQL Query and Update](querying/README.md#sparql-queries-and-updates)
across W3C SPARQL 1.0, 1.1 and 1.2 alongside supported Apache Jena ARQ extensions,
automatic federated `SERVICE` bound-join pushdown, disk-spilling streaming execution and
[incremental views](querying/incremental-views.md). Join planning combines characteristic
sets, worst-case-optimal Leapfrog Triejoin, range and band inequality joins and factorized
aggregation.

[Standards conformance](querying/README.md#standards-conformance) pairs the W3C suites with
a reference algebra evaluator and differential checks. The querying guides also cover
[command-line tools](querying/formats-and-tooling.md#command-line), local
[update previews](USAGE.md#previewing-a-write),
[aggregate error settings](querying/README.md#aggregate-errors) and
[formatting and editor support](querying/formats-and-tooling.md#formatter-and-editor-support).

### Storage and history

Sparkles loads RDF into [compressed quad permutations](storage/README.md#storage-and-indexes)
with durable group commits, online compaction, clones, integrity checks and
[dataset storage quotas](storage/README.md#dataset-storage-quotas). Snapshots share
persistent tree nodes with the writer so readers isolate cleanly without blocking writes.

[Versioning and branches](storage/versioning.md) provide gap-free retained commits, `AS OF`
time travel, commit diffs, SSE change feeds, RDF Patch, conflict-checked merges on
protected branches and [Git export and ref import](storage/versioning.md#git-serialization-and-export).

### Search and graph analysis

Sparkles combines [full-text, vector and hybrid search](search/README.md#search) directly
with SPARQL patterns. BM25 full-text search ships 29 Lucene-compatible analyzers and CJK
dictionary segmentation, while vector search provides quantized (`sq8`, `f16`, `bq`, `pq`)
and filtered HNSW indexes, result caching, reciprocal rank fusion and embeddings on write.

Graph analytics include shortest, k-shortest, weighted and bounded all-paths search beside
community detection, centrality, similarity and graph embeddings.
[GeoSPARQL](search/README.md#geosparql) adds OGC GeoSPARQL 1.1 functions, versioned v4
spatial indexes, k-NN joins, datum shifts and map views.

### Reasoning, validation and schema

Sparkles derives facts through
[incremental RDFS, OWL 2 RL, Jena rules and Datalog programs](reasoning/README.md#reasoning)
with default-on Union-Find `owl:sameAs` compression,
[SHACL-AF and SPIN rules](reasoning/validation.md#shacl-rules), query-time RDFS and OWL 2
QL rewriting and cached demand derivation. Explanations produce derivation trees, bounded
why-not hypotheses, entailment diffs and minimal supports.

The native [OWL 2 ontology API and classifier](reasoning/owl-classification.md#owl-2-ontologies)
reads, edits and classifies OWL 2 EL, Horn-SHIQ and bounded counting DL ontologies,
including DL-safe SWRL `DLSafeRule` axioms parsed from functional-style syntax, RDF/XML,
Turtle, OWL/XML and JSON.
When a Horn-SHIQ run exceeds its memory budget, it retries with deferred automaton states before falling back to OWL 2 EL. It checks large datatype components on demand. Checked models and proofs can establish class and instance answers for enumerated fillers with counting, and Horn countermodels with bounded locality can certify finite unions with qualified counts. Horn lower and upper bounds with coalesced inverse-aware picks and a native SROIQ(D) tableau settle ontologies after a bounded disjunctive run falls back, covering nominals, assertions, disjointness groups and qualified cardinalities across open-class modules and full-ontology realization. The ontology API supports the OWL form of [OML models](reasoning/owl-classification.md#oml-and-opencaesar-models).
Validation covers [SHACL 1.2](reasoning/validation.md#shacl),
[ShEx 2.2](reasoning/validation.md#shex), combined write guards and
[schema discovery with drafted shapes](reasoning/validation.md#schema-discovery-and-drafted-shapes).

### Server and security

The server implements [Apache Jena Fuseki protocols](server/README.md#server-and-protocols),
configuration conversion, read-only GraphQL, versioned stored queries, a DCAT 3
[resource catalog](server/README.md#resource-catalog) and
[linked-data publishing](server/README.md#linked-data-publishing) with content negotiation
and an OLS4 REST subset. [Access controls](server/README.md#access-control-and-security)
enforce dataset, graph, branch, endpoint and triple grants across Basic, OIDC, API-token,
trusted-proxy and TLS authentication.
[Reviewed updates and uploads](API.md#reviewed-updates-and-uploads) can require the
selected branch and head to match at publication.

### AI and agents

Sparkles connects agents over [MCP](ai/README.md#mcp-server) with scoped tool profiles
(`explore`, `memory`, `admin`), semantic search, policy-driven `sparql_update` approval
queues, scratch-branch handoffs and data-change subscriptions.
[Plain-language Ask](ai/README.md#questions-in-plain-language) turns questions into checked
queries with [stage diagnostics](ai/README.md#ask-stage-diagnostics), running in HTTP,
CLI, `/ui/ask` ([screenshot](images/ask-answer.png)) or a `Shift+A` drawer
([screenshot](images/ask-drawer.png)).

Agents store [cited memory](ai/README.md#agent-memory), ingest Markdown, HTML, PDF and
Office files through
[document ingestion](ai/graphrag-and-ingestion.md#document-ingestion), query hierarchical
Leiden [GraphRAG community reports](ai/graphrag-and-ingestion.md#community-reports-graphrag)
and build on versioned [evidence](ai/graphrag-and-ingestion.md#evidence-profile),
[valid-time](ai/graphrag-and-ingestion.md#valid-time-profile) and
[durable-job](ai/graphrag-and-ingestion.md#durable-jobs) primitives.

### Visualization and editing

The embedded [web UI](visualization/README.md#web-ui) shares one
[app shell](visualization/README.md#app-shell) with WCAG AA light and dark tokens, a
responsive navigation rail and a `Ctrl+K` / `Cmd+K` command palette. Analysts edit SPARQL
queries, inspect result tables, plans and histories, and navigate graphs and spatial data
in [Explore](visualization/explore-and-query.md#explore) and
[maps](visualization/explore-and-query.md#maps).

For vocabulary curation, the
[ontology editor](visualization/ontology-workbench.md#ontology-editor) pairs asserted and
inferred views with DL Query, Manchester editing, discussions, watches,
[change requests](API.md#change-requests), bulk edits, co-editing and import closure
management. The [ontology browser](visualization/ontology-workbench.md#ontology-browser),
[SKOS thesaurus editor](visualization/ontology-workbench.md#thesaurus-editor),
[visual SHACL shape editor](visualization/ontology-workbench.md#visual-shacl-shape-editor)
and [nested SHACL-driven forms](visualization/ontology-workbench.md#nested-forms-lists-and-alternatives)
write changes as previewed commits.

### Libraries and integrations

Applications embed the engine directly through
[Rust, Python, JVM (Apache Jena) and Node.js bindings](integrations/README.md#libraries-and-bindings)
or connect over HTTP through the native Rust and TypeScript clients. The integration guide
documents Jena compatibility and API parity across bindings.

### Deployment and operations

Sparkles deploys as a single binary through
[NixOS, Docker or Kubernetes (Helm)](operations/README.md#deployment) with layered settings,
shared memory budgets and outbound notifications. The
[metrics parity contract](specs/C01-observability-and-budgets.md#metrics-parity) spans JSON,
Prometheus and OTLP, alongside [incremental encrypted backups](operations/README.md#backups),
single-dataset asynchronous read replicas on `main`, integrity checks, format migration and
degraded-safe dataset startup.

## Status, compatibility and gaps

Check [Capability matrix and status](CAPABILITIES.md) for per-subsystem maturity grades
from planned through complete, [Compatibility boundaries](CAPABILITIES.md#compatibility-boundaries)
for documented scope limits and [Known gaps](CAPABILITIES.md#known-gaps) for remaining work
across every category. Read [Comparison](COMPARISON.md) for engine-by-engine differences
against Jena, QLever, Fluree and Oxigraph, and [Benchmarks](BENCHMARKS.md) for measured
results and tradeoffs.
