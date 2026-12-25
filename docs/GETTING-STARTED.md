---
description: Load a service-dependency graph, derive policy consequences with proofs, catch a contradiction, and query a dataset over HTTP.
---

# Quick start

Operational knowledge rarely stays in one table. When service dependencies, live aliases,
and deployment rules live in separate systems, an automated check can miss that a worker
reaches a regulated database. This guide loads a small service graph and three OWL rules
into Sparkles, records a new alias, observes the inferred approval requirement and its
proof tree, catches a contradictory write, and repeats a dataset workflow over HTTP.

> **Experimental software:** Keep source data and rebuild steps. On-disk formats and APIs
> can change without a migration path, and restores require a compatible build.

## Run Sparkles

[Install Sparkles](get-started/install.md) with Docker Compose, Kubernetes, Nix or a library, then start a server on port 3030.

### Docker Compose

[Start a container](get-started/install.md#docker-compose) with a named volume for the data.

### Kubernetes (Helm)

[Install the Helm chart](get-started/install.md#kubernetes-helm) with a persistent volume.

### Nix and NixOS

[Run the flake or the NixOS module](get-started/install.md#nix-and-nixos).

### Embedded libraries and HTTP clients

[Open a store from Rust, Python, the JVM or JavaScript](get-started/install.md#embedded-libraries-and-http-clients).

### Build from source

[The install guide](get-started/install.md#source-build) lists the toolchain and the build commands.

## Local quick start

### Prerequisites

Build the `sparkles` binary from [source](get-started/install.md#source-build) and add it
to `PATH`, then switch to an empty working directory. Container images, Helm deployments,
and `nix run` start a server directly without adding the CLI binary to the shell path.

### Initial graph and policy

Write a Turtle file describing three service dependencies, one customer PII database, and
three OWL policy rules. Dependencies are transitive, PII stores are sensitive stores, any
service that depends on a sensitive store requires human approval, and auto-deploy
eligibility is disjoint from human approval. Load the file into a new persistent store at
`./ops`.

```sh
cat > services.ttl <<'TTL'
PREFIX ops:  <https://ops.example/>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

ops:checkout      ops:dependsOn ops:billing-api .
ops:billing-api   ops:dependsOn ops:ledger-db .
ops:refund-worker ops:dependsOn ops:payments-gateway .
ops:ledger-db     a ops:PiiStore .

ops:dependsOn a owl:ObjectProperty , owl:TransitiveProperty .
ops:PiiStore rdfs:subClassOf ops:SensitiveStore .
[ a owl:Restriction ;
  owl:onProperty ops:dependsOn ;
  owl:someValuesFrom ops:SensitiveStore ] rdfs:subClassOf ops:RequiresHumanApproval .
ops:AutoDeployEligible a owl:Class ; owl:disjointWith ops:RequiresHumanApproval .
TTL
sparkles load --create --loc ./ops services.ttl
```

### First inference and query

Materialize OWL 2 RL inferences and ask which services require human approval.

```sh
sparkles infer run --loc ./ops --profile owl-rl
sparkles query --loc ./ops --results csv \
  'PREFIX ops: <https://ops.example/> SELECT ?service WHERE { ?service a ops:RequiresHumanApproval } ORDER BY ?service'
```

The query returns two services. `ops:refund-worker` does not appear because
`ops:payments-gateway` is not yet connected to `ops:billing-api`.

```text
service
https://ops.example/billing-api
https://ops.example/checkout
```

### Consequence of a new fact

Record an alias from live telemetry stating that `ops:payments-gateway` is the same service
as `ops:billing-api`, update inferences incrementally, and run the same query again.

```sh
sparkles update --loc ./ops \
  'PREFIX ops: <https://ops.example/> PREFIX owl: <http://www.w3.org/2002/07/owl#> INSERT DATA { ops:payments-gateway owl:sameAs ops:billing-api }'
sparkles infer run --loc ./ops --profile owl-rl
sparkles query --loc ./ops --results csv \
  'PREFIX ops: <https://ops.example/> SELECT ?service WHERE { ?service a ops:RequiresHumanApproval } ORDER BY ?service'
```

The query now returns two additional services even though no service tags changed.

```text
service
https://ops.example/billing-api
https://ops.example/checkout
https://ops.example/payments-gateway
https://ops.example/refund-worker
```

Ask Sparkles why `ops:refund-worker` belongs to `ops:RequiresHumanApproval` to inspect the
proof chain back to the asserted triples and rules.

```sh
sparkles infer --loc ./ops --why 'ops:refund-worker a ops:RequiresHumanApproval'
```

```text
derivation 1 of 1 (depth 4, from commit 4):
  ops:refund-worker a ops:RequiresHumanApproval    derived by cax-sco (owl-rl, OWL 2 RL cax-sco)
    _:b0 rdfs:subClassOf ops:RequiresHumanApproval    asserted in graph default
    ops:refund-worker a _:b0    derived by cls-svf1 (owl-rl, OWL 2 RL cls-svf1)
      _:b0 owl:someValuesFrom ops:SensitiveStore    asserted in graph default
      _:b0 owl:onProperty ops:dependsOn    asserted in graph default
      ops:ledger-db a ops:SensitiveStore    derived by cax-sco (owl-rl, OWL 2 RL cax-sco)
        ops:PiiStore rdfs:subClassOf ops:SensitiveStore    asserted in graph default
        ops:ledger-db a ops:PiiStore    asserted in graph default
      ops:refund-worker ops:dependsOn ops:ledger-db    derived by prp-trp (owl-rl, OWL 2 RL prp-trp)
        ops:dependsOn a owl:TransitiveProperty    asserted in graph default
        ops:refund-worker ops:dependsOn ops:billing-api    derived by eq-rep-o (owl-rl, OWL 2 RL eq-rep-o)
          ops:payments-gateway owl:sameAs ops:billing-api    asserted in graph default
          ops:refund-worker ops:dependsOn ops:payments-gateway    asserted in graph default
        ops:billing-api ops:dependsOn ops:ledger-db    asserted in graph default
```

### Contradiction check

Suppose a deployment script or agent reads an outdated ticket and marks `ops:refund-worker`
as eligible for automatic deployment. Run the inference check to detect the conflict with
the disjoint class rule.

```sh
sparkles update --loc ./ops \
  'PREFIX ops: <https://ops.example/> INSERT DATA { ops:refund-worker a ops:AutoDeployEligible }'
sparkles infer run --loc ./ops --profile owl-rl --check
```

Sparkles prints the conflict and exits with status `1`, giving a pipeline or agent workflow
a hard stop before deployment proceeds.

```text
cax-dw         ops:refund-worker is an instance of the disjoint classes ops:AutoDeployEligible and ops:RequiresHumanApproval (uses inferences)
violations-found: 1 finding (19 checks; this is not a full OWL consistency check)
```

## First dataset over HTTP and the web UI

Run the HTTP server when several clients or the browser workbench share datasets. Start a
server on port `3030` from a terminal (or use Docker Compose or Nix from
[installation](get-started/install.md)).

```sh
sparkles serve --data ./data
```

In a second terminal, create a persistent dataset named `catalog` and wait until its
readiness probe returns `200`.

```sh
curl -fsS -X POST http://localhost:3030/$/datasets \
  -H 'Content-Type: application/json' \
  -d '{"dbName":"catalog","dbType":"persistent"}'
curl --retry 5 -fsS http://localhost:3030/$/ready/catalog
```

Write a sample Turtle file and upload it to the default graph through the Graph Store
Protocol endpoint. `PUT` replaces the target graph; use `POST` to append into an existing
graph. Sparkles also reads N-Triples, N-Quads, TriG, RDF/XML, JSON-LD, and Jena binary
formats.

```sh
printf '%s\n' '<https://ops.example/checkout> <https://ops.example/owner> "Platform" .' > data.ttl
curl -fsS -X PUT 'http://localhost:3030/catalog/data?default' \
  -H 'Content-Type: text/turtle' \
  --data-binary @data.ttl
```

Query the current triple count, apply a SPARQL update, and run the count query again to
verify that the count rises from `1` to `2`.

```sh
curl -fsS http://localhost:3030/catalog/sparql \
  -H 'Accept: text/csv' \
  --data-urlencode 'query=SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
curl -fsS -X POST http://localhost:3030/catalog/update \
  -H 'Content-Type: application/sparql-update' \
  --data-raw 'INSERT DATA { <https://ops.example/checkout> <https://ops.example/tier> "critical" }'
curl -fsS http://localhost:3030/catalog/sparql \
  -H 'Accept: text/csv' \
  --data-urlencode 'query=SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
```

Open `http://localhost:3030/ui/` in a browser to browse classes and resources, run queries
with visual profiles, inspect commit history, or start an isolated branch in the ontology
workbench. Container images and Nix builds include `/ui/`; source builds require the
optional web UI build step in [source build](get-started/install.md#source-build).

## Next steps

- **Semantic Web track:** continue the service operations and agent-memory scenario with named graphs, SPARQL, OWL proofs, and SHACL shapes in [Learn the Semantic Web](learn/README.md).
- **Use cases:** see agent memory, software operations, biomedical ontologies, and geospatial networks in [use cases](use-cases/README.md), or run the archived [museum catalog tutorial](examples/museum/README.md).
- **Web workbench:** browse screenshots of the query editor, graph diffs, and ontology workbench in the [UI tour](visualization/ui-tour.md).
- **Deployment and security:** configure authentication, access control, backups, and monitoring in [Deploy](deploy/README.md).
- **Reference and evaluation:** inspect the [CLI reference](reference/cli.md), [HTTP API](reference/http-api.md), [benchmarks](BENCHMARKS.md), and [engine comparison](COMPARISON.md).
