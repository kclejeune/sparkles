---
description: Load a Turtle dataset, start the Sparkles server, run SPARQL over HTTP, preview an update before committing, and open a browser demo preset.
---

# Quick start

This walkthrough loads a small service-dependency graph into a local dataset, starts the Sparkles HTTP server, queries the graph with SPARQL, previews a change before committing it, and opens an interactive demo in the browser workbench. Complete [Installation](install.md) first so `sparkles` is available on `PATH`, or start the server with `nix run` or `docker compose`.

## Dataset load and server startup

Write a short Turtle file describing three services, their dependency chain, and a regulated database, then bulk-load it into a fresh database directory at `./ops`.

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

sparkles load --create --loc ./ops services.ttl
```

Start the server against that database directory. By default `sparkles serve` binds loopback (`127.0.0.1:3030`) so only local clients can reach it.

```sh
sparkles serve --loc ops=./ops
```

In a second terminal, confirm that the `ops` dataset reports ready.

```sh
curl -fsS http://localhost:3030/$/ready/ops
```

The examples below call four standard endpoints on the running server:

```http
GET  /$/ready/{dataset}
POST /{dataset}/sparql
POST /{dataset}/update?dryRun=true
POST /{dataset}/update
```

## Querying over HTTP

Ask the server which services reach any `ops:PiiStore` through one or more `ops:dependsOn` hops. Request CSV output with an `Accept` header.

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

Sparkles walks the transitive path and returns both upstream services (output shown verbatim):

```text
label,owner
Billing API,Billing
Checkout,Commerce
```

The same `/ops/sparql` endpoint works with Apache Jena HTTP clients, `sparkles-client`, `@sparkles-rdf/client`, and any standard SPARQL client.

## Write previews before commit

Every committed write advances a gap-free commit number on the dataset. Before mutating live data, send a SPARQL Update with `dryRun=true` to check net quad changes, storage quotas, and active SHACL or ShEx write guards without advancing the head commit.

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

The response includes `Sparkles-Dry-Run: true` and `Sparkles-Dry-Run-Outcome: commit`, along with a JSON summary reporting four inserted quads and the current head commit. Because the preview does not write, re-running the query above still returns two rows.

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

Re-running the SPARQL query now returns three services: `Billing API`, `Checkout`, and `Refund Worker`. For larger edits, isolate work on a zero-copy branch and preview the merge before publishing to `main` ([Versions and branches](../features/versions-and-branches.md)).

## Browser workbench and demo datasets

When running a container image, a Nix build, or a source build with the UI bundle enabled, open `http://localhost:3030/ui/datasets?demo=ops-demo` in a browser. The link opens the **Load a demo dataset** dialog on the service-operations preset, which combines service dependencies, named monitoring graphs, an OWL deployment policy, and cited agent claims.

Click **Load demo data** to create the dataset, view starter queries, and follow a guided tour of the Query, Explore, and Ontology screens.

![Load a demo dataset dialog showing starter queries and guided steps after loading ops-demo](../images/ui-demo-presets-loaded.png)

Open any starter query to inspect execution phase timings, tabular results, and graph views directly in the browser.

![SPARQL query editor showing a grouped SELECT query, execution phase timings, and tabular results](../images/query.png)

## Next steps

- **Web UI tour:** scan the query, explore, ontology, branch, and admin screens in [UI tour and gallery](../features/ui-tour.md).
- **Versioning and branches:** learn snapshots, time-travel queries, and three-way merges in [Versions and branches](../features/versions-and-branches.md).
- **RDF and SPARQL fundamentals:** build on the operations graph through six chapters in [The Semantic Web book](../learn/README.md).
- **Production hardening:** configure authentication, TLS, and resource budgets in [Access control and security](../deploy/access-control.md) and [Configuration and sizing](../deploy/configure.md).
- **Existing stores:** move data and clients off Fuseki, QLever, Oxigraph, GraphDB, Stardog, or Neo4j in [Migrating to Sparkles](../compare/migration.md).
