---
description: Load a Turtle dataset, start the Sparkles server, run SPARQL over HTTP, preview an update before committing, and open a browser demo preset.
---

# Quick start

Load a service-dependency graph into a local store, start the HTTP server, run a SPARQL query, and preview an update before committing. Then open a demo dataset in the browser workbench. Complete [Installation](install.md) first so `sparkles` is on `PATH`, or start the server with `nix run` or `docker compose`.

## Dataset load and server startup

Write a short Turtle file describing three services, their dependency chain, and a regulated database. Bulk-load it into a fresh directory at `./ops`.

```sh
cat > services.ttl <<'TTL'
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

ops:checkout    a ops:Service ;
                rdfs:label "Checkout" ;
                ops:owner "Commerce" ;
                ops:dependsOn ops:billing-api .
ops:billing-api a ops:Service ;
                rdfs:label "Billing API" ;
                ops:owner "Billing" ;
                ops:dependsOn ops:ledger-db .
ops:ledger-db   a ops:PiiStore ;
                rdfs:label "Ledger DB" .
TTL

sparkles load --create --store ./ops services.ttl
```

Start the server against that directory. By default `sparkles serve` binds loopback (`127.0.0.1:3030`) so only local clients can connect.

```sh
sparkles serve --mount ops=./ops
```

In a second terminal, confirm that the `ops` dataset reports ready.

```sh
curl -fsS http://localhost:3030/api/v1/datasets/ops/ready
```

The requests below call these HTTP endpoints:

```http
GET  /api/v1/datasets/{dataset}/ready
POST /{dataset}/sparql
POST /{dataset}/update?dryRun=true
POST /{dataset}/update
```

## Querying over HTTP

Ask which services reach any `ops:PiiStore` across one or more `ops:dependsOn` hops, requesting CSV output with an `Accept` header.

```sh
curl -fsS http://localhost:3030/ops/sparql \
  -H 'Accept: text/csv' \
  --data-urlencode 'query=
    PREFIX ops: <https://ops.example/>
    PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
    SELECT ?label ?owner WHERE {
      ?service ops:dependsOn+ ?store ;
               rdfs:label ?label ;
               ops:owner ?owner .
      ?store a ops:PiiStore .
    } ORDER BY ?label'
```

Sparkles walks the transitive path and returns both upstream services (verbatim output):

```text
label,owner
Billing API,Billing
Checkout,Commerce
```

The `/ops/sparql` endpoint works with Apache Jena HTTP clients, `sparkles-client`, `@sparkles-db/client`, and any standard SPARQL client.

## Write previews and commits

Every committed write advances a gap-free commit number on the dataset. Send a SPARQL Update with `dryRun=true` first to check net quad changes, storage quotas, and active SHACL or ShEx write guards without advancing the head commit.

```sh
curl -i -fsS -X POST 'http://localhost:3030/ops/update?dryRun=true' \
  -H 'Content-Type: application/sparql-update' \
  --data-raw '
    PREFIX ops: <https://ops.example/>
    PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
    INSERT DATA {
      ops:refund-worker a ops:Service ;
                        rdfs:label "Refund Worker" ;
                        ops:owner "Billing" ;
                        ops:dependsOn ops:billing-api .
    }'
```

The response includes `Sparkles-Dry-Run: true`, `Sparkles-Dry-Run-Outcome: commit`, and a JSON summary reporting four inserted quads and the current head commit. Because nothing was written, re-running the query still returns two rows.

Drop `dryRun=true` to commit the change:

```sh
curl -fsS -X POST http://localhost:3030/ops/update \
  -H 'Content-Type: application/sparql-update' \
  --data-raw '
    PREFIX ops: <https://ops.example/>
    PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
    INSERT DATA {
      ops:refund-worker a ops:Service ;
                        rdfs:label "Refund Worker" ;
                        ops:owner "Billing" ;
                        ops:dependsOn ops:billing-api .
    }'
```

Re-running the SPARQL query now returns three services: `Billing API`, `Checkout`, and `Refund Worker`. For larger edits, isolate work on a zero-copy branch and preview the merge before updating `main` ([Versions and branches](../features/versions-and-branches.md)).

## Browser workbench demos

When the UI bundle is enabled (container images, Nix builds, or source builds with the UI step), open `http://localhost:3030/ui/datasets?demo=ops-demo`. That URL opens **Load a demo dataset** on the service-operations preset, which combines service dependencies, named monitoring graphs, an OWL deployment policy, and cited agent claims.

Click **Load demo data** to create the dataset, view starter queries, and tour the Query, Explore, and Ontology screens.

![Load a demo dataset dialog showing starter queries and guided steps after loading ops-demo](../images/ui-demo-presets-loaded.png)

Open any starter query to inspect execution phase timings, tabular results, and graph views in the browser.

![SPARQL query editor showing a grouped SELECT query, execution phase timings, and tabular results](../images/query.png)

## Next steps

- **Web UI tour:** scan the query, explore, ontology, branch, and admin screens in [UI tour and gallery](../features/ui-tour.md).
- **Versioning and branches:** learn snapshots, time-travel queries, and three-way merges in [Versions and branches](../features/versions-and-branches.md).
- **RDF and SPARQL fundamentals:** build from triples through ontology alignment in [The Semantic Web book](../learn/README.md).
- **Production hardening:** configure authentication, TLS, and resource budgets in [Access control and security](../deploy/access-control.md) and [Configuration and sizing](../deploy/configure.md).
- **Existing stores:** move data and clients off Fuseki, QLever, Oxigraph, GraphDB, Stardog, or Neo4j in [Migrating to Sparkles](migration/README.md).
