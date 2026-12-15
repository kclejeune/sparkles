---
description: Core design principles and capability index covering SPARQL querying, OWL 2 reasoning, SHACL and ShEx validation, search, versioned branches, AI agents, and the web workbench.
---

# Features

## Design principles

Graph projects routinely split storage, reasoning, validation, search, and versioning across separate services. Sparkles puts RDF storage, SPARQL 1.0–1.2, OWL 2 reasoning, SHACL and ShEx write guards, full-text, vector and spatial search, versioned branches, and grounded MCP agent memory in one Rust engine ([system design](ARCHITECTURE.md)).

Performance is a prerequisite for keeping those workflows together. Seven compressed quad permutations, a streaming cost-based executor, and native Rust OWL 2 EL and DL classification deliver sub-millisecond indexed lookups, millisecond-scale WatDiv joins, fast bulk loads, and low resident memory ([benchmarks](BENCHMARKS.md)).

Developers and curators share the same binary. Deploy a Fuseki-compatible HTTP server, embed native bindings in Rust, Python, JVM, or Node.js, check files with the built-in formatter, linter, and LSP, and inspect dry-run commit previews before writing ([getting started](GETTING-STARTED.md)).

Engine speed turns directly into live browser workflows. Curators explore graphs, scrub time-travel diffs, trace reasoning proofs, classify ontologies, and merge branches in the embedded web workbench ([UI tour](visualization/ui-tour.md)).

## Status, compatibility and gaps

Review the [capability matrix](CAPABILITIES.md#capability-status), [compatibility boundaries](CAPABILITIES.md#compatibility-boundaries), and [known gaps](CAPABILITIES.md#known-gaps) before migrating a workload. Planned work is tracked in the [roadmap](ROADMAP.md) and [design specifications](specs/README.md).

## Querying

Run SPARQL locally, over HTTP or through an embedded library. To see how an
edit affects an application, [compare the same query across two revisions](API.md#comparing-a-query-between-two-states).
The comparison shows which rows were added or removed, even when the total
count stayed the same.

[Preview an update](USAGE.md#previewing-a-write) before applying it.
[Reviewed updates and uploads](API.md#reviewed-updates-and-uploads) can require
the branch and its latest commit to match the version that was reviewed.

A [SPARQL query](querying/README.md#sparql-queries-and-updates) can read from
another endpoint through `SERVICE`. Use an [incremental view](querying/incremental-views.md)
to follow changes to a supported table query. Check [standards coverage](querying/README.md#standards-conformance)
and [aggregate errors](querying/README.md#aggregate-errors) when porting a query.
The [command-line tools](querying/formats-and-tooling.md#command-line) and
[editor support](querying/formats-and-tooling.md#formatter-and-editor-support)
help check syntax before execution.

## Storage and history

A commit number identifies a revision, and reading it requires retained data.
Pin a [named snapshot](storage/versioning.md#time-travel-and-snapshots)
before compaction when an earlier answer must stay readable across rewrites.
Include the text index when the query uses full-text search.

[Branches](storage/versioning.md#branches-and-merges) isolate proposed changes.
Compare the graphs before merging, follow the [change feed](storage/versioning.md#diffs-change-feeds-and-history-queries)
or [export to Git](storage/versioning.md#git-serialization-and-export).
Account for retained data when setting [storage quotas](storage/README.md#dataset-storage-quotas).
The [storage guide](storage/README.md#storage-and-indexes) covers loading and compaction.

## Search and graph analysis

Sparkles separates entity lookup from document and semantic retrieval. Use
[entity search](search/README.md#entity-search) for incomplete or mistyped names
at the branch head, and [full-text search](search/README.md#full-text-search)
for words in indexed literals. The [hybrid example](search/README.md#vector-search-and-embeddings)
combines text and vector ranks using supplied vectors, without a model call.

[Path search](search/README.md#path-search) returns the edges connecting two
resources. [Graph algorithms](search/README.md#graph-algorithms) find communities
and rank nodes. [GeoSPARQL](search/README.md#geosparql) answers a different question,
such as which galleries are nearest to a point.

## Reasoning, validation and schema

When `Portrait` is a subclass of `Painting`, [RDFS inference](reasoning/README.md#reasoning)
includes portraits in a query for paintings without duplicating asserted triples.
An explanation traces a derived fact to the assertions and rules that support it.
OWL 2 RL rules derive facts, and OWL 2 QL rewrites queries at evaluation time.

[Classify an ontology](reasoning/owl-classification.md#owl-2-ontologies) to find
class relationships. The [report](reasoning/owl-classification.md#completeness-partial-results-and-benchmarks)
distinguishes coverage of accepted axioms from coverage of the whole input.
Strict mode rejects incomplete results. The ontology API also reads the OWL
form of [OML models](reasoning/owl-classification.md#oml-and-opencaesar-models).

Use [SHACL](reasoning/validation.md#shacl) or [ShEx](reasoning/validation.md#shex)
to check a proposed write against constraints. [Draft shapes](reasoning/validation.md#schema-discovery-and-drafted-shapes)
from existing data and review the [limits](CAPABILITIES.md#compatibility-boundaries)
before enforcing them. [SHACL rules](reasoning/validation.md#shacl-rules) derive
additional triples.

## Server and security

Existing SPARQL and Graph Store clients can reuse the HTTP endpoint after checking
the [Fuseki migration checklist](COMPARISON.md#fuseki-migration-checklist). The
[server](server/README.md#server-and-protocols) also offers stored queries and
read-only GraphQL. Configure [access grants](server/README.md#access-control-and-security)
before exposing a dataset beyond loopback.

Register sources in the [resource catalog](server/README.md#resource-catalog).
[Linked-data publishing](server/README.md#linked-data-publishing) lets browsers
and RDF clients request different representations of a resource.

## AI and agents

Answers can carry source citations tied to specific commits. The
[memory example](ai/README.md#agent-memory) records a fact with a citation and
recalls it without a model. Keep [evidence and reviews](ai/graphrag-and-ingestion.md#evidence-profile)
with the claim. [Validity dates](ai/graphrag-and-ingestion.md#valid-time-profile)
record when the claim held, which can differ from when the database stored it.

[MCP](ai/README.md#mcp-server) exposes tools by profile. Writes require separate
opt-in and permission. [Ask](ai/README.md#questions-in-plain-language) uses a
configured model to propose SPARQL. Review the query and sources in the
[payments team example](visualization/ui-tour.md#ask-graphrag-and-agent-memory).
[Stage diagnostics](ai/README.md#ask-stage-diagnostics) separate model calls from execution.

[Document ingestion](ai/graphrag-and-ingestion.md#document-ingestion) extracts
text for search. [GraphRAG reports](ai/graphrag-and-ingestion.md#community-reports-graphrag)
summarize communities. The [jobs guide](ai/graphrag-and-ingestion.md#durable-jobs)
covers work that must survive a restart.

## Visualization and editing

The workbench provides dedicated views for reading, modeling and reviewing edits.
Inspect an entity in the [ontology browser](visualization/ontology-workbench.md#ontology-browser),
edit class axioms in the [ontology editor](visualization/ontology-workbench.md#ontology-editor),
or curate labels and mappings in the [SKOS editor](visualization/ontology-workbench.md#thesaurus-editor).
Review a proposed merge through a [change request](API.md#change-requests).

The [shape editor](visualization/ontology-workbench.md#visual-shacl-shape-editor)
defines constraints. [Nested forms](visualization/ontology-workbench.md#nested-forms-lists-and-alternatives)
use them to edit records. The [web UI](visualization/ui-tour.md)
has a [command palette](visualization/ui-tour.md#app-shell-and-command-palette). Inspect relationships
in [Explore](visualization/explore-and-query.md#explore) and locations on
[maps](visualization/explore-and-query.md#maps).

## Libraries and integrations

A persistent dataset stays locked while its owning process holds it open, so the
choice between an [embedded library and an HTTP client](integrations/README.md#libraries-and-bindings)
depends on how many processes share the store.

| Application | Access |
|---|---|
| One process owns the files | Embed Sparkles in [Rust](USAGE.md#embedding-the-library), [Python](USAGE.md#python), [Node.js](USAGE.md#javascript-and-typescript) or the [JVM](USAGE.md#jvm-apache-jena). Some Jena queries fall back to ARQ. |
| Several processes need the same data | Let the server own the files. Use SPARQL over HTTP, the [Rust client](USAGE.md#rust-client) or the [TypeScript client](USAGE.md#javascript-and-typescript). |

## Deployment and operations

An [asynchronous replica](operations/README.md#replication) follows one
dataset’s `main` branch and can lag behind the primary. An operator must
promote the replica during failover. [Incremental backups](operations/README.md#backups) support optional
encryption, while live data files require host storage encryption.

[Deployment options](operations/README.md#deployment) include NixOS, Docker
and Helm. Local embeddings, OCR and backup encryption require runtime configuration.
Check [resource limits](operations/README.md#memory-and-resource-limits) and
[metrics](specs/C01-observability-and-budgets.md#metrics-parity) before sizing a
deployment. The [engine comparison](COMPARISON.md) and [benchmark reports](BENCHMARKS.md)
describe migration choices and measured tradeoffs.
