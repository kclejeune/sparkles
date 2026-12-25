---
description: Answer document questions with span-verified RDF 1.2 claims, BM25 and GraphRAG community reports, and engine-enforced audience scoping.
---

# Document question answering with GraphRAG

Questions over document collections split into two shapes: specific lookups that need an exact citation, and broad synthesis across dozens of reports. Sparkles stores extracted claims with verbatim source spans inside audience-scoped named graphs, indexes them for BM25 and vector search, and builds Leiden GraphRAG community summaries under access control.

## Failure modes in conventional stores

Chunk-only retrieval pipelines and untyped search indexes struggle when accuracy, synthesis, and access boundaries must hold together.

- **Broken corpus synthesis:** top-k vector search fetches isolated paragraphs and misses themes spread across many reports.
- **Detached provenance:** pasting prose chunks into a prompt hides which specific claim came from which document revision.
- **Permission leaks:** filtering passages after retrieval lets restricted facts bleed into shared summaries or aggregate counts.
- **Redaction gaps:** forwarding raw uploads straight to external models risks exposing secrets or PII before policy checks run.

## Provenance chains, communities, and audience scoping

Uploaded documents convert to Markdown in a memory-bounded process, pass redaction rules, and produce span-verified RDF 1.2 claims stored in audience-scoped named graphs.

How do extracted claims stay traceable to their source passages while respecting reader permissions?

```mermaid
flowchart TD
    docs["Uploaded documents"] --> redact["Conversion and redaction"]
    redact --> graphs["Audience named graphs (RDF 1.2 claims + quotes)"]
    graphs --> local["BM25, vector, and SPARQL retrieval"]
    graphs --> leiden["Leiden community reports (GraphRAG)"]
    local --> acl["Engine-enforced graph grants"]
    leiden --> acl
    acl --> answer["Cited local or global answer"]
```

In `auto` mode, Ask answers entity lookups and counts with local SPARQL and routes corpus-wide themes through map-reduce over Leiden community reports. Graph grants apply inside the query engine so hidden graphs stay invisible across SPARQL, full-text search, and Ask history.

## Worked example

The following synthetic corpus separates public status claims from internal postmortem claims across two named graphs. The local retrieval steps run without a model or server, followed by the server configuration for ingestion, GraphRAG, and audience scoping.

### Indexing span-cited claims across graphs

Load a TriG file containing two audience-scoped named graphs. Each claim uses an RDF 1.2 reifier to attach the source document IRI and verbatim quote directly to the statement.

```sh
cat > claims.trig <<'EOF'
@prefix ex: <https://docs.example/> .
@prefix prov: <http://www.w3.org/ns/prov#> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix spk: <urn:x-sparkles:> .

GRAPH <urn:docs:public> {
  ex:service-search ex:slaTarget "99.9%" .
  ex:claim-1 rdf:reifies <<( ex:service-search ex:slaTarget "99.9%" )>> ;
    prov:wasDerivedFrom ex:q1-status-report ;
    spk:quote "Search uptime target remains 99.9% for customer queries." .
}

GRAPH <urn:docs:internal> {
  ex:service-search ex:rootCause "replica index lag during nightly compaction" .
  ex:claim-2 rdf:reifies <<( ex:service-search ex:rootCause "replica index lag during nightly compaction" )>> ;
    prov:wasDerivedFrom ex:postmortem-2026-04 ;
    spk:quote "Search latency spiked due to replica index lag during nightly compaction." .
}
EOF

sparkles load --create --loc ./docqa claims.trig
sparkles index text build --loc ./docqa --predicate urn:x-sparkles:quote
```

Join a BM25 full-text search on `spk:quote` with the RDF 1.2 provenance chain to retrieve every matching claim alongside its source document, verbatim quote, and graph boundary.

```sparql
PREFIX text: <http://jena.apache.org/text#>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX spk: <urn:x-sparkles:>

SELECT ?g ?source ?s ?p ?o ?quote WHERE {
  GRAPH ?g {
    (?claim ?score) text:query (spk:quote "search" 5) .
    ?claim rdf:reifies <<( ?s ?p ?o )>> ;
           prov:wasDerivedFrom ?source ;
           spk:quote ?quote .
  }
}
ORDER BY DESC(?score)
```

With unrestricted local access, the query returns both the public SLA claim and the internal postmortem cause, each bound to its source and graph:

```text
?g                  ?source                          ?s                              ?p            ?o                                            ?quote
<urn:docs:public>   <https://docs.example/q1-status-report> <https://docs.example/service-search> <https://docs.example/slaTarget>  "99.9%"                                       "Search uptime target remains 99.9% for customer queries."
<urn:docs:internal> <https://docs.example/postmortem-2026-04> <https://docs.example/service-search> <https://docs.example/rootCause> "replica index lag during nightly compaction" "Search latency spiked due to replica index lag during nightly compaction."
```

### Adding server ingestion, GraphRAG, and grants

On a running server with a configured model provider, ingest raw PDF, Markdown, HTML, or Office documents and build hierarchical Leiden community summaries over the extracted graph.

```sh
sparkles ingest --server http://127.0.0.1:3030 --dataset docqa report.pdf
sparkles graphrag build --server http://127.0.0.1:3030 --dataset docqa
```

Restrict external readers to the public graph in the server authentication configuration. The query engine enforces this graph mask across SPARQL, full-text hits, and Ask.

```toml
[[users.grants]]
dataset = "docqa"
level = "read"
graphs = ["urn:docs:public"]
endpoints = ["query", "gsp-r"]
```

Under that grant, the same provenance query returns only the `urn:docs:public` row and hides `urn:docs:internal` completely.

## Evidence governance, refresh, and limits

Explore visualizes Leiden communities alongside their generated reports and underlying member entities for rapid audit.

![Explore overview showing seven GraphRAG communities with the selected report](../images/explore-communities.png)

- **Redaction before model calls:** `memory.redaction` strips secrets and PII during server ingestion before text reaches storage or external models.
- **Claim-proposal governance:** `mode: "claims"` commits sources, chunks, and proposals atomically, holding unaccepted proposals outside projected answers.
- **Incremental refresh:** `refresh.mode: auto` regenerates only changed communities within daily and per-build token budgets.
- **Report visibility limits:** reading GraphRAG reports requires grants covering the build footprint, and policy-scoped reports require unrestricted read access; callers without report access fall back to local SPARQL Ask over visible graphs.

## Related guides

- [Document ingestion](../ai/graphrag-and-ingestion.md#document-ingestion) covers file conversion, redaction, and claim-proposal mode.
- [Community reports (GraphRAG)](../ai/graphrag-and-ingestion.md#community-reports-graphrag) details Leiden clustering, budgets, and incremental refresh.
- [Questions in plain language](../ai/README.md#questions-in-plain-language) explains Ask grounding, local versus global routing, and repair switches.
- [Full-text search](../search/README.md#full-text-search) covers BM25 indexing, stemmers, and hybrid search with vectors.
- [Graph and triple protections](../server/README.md#graph-and-triple-protections) documents audience grants and triple-level masking.
