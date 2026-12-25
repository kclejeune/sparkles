---
description: Answer document questions with span-verified RDF 1.2 claims, BM25 and GraphRAG community reports, and engine-enforced audience scoping.
---

# Document question answering with GraphRAG

Questions over document collections fail when a team needs both verbatim citations for specific facts and synthesis across dozens of reports without leaking restricted sources. Sparkles stores extracted claims with exact quotes inside audience-scoped named graphs, indexes them for ranked full-text and vector search, and builds hierarchical community summaries under access control.

## Retrieval gaps in chunk-only pipelines

Chunk-only retrieval pipelines and untyped search indexes break down when citation accuracy, corpus synthesis, and access boundaries must hold together.

- **Broken corpus synthesis:** top-k vector search fetches isolated paragraphs and misses themes spread across many reports.
- **Detached provenance:** pasting prose chunks into a prompt hides which specific claim came from which document revision.
- **Permission leaks:** filtering passages after retrieval lets restricted facts bleed into shared summaries or aggregate counts.
- **Redaction gaps:** forwarding raw uploads straight to external models risks exposing secrets or personal data before policy checks run.

## Cited claims, communities, and graph grants

Uploaded documents convert to Markdown in a memory-bounded process, pass redaction rules, and produce span-verified claims stored in audience-scoped named graphs. Each claim uses an RDF 1.2 reifier, a node that attaches provenance metadata and a verbatim quote directly to a triple.

Sparkles pairs BM25 (a ranked full-text scoring model) and vector search for targeted lookups with Leiden (a graph community-detection algorithm) summaries for broad thematic questions. How do extracted claims stay traceable to their source passages while respecting reader permissions?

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

Explore displays the Leiden communities alongside each generated report and its member entities for audit.

![Explore overview showing seven GraphRAG communities with the selected report](../images/explore-communities.png)

## Worked example

The following synthetic corpus separates public status claims from internal postmortem claims across two named graphs. The local indexing and provenance steps run without a model or server, followed by the server commands for ingestion, community reports, and audience scoping.

### Indexing span-cited claims across graphs

Load a TriG file containing two audience-scoped named graphs, then build a BM25 full-text index over `urn:x-sparkles:quote`.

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

Save the following query as `search-claims.rq` to join BM25 matches on `spk:quote` with each claim's source document and graph scope.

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

Run the query against `./docqa`.

```sh
sparkles query --loc ./docqa --query search-claims.rq
```

With unrestricted local access, the query returns both the public SLA claim and the internal postmortem cause (IRIs shortened and `?s` and `?quote` omitted for display):

```text
?g                  ?source                ?p           ?o
<urn:docs:public>   ex:q1-status-report    ex:slaTarget "99.9%"
<urn:docs:internal> ex:postmortem-2026-04  ex:rootCause "replica index lag during nightly compaction"
```

### Server ingestion, GraphRAG, and reader grants

Server-side extraction requires enabling the dataset assistant with document ingestion turned on and an extract model role allowed to receive documents. Upload a file to `/$/ingest/{ds}` with an explicit `graph` field to route facts into an audience-scoped named graph (for a local store without a server, run `sparkles ingest` against the database directory with `--graph`).

```sh
curl -F file=@report.pdf -F graph=urn:docs:public \
  'http://127.0.0.1:3030/$/ingest/docqa'
```

Ingestion writes proposals onto a review branch by default. After approving and merging that branch into `main`, build Leiden community reports (this requires `graphrag.json` with GraphRAG enabled, a `principal`, and projection graphs configured; `--confirm` accepts the token estimate non-interactively).

```sh
sparkles graphrag build --server http://127.0.0.1:3030 --dataset docqa --confirm
```

To restrict an external reader to the public graph, place a grant inside that user's `[[users]]` block in the server auth config. Grants combine by union, so confirm the user holds no broader dataset grant through another entry or role.

```toml
[[users]]
name = "partner-reader"
password = "$argon2id$..."  # sparkles auth hash

[[users.grants]]
dataset = "docqa"
level = "read"
graphs = ["urn:docs:public"]
endpoints = ["query", "gsp-r"]
```

Under that grant, the same provenance query returns only the `urn:docs:public` row and hides `urn:docs:internal` completely.

## Limits

- **Redaction defaults:** built-in secret patterns run by default during server ingestion under `memory.redaction`, while optional personal-data (PII) detectors must be enabled explicitly in configuration.
- **Report visibility:** reading GraphRAG community reports requires grants covering the entire build footprint, and policy-scoped reports require unrestricted read access. Callers without report access fall back to local SPARQL Ask over their visible graphs.
- **Review branch lag:** automatic ingestion stages claims on a review branch by default, so community summaries reflect new documents only after those branches merge into `main`.

## Related guides

- [Document ingestion](../ai/graphrag-and-ingestion.md#document-ingestion) covers file conversion, redaction settings, and claim-proposal mode (`mode: "claims"`).
- [Community reports (GraphRAG)](../ai/graphrag-and-ingestion.md#community-reports-graphrag) details Leiden clustering, budgets, and incremental refresh (`refresh.mode: auto`).
- [Questions in plain language](../ai/README.md#questions-in-plain-language) explains Ask grounding, local versus global routing, and repair switches.
- [Full-text search](../search/README.md#full-text-search) covers BM25 indexing, stemmers, and hybrid search with vectors.
- [Graph and triple protections](../server/README.md#graph-and-triple-protections) documents audience grants and triple-level masking.
