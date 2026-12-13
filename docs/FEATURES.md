---
description: Choose how to query a graph, review an ontology edit, cite a source or run Sparkles. Check what the source build supports and where its limits matter.
---

# Features

A museum discovers a mistake in an engraving credit. Which catalog entries
will change? Can a curator check the correction before publishing it?
Which source supported the previous answer?

The [museum exercise](examples/museum/README.md) follows that correction
from a proposed edit to a query result and a citation.

[Reviewed updates and uploads](API.md#reviewed-updates-and-uploads) can require the
selected branch and head to match at publication.

## Status, compatibility and gaps

Sparkles is experimental and builds from source. Keep the original data and the
means to regenerate it. The [capability matrix](CAPABILITIES.md#capability-status)
gives the scope and first limitation of each feature.

Check the [compatibility boundaries](CAPABILITIES.md#compatibility-boundaries)
before migrating data and the [known gaps](CAPABILITIES.md#known-gaps) before
choosing a workflow. The [roadmap](ROADMAP.md) lists planned features.
The [design specifications](specs/README.md) describe their behavior.

## Querying

**Did the correction change the answer?** Run this query against the
`original` and `corrected` snapshots in the museum exercise.

```sparql
PREFIX m: <https://museum.example/>
SELECT ?artist WHERE {
  GRAPH m:plates { m:p3 m:engraver ?artist }
}
```

Both snapshots return one row. The artist changes from `m:mv` to `m:reed`.
The [query comparison](API.md#comparing-a-query-between-two-states) shows one
removed row and one added row. To inspect a proposed write before it happens,
[preview the update](USAGE.md#previewing-a-write).

A [SPARQL query](querying/README.md#sparql-queries-and-updates) can read from
another endpoint through `SERVICE`. Use an [incremental view](querying/incremental-views.md)
to follow changes to a supported table query. Check [standards coverage](querying/README.md#standards-conformance)
and [aggregate errors](querying/README.md#aggregate-errors) when porting a query.
The [command-line tools](querying/formats-and-tooling.md#command-line) and
[editor support](querying/formats-and-tooling.md#formatter-and-editor-support)
help check syntax before execution.

## Storage and history

**Will yesterday’s answer still be available?** A commit number identifies a
revision. Reading it requires retained data. Pin a [named snapshot](storage/versioning.md#time-travel-and-snapshots)
before compaction if the revision must stay readable. Include the text index
if the query uses full-text search.

[Branches](storage/versioning.md#branches-and-merges) isolate proposed changes.
Compare the graphs before merging, follow the [change feed](storage/versioning.md#diffs-change-feeds-and-history-queries)
or [export to Git](storage/versioning.md#git-serialization-and-export).
Account for retained data when setting [storage quotas](storage/README.md#dataset-storage-quotas).
The [storage guide](storage/README.md#storage-and-indexes) covers loading and compaction.

## Search and graph analysis

**Which search fits an incomplete name or a description?** Use
[entity search](search/README.md#entity-search) for a mistyped name at the branch
head. Use [full-text search](search/README.md#full-text-search) for words in
indexed literals. The [hybrid example](search/README.md#vector-search-and-embeddings)
combines text and vector ranks using supplied vectors, without a model call.

[Path search](search/README.md#path-search) returns the edges connecting two
resources. [Graph algorithms](search/README.md#graph-algorithms) find communities
and rank nodes. [GeoSPARQL](search/README.md#geosparql) answers a different question,
such as which galleries are nearest to a point.

## Reasoning, validation and schema

**Why does a work appear under a broader category?** If `Portrait` is a subclass
of `Painting`, [RDFS inference](reasoning/README.md#reasoning) can include
portraits in a query for paintings. An explanation traces a derived fact to the assertions and rules
that support it. OWL 2 RL rules derive facts. OWL 2 QL rewrites queries.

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

**Which clients can reuse the endpoint?** Start with the
[Fuseki migration checklist](COMPARISON.md#fuseki-migration-checklist) for SPARQL
and Graph Store clients. The [server](server/README.md#server-and-protocols)
also offers stored queries and read-only GraphQL. Configure
[access grants](server/README.md#access-control-and-security) before sharing a dataset.

Register sources in the [resource catalog](server/README.md#resource-catalog).
[Linked-data publishing](server/README.md#linked-data-publishing) lets browsers
and RDF clients request different representations of a resource.

## AI and agents

**Which source supports an attribution?** The [memory example](ai/README.md#agent-memory)
records a fact with a citation and recalls it without a model. Keep
[evidence and reviews](ai/graphrag-and-ingestion.md#evidence-profile) with the
claim. [Validity dates](ai/graphrag-and-ingestion.md#valid-time-profile) describe
when the claim held, which can differ from when the catalog recorded it.

[MCP](ai/README.md#mcp-server) exposes tools by profile. Writes require separate
opt-in and permission. [Ask](ai/README.md#questions-in-plain-language) uses a
configured model to propose SPARQL. Review the query and sources in the
[payments team example](visualization/README.md#who-is-on-the-payments-team).
[Stage diagnostics](ai/README.md#ask-stage-diagnostics) separate model calls from execution.

[Document ingestion](ai/graphrag-and-ingestion.md#document-ingestion) extracts
text for search. [GraphRAG reports](ai/graphrag-and-ingestion.md#community-reports-graphrag)
summarize communities. The [jobs guide](ai/graphrag-and-ingestion.md#durable-jobs)
covers work that must survive a restart.

## Visualization and editing

**Which editor fits the change?** Inspect an entity in the
[ontology browser](visualization/ontology-workbench.md#ontology-browser).
Edit class axioms in the [ontology editor](visualization/ontology-workbench.md#ontology-editor)
or labels and mappings in the [SKOS editor](visualization/ontology-workbench.md#thesaurus-editor).
Review a proposed merge through a [change request](API.md#change-requests).

The [shape editor](visualization/ontology-workbench.md#visual-shacl-shape-editor)
defines constraints. [Nested forms](visualization/ontology-workbench.md#nested-forms-lists-and-alternatives)
use them to edit records. The [web UI](visualization/README.md#web-ui)
has a [command palette](visualization/README.md#app-shell). Inspect relationships
in [Explore](visualization/explore-and-query.md#explore) and locations on
[maps](visualization/explore-and-query.md#maps).

## Libraries and integrations

**Which process owns the store?** A persistent dataset stays locked while its
owner holds it open. Choose the [embedded library or HTTP client](integrations/README.md#libraries-and-bindings)
accordingly.

| Application | Access |
|---|---|
| One process owns the files | Embed Sparkles in [Rust](USAGE.md#embedding-the-library), [Python](USAGE.md#python), [Node.js](USAGE.md#javascript-and-typescript) or the [JVM](USAGE.md#jvm-apache-jena). Some Jena queries fall back to ARQ. |
| Several processes need the same data | Let the server own the files. Use SPARQL over HTTP, the [Rust client](USAGE.md#rust-client) or the [TypeScript client](USAGE.md#javascript-and-typescript). |

## Deployment and operations

**What happens if the primary fails?** An [asynchronous replica](operations/README.md#replication)
follows one dataset’s `main` branch and can lag. Promotion is manual.
[Incremental backups](operations/README.md#backups) support optional encryption.
Live data files need host storage encryption.

[Deployment options](operations/README.md#deployment) include NixOS, Docker
and Helm. Local embeddings, OCR and backup encryption require runtime configuration.
Check [resource limits](operations/README.md#memory-and-resource-limits) and
[metrics](specs/C01-observability-and-budgets.md#metrics-parity) before sizing a
deployment. The [engine comparison](COMPARISON.md) and [benchmark reports](BENCHMARKS.md)
describe migration choices and measured tradeoffs.
